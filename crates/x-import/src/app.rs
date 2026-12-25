//! 앱별 변환. 읽는 키는 형식 정의와 아래 변환기에 적힌 것뿐이다. 클립보드·메모 같은 내용은 읽지 않는다.

use std::path::Path;

use serde_json::Value;
use toml::Table;

use crate::mapping::{AppDef, Kind, MapDef};
use crate::{Imported, Parsed, bad, bundle, keys, read_limited};

const MAX_ITEMS: usize = 5000;

pub fn convert(def: &AppDef, path: &Path, os_natural: bool) -> Parsed<Imported> {
    let mut out = Imported::default();
    match def.format.as_str() {
        "raycast" => raycast(&json(&read_limited(path)?)?, &mut out)?,
        "alfred" => alfred(path, &mut out)?,
        "linearmouse" => linearmouse(&read_limited(path)?, os_natural, &mut out)?,
        _ => mapped(def, &document(&read_limited(path)?)?, &mut out),
    }
    for s in &def.skip {
        out.skip(&s.label, &s.hint);
    }
    if out.files.is_empty() && out.skipped.len() == def.skip.len() {
        return Err(bad("import.error.nothing"));
    }
    Ok(out)
}

fn json(b: &[u8]) -> Parsed<Value> {
    serde_json::from_slice(b).map_err(|_| bad("import.error.format"))
}

/// plist(이진·XML) 또는 JSON.
fn document(b: &[u8]) -> Parsed<Value> {
    if b.starts_with(b"bplist") || b.trim_ascii_start().starts_with(b"<") {
        let v: plist::Value = plist::from_bytes(b).map_err(|_| bad("import.error.format"))?;
        return Ok(from_plist(v, 0));
    }
    json(b)
}

fn from_plist(v: plist::Value, depth: usize) -> Value {
    if depth > 64 {
        return Value::Null;
    }
    match v {
        plist::Value::Array(a) => a.into_iter().map(|v| from_plist(v, depth + 1)).collect(),
        plist::Value::Dictionary(d) => {
            Value::Object(d.into_iter().map(|(k, v)| (k, from_plist(v, depth + 1))).collect())
        }
        plist::Value::Boolean(b) => b.into(),
        plist::Value::Real(f) => f.into(),
        plist::Value::Integer(i) => {
            i.as_signed().map(Value::from).or_else(|| i.as_unsigned().map(Value::from)).unwrap_or(Value::Null)
        }
        plist::Value::String(s) => s.into(),
        // 묶인 데이터 안에 JSON이나 plist를 넣어 두는 앱이 있다.
        plist::Value::Data(d) => {
            serde_json::from_slice(&d).unwrap_or_else(|_| match plist::from_bytes::<plist::Value>(&d) {
                Ok(v) => from_plist(v, depth + 8),
                Err(_) => Value::Null,
            })
        }
        _ => Value::Null,
    }
}

fn at<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    // 키 이름에 점이 들어 있는 앱도 있어 통째로 먼저 찾는다.
    v.get(path).or_else(|| path.split('.').try_fold(v, |v, k| v.get(k)))
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_bool().map(|b| f64::from(u8::from(b)))).or_else(|| v.as_str()?.trim().parse().ok())
}

fn boolean(v: &Value) -> Option<bool> {
    v.as_bool().or_else(|| num(v).map(|n| n != 0.0))
}

fn value(m: &MapDef, v: &Value) -> Option<toml::Value> {
    let n = || {
        let n = num(v)? * m.scale;
        let inside = n.is_finite() && m.min.is_none_or(|x| n >= x) && m.max.is_none_or(|x| n <= x);
        inside.then_some(n)
    };
    Some(match m.kind {
        Kind::Int => (n()?.round() as i64).into(),
        Kind::Float => n()?.into(),
        Kind::Seconds => format!("{}s", n()?.round() as i64).into(),
        Kind::Bool => boolean(v)?.into(),
        Kind::Enum => {
            let key = num(v).map(|n| n.to_string()).or_else(|| v.as_str().map(String::from))?;
            m.values.get(&key)?.clone()
        }
        Kind::List => {
            let inner;
            let a = match v.as_str() {
                Some(s) => {
                    inner = serde_json::from_str::<Value>(s).ok()?;
                    inner.as_array()?
                }
                None => v.as_array()?,
            };
            toml::Value::Array(a.iter().filter_map(|x| x.as_str().map(|s| s.into())).take(MAX_ITEMS).collect())
        }
    })
}

fn mapped(def: &AppDef, doc: &Value, out: &mut Imported) {
    for m in &def.map {
        let Some((from, v)) = m.from.iter().find_map(|k| at(doc, k).map(|v| (k, v))) else { continue };
        match value(m, v) {
            Some(v) => {
                out.set("config.toml", &m.to, v);
                if m.approx {
                    out.approx.push(("config.toml".into(), m.to.clone()));
                }
            }
            None => out.skip(from, "import.hint.out_of_range"),
        }
    }
    let root = if def.shortcut_root.is_empty() { doc } else { doc.get(&def.shortcut_root).unwrap_or(doc) };
    let Some(o) = root.as_object() else { return };
    for (k, v) in o.iter().take(MAX_ITEMS) {
        let Some(chord) = keys::from_value(v) else { continue };
        match def.shortcuts.get(k) {
            Some(c) => out.bind(c, chord),
            // 단축키가 있는데 대응하는 커맨드가 없으면 알려 준다.
            None => out.skip(format!("{k} ({chord})"), "import.hint.no_match"),
        }
    }
}

fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// 같은 이름이 둘이면 병합할 때 구분되지 않는다. 뒤엣것에 번호를 붙인다.
fn unique(seen: &mut std::collections::HashSet<String>, name: &str) -> String {
    let mut n = name.to_string();
    let mut i = 2;
    while !seen.insert(n.clone()) {
        n = format!("{name} {i}");
        i += 1;
    }
    n
}

/// 스니펫 내보내기 `[{name, text, keyword?}]`, 퀵링크 내보내기 `[{name, link}]`.
fn raycast(v: &Value, out: &mut Imported) -> Parsed<()> {
    let a = v.as_array().ok_or_else(|| bad("import.error.format"))?;
    let mut seen = Default::default();
    for x in a.iter().take(MAX_ITEMS) {
        let Some(name) = text(x, "name") else { continue };
        if let Some(t) = text(x, "text") {
            snippet(out, unique(&mut seen, name), text(x, "keyword"), t, "raycast");
        } else if let Some(link) = text(x, "link") {
            let mut t = Table::new();
            t.insert("name".into(), unique(&mut seen, name).into());
            t.insert("url".into(), link.replace("{argument}", "{query}").into());
            t.insert("origin".into(), "import:raycast".into());
            out.push("quicklinks.toml", "quicklink", t);
        }
    }
    Ok(())
}

fn snippet(out: &mut Imported, name: String, keyword: Option<&str>, body: &str, app: &str) {
    let mut t = Table::new();
    if body.contains('{') && body.contains('}') {
        // 자리표시자 문법은 앱마다 다르다.
        out.approx.push(("snippets.toml".into(), name.clone()));
    }
    t.insert("name".into(), name.into());
    if let Some(k) = keyword {
        t.insert("keyword".into(), k.into());
    }
    t.insert("text".into(), body.into());
    t.insert("origin".into(), format!("import:{app}").into());
    out.push("snippets.toml", "snippet", t);
}

fn alfred(path: &Path, out: &mut Imported) -> Parsed<()> {
    let mut seen = Default::default();
    let mut one = |b: &[u8], out: &mut Imported| {
        if let Ok(v) = json(b)
            && let Some(s) = v.get("alfredsnippet")
            && let Some(body) = text(s, "snippet")
        {
            let name = text(s, "name").unwrap_or_else(|| text(s, "keyword").unwrap_or("snippet"));
            snippet(out, unique(&mut seen, name), text(s, "keyword"), body, "alfred");
        }
    };
    if !path.is_dir() {
        for (name, body) in bundle::unzip(&read_limited(path)?)? {
            if name.ends_with(".json") {
                one(&body, out);
            }
        }
        return Ok(());
    }
    let list = |p: &Path| -> Vec<std::path::PathBuf> {
        let mut v: Vec<_> =
            std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).take(MAX_ITEMS).collect();
        v.sort();
        v
    };
    for dir in list(&path.join("snippets")) {
        for f in list(&dir).iter().filter(|f| f.extension().is_some_and(|e| e == "json")) {
            if let Ok(b) = read_limited(f) {
                one(&b, out);
            }
        }
    }
    let sites = path.join("preferences/features/websearch/prefs.plist");
    if let Ok(b) = read_limited(&sites)
        && let Some(o) = document(&b)?.get("customSites").and_then(Value::as_object)
    {
        let mut seen = Default::default();
        for s in o.values().take(MAX_ITEMS) {
            let (Some(url), Some(k)) = (text(s, "url"), text(s, "keyword")) else { continue };
            let mut t = Table::new();
            t.insert("name".into(), unique(&mut seen, text(s, "text").unwrap_or(k)).into());
            t.insert("keyword".into(), k.into());
            t.insert("url".into(), url.into());
            t.insert("origin".into(), "import:alfred".into());
            out.push("quicklinks.toml", "quicklink", t);
        }
    }
    // 워크플로는 이름만 보여 준다.
    for w in list(&path.join("workflows")) {
        if let Ok(v) = read_limited(&w.join("info.plist")).and_then(|b| document(&b))
            && let Some(n) = text(&v, "name")
        {
            out.skip(n, "import.hint.workflow");
        }
    }
    Ok(())
}

/// 스킴 변환은 입력 모듈의 것을 쓴다 (FR-INP-011).
fn linearmouse(b: &[u8], os_natural: bool, out: &mut Imported) -> Parsed<()> {
    let s = std::str::from_utf8(b).map_err(|_| bad("import.error.format"))?;
    let i = x_mod_input::import::linearmouse(s, os_natural).map_err(|_| bad("import.error.format"))?;
    for u in i.unsupported {
        out.skip(u, "import.hint.no_match");
    }
    if !i.schemes.is_empty() {
        let list = toml::Value::Array(i.schemes.into_iter().take(MAX_ITEMS).map(toml::Value::Table).collect());
        out.set("config.toml", "input.scheme", list);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Request, Response, handle, mapping};
    use serde_json::json;

    fn run(app: &str, name: &str, body: &[u8]) -> Response {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(name);
        std::fs::write(&p, body).unwrap();
        handle(&Request::App { app: app.into(), path: p, os_natural: true })
    }
    fn ok(r: Response) -> Imported {
        match r {
            Response::Ok(i) => i,
            Response::Err(e) => panic!("{}", e.key),
        }
    }
    fn plist_of(v: Value) -> Vec<u8> {
        let mut b = Vec::new();
        plist::to_writer_binary(&mut b, &v).unwrap();
        b
    }

    #[test]
    fn fr_set_016_rectangle_json_and_plist() {
        let j = json!({
            "bundleId": "com.knollsoft.Rectangle",
            "defaults": {"gapSize": {"float": 8}, "disabledApps": {"string": "[\"com.example.a\"]"}},
            "shortcuts": {
                "leftHalf": {"keyCode": 123, "modifierFlags": 786432},
                "larger": {"keyCode": 24, "modifierFlags": 786432},
                "center": {}
            }
        });
        let i = ok(run("rectangle", "RectangleConfig.json", j.to_string().as_bytes()));
        assert_eq!(i.files["config.toml"]["window"]["gap"].as_integer(), Some(8));
        assert_eq!(i.files["config.toml"]["window"]["ignore"][0].as_str(), Some("com.example.a"));
        let b = i.files["keymap.toml"]["bindings"].as_table().unwrap();
        assert_eq!((b.len(), b["window.snap.left-half"].as_str()), (1, Some("Ctrl+Alt+Left")));
        assert!(i.skipped.iter().any(|n| n.label == "larger (Ctrl+Alt+=)"), "대응이 없는 동작은 알려 준다");

        let p = plist_of(json!({"gapSize": 70.0, "maximize": {"keyCode": 36, "modifierFlags": 786432}, "SUFoo": 1}));
        let i = ok(run("rectangle", "x.plist", &p));
        assert_eq!(i.files["keymap.toml"]["bindings"]["window.snap.maximize"].as_str(), Some("Ctrl+Alt+Enter"));
        assert!(!i.files.contains_key("config.toml"), "범위를 벗어난 값은 옮기지 않는다");
        assert!(i.skipped.iter().any(|n| n.label == "gapSize"));
    }

    #[test]
    fn fr_set_016_simple_preferences() {
        let i = ok(run(
            "stats",
            "a.plist",
            &plist_of(json!({"CPU_state": true, "RAM_state": false, "CPU_updateInterval": 3})),
        ));
        assert_eq!(i.files["config.toml"]["monitor"]["interval"].as_str(), Some("2s"));
        assert_eq!(i.files["config.toml"]["monitor"]["widgets"]["memory"]["enabled"].as_bool(), Some(false));
        let i = ok(run("aldente", "a.plist", &plist_of(json!({"chargeVal": 80}))));
        assert_eq!(i.files["config.toml"]["power"]["charge"]["limit"].as_integer(), Some(80));
        let i = ok(run("hidden-bar", "a.plist", &plist_of(json!({"numberOfSecondForAutoHide": 10.0}))));
        assert_eq!(i.files["config.toml"]["menubar"]["reveal"]["rehide_after"].as_str(), Some("10s"));
    }

    #[test]
    fn fr_set_016_raycast_files() {
        let i = ok(run(
            "raycast",
            "s.json",
            json!([{"name": "주소", "text": "서울", "keyword": ";addr"}, {"name": "주소", "text": "{clipboard}"}])
                .to_string()
                .as_bytes(),
        ));
        let s = i.files["snippets.toml"]["snippet"].as_array().unwrap();
        assert_eq!((s[0]["keyword"].as_str(), s[1]["name"].as_str()), (Some(";addr"), Some("주소 2")));
        assert_eq!(s[0]["origin"].as_str(), Some("import:raycast"));
        assert_eq!(i.approx.len(), 1);
        let i = ok(run(
            "raycast",
            "q.json",
            json!([{"name": "검색", "link": "https://e.com/?q={argument}"}]).to_string().as_bytes(),
        ));
        assert_eq!(i.files["quicklinks.toml"]["quicklink"][0]["url"].as_str(), Some("https://e.com/?q={query}"));
    }

    #[test]
    fn fr_set_016_alfred_folder_and_archive() {
        let one =
            |n: &str| json!({"alfredsnippet": {"name": n, "keyword": "!a", "snippet": "본문", "uid": "1"}}).to_string();
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("A.alfredpreferences");
        for (f, b) in [
            ("snippets/모음/a.json", one("하나").into_bytes()),
            ("workflows/w1/info.plist", plist_of(json!({"name": "내 워크플로"}))),
            (
                "preferences/features/websearch/prefs.plist",
                plist_of(
                    json!({"customSites": {"u": {"keyword": "ex", "text": "예제", "url": "https://e.com/{query}"}}}),
                ),
            ),
        ] {
            let f = p.join(f);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, b).unwrap();
        }
        let i = ok(handle(&Request::App { app: "alfred".into(), path: p, os_natural: true }));
        assert_eq!(i.files["snippets.toml"]["snippet"][0]["text"].as_str(), Some("본문"));
        assert_eq!(i.files["quicklinks.toml"]["quicklink"][0]["keyword"].as_str(), Some("ex"));
        assert!(i.skipped.iter().any(|n| n.label == "내 워크플로" && n.reason.key == "import.hint.workflow"));
        let z = bundle::zip(&[("하나.json".to_string(), one("하나").into_bytes())].into()).unwrap();
        assert_eq!(
            ok(run("alfred", "c.alfredsnippets", &z)).files["snippets.toml"]["snippet"].as_array().unwrap().len(),
            1
        );
    }

    #[test]
    fn fr_inp_011_linearmouse_uses_os_direction() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("linearmouse.json");
        let src = r#"{"schemes":[{"if":{"device":{"category":"mouse"}},"scrolling":{"reverse":{"vertical":true}}},{"if":{"display":7},"pointer":{"speed":0.2}}]}"#;
        std::fs::write(&p, src).unwrap();
        for (os_natural, want) in [(true, "standard"), (false, "natural")] {
            let i = ok(handle(&Request::App { app: "linearmouse".into(), path: p.clone(), os_natural }));
            let s = i.files["config.toml"]["input"]["scheme"].as_array().unwrap();
            assert_eq!((s.len(), s[0]["scroll"]["direction"].as_str()), (1, Some(want)));
            assert_eq!(s[0]["origin"].as_str(), Some("import:linearmouse"));
            assert!(!i.skipped.is_empty(), "옮기지 못한 조건을 알려 준다");
        }
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        for a in mapping::apps() {
            for b in [&b""[..], b"{", b"bplist00garbage", b"<plist><dict>", b"[]", b"PK\x03\x04"] {
                assert!(matches!(run(&a.id, "x", b), Response::Err(_)), "{} {b:?}", a.id);
            }
        }
        assert!(matches!(
            handle(&Request::App { app: "none".into(), path: "/dev/zero".into(), os_natural: true }),
            Response::Err(_)
        ));
        assert!(matches!(
            handle(&Request::App { app: "raycast".into(), path: "/dev/zero".into(), os_natural: true }),
            Response::Err(_)
        ));
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_json_never_panics(s in "[\\[\\]{}\",:0-9a-z ]{0,80}", b in proptest::collection::vec(0u8.., 0..64)) {
            for a in ["raycast", "rectangle", "stats"] {
                let def = mapping::app(a).unwrap();
                if let Ok(v) = json(s.as_bytes()) {
                    let mut o = Imported::default();
                    let _ = raycast(&v, &mut o);
                    mapped(def, &v, &mut o);
                }
            }
            let _ = document(&b);
            let _ = linearmouse(s.as_bytes(), true, &mut Imported::default());
        }
    }
}
