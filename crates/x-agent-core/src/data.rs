//! 백업과 복원, 번들, 저장 공간, 진단 번들, 제거 (specs/11 §4.5, 4.8, 4.9).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::json;
use x_core::store::Ledger;
use x_core::*;
use x_i18n::LocalizedText;
use x_viewmodel::*;

use crate::Agent;
use crate::core_views::button;
use crate::rows::{bytes, info, literal, press, row, section, toggle};

pub const BACKUP: &str = "backup";
pub const COPY: &str = "conflict-copy";
pub const EXPORT: &str = "bundle-export";
pub const STORAGE: &str = "storage-clear";
pub const DIAGNOSTICS: &str = "diagnostics";
pub const UNINSTALL: &str = "uninstall";

/// 로그 한 파일에서 넣는 끝부분.
const LOG_TAIL: usize = 1024 * 1024;
/// 미리보기에 보이는 크기.
const SHOWN: usize = 64 * 1024;
const REDACTED: &str = "<redacted>";
/// 저장 공간의 종류 (FR-SET-072).
pub const KINDS: [&str; 4] = ["clipboard", "capture", "metrics", "activity"];
/// 비밀 저장소에 두는 것. 데이터까지 지울 때 함께 지운다.
const SECRETS: [&str; 3] = [crate::cloud::TOKEN, crate::cloud::IDENTITY, "clipboard.key"];

#[derive(Default)]
pub struct DataUi {
    st: Mutex<St>,
}

#[derive(Default)]
struct St {
    point: Option<String>,
    /// 복원할 파일. 비면 전체.
    file: String,
    copy: Option<String>,
    /// 켜고 끄는 항목에서 뺀 것.
    off: BTreeSet<String>,
    clear: Option<String>,
    diag: Vec<(String, String)>,
    diag_view: String,
    diag_path: Option<PathBuf>,
    erase: bool,
    /// 되돌리지 못한 것이 있어 계속할지 묻고 있다. 되돌리기를 끝낸 항목들.
    unrestored: Option<Vec<Removed>>,
}

fn failed(e: x_config::ConfigError) -> CommandError {
    CommandError::Failed { reason: e.message() }
}

fn io<E>(_: E) -> CommandError {
    CommandError::failed("cloud.error.io")
}

fn t(a: &Agent, k: &str) -> String {
    a.localizer.text(k)
}

/// 유닉스 시각을 `YYYY-MM-DD HH:MM`(UTC가 아니라 상대 표기)로 보이면 표준 시간대가 필요하다. 얼마나 지났는지로 적는다.
pub fn ago(a: &Agent, ts: i64) -> String {
    let min = ((unix_now() - ts) / 60).max(0);
    let (k, n) = match min {
        0 => ("time.now", 0),
        1..60 => ("time.minutes", min),
        60..1440 => ("time.hours", min / 60),
        _ => ("time.days", min / 1440),
    };
    a.localizer.render(&LocalizedText::new(k).arg("n", n))
}

// ───────────────────────────── 백업 ─────────────────────────────

/// 백업 한 시점의 이름: 언제, 어떤 계기로.
pub fn point_rows(a: &Agent) -> Vec<SettingRowVm> {
    let points = a.config.restore_points();
    points
        .iter()
        .take(100)
        .map(|p| {
            let reason = p.reason.as_deref().unwrap_or("change");
            let label = format!("{} · {}", ago(a, p.taken_at_ms / 1000), t(a, &format!("backup.reason.{reason}")));
            press(format!("point.{}", p.id), label, p.files.join(", "), t(a, "backup.compare"))
        })
        .collect()
}

pub fn show_backups(a: &Agent) {
    a.data.st.lock().point = None;
    let rows = point_rows(a);
    let text = t(a, if rows.is_empty() { "backup.empty" } else { "backup.text" });
    a.views.show_sheet(
        a,
        SheetVm {
            id: BACKUP.into(),
            visible: true,
            title: t(a, "backup.title"),
            text,
            sections: vec![section("", rows)],
            buttons: vec![button(a, "cancel", ButtonStyle::Cancel)],
            ..Default::default()
        },
    );
}

/// 현재와의 차이를 보여 준다 (FR-SET-068).
fn show_point(a: &Agent) {
    let (Some(id), file) = ({
        let s = a.data.st.lock();
        (s.point.clone(), s.file.clone())
    }) else {
        return;
    };
    let point = a.config.restore_points().into_iter().find(|p| p.id == id);
    let mut options = vec![(String::new(), t(a, "backup.whole"))];
    options.extend(point.iter().flat_map(|p| &p.files).map(|f| (f.clone(), f.clone())));
    let (code, error) = match a.config.restore_diff(&id, Some(file.as_str()).filter(|f| !f.is_empty())) {
        Ok(d) => (diff_text(&d), None),
        Err(e) => (String::new(), Some(a.localizer.render(&e.message()))),
    };
    let same = code.is_empty() && error.is_none();
    a.views.show_sheet(
        a,
        SheetVm {
            id: BACKUP.into(),
            visible: true,
            title: t(a, "backup.title"),
            text: t(a, if same { "backup.same" } else { "backup.diff_text" }),
            code: (!same).then_some(code),
            error,
            sections: vec![section(
                "",
                vec![row("file", t(a, "backup.scope"), "", ControlVm::Choice { value: file, options })],
            )],
            buttons: vec![
                button(a, "back", ButtonStyle::Normal),
                button(a, "cancel", ButtonStyle::Cancel),
                SheetButtonVm { enabled: !same, ..button(a, "restore", ButtonStyle::Destructive) },
            ],
            ..Default::default()
        },
    );
}

fn diff_text(d: &[(String, Vec<String>)]) -> String {
    let one = |(f, lines): &(String, Vec<String>)| format!("── {f}\n{}", lines.join("\n"));
    let s: String = d.iter().filter(|(_, l)| !l.is_empty()).map(one).collect::<Vec<_>>().join("\n\n");
    clip(&s, SHOWN)
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let end = (0..=max).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0);
    format!("{}…", &s[..end])
}

pub async fn restore(a: &Arc<Agent>, id: &str, file: Option<&str>) -> CmdResult {
    let (c, undo) = a.config.restore(id, file).map_err(failed)?;
    a.on_config_change(crate::import::everything(a, c)).await;
    Ok(Done::ok().feedback(Feedback::success("icon.settings", "backup.done")).undo(crate::import::undo_to(
        a,
        undo,
        "cmd.settings.backup.restore.title",
    )))
}

impl Agent {
    /// 클라우드 드라이브가 만든 충돌 사본을 한 번씩만 알린다 (FR-SET-078).
    pub(crate) fn check_conflict_copies(&self) {
        use x_core::store::StateStore;
        let now: BTreeSet<String> = self.config.conflict_copies().into_iter().map(|(c, _)| c).collect();
        let seen: BTreeSet<String> = StateStore::get(self.db.as_ref(), "settings", "conflict_copies")
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        if now == seen {
            return;
        }
        if now.difference(&seen).next().is_some() {
            self.hud.show(
                &Feedback::warning("icon.warning", LocalizedText::new("copy.found").arg("n", now.len()))
                    .with_action(LocalizedText::new("copy.review"), "settings.backup.conflicts"),
            );
        }
        StateStore::set(self.db.as_ref(), "settings", "conflict_copies", json!(now));
    }
}

/// 충돌 사본 하나의 차이를 보고 고르게 한다. 남은 것이 없으면 `false`.
pub fn show_copy(a: &Agent, name: Option<&str>) -> bool {
    let copies = a.config.conflict_copies();
    let Some((copy, original)) = copies.iter().find(|(c, _)| name.is_none_or(|n| n == c)) else { return false };
    let read = |n: &str| std::fs::read_to_string(a.dirs.config.join(n)).unwrap_or_default();
    a.data.st.lock().copy = Some(copy.clone());
    a.views.show_sheet(
        a,
        SheetVm {
            id: COPY.into(),
            visible: true,
            title: t(a, "copy.title"),
            text: a.localizer.render(&LocalizedText::new("copy.text").arg("copy", copy).arg("file", original)),
            code: Some(clip(&x_config::diff_lines(&read(original), &read(copy)).join("\n"), SHOWN)),
            buttons: vec![
                button(a, "cancel", ButtonStyle::Cancel),
                button(a, "keep_current", ButtonStyle::Normal),
                button(a, "use_copy", ButtonStyle::Normal),
            ],
            ..Default::default()
        },
    );
    true
}

// ───────────────────────────── 번들 ─────────────────────────────

fn downloads(a: &Agent) -> PathBuf {
    let d = std::env::var_os("HOME").map(|h| Path::new(&h).join("Downloads")).filter(|d| d.is_dir());
    // 시험과 헤드리스 실행에서는 데이터 폴더에 둔다.
    d.filter(|_| a.dirs.data.starts_with(std::env::var_os("HOME").unwrap_or_default()))
        .unwrap_or_else(|| a.dirs.data.join("exports"))
}

pub fn show_export(a: &Agent) {
    let set = x_config::read_set(&a.dirs.config).unwrap_or_default();
    let rows = {
        let mut s = a.data.st.lock();
        // 이 기기 전용 값은 기본으로 뺀다.
        s.off = [x_import::bundle::LOCAL_FILE.to_string()].into();
        set.iter().map(|(n, b)| toggle(n, n, bytes(b.len() as u64), !s.off.contains(n))).collect()
    };
    export_sheet(a, rows);
}

fn export_sheet(a: &Agent, rows: Vec<SettingRowVm>) {
    a.views.show_sheet(
        a,
        SheetVm {
            id: EXPORT.into(),
            visible: true,
            title: t(a, "bundle.title"),
            text: t(a, "bundle.text"),
            sections: vec![section("", rows)],
            buttons: vec![button(a, "cancel", ButtonStyle::Cancel), button(a, "export", ButtonStyle::Primary)],
            ..Default::default()
        },
    );
}

/// 경로를 고르지 않았을 때 번들을 두는 자리.
pub fn export_path(a: &Agent) -> PathBuf {
    downloads(a).join(format!("X-{}.xbundle", unix_now()))
}

/// 설정을 파일 하나로 내보낸다. 있던 파일은 덮어쓰지 않고 번호를 붙인다 (FR-SET-069). `files`가 없으면 `local.toml`을 뺀 전부.
pub fn export(a: &Agent, path: Option<PathBuf>, files: Option<Vec<String>>) -> CmdResult {
    let mut set = x_config::read_set(&a.dirs.config).map_err(io)?;
    match &files {
        Some(f) => {
            if let Some(no) = f.iter().find(|f| !set.contains_key(*f)) {
                let reason = LocalizedText::new("bundle.no_file").arg("file", no);
                return Err(CommandError::Failed { reason });
            }
            set.retain(|n, _| f.contains(n));
        }
        None => set.retain(|n, _| n != x_import::bundle::LOCAL_FILE),
    }
    let os = a.manager.env().platform.os.config_key();
    let body = x_import::bundle::write(&set, env!("CARGO_PKG_VERSION"), os).map_err(io)?;
    let path = x_config::write_new(&path.unwrap_or_else(|| export_path(a)), &body).map_err(io)?;
    Ok(Done::ok()
        .feedback(Feedback::success("icon.settings", LocalizedText::new("bundle.done").arg("n", set.len())))
        .result(json!({ "path": path, "files": set.keys().collect::<Vec<_>>() })))
}

// ───────────────────────────── 저장 공간 ─────────────────────────────

fn size(p: &Path) -> u64 {
    let Ok(md) = std::fs::symlink_metadata(p) else { return 0 };
    if md.is_dir() {
        return std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| size(&e.path())).sum();
    }
    if md.is_file() { md.len() } else { 0 }
}

/// 이 종류의 파일들. 지표와 사용 기록은 `state.db`의 행이라 파일이 없다.
fn files_of(a: &Agent, kind: &str) -> Vec<PathBuf> {
    match kind {
        "clipboard" => {
            let rd = std::fs::read_dir(&a.dirs.data).into_iter().flatten().flatten();
            rd.filter(|e| e.file_name().to_string_lossy().starts_with("clipboard")).map(|e| e.path()).collect()
        }
        "capture" => vec![a.dirs.data.join("blobs/capture")],
        _ => vec![],
    }
}

/// 캡처 모듈이 꺼져 있을 때 기록과 그 파일을 지운다. 모듈의 "기록 지우기"처럼 보관한 항목은 남긴다.
fn clear_captures(data: &Path) -> Result<(), x_store::StoreError> {
    let db = x_store::captures::CaptureStore::open(&data.join("state.db"))?;
    let mut ids = Vec::new();
    db.scan(&Default::default(), |r| {
        if !r.kept {
            ids.push(r.id);
        }
        true
    })?;
    for f in db.delete(&ids)? {
        let _ = std::fs::remove_file(data.join("blobs/capture").join(f));
    }
    Ok(())
}

fn records(a: &Agent, n: impl std::fmt::Display) -> String {
    a.localizer.render(&LocalizedText::new("storage.records").arg("n", n.to_string()))
}

pub fn storage_rows(a: &Agent) -> Vec<SettingRowVm> {
    use x_store::ActivityLog;
    KINDS
        .iter()
        .map(|k| {
            let used = match *k {
                "activity" => records(a, a.db.recent(100_000).len()),
                "metrics" => records(a, a.db.metric_rows()),
                _ => bytes(files_of(a, k).iter().map(|p| size(p)).sum()),
            };
            let c = ControlVm::Button {
                label: t(a, "storage.clear"),
                command: Some("settings.data.clear".into()),
                args_json: json!({ "kind": k }).to_string(),
                destructive: true,
            };
            SettingRowVm {
                source: used,
                ..row(format!("storage.{k}"), t(a, &format!("storage.kind.{k}")), t(a, &format!("storage.desc.{k}")), c)
            }
        })
        .collect()
}

/// 한 종류를 지운다. 되돌릴 수 없으므로 디스패처가 먼저 확인을 받는다.
pub async fn clear(a: &Arc<Agent>, kind: &str) -> CmdResult {
    // 켜진 모듈이 파일을 열고 있으면 그 모듈이 지워야 한다.
    let by_module = match kind {
        "clipboard" => Some(("launcher.clipboard.clear", json!({ "range": "all" }))),
        "capture" => Some(("capture.history.clear", json!({}))),
        "metrics" => Some(("monitor.history.clear", json!({}))),
        _ => None,
    };
    if kind == "activity" {
        a.db.clear_activity();
        let _ = a.invoke_async("launcher.history.clear", json!({}), Origin::Settings, true).await;
    }
    let mut done = kind == "activity";
    if let Some((id, args)) = by_module
        && a.dispatcher.availability(&CommandId::new(id)).is_ok()
    {
        a.invoke_async(id, args, Origin::Settings, true).await?;
        done = true;
    }
    if !done {
        match kind {
            "metrics" => x_core::metrics::MetricStore::clear(&*a.db).map_err(io)?,
            "capture" => clear_captures(&a.dirs.data).map_err(io)?,
            // 올라와 있는데 지우는 커맨드가 없으면 열린 파일을 건드리지 않는다.
            _ if a.manager.loaded("launcher").is_some() => return Err(CommandError::failed("storage.busy")),
            _ => {
                for f in files_of(a, kind) {
                    std::fs::remove_file(&f).map_err(io)?;
                }
            }
        }
    }
    a.settings.refresh(a);
    let name = t(a, &format!("storage.kind.{kind}"));
    Ok(Done::ok().feedback(Feedback::success("icon.settings", LocalizedText::new("storage.done").arg("name", name))))
}

pub fn ask_clear(a: &Agent, kind: &str) {
    a.data.st.lock().clear = Some(kind.into());
    let name = t(a, &format!("storage.kind.{kind}"));
    a.views.show_sheet(
        a,
        SheetVm {
            id: STORAGE.into(),
            visible: true,
            title: a.localizer.render(&LocalizedText::new("storage.ask_title").arg("name", name)),
            text: t(a, "storage.ask_text"),
            buttons: vec![button(a, "cancel", ButtonStyle::Cancel), button(a, "clear", ButtonStyle::Destructive)],
            ..Default::default()
        },
    );
}

// ───────────────────────────── 진단 번들 ─────────────────────────────

/// 규칙의 조건식이 들어가는 키. 신호와 숫자는 남기고 따옴표 안의 이름만 가린다.
const CONDITIONS: [&str; 4] = ["on", "if", "while", "on_change"];
/// 정해진 낱말만 담는 목록. 나머지 글 목록(앱, 폴더, 네트워크)은 가린다.
const WORD_LISTS: [&str; 10] = [
    "after_capture",
    "always_record",
    "cycle",
    "exclude_interfaces",
    "hidden",
    "languages",
    "order",
    "patterns",
    "presets",
    "tiles",
];

/// 모듈 상태에서 이름과 목록(앱, 창 배치, 기기)을 가린다. 바로 아래의 상태 낱말과 숫자, 스위치만 남긴다.
fn redact_detail(v: &mut serde_json::Value, top: bool) {
    use serde_json::Value;
    match v {
        Value::Object(m) => {
            for v in m.values_mut() {
                redact_detail(v, top && !v.is_object());
            }
        }
        Value::Array(l) => l.iter_mut().for_each(|v| redact_detail(v, false)),
        Value::String(s) if !top || !is_word(s) => *s = REDACTED.into(),
        _ => {}
    }
}

/// 정해진 값(선택지, 길이, 조합, 커맨드)처럼 보이는가. 빈칸, 경로, 주소가 있으면 사용자가 적은 글이다.
fn is_word(s: &str) -> bool {
    s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+:#%".contains(c))
}

/// 조건식에서 등록된 선택지가 아닌 따옴표 안의 글을 가린다.
fn redact_condition(s: &str) -> String {
    use x_core::signal::SignalType;
    let known = |w: &str| x_context::catalog::all().any(|s| matches!(s.ty, SignalType::Enum(l) if l.contains(&w)));
    let mut out = String::new();
    for (n, part) in s.split(['\'', '"']).enumerate() {
        if n % 2 == 1 {
            out += &format!("'{}'", if known(part) { part } else { REDACTED });
        } else {
            out += part;
        }
    }
    out
}

/// 값 안의 사용자 내용을 가린다 (FR-SET-101). 키와 구조, 숫자와 스위치, 정해진 낱말만 남긴다.
/// `list`는 이 값이 들어 있는 최상위 목록이나 구획의 이름.
fn redact(v: &mut toml::Value, list: &str, key: &str, hide: bool) {
    let hide = hide
        // 스니펫 본문, 퀵링크 URL, 규칙과 프리셋의 글 인자, 별칭의 값, 붙인 이름, 서버 정보.
        || matches!(
            key,
            "args" | "with" | "text" | "body" | "url" | "content" | "template" | "path" | "alias" | "title"
                | "description" | "endpoint" | "host" | "user" | "username" | "bucket" | "region" | "app" | "apps"
                | "bundle_id" | "device" | "app_aliases" | "keyword"
        )
        || key == "name" && matches!(list, "rule" | "profile");
    match v {
        toml::Value::Table(t) => {
            for (k, v) in t.iter_mut() {
                redact(v, if list.is_empty() { k } else { list }, k, hide);
            }
        }
        toml::Value::Array(a) => {
            let words = WORD_LISTS.contains(&key);
            for v in a.iter_mut() {
                let hide = hide || v.is_str() && !words;
                redact(v, list, if v.is_str() { "" } else { key }, hide);
            }
        }
        toml::Value::String(s) => {
            if !hide && CONDITIONS.contains(&key) && list == "rule" {
                *s = redact_condition(s);
            } else if hide || !is_word(s) {
                *s = REDACTED.into();
            }
        }
        _ => {}
    }
}

pub fn redact_config(src: &str) -> String {
    match toml::from_str::<toml::Table>(src) {
        Ok(t) => {
            let mut v = toml::Value::Table(t);
            redact(&mut v, "", "", false);
            toml::to_string(&v).unwrap_or_default()
        }
        // 읽을 수 없으면 무엇이 들어 있는지 모르므로 넣지 않는다.
        Err(_) => "# unparsable, omitted\n".into(),
    }
}

/// 홈 디렉터리를 `~`로, 남은 사용자 이름을 `<user>`로.
pub fn redact_home(s: &str, home: &str) -> String {
    let home = home.trim_end_matches(['/', '\\']);
    if home.len() < 2 {
        return s.into();
    }
    let user = home.rsplit(['/', '\\']).next().unwrap_or_default();
    let s = s.replace(home, "~");
    // 짧은 이름은 다른 낱말의 일부일 때가 많다. 경로 마디로 나올 때만 가린다.
    if user.len() < 2 {
        return s;
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(i) = rest.find(user) {
        let (head, tail) = (&rest[..i], &rest[i + user.len()..]);
        let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
        out.push_str(head);
        out.push_str(if edge(head.chars().last().or(out.chars().last())) && edge(tail.chars().next()) {
            "<user>"
        } else {
            user
        });
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// 진단 번들에 들어갈 파일들. 클립보드와 캡처는 모으지 않는다.
pub fn collect(a: &Agent) -> Vec<(String, String)> {
    let mut status = crate::control::app_status(a);
    for m in status["modules"].as_array_mut().into_iter().flatten() {
        redact_detail(&mut m["detail"], true);
    }
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
    let pretty = |v: serde_json::Value| serde_json::to_string_pretty(&v).unwrap_or_default();
    let p = &a.manager.env().platform;
    let perms: BTreeMap<_, _> =
        crate::perms::needed(a).iter().map(|(p, _)| (p.id(), format!("{:?}", crate::perms::status(a, *p)))).collect();
    // 문구의 인자에는 설정 값이 들어 있을 수 있다. 어디가 어떻게 틀렸는지만 남긴다.
    let issues: Vec<_> = a
        .config
        .issues()
        .iter()
        .map(|i| {
            let file = i.file.as_ref().and_then(|f| f.file_name()).map(|f| f.to_string_lossy().into_owned());
            json!({ "severity": i.severity, "file": file, "line": i.line, "key": i.key, "problem": i.message.key })
        })
        .collect();
    let mut out = vec![
        ("status.json".to_string(), pretty(status)),
        (
            "system.json".into(),
            pretty(json!({
                "os": p.os, "os_version": p.host.os_version(), "arch": std::env::consts::ARCH,
                "displays": p.displays.displays().map(|d| d.len()).unwrap_or(0), "permissions": perms,
                "ledger": a.db.all().iter().map(|e| format!("{}:{}", e.module, e.kind)).collect::<Vec<_>>(),
            })),
        ),
        ("metrics.json".into(), pretty(json!(a.manager.env().accounting.snapshot()))),
        ("config-issues.json".into(), pretty(json!(issues))),
    ];
    for (n, b) in x_config::read_set(&a.dirs.config).unwrap_or_default() {
        // 스크립트는 사용자의 코드라 이름만 남긴다.
        let body =
            if n.starts_with("scripts/") { "# omitted\n".into() } else { redact_config(&String::from_utf8_lossy(&b)) };
        out.push((format!("config/{n}"), body));
    }
    let mut logs: Vec<_> = std::fs::read_dir(&a.dirs.logs).into_iter().flatten().flatten().map(|e| e.path()).collect();
    logs.retain(|p| p.is_file() && p.to_string_lossy().contains(".log"));
    logs.sort();
    for p in logs.iter().rev().take(3) {
        let b = std::fs::read(p).unwrap_or_default();
        let tail = String::from_utf8_lossy(&b[b.len().saturating_sub(LOG_TAIL)..]).into_owned();
        out.push((format!("logs/{}", p.file_name().unwrap_or_default().to_string_lossy()), tail));
    }
    out.into_iter().map(|(n, s)| (n, redact_home(&s, &home))).collect()
}

pub fn show_diagnostics(a: &Agent) {
    let parts = collect(a);
    {
        let mut s = a.data.st.lock();
        s.off.clear();
        s.diag_view = parts[0].0.clone();
        s.diag = parts;
        s.diag_path = None;
    }
    diagnostics_sheet(a);
}

fn diagnostics_sheet(a: &Agent) {
    let s = a.data.st.lock();
    let rows = s.diag.iter().map(|(n, b)| toggle(n, n, bytes(b.len() as u64), !s.off.contains(n))).collect();
    let options = s.diag.iter().map(|(n, _)| (n.clone(), n.clone())).collect();
    let view = row("view", t(a, "diagnostics.view"), "", ControlVm::Choice { value: s.diag_view.clone(), options });
    let vm = SheetVm {
        id: DIAGNOSTICS.into(),
        visible: true,
        title: t(a, "diagnostics.title"),
        text: t(a, "diagnostics.text"),
        code: s.diag.iter().find(|(n, _)| *n == s.diag_view).map(|(_, b)| clip(b, SHOWN)),
        sections: vec![section(t(a, "diagnostics.parts"), rows), section("", vec![view])],
        buttons: vec![button(a, "cancel", ButtonStyle::Cancel), button(a, "save", ButtonStyle::Primary)],
        ..Default::default()
    };
    drop(s);
    a.views.show_sheet(a, vm);
}

pub fn save_diagnostics(a: &Agent, path: Option<PathBuf>, parts: &[(String, String)]) -> CmdResult {
    let path = path.unwrap_or_else(|| downloads(a).join(format!("X-diagnostics-{}.zip", unix_now())));
    let bad = |_| CommandError::failed("settings.diagnostics.failed");
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let zbad = |_| CommandError::failed("settings.diagnostics.failed");
    for (n, b) in parts {
        z.start_file(n.as_str(), zip::write::SimpleFileOptions::default()).map_err(zbad)?;
        z.write_all(b.as_bytes()).map_err(bad)?;
    }
    let body = z.finish().map_err(zbad)?.into_inner();
    let path = x_config::write_new(&path, &body).map_err(bad)?;
    a.shell.request(ShellRequest::RevealFile { path: path.display().to_string() });
    Ok(Done::ok().result(json!({ "path": path, "files": parts.iter().map(|p| &p.0).collect::<Vec<_>>() })))
}

// ───────────────────────────── 제거 ─────────────────────────────

/// 제거하기 전에 되돌릴 것과 지울 것을 보여 준다 (FR-SET-110).
pub fn show_uninstall(a: &Agent) {
    let erase = a.data.st.lock().erase;
    let restore: Vec<_> =
        a.db.all().iter().map(|e| info(crate::conflicts::ledger_name(a, &e.module, &e.kind), "")).collect();
    let mut sections = Vec::new();
    if !restore.is_empty() {
        sections.push(section(t(a, "uninstall.restore"), restore));
    }
    let parts = ["autostart", "helper", "url"].map(|p| info(t(a, &format!("settings.uninstall.part.{p}")), ""));
    sections.push(section(t(a, "uninstall.parts"), parts.to_vec()));
    sections.push(section("", vec![toggle("erase", t(a, "uninstall.erase"), t(a, "uninstall.erase_desc"), erase)]));
    a.views.show_sheet(
        a,
        SheetVm {
            id: UNINSTALL.into(),
            visible: true,
            title: t(a, "uninstall.title"),
            text: t(a, "uninstall.text"),
            sections,
            buttons: vec![button(a, "cancel", ButtonStyle::Cancel), button(a, "uninstall", ButtonStyle::Destructive)],
            ..Default::default()
        },
    );
}

/// 제거하며 한 일 하나.
#[derive(Clone, Debug)]
pub struct Removed {
    name: String,
    result: Result<(), String>,
    /// 실패했을 때 손으로 하는 방법의 사전 키.
    manual: String,
}

fn removed(name: String, result: Result<(), String>, manual: &str) -> Removed {
    Removed { name, result, manual: format!("uninstall.manual.{manual}") }
}

/// 바꾼 시스템 설정을 되돌린다. 모두 되돌려야 [`finish_uninstall`]로 넘어간다 (FR-SET-111).
async fn restore_system(a: &Arc<Agent>) -> Vec<Removed> {
    let mut out = Vec::new();
    let entries = a.db.all();
    let modules: BTreeSet<_> = entries.iter().map(|e| e.module.clone()).collect();
    let mut errors = BTreeMap::new();
    // 모듈이 살아 있으면 되돌린 값을 다시 적용할 수 있다. 먼저 모두 내린다.
    a.manager.shutdown().await;
    a.input.emergency_uninstall();
    for m in &modules {
        if let Err(e) = a.manager.recover(m, RecoveryReason::Uninstall).await {
            errors.insert(m.clone(), e.to_string());
        }
    }
    let left = a.db.all();
    for e in &entries {
        let still = left.iter().any(|l| l.module == e.module && l.kind == e.kind);
        let r = if still {
            Err(errors.get(&e.module).cloned().unwrap_or_else(|| t(a, "uninstall.not_restored")))
        } else {
            Ok(())
        };
        out.push(removed(crate::conflicts::ledger_name(a, &e.module, &e.kind), r, &e.module));
    }
    out
}

/// 등록을 지우고, 고르면 데이터도 지운다 (FR-SET-112).
fn finish_uninstall(a: &Agent, erase: bool, out: &mut Vec<Removed>) {
    for (name, r) in a.manager.env().platform.host.unregister_components() {
        let r = r.map_err(|e| a.localizer.render(&CommandError::from(e).message()));
        let part = name.key.rsplit('.').next().unwrap_or_default().to_string();
        out.push(removed(a.localizer.render(&name), r, &part));
    }
    if erase {
        for k in SECRETS {
            let _ = a.manager.env().platform.secrets.delete(k);
        }
        out.push(removed(t(a, "uninstall.data"), erase_data(a).map_err(|e| e.kind().to_string()), "data"));
    }
}

fn erase_data(a: &Agent) -> std::io::Result<()> {
    let gone = |r: std::io::Result<()>| match r {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    };
    // 설정 폴더는 사용자의 git 저장소나 클라우드 폴더일 수 있다. X가 만든 이름만 지운다.
    for n in x_config::read_set(&a.dirs.config)?.keys() {
        gone(std::fs::remove_file(a.dirs.config.join(n)))?;
    }
    for d in ["scripts", ""] {
        // 비었을 때만 지워진다.
        let _ = std::fs::remove_dir(a.dirs.config.join(d));
    }
    a.db.detach().map_err(std::io::Error::other)?;
    for d in [&a.dirs.data, &a.dirs.cache, &a.dirs.logs] {
        gone(std::fs::remove_dir_all(d))?;
    }
    Ok(())
}

/// 한 일과 실패한 것의 수동 방법. `ask`면 아직 끝난 것이 아니라 계속할지 묻는다.
fn show_result(a: &Agent, out: &[Removed], ask: bool) {
    let rows = out
        .iter()
        .map(|r| match &r.result {
            Ok(()) => info(&r.name, t(a, "uninstall.ok")),
            Err(e) => {
                let how = Some(t(a, &r.manual)).filter(|s| *s != r.manual);
                SettingRowVm {
                    error: Some(e.clone()),
                    description: how.unwrap_or_else(|| t(a, "uninstall.manual.other")),
                    ..info(&r.name, t(a, "uninstall.failed"))
                }
            }
        })
        .collect();
    let (title, text) = if ask {
        ("uninstall.failed_title", "uninstall.failed_text")
    } else {
        ("uninstall.done_title", "uninstall.done_text")
    };
    let buttons = if ask {
        vec![
            button(a, "cancel", ButtonStyle::Cancel),
            button(a, "retry", ButtonStyle::Normal),
            button(a, "continue", ButtonStyle::Destructive),
        ]
    } else {
        vec![button(a, "quit", ButtonStyle::Primary)]
    };
    a.views.show_sheet(
        a,
        SheetVm {
            id: UNINSTALL.into(),
            visible: true,
            title: t(a, title),
            text: t(a, text),
            sections: vec![section("", rows)],
            buttons,
            ..Default::default()
        },
    );
}

// ───────────────────────────── 설정 폴더 ─────────────────────────────

/// 클라우드 드라이브나 git 저장소 안인가 (FR-SET-084).
pub fn managed_elsewhere(dir: &Path) -> bool {
    const CLOUD: [&str; 6] = ["Mobile Documents", "CloudStorage", "Dropbox", "OneDrive", "Google Drive", "iCloudDrive"];
    dir.components().any(|c| CLOUD.iter().any(|n| c.as_os_str().to_string_lossy().starts_with(n)))
        || dir.ancestors().any(|d| d.join(".git").exists())
}

/// 설정 폴더를 옮기고 다시 시작한다 (FR-SET-075). 새 자리에 이미 설정이 있으면 그것을 쓰고 지금 파일은 둔다.
pub fn move_config(a: &Agent, to: &str) -> Result<(), LocalizedText> {
    let to = x_config::expand_tilde(Path::new(to.trim()));
    let bad = |_| LocalizedText::new("settings.folder.failed");
    if !to.is_absolute() {
        return Err(LocalizedText::new("settings.folder.absolute"));
    }
    if std::env::var_os(x_config::CONFIG_DIR_ENV).is_some_and(|v| !v.is_empty()) {
        return Err(LocalizedText::new("settings.folder.env"));
    }
    let from = &a.dirs.config;
    if to == *from {
        return Ok(());
    }
    std::fs::create_dir_all(&to).map_err(bad)?;
    let set = x_config::read_set(from).map_err(bad)?;
    let adopt = !x_config::read_set(&to).map_err(bad)?.is_empty();
    if !adopt {
        a.config.snapshot("move").map_err(|e| e.message())?;
        for (n, b) in &set {
            let p = to.join(n);
            std::fs::create_dir_all(p.parent().unwrap_or(&to)).map_err(bad)?;
            x_config::atomic_write(&p, b).map_err(bad)?;
        }
    }
    let home = a.location_home();
    std::fs::create_dir_all(&home).map_err(bad)?;
    let mark = home.join(x_config::LOCATION_FILE);
    if to == home {
        let _ = std::fs::remove_file(&mark);
    } else {
        x_config::atomic_write(&mark, format!("{}\n", to.display()).as_bytes()).map_err(bad)?;
    }
    // 새 자리가 정해진 뒤에 옛 파일을 지운다.
    if !adopt {
        for n in set.keys() {
            let _ = std::fs::remove_file(from.join(n));
        }
    }
    a.shell.request(ShellRequest::Restart);
    Ok(())
}

// ───────────────────────────── 시트 의도 ─────────────────────────────

pub fn set_value(a: &Agent, id: &str, key: &str, v: &str) {
    let on = v.trim() == "true";
    let text = literal(v).and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    let flip = |s: &mut St| {
        if on {
            s.off.remove(key);
        } else {
            s.off.insert(key.into());
        }
    };
    match id {
        BACKUP => {
            {
                let mut s = a.data.st.lock();
                if let Some(p) = key.strip_prefix("point.") {
                    (s.point, s.file) = (Some(p.into()), String::new());
                } else if key == "file" {
                    s.file = text;
                }
            }
            show_point(a);
        }
        EXPORT => {
            let set = x_config::read_set(&a.dirs.config).unwrap_or_default();
            let rows = {
                let mut s = a.data.st.lock();
                flip(&mut s);
                set.iter().map(|(n, b)| toggle(n, n, bytes(b.len() as u64), !s.off.contains(n))).collect()
            };
            export_sheet(a, rows);
        }
        DIAGNOSTICS => {
            {
                let mut s = a.data.st.lock();
                if key == "view" {
                    s.diag_view = text;
                } else {
                    flip(&mut s);
                }
            }
            diagnostics_sheet(a);
        }
        UNINSTALL => {
            a.data.st.lock().erase = on;
            show_uninstall(a);
        }
        _ => {}
    }
}

pub async fn sheet_button(a: &Arc<Agent>, id: &str, b: &str) {
    let run = async |cmd: &str, args: serde_json::Value| {
        let _ = a.invoke_async(cmd, args, Origin::Settings, true).await;
    };
    match (id, b) {
        (BACKUP, "back") => show_backups(a),
        (BACKUP, "restore") => {
            a.views.close_sheet(a, id);
            let (point, file) = {
                let s = a.data.st.lock();
                (s.point.clone().unwrap_or_default(), s.file.clone())
            };
            let args = if file.is_empty() { json!({ "id": point }) } else { json!({ "id": point, "file": file }) };
            run("settings.backup.restore", args).await;
        }
        (COPY, "keep_current" | "use_copy") => {
            let copy = a.data.st.lock().copy.take().unwrap_or_default();
            match a.config.resolve_conflict(&copy, b == "use_copy") {
                Ok(c) => a.on_config_change(crate::import::everything(a, c)).await,
                Err(e) => a.hud.show(&Feedback::warning("icon.warning", e.message())),
            }
            a.views.close_sheet(a, id);
            show_copy(a, None);
        }
        (EXPORT, "export") => {
            a.views.close_sheet(a, id);
            let set = x_config::read_set(&a.dirs.config).unwrap_or_default();
            let off = a.data.st.lock().off.clone();
            let files: Vec<_> = set.into_keys().filter(|n| !off.contains(n)).collect();
            match export(a, None, Some(files)) {
                Ok(d) => {
                    if let Some(p) = d.result.as_ref().and_then(|r| r["path"].as_str()) {
                        a.shell.request(ShellRequest::RevealFile { path: p.into() });
                    }
                    if let Some(f) = d.feedback {
                        a.hud.show(&f);
                    }
                }
                Err(e) => a.hud.show(&Feedback::warning("icon.warning", e.message())),
            }
        }
        (STORAGE, "clear") => {
            a.views.close_sheet(a, id);
            if let Some(kind) = a.data.st.lock().clear.take() {
                let a2 = a.clone();
                a.handle.spawn(async move {
                    match clear(&a2, &kind).await {
                        Ok(d) => d.feedback.iter().for_each(|f| a2.hud.show(f)),
                        Err(e) => a2.hud.show(&Feedback::warning("icon.warning", e.message())),
                    }
                });
            }
        }
        (DIAGNOSTICS, "save") => {
            a.views.close_sheet(a, id);
            let (parts, path) = {
                let mut s = a.data.st.lock();
                let off = std::mem::take(&mut s.off);
                let mut parts = std::mem::take(&mut s.diag);
                parts.retain(|(n, _)| !off.contains(n));
                (parts, s.diag_path.take())
            };
            if let Err(e) = save_diagnostics(a, path, &parts) {
                a.hud.show(&Feedback::warning("icon.warning", e.message()));
            }
        }
        (UNINSTALL, "uninstall" | "retry") => {
            let mut done = a.data.st.lock().unrestored.take().unwrap_or_default();
            done.retain(|r| r.result.is_ok());
            done.extend(restore_system(a).await);
            if done.iter().any(|r| r.result.is_err()) {
                show_result(a, &done, true);
                a.data.st.lock().unrestored = Some(done);
                return;
            }
            let erase = std::mem::take(&mut a.data.st.lock().erase);
            finish_uninstall(a, erase, &mut done);
            show_result(a, &done, false);
        }
        (UNINSTALL, "continue") => {
            let Some(mut done) = a.data.st.lock().unrestored.take() else { return };
            let erase = std::mem::take(&mut a.data.st.lock().erase);
            finish_uninstall(a, erase, &mut done);
            show_result(a, &done, false);
        }
        (UNINSTALL, "quit") => {
            a.views.close_sheet(a, id);
            a.shell.request(ShellRequest::QuitForGood);
        }
        _ => {
            let mut s = a.data.st.lock();
            s.erase = false;
            s.diag.clear();
            let stopped = s.unrestored.take().is_some();
            drop(s);
            a.views.close_sheet(a, id);
            if stopped {
                // 되돌리느라 모듈을 모두 내렸다. 다시 시작해야 쓰던 대로 돌아간다.
                a.shell.request(ShellRequest::Restart);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_set_101_user_content_is_hidden() {
        let s = redact_config(
            r#"
[[snippet]]
name = "sig"
text = "secret body"
[[quicklink]]
name = "wiki"
url = "https://intra.example/x"
[[rule]]
name = "r"
[[rule.do]]
command = "window.layout.apply"
args = { name = "private", n = 3, list = ["a private"] }
"#,
        );
        assert!(!s.contains("secret") && !s.contains("intra") && !s.contains("private"), "{s}");
        assert!(s.contains("window.layout.apply") && s.contains("n = 3") && s.contains("\"sig\""), "{s}");
        assert!(!redact_config("text = \"secret").contains("secret"), "읽을 수 없는 파일은 넣지 않는다");
    }

    #[test]
    fn fr_set_101_home_and_user_name_are_hidden() {
        let s = redact_home("/Users/jin/Library/a.log jin@host /Volumes/jin/x jinja /tmp/jin", "/Users/jin");
        assert_eq!(s, "~/Library/a.log <user>@host /Volumes/<user>/x jinja /tmp/<user>");
        assert_eq!(redact_home("abc", ""), "abc");
    }

    #[test]
    fn fr_set_084_managed_folders() {
        assert!(managed_elsewhere(Path::new("/U/a/Library/Mobile Documents/com~apple~CloudDocs/x")));
        assert!(managed_elsewhere(Path::new("/U/a/Library/CloudStorage/OneDrive-Work/x")));
        let d = std::env::temp_dir().join(format!("x-git-{}", std::process::id()));
        std::fs::create_dir_all(d.join("repo/.git")).unwrap();
        std::fs::create_dir_all(d.join("repo/sub")).unwrap();
        assert!(managed_elsewhere(&d.join("repo/sub")) && !managed_elsewhere(&d.join("other")));
        std::fs::remove_dir_all(d).unwrap();
    }
}
