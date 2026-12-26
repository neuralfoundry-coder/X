//! 밖에서 온 설정: 다른 앱, 번들, 공유 파일, `x://import` 링크 (FR-SET-015–023, 070).
//!
//! 해석은 격리된 `x-worker import` 프로세스가 하고 여기서는 결과만 받는다. 순서는 언제나 미리보기 → 선택 → 병합이다.
//! 다른 앱의 파일은 읽기만 한다.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde_json::json;
#[cfg(not(windows))]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use x_command::Keymap;
use x_config::{PlanItem, Seg};
use x_core::store::StateStore;
use x_core::*;
use x_i18n::LocalizedText;
use x_import::{AppDef, Imported, Request, Response};
use x_viewmodel::*;

use crate::Agent;
use crate::core_views::button;
use crate::rows::{info, literal, row, section, toggle};

pub const SHEET: &str = "import";
const TIMEOUT: Duration = Duration::from_secs(20);
/// 해석 결과의 상한. 원본보다 클 이유가 없다.
#[cfg(not(windows))]
const MAX_OUTPUT: u64 = 2 * x_import::MAX_INPUT_BYTES;
/// 링크로 받는 파일의 상한.
const MAX_LINK_BYTES: u64 = 8 * 1024 * 1024;

type ParseFn = Arc<dyn Fn(&Request) -> Response + Send + Sync>;

#[derive(Default)]
pub struct Importer {
    /// 테스트에서 프로세스 대신 쓴다.
    direct: RwLock<Option<ParseFn>>,
    home: RwLock<Option<PathBuf>>,
    st: Mutex<Option<ImportState>>,
}

#[derive(Clone)]
pub struct Found {
    pub def: &'static AppDef,
    pub running: bool,
    pub version: Option<String>,
    /// 자동으로 읽을 자리.
    pub file: Option<PathBuf>,
}

#[derive(Clone, Default)]
struct ImportState {
    found: Vec<Found>,
    chosen: BTreeSet<String>,
    /// 사용자가 준 파일 (앱 ID → 경로).
    files: BTreeMap<String, PathBuf>,
    preview: Option<Preview>,
    error: Option<String>,
    /// 백업에 남길 계기.
    reason: &'static str,
}

#[derive(Clone, Default)]
struct Preview {
    items: Vec<Item>,
    skipped: Vec<(String, x_import::Note)>,
    scripts: Vec<(String, String, bool, bool)>,
    errors: Vec<(String, LocalizedText)>,
    made_on: Option<String>,
}

#[derive(Clone)]
struct Item {
    source: String,
    plan: PlanItem,
    approx: bool,
    include: bool,
    /// 같은 조합을 쓰는 다른 커맨드.
    clash: Option<String>,
}

impl Item {
    fn command(&self) -> Option<&str> {
        match (self.plan.file.as_str(), self.plan.addr.as_slice()) {
            ("keymap.toml", [Seg::Key(b), Seg::Key(c)]) if b == "bindings" => Some(c),
            _ => None,
        }
    }
}

fn helper() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?.parent()?.join(if cfg!(windows) { "x-worker.exe" } else { "x-worker" });
    p.is_file().then_some(p)
}

/// 격리해서 띄운 작업 프로세스에서 해석한다. 격리할 수 없으면 해석하지 않는다.
#[cfg(windows)]
async fn parse_in_process(req: &Request) -> Option<Response> {
    let (exe, body) = (helper()?, serde_json::to_string(req).ok()?);
    let (mut child, tx, mut rx) = x_ipc::WorkerProcess::spawn_import(&exe).ok()?;
    let work = tokio::task::spawn_blocking(move || {
        tx.send(&body).ok()?;
        rx.recv::<String>().ok()
    });
    let out = tokio::time::timeout(TIMEOUT, work).await;
    // 시간이 넘으면 프로세스를 끝내 기다리던 스레드도 풀어 준다.
    child.kill();
    serde_json::from_str(&out.ok()?.ok()??).ok()
}

#[cfg(not(windows))]
/// 권한도 환경도 없는 짧은 프로세스에서 해석한다.
async fn parse_in_process(req: &Request) -> Option<Response> {
    let mut child = tokio::process::Command::new(helper()?)
        .arg("import")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let (mut i, o) = (child.stdin.take()?, child.stdout.take()?);
    let body = serde_json::to_vec(req).ok()?;
    let work = async {
        i.write_all(&body).await.ok()?;
        drop(i);
        let mut out = Vec::new();
        o.take(MAX_OUTPUT).read_to_end(&mut out).await.ok()?;
        serde_json::from_slice(&out).ok()
    };
    tokio::time::timeout(TIMEOUT, work).await.ok().flatten()
}

async fn parse(a: &Agent, req: Request) -> Response {
    let direct = a.importer.direct.read().clone();
    let r = match direct {
        Some(f) => tokio::task::spawn_blocking(move || f(&req)).await.ok(),
        None => parse_in_process(&req).await,
    };
    r.unwrap_or_else(|| Response::Err(LocalizedText::new("import.error.helper")))
}

fn home(a: &Agent) -> Option<PathBuf> {
    a.importer.home.read().clone().or_else(|| std::env::var_os("HOME").map(PathBuf::from))
}

impl Agent {
    /// 테스트용: 해석을 이 함수로, 홈 디렉터리를 이 자리로 바꾼다.
    #[doc(hidden)]
    pub fn set_import_for_test(&self, home: &Path, parse: ParseFn) {
        *self.importer.home.write() = Some(home.into());
        *self.importer.direct.write() = Some(parse);
    }
}

/// 설치되어 있는, 형식 정의가 있는 앱 (FR-SET-015).
pub fn detect(a: &Agent) -> Vec<Found> {
    let p = &a.manager.env().platform;
    let apps = p.apps.list().unwrap_or_default();
    let home = home(a);
    x_import::apps()
        .iter()
        .filter_map(|def| {
            let e = apps.iter().find(|e| def.bundle_ids.contains(&e.id))?;
            let expand = |s: &String| home.as_ref().map(|h| h.join(s.trim_start_matches("~/")));
            Some(Found {
                def,
                running: e.running,
                version: p.host.app_version(&e.path),
                file: def.paths.iter().filter_map(expand).find(|p| p.exists()),
            })
        })
        .collect()
}

fn os_natural(a: &Agent) -> bool {
    a.manager.env().platform.pointer.natural_scroll().ok().flatten().unwrap_or(true)
}

// ───────────────────────────── 시작 ─────────────────────────────

/// 감지한 앱을 고르는 단계부터 연다. 앱이나 파일을 받았으면 곧바로 미리보기를 만든다.
pub async fn begin(a: &Arc<Agent>, app: Option<&str>, file: Option<&Path>) -> Result<(), LocalizedText> {
    let found = detect(a);
    let mut st = ImportState { reason: "import", ..Default::default() };
    st.chosen = match app {
        Some(id) => {
            let def = x_import::app(id).ok_or_else(|| LocalizedText::new("import.error.unknown_app"))?;
            if let Some(f) = file {
                st.files.insert(def.id.clone(), f.into());
            }
            [def.id.clone()].into()
        }
        None => found.iter().map(|f| f.def.id.clone()).collect(),
    };
    st.found = found;
    // 앱을 적지 않은 파일은 확장자로 고른다.
    if let (None, Some(f)) = (app, file) {
        let id = app_for_file(f, &st.found).ok_or_else(|| LocalizedText::new("import.error.format"))?;
        st.chosen = [id.clone()].into();
        st.files.insert(id, f.into());
    }
    let direct = app.is_some() || file.is_some();
    *a.importer.st.lock() = Some(st);
    if direct {
        read_chosen(a).await;
    }
    Ok(())
}

/// 확장자가 맞는 앱. 여러 개면 설치된 앱이 먼저다.
fn app_for_file(f: &Path, found: &[Found]) -> Option<String> {
    let ext = f.extension()?.to_str()?.to_lowercase();
    let fits = |d: &&AppDef| d.exports.contains(&ext);
    let by_name = |d: &&AppDef| {
        let n = f.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_lowercase();
        n.contains(&d.id) || n.contains(&d.name.to_lowercase())
    };
    let all: Vec<&AppDef> = x_import::apps().iter().filter(fits).collect();
    let named = all.iter().copied().find(by_name);
    let installed = found.iter().map(|f| f.def).find(fits);
    named.or(installed).or_else(|| (all.len() == 1).then(|| all[0])).map(|d| d.id.clone())
}

pub fn found_any(a: &Agent) -> bool {
    a.importer.st.lock().as_ref().is_some_and(|s| !s.found.is_empty())
}

pub fn in_preview(a: &Agent) -> bool {
    a.importer.st.lock().as_ref().is_some_and(|s| s.preview.is_some())
}

pub fn back_to_pick(a: &Agent) {
    if let Some(s) = a.importer.st.lock().as_mut() {
        s.preview = None;
    }
}

/// 고른 앱을 읽어 미리보기를 만든다.
pub async fn read_chosen(a: &Arc<Agent>) {
    let Some(st) = a.importer.st.lock().clone() else { return };
    let natural = os_natural(a);
    let mut sources = Vec::new();
    let mut errors = Vec::new();
    for id in &st.chosen {
        let Some(def) = x_import::app(id) else { continue };
        let path = st.files.get(id).cloned().or_else(|| st.found.iter().find(|f| f.def.id == *id)?.file.clone());
        let mut got = match path {
            Some(path) => match parse(a, Request::App { app: id.clone(), path, os_natural: natural }).await {
                Response::Ok(i) => i,
                Response::Err(e) => {
                    errors.push((def.name.clone(), e));
                    Imported::default()
                }
            },
            None => {
                if !def.exports.is_empty() {
                    let ext = def.exports.iter().map(|e| format!(".{e}")).collect::<Vec<_>>().join(", ");
                    errors.push((def.name.clone(), LocalizedText::new("import.need_export").arg("ext", ext)));
                }
                Imported {
                    skipped: def
                        .skip
                        .iter()
                        .map(|s| x_import::Note { label: s.label.clone(), reason: LocalizedText::new(&s.hint) })
                        .collect(),
                    ..Default::default()
                }
            }
        };
        // 단축키를 읽지 못하는 앱은 같은 배정의 세트로 대신한다.
        if !got.files.contains_key("keymap.toml")
            && let Some(set) = x_import::shortcut_set(&def.suggest_set)
        {
            got.files.insert("keymap.toml".into(), bindings(set));
        }
        sources.push((def.name.clone(), got));
    }
    let mut p = preview(a, sources);
    p.errors = errors;
    if let Some(s) = a.importer.st.lock().as_mut() {
        s.preview = Some(p);
    }
}

fn bindings(set: &BTreeMap<String, String>) -> toml::Table {
    let b: toml::Table = set.iter().map(|(c, k)| (c.clone(), k.clone().into())).collect();
    [("bindings".to_string(), b.into())].into_iter().collect()
}

/// 번들이나 공유 파일의 미리보기를 연다 (FR-SET-070).
pub async fn begin_bundle(a: &Arc<Agent>, path: &Path) -> Result<(), LocalizedText> {
    let got = match parse(a, Request::Bundle { path: path.into() }).await {
        Response::Ok(i) => i,
        Response::Err(e) => return Err(e),
    };
    let name = path.file_stem().and_then(|n| n.to_str()).unwrap_or("bundle").to_string();
    let p = preview(a, vec![(name, got)]);
    *a.importer.st.lock() = Some(ImportState { preview: Some(p), reason: "bundle", ..Default::default() });
    Ok(())
}

/// `x://import?url=…`. https만 받고, 받은 뒤에는 파일과 똑같이 다룬다.
pub async fn begin_link(a: &Arc<Agent>, url: &str) -> Result<(), LocalizedText> {
    // 링크는 아무 웹 페이지나 만들 수 있다. 이 컴퓨터의 다른 서버를 두드리는 데 쓰이지 않게 한다.
    if !url.trim().to_ascii_lowercase().starts_with("https://") {
        return Err(LocalizedText::new("cloud.error.bad_url"));
    }
    let (svc, u) = (a.cloud.service.clone(), url.trim().to_string());
    let body = tokio::task::spawn_blocking(move || svc.http.get(&u, MAX_LINK_BYTES)).await;
    let body = body.map_err(|_| LocalizedText::new("cloud.error.offline"))?.map_err(|e| LocalizedText::new(e.key()))?;
    let dir = a.dirs.cache.join("incoming");
    let bundle = url.split(['?', '#']).next().is_some_and(|p| p.ends_with(".xbundle"));
    let path = dir.join(if bundle { "link.xbundle" } else { "link.toml" });
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&path, body))
        .map_err(|_| LocalizedText::new("cloud.error.io"))?;
    let r = begin_bundle(a, &path).await;
    let _ = std::fs::remove_file(&path);
    r
}

/// 가져온 규칙은 꺼 둔다. 남이 만든 것이 읽어 보기도 전에 움직이지 않게 한다.
/// 이미 있는 규칙과 같은 것은 지금 상태를 그대로 둔다.
fn switched_off(rules: &toml::Table, now: &toml::Table) -> toml::Table {
    let list = |t: &toml::Table| t.get("rule").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    let bare = |r: &toml::Value| {
        let mut r = r.clone();
        r.as_table_mut().and_then(|t| t.remove("enabled"));
        r
    };
    let own = list(now);
    let mut t = rules.clone();
    for r in t.get_mut("rule").and_then(|r| r.as_array_mut()).into_iter().flatten() {
        if let Some(same) = own.iter().find(|o| bare(o) == bare(r)) {
            *r = same.clone();
        } else if let Some(r) = r.as_table_mut() {
            r.insert("enabled".into(), false.into());
        }
    }
    t
}

fn preview(a: &Agent, sources: Vec<(String, Imported)>) -> Preview {
    let mut p = Preview::default();
    for (source, got) in sources {
        p.made_on = p.made_on.or(got.made_on);
        for (file, table) in &got.files {
            let table =
                &if file == "rules.toml" { switched_off(table, &a.config.file_table(file)) } else { table.clone() };
            for plan in x_config::plan(file, &a.config.file_table(file), table) {
                let approx = got.approx.iter().any(|(f, k)| f == file && *k == plan.label());
                p.items.push(Item { source: source.clone(), plan, approx, include: true, clash: None });
            }
        }
        for (name, body) in got.scripts {
            let name = format!("scripts/{name}");
            let old = std::fs::read_to_string(a.dirs.config.join(&name)).ok();
            if old.as_deref() != Some(body.as_str()) {
                p.scripts.push((name, body, true, old.is_some()));
            }
        }
        p.skipped.extend(got.skipped.into_iter().map(|n| (source.clone(), n)));
    }
    settle(a, &mut p.items, None);
    p
}

/// 조합이 겹치지 않게 고른다 (FR-SET-019). 가져온 것끼리는 먼저 온 것이, 사용자가 이미 정한 것과 겹치면
/// 이미 정한 것이 남는다. `keep`은 사용자가 방금 켠 항목이라 그것이 이긴다.
fn settle(a: &Agent, items: &mut [Item], keep: Option<usize>) {
    let os = a.manager.env().platform.os;
    let chord = |i: &Item| i.command().and(i.plan.value.as_str()).and_then(|s| x_command::parse_chord(s, os));
    let own = a.config.file_table("keymap.toml");
    let own = own.get("bindings").and_then(|b| b.as_table()).cloned().unwrap_or_default();
    let mut order: Vec<usize> = keep.into_iter().collect();
    order.extend((0..items.len()).filter(|i| Some(*i) != keep));
    let mut taken: BTreeMap<_, String> = BTreeMap::new();
    for n in order {
        let Some(c) = chord(&items[n]) else { continue };
        let cmd = items[n].command().unwrap_or_default().to_string();
        let user = own
            .iter()
            .find(|(k, v)| **k != cmd && v.as_str().and_then(|s| x_command::parse_chord(s, os)) == Some(c))
            // 그 커맨드도 가져온 조합으로 바뀌면 겹치지 않는다.
            .filter(|(k, _)| !items.iter().any(|i| i.include && i.command() == Some(k)))
            .map(|(k, _)| k.clone());
        let clash = taken.get(&c).filter(|t| **t != cmd).cloned().or(user);
        if clash.is_some() && keep != Some(n) {
            items[n].include = false;
        }
        items[n].clash = clash;
        if items[n].include {
            taken.entry(c).or_insert(cmd);
        }
    }
}

// ───────────────────────────── 화면 ─────────────────────────────

fn title_of(a: &Agent, command: &str) -> String {
    let reg = a.dispatcher.registry();
    reg.get(&CommandId::new(command)).map_or(command.into(), |e| a.localizer.render(&e.spec.title))
}

/// 설정 창에서 쓰는 이름. 이름이 없는 항목(스니펫, 규칙 따위)은 주소를 그대로 보인다.
fn setting_name(a: &Agent, key: &str) -> String {
    let k = format!("settings.key.{key}");
    let t = a.localizer.text(&k);
    if t == k { key.into() } else { format!("{t} ({key})") }
}

fn item_row(a: &Agent, n: usize, i: &Item) -> SettingRowVm {
    let t = |k: &str| a.localizer.text(&format!("import.{k}"));
    let os = a.manager.env().platform.os;
    let show = |v: &toml::Value| match (i.command(), v.as_str()) {
        (Some(_), Some(s)) => {
            x_command::parse_chord(s, os).map_or(s.into(), |c| x_command::format_chord_display(&c, os))
        }
        // 스니펫 본문처럼 긴 값은 한 줄로 줄인다.
        _ => v.to_string().replace('\n', " ").chars().take(120).collect(),
    };
    let label = i.command().map_or_else(|| setting_name(a, &i.plan.label()), |c| title_of(a, c));
    let mut desc = vec![show(&i.plan.value), t(if i.approx { "approx" } else { "exact" })];
    if let Some(old) = &i.plan.current {
        desc.push(a.localizer.render(&LocalizedText::new("import.overwrites").arg("old", show(old))));
    }
    let error = i
        .clash
        .as_ref()
        .map(|c| a.localizer.render(&LocalizedText::new("settings.keymap.conflict").arg("command", title_of(a, c))));
    SettingRowVm { source: i.source.clone(), error, ..toggle(format!("item.{n}"), label, desc.join(" · "), i.include) }
}

/// 시트에 넣을 줄. 고르는 단계와 미리보기 단계를 함께 만든다.
pub fn sections(a: &Agent) -> (Vec<SettingSectionVm>, Option<String>) {
    let g = a.importer.st.lock();
    let Some(st) = g.as_ref() else { return (vec![], None) };
    let t = |k: &str| a.localizer.text(&format!("import.{k}"));
    let Some(p) = &st.preview else {
        let rows = st
            .found
            .iter()
            .map(|f| {
                let mut desc = vec![t(if f.running { "running" } else { "installed" })];
                if let Some(v) = &f.version {
                    desc.push(v.clone());
                }
                if st.files.contains_key(&f.def.id) {
                    desc.push(t("from_file"));
                } else if f.file.is_none() && !f.def.exports.is_empty() {
                    let ext = f.def.exports.iter().map(|e| format!(".{e}")).collect::<Vec<_>>().join(", ");
                    desc.push(a.localizer.render(&LocalizedText::new("import.need_export").arg("ext", ext)));
                }
                let warn = !x_import::version_verified(f.def, f.version.as_deref());
                SettingRowVm {
                    error: warn.then(|| t("unverified")),
                    ..toggle(format!("app.{}", f.def.id), &f.def.name, desc.join(" · "), st.chosen.contains(&f.def.id))
                }
            })
            .collect();
        return (vec![section(t("found"), rows)], st.error.clone());
    };
    let mut out: Vec<SettingSectionVm> = Vec::new();
    // 앱이나 파일을 바로 지정하면 앱 고르기를 거치지 않으므로 여기서도 알린다 (FR-SET-022).
    let doubtful = st.found.iter().filter(|f| st.chosen.contains(&f.def.id));
    let doubtful = doubtful.filter(|f| !x_import::version_verified(f.def, f.version.as_deref()));
    let doubtful: Vec<_> = doubtful.map(|f| info(&f.def.name, t("unverified"))).collect();
    if !doubtful.is_empty() {
        out.push(section("", doubtful));
    }
    for (n, i) in p.items.iter().enumerate() {
        let r = item_row(a, n, i);
        match out.iter_mut().find(|s| s.title == i.source) {
            Some(s) => s.rows.push(r),
            None => out.push(section(&i.source, vec![r])),
        }
    }
    if !p.scripts.is_empty() {
        let rows = p.scripts.iter().enumerate().map(|(n, (name, _, on, over))| {
            let d = if *over { "script_overwrites" } else { "script" };
            toggle(format!("script.{n}"), name.trim_start_matches("scripts/"), t(d), *on)
        });
        out.push(section(t("scripts"), rows.collect()));
    }
    if !p.skipped.is_empty() {
        let rows = p.skipped.iter().map(|(s, n)| SettingRowVm {
            source: s.clone(),
            ..row("", &n.label, a.localizer.render(&n.reason), ControlVm::Info { value: t("skipped") })
        });
        out.push(section(t("skipped_section"), rows.collect()));
    }
    for (s, e) in &p.errors {
        out.push(section("", vec![info(s, a.localizer.render(e))]));
    }
    if p.items.is_empty() && p.scripts.is_empty() {
        out.insert(0, section("", vec![info(t("nothing"), "")]));
    }
    let here = a.manager.env().platform.os.config_key();
    let other = p.made_on.as_deref().filter(|o| *o != here);
    (out, other.map(|_| t("other_os")))
}

/// 미리보기의 내용 (`xctl config import --dry-run`).
pub fn listing(a: &Agent) -> serde_json::Value {
    let g = a.importer.st.lock();
    let Some(p) = g.as_ref().and_then(|s| s.preview.as_ref()) else { return json!([]) };
    let items = p.items.iter().map(|i| {
        json!({ "file": i.plan.file, "key": i.plan.label(), "value": i.plan.value, "current": i.plan.current,
                "include": i.include })
    });
    let scripts = p.scripts.iter().map(|s| json!({ "file": s.0, "overwrites": s.3 }));
    items.chain(scripts).collect()
}

pub fn show(a: &Agent) {
    let (sections, error) = sections(a);
    let preview = in_preview(a);
    let t = |k: &str| a.localizer.text(&format!("import.{k}"));
    a.views.show_sheet(
        a,
        SheetVm {
            id: SHEET.into(),
            visible: true,
            title: t("title"),
            text: t(if preview { "preview_text" } else { "pick_text" }),
            sections,
            error,
            accepts_drop: true,
            buttons: vec![
                button(a, "cancel", ButtonStyle::Cancel),
                button(a, if preview { "apply" } else { "read" }, ButtonStyle::Primary),
            ],
            ..Default::default()
        },
    );
}

/// 줄의 값. 다른 화면의 키면 `false`.
pub async fn set_value(a: &Arc<Agent>, key: &str, v: &str) -> bool {
    let on = v.trim() == "true";
    if key == "drop" {
        let Some(toml::Value::String(p)) = literal(v) else { return true };
        let p = PathBuf::from(p);
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
        let r =
            if ext == "xbundle" || ext == "toml" { begin_bundle(a, &p).await } else { begin(a, None, Some(&p)).await };
        if let (Err(e), Some(s)) = (r, a.importer.st.lock().as_mut()) {
            s.error = Some(a.localizer.render(&e));
        }
        return true;
    }
    let mut g = a.importer.st.lock();
    let Some(st) = g.as_mut() else { return false };
    if let Some(id) = key.strip_prefix("app.") {
        if on {
            st.chosen.insert(id.into());
        } else {
            st.chosen.remove(id);
        }
    } else if let Some(n) = key.strip_prefix("item.").and_then(|n| n.parse::<usize>().ok()) {
        if let Some(p) = st.preview.as_mut().filter(|p| n < p.items.len()) {
            p.items[n].include = on;
            settle(a, &mut p.items, on.then_some(n));
        }
    } else if let Some(n) = key.strip_prefix("script.").and_then(|n| n.parse::<usize>().ok()) {
        if let Some(s) = st.preview.as_mut().and_then(|p| p.scripts.get_mut(n)) {
            s.2 = on;
        }
    } else {
        return false;
    }
    true
}

pub async fn sheet_button(a: &Arc<Agent>, b: &str) {
    match b {
        "read" => {
            read_chosen(a).await;
            show(a);
        }
        "apply" => {
            a.views.close_sheet(a, SHEET);
            run_apply(a).await;
        }
        _ => {
            a.importer.st.lock().take();
            a.views.close_sheet(a, SHEET);
        }
    }
}

/// 되돌리기 기록에 남도록 커맨드로 적용한다. 적용한 항목 수를 준다.
pub async fn run_apply(a: &Arc<Agent>) -> usize {
    let r = a.dispatcher.run(Invocation::new("settings.import.apply", Origin::Settings)).await;
    r.ok().and_then(|o| o.result).and_then(|v| v["count"].as_u64()).unwrap_or(0) as usize
}

// ───────────────────────────── 적용 ─────────────────────────────

/// 고른 항목을 합친다. 되돌리면 통째로 되돌아간다 (FR-SET-021).
pub async fn apply(a: &Arc<Agent>) -> CmdResult {
    let st = a.importer.st.lock().take();
    let Some(ImportState { preview: Some(p), reason, .. }) = st else {
        return Err(CommandError::failed("import.nothing"));
    };
    let mut plans: Vec<PlanItem> = Vec::new();
    let mut origins = StateStore::get(a.db.as_ref(), "settings", "import_origins")
        .and_then(|v| serde_json::from_value::<BTreeMap<String, String>>(v).ok())
        .unwrap_or_default();
    for i in p.items.iter().filter(|i| i.include) {
        origins.insert(format!("{}:{}", i.plan.file, i.plan.label()), i.source.clone());
        plans.push(i.plan.clone());
    }
    let scripts: Vec<_> = p.scripts.into_iter().filter(|s| s.2).collect();
    let count = plans.len() + scripts.len();
    if count == 0 {
        return Ok(Done::ok().result(json!({ "count": 0 })));
    }
    plans.extend(displaced(a, &plans));
    let fail = |e: x_config::ConfigError| CommandError::Failed { reason: e.message() };
    let (change, undo) = a.config.apply_plan(&plans, reason).map_err(fail)?;
    let io = |_| CommandError::failed("cloud.error.io");
    for (name, body, ..) in &scripts {
        // 이름은 해석기가 걸렀지만 쓰기 전에 다시 본다. 가져온 스크립트는 처음 실행할 때 내용을 보여 주고 허락을 받는다.
        if x_config::valid_name(name) && name.starts_with("scripts/") {
            let path = a.dirs.config.join(name);
            std::fs::create_dir_all(a.dirs.config.join("scripts")).map_err(io)?;
            x_config::atomic_write(&path, body.as_bytes()).map_err(io)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
            }
        }
    }
    StateStore::set(a.db.as_ref(), "settings", "import_origins", json!(origins));
    a.on_config_change(everything(a, change)).await;
    Ok(Done::ok()
        .result(json!({ "count": count }))
        .feedback(Feedback::success("icon.settings", LocalizedText::new("import.done").arg("n", count)))
        .undo(undo_to(a, undo, "cmd.settings.import.start.title")))
}

/// 가져온 조합에 밀려나는 커맨드의 배정을 비운다.
fn displaced(a: &Agent, plans: &[PlanItem]) -> Vec<PlanItem> {
    let os = a.manager.env().platform.os;
    let mut table = a.config.keymap();
    let set: BTreeMap<String, String> = plans
        .iter()
        .filter(|p| p.file == "keymap.toml")
        .filter_map(|p| match p.addr.as_slice() {
            [Seg::Key(b), Seg::Key(c)] if b == "bindings" => Some((c.clone(), p.value.as_str()?.to_string())),
            _ => None,
        })
        .collect();
    let b = table.entry("bindings").or_insert_with(|| toml::Table::new().into());
    if let Some(b) = b.as_table_mut() {
        b.extend(set.iter().map(|(c, k)| (c.clone(), k.clone().into())));
    }
    let km = Keymap::build(&table, os, true);
    let chords: BTreeSet<_> = set.values().filter_map(|k| x_command::parse_chord(k, os)).collect();
    km.bindings
        .iter()
        .filter(|(c, k)| !set.contains_key(c.as_str()) && k.iter().any(|k| chords.contains(k)))
        .map(|(c, _)| PlanItem {
            file: "keymap.toml".into(),
            addr: vec![Seg::Key("bindings".into()), Seg::Key(c.to_string())],
            value: toml::Value::String(String::new()),
            current: None,
        })
        .collect()
}

/// 창 관리 단축키 세트를 고른다 (FR-SET-023).
pub async fn apply_set(a: &Arc<Agent>, name: &str) -> CmdResult {
    let set = x_import::shortcut_set(name).ok_or_else(|| CommandError::invalid("set", "error.arg.type"))?;
    let mut p = Preview::default();
    for plan in x_config::plan("keymap.toml", &a.config.file_table("keymap.toml"), &bindings(set)) {
        p.items.push(Item { source: name.into(), plan, approx: false, include: true, clash: None });
    }
    *a.importer.st.lock() = Some(ImportState { preview: Some(p), reason: "import", ..Default::default() });
    apply(a).await
}

/// 모든 구획이 바뀐 것으로 알린다.
pub fn everything(a: &Agent, c: x_config::ConfigChange) -> x_config::ConfigChange {
    let extra = [x_config::COMMANDS_SECTION.to_string(), x_config::KEYMAP_SECTION.to_string()];
    x_config::ConfigChange {
        sections: a.config.effective_all().keys().cloned().chain(extra).collect(),
        errors: c.errors,
    }
}

/// 백업 시점으로 통째로 되돌리는 되돌리기.
pub fn undo_to(a: &Arc<Agent>, point: String, label: &str) -> Undo {
    let me = Arc::downgrade(a);
    Undo::new(label, move || {
        let (me, point) = (me.clone(), point.clone());
        async move {
            let a = me.upgrade().ok_or_else(|| CommandError::failed("error.command.not_ready"))?;
            let (c, _) = a.config.restore(&point, None).map_err(|e| CommandError::Failed { reason: e.message() })?;
            a.on_config_change(everything(&a, c)).await;
            Ok(())
        }
    })
}
