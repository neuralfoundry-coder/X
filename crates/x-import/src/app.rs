//! 앱별 변환. 읽는 키는 형식 정의와 아래 변환기에 적힌 것뿐이다. 클립보드·메모 같은 내용은 읽지 않는다.

use std::path::Path;

use serde_json::Value;
use toml::Table;

use crate::mapping::{AppDef, Kind, MapDef};
use crate::{Imported, Parsed, bad, bundle, keys, read_limited};

const MAX_ITEMS: usize = 5000;

pub fn convert(def: &AppDef, path: &Path) -> Parsed<Imported> {
    let mut out = Imported::default();
    match def.format.as_str() {
        "raycast" => raycast(&json(&read_limited(path)?)?, &mut out)?,
        "alfred" => alfred(path, &mut out)?,
        "linearmouse" => linearmouse(&json(&strip_comments(&read_limited(path)?))?, &mut out)?,
        "loop" => loop_app(def, &json(&read_limited(path)?)?, &mut out)?,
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

/// JSON의 `//`, `/* */` 주석을 지운다. 문자열 안은 건드리지 않는다.
fn strip_comments(b: &[u8]) -> Vec<u8> {
    let (mut out, mut i, mut in_str) = (Vec::with_capacity(b.len()), 0, false);
    while i < b.len() {
        let two = b.get(i..i + 2).unwrap_or(&[]);
        if in_str {
            if b[i] == b'\\' {
                out.extend_from_slice(two);
                i += 2;
                continue;
            }
            in_str = b[i] != b'"';
        } else if two == b"//" {
            i += b[i..].iter().position(|c| *c == b'\n').unwrap_or(b.len() - i);
            continue;
        } else if two == b"/*" {
            i += b[i + 2..].windows(2).position(|w| w == b"*/").map(|p| p + 4).unwrap_or(b.len() - i);
            continue;
        } else {
            in_str = b[i] == b'"';
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn linearmouse(v: &Value, out: &mut Imported) -> Parsed<()> {
    let schemes = match v.get("schemes") {
        Some(Value::Array(a)) => a.as_slice(),
        Some(o @ Value::Object(_)) => std::slice::from_ref(o),
        _ => return Err(bad("import.error.format")),
    };
    for (i, s) in schemes.iter().enumerate().take(200) {
        let name = format!("LinearMouse {}", i + 1);
        let (mut t, mut scroll, mut pointer, mut buttons) = (Table::new(), Table::new(), Table::new(), Table::new());
        t.insert("name".into(), name.clone().into());
        t.insert("origin".into(), "import:linearmouse".into());
        let cond = s.get("if").map(|c| c.as_array().and_then(|a| a.first()).unwrap_or(c));
        if s.get("if").and_then(Value::as_array).is_some_and(|a| a.len() > 1) {
            out.skip(format!("{name}: if"), "import.hint.condition");
            continue;
        }
        let mut when = Table::new();
        let mut unknown = false;
        for (k, c) in cond.and_then(Value::as_object).into_iter().flatten() {
            match (k.as_str(), c) {
                ("device", d) => {
                    let id = |k: &str| {
                        d.get(k).and_then(|x| {
                            x.as_u64().or_else(|| u64::from_str_radix(x.as_str()?.trim_start_matches("0x"), 16).ok())
                        })
                    };
                    let class = d.get("category").map(|c| c.as_array().and_then(|a| a.first()).unwrap_or(c));
                    if let (Some(v), Some(p)) = (id("vendorID"), id("productID")) {
                        when.insert("device".into(), format!("{v:04x}:{p:04x}").into());
                    } else if let Some(c @ ("mouse" | "trackpad")) = class.and_then(Value::as_str) {
                        when.insert("device-class".into(), c.into());
                    } else {
                        unknown = true;
                    }
                }
                ("app", Value::String(a)) => {
                    when.insert("app".into(), vec![a.clone()].into());
                }
                _ => unknown = true,
            }
        }
        // 조건을 잃은 채로 가져오면 엉뚱한 장치에 적용된다. 통째로 건너뛴다.
        if unknown {
            out.skip(format!("{name}: if"), "import.hint.condition");
            continue;
        }
        if !when.is_empty() {
            t.insert("if".into(), when.into());
        }
        for (part, p) in s.as_object().into_iter().flatten().filter(|(k, _)| *k != "if") {
            for (k, v) in p.as_object().into_iter().flatten() {
                let label = format!("{name}: {part}.{k}");
                match (part.as_str(), k.as_str()) {
                    // 원본은 OS 방향에 대한 반전이고 X는 최종 방향이다. 자연스러운 스크롤이 켜진 기본값으로 옮긴다.
                    ("scrolling", "reverse") => {
                        let axis = |a: &str| v.as_bool().or_else(|| v.get(a)?.as_bool());
                        for (a, key) in [("vertical", "direction"), ("horizontal", "direction_horizontal")] {
                            if let Some(r) = axis(a) {
                                scroll.insert(key.into(), if r { "standard" } else { "system" }.into());
                            }
                        }
                        out.approx.push(("config.toml".into(), name.clone()));
                    }
                    ("scrolling", "speed") => match num(v).filter(|n| (0.1..=10.0).contains(n)) {
                        Some(n) => {
                            scroll.insert("speed".into(), n.into());
                        }
                        None => out.skip(label, "import.hint.out_of_range"),
                    },
                    ("pointer", "speed") => match num(v).filter(|n| (0.0..=1.0).contains(n)) {
                        Some(n) => {
                            pointer.insert("speed".into(), n.into());
                        }
                        None => out.skip(label, "import.hint.out_of_range"),
                    },
                    ("pointer", "disableAcceleration") => {
                        if v.as_bool() == Some(true) {
                            pointer.insert("acceleration".into(), "off".into());
                        }
                    }
                    ("buttons", "mappings") => {
                        for m in v.as_array().into_iter().flatten().take(64) {
                            let b = m.get("button").and_then(Value::as_u64);
                            let plain = ["command", "shift", "option", "control"]
                                .iter()
                                .all(|k| m.get(*k).and_then(Value::as_bool) != Some(true));
                            let act = match m.get("action").and_then(Value::as_str) {
                                Some("mouse.button.back") => Some("back"),
                                Some("mouse.button.forward") => Some("forward"),
                                _ => None,
                            };
                            match (b, act) {
                                (Some(b @ 2..=15), Some(a)) if plain => {
                                    let key = if b == 2 { "middle".into() } else { format!("button{}", b + 1) };
                                    buttons.insert(key, a.into());
                                }
                                _ => out.skip(label.clone(), "import.hint.no_match"),
                            }
                        }
                    }
                    _ => out.skip(label, "import.hint.no_match"),
                }
            }
        }
        let empty = scroll.is_empty() && pointer.is_empty() && buttons.is_empty();
        for (k, v) in [("scroll", scroll), ("pointer", pointer), ("buttons", buttons)] {
            if !v.is_empty() {
                t.insert(k.into(), v.into());
            }
        }
        if !empty {
            let c = out.files.entry("config.toml".into()).or_default();
            let i = c.entry("input").or_insert_with(|| Table::new().into());
            if let Some(a) = i
                .as_table_mut()
                .and_then(|i| i.entry("scheme").or_insert_with(|| toml::Value::Array(vec![])).as_array_mut())
            {
                a.push(t.into());
            }
        }
    }
    Ok(())
}

/// 키 바인딩 내보내기: `[{direction, keybind: [키 코드]}]`. 트리거 키는 함께 눌러야 하는 수식키다.
fn loop_app(def: &AppDef, v: &Value, out: &mut Imported) -> Parsed<()> {
    let list = v.as_array().or_else(|| v.get("actions")?.as_array()).ok_or_else(|| bad("import.error.format"))?;
    let codes = |v: Option<&Value>| -> Vec<u64> {
        v.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect()
    };
    let trigger = codes(v.get("triggerKey"));
    for x in list.iter().take(MAX_ITEMS) {
        let Some(dir) = text(x, "direction") else { continue };
        let mut k = codes(x.get("keybind"));
        if k.is_empty() {
            continue;
        }
        k.extend(&trigger);
        match (def.shortcuts.get(dir), keys::from_codes(&k)) {
            (Some(c), Some(chord)) => out.bind(c, chord),
            (Some(_), None) => out.skip(dir, "import.hint.trigger"),
            (None, _) => out.skip(dir, "import.hint.no_match"),
        }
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
        handle(&Request::App { app: app.into(), path: p })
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
        let i =
            ok(run("mos", "a.plist", &plist_of(json!({"smooth": true, "step": 35.0, "duration": 4.0, "speed": 2.7}))));
        let s = &i.files["config.toml"]["input"]["default"]["scroll"];
        assert_eq!(
            (s["smooth"].as_bool(), s["step"].as_integer(), s["duration_ms"].as_integer()),
            (Some(true), Some(35), Some(300))
        );
        assert!(i.approx.contains(&("config.toml".into(), "input.default.scroll.step".into())));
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
        let i = ok(handle(&Request::App { app: "alfred".into(), path: p }));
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
    fn fr_set_016_linearmouse_schemes() {
        let src = r#"{ // 주석
          "schemes": [
            {"if": {"device": {"category": "mouse"}}, "scrolling": {"reverse": {"vertical": true}, "distance": "auto"},
             "pointer": {"disableAcceleration": true, "speed": 0.4},
             "buttons": {"mappings": [{"button": 3, "action": "mouse.button.back"}, {"button": 4, "command": true, "action": "mouse.button.back"}]}},
            {"if": {"display": "X//Y"}, "pointer": {"speed": 0.2}}
          ] }"#;
        let i = ok(run("linearmouse", "l.json", src.as_bytes()));
        let s = i.files["config.toml"]["input"]["scheme"].as_array().unwrap();
        assert_eq!(s.len(), 1, "조건을 옮기지 못한 스킴은 통째로 건너뛴다");
        assert_eq!(s[0]["if"]["device-class"].as_str(), Some("mouse"));
        assert_eq!(
            (s[0]["scroll"]["direction"].as_str(), s[0]["buttons"]["button4"].as_str()),
            (Some("standard"), Some("back"))
        );
        assert_eq!(s[0]["buttons"].as_table().unwrap().len(), 1);
        assert_eq!(s[0]["origin"].as_str(), Some("import:linearmouse"));
    }

    #[test]
    fn fr_set_016_loop_keybinds() {
        let j = json!({"triggerKey": [59, 58], "actions": [{"direction": "leftHalf", "keybind": [123]}, {"direction": "custom", "keybind": [0]}, {"direction": "maximize", "keybind": []}]});
        let i = ok(run("loop", "k.json", j.to_string().as_bytes()));
        assert_eq!(i.files["keymap.toml"]["bindings"]["window.snap.left-half"].as_str(), Some("Ctrl+Alt+Left"));
        assert!(i.skipped.iter().any(|n| n.label == "custom"));
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        for a in mapping::apps() {
            for b in [&b""[..], b"{", b"bplist00garbage", b"<plist><dict>", b"[]", b"PK\x03\x04"] {
                assert!(matches!(run(&a.id, "x", b), Response::Err(_)), "{} {b:?}", a.id);
            }
        }
        assert!(matches!(handle(&Request::App { app: "none".into(), path: "/dev/zero".into() }), Response::Err(_)));
        assert!(matches!(handle(&Request::App { app: "raycast".into(), path: "/dev/zero".into() }), Response::Err(_)));
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_json_never_panics(s in "[\\[\\]{}\",:0-9a-z ]{0,80}", b in proptest::collection::vec(0u8.., 0..64)) {
            for a in ["raycast", "linearmouse", "loop", "rectangle"] {
                let def = mapping::app(a).unwrap();
                if let Ok(v) = json(&strip_comments(s.as_bytes())) {
                    let mut o = Imported::default();
                    let _ = raycast(&v, &mut o);
                    let _ = linearmouse(&v, &mut o);
                    let _ = loop_app(def, &v, &mut o);
                    mapped(def, &v, &mut o);
                }
            }
            let _ = document(&b);
            strip_comments(&b);
        }
    }
}
