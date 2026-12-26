//! 커맨드 (specs/04 §5)와 셸에서 온 파일 열기·끌어다 놓기.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use x_core::{
    ArgKind, ArgSpec, ArgValue, CmdResult, CommandError, CommandSpec, Concurrency, Done, Feedback, Invocation, Origin,
    Tier, Undo,
};
use x_i18n::LocalizedText;
use x_ipc::archive::{CreateFormat, Preset, Reason, Report, Secret};
use x_viewmodel::ShellRequest;
use x_viewmodel::archive::{FieldKind, FieldVm, OptionVm};

use crate::ask::field;
use crate::config::{Conflict, OpenAction};
use crate::memory::{self, MAX_PASSWORDS, SavedPassword};
use crate::ops::{Core, CreateReq, Created, ExtractReq, Extracted, Place, Res, file_name, text};
use crate::{browse, parts};

/// 이만큼 걸리면 진행 창을 띄운다. 두 번 눌러 연 큰 파일이 아무 반응이 없어 보이지 않게 한다.
const SHOW_AFTER: Duration = Duration::from_secs(2);

/// 설정에서 고를 수 있는 문서 형식 (FR-ARC-081). 번들의 문서 형식 선언(xtask)과 같아야 한다.
pub const ASSOCIATIONS: [&str; 17] = [
    "zip", "7z", "rar", "alz", "tar", "gz", "tgz", "bz2", "tbz", "xz", "txz", "zst", "lz4", "lzh", "cab", "cpio", "arj",
];

fn arg(name: &str, kind: ArgKind) -> ArgSpec {
    ArgSpec { label: LocalizedText::new(format!("archive.arg.{name}")), ..ArgSpec::new(name, kind) }
}

fn list(item: ArgKind) -> ArgKind {
    ArgKind::List { item: Box::new(item) }
}

fn one_of(values: &[&str]) -> ArgKind {
    ArgKind::Enum { values: values.iter().map(|s| s.to_string()).collect() }
}

pub fn specs() -> Vec<CommandSpec> {
    // 대기열은 모듈이 관리한다 (FR-ARC-064). 디스패처의 줄 세우기는 한 번에 하나만 돌려 여기에 맞지 않는다.
    let cmd = |id: &str, icon: &str| CommandSpec::new(id, icon).concurrency(Concurrency::Parallel);
    let paths = || arg("path", list(ArgKind::Path));
    let path = || arg("path", ArgKind::Path);
    let password = || arg("password", ArgKind::String).sensitive();
    let encoding = || arg("encoding", ArgKind::String);
    let conflict = || arg("conflict", one_of(&["ask", "overwrite", "skip", "rename"]));
    let extract = |id: &str| {
        cmd(id, "icon.archive.extract")
            .undoable()
            .guarded()
            .signals(&["archive.job.active", "archive.job.count"])
            .keywords(&["압축 풀기", "해제", "unzip", "extract", "unarchive", "decompress"])
            .arg(paths())
            .arg(password())
            .arg(encoding())
            .arg(conflict())
            .arg(arg("open", ArgKind::Bool))
            .arg(arg("delete_source", ArgKind::Bool))
            .arg(arg("strict", ArgKind::Bool))
    };
    let formats: Vec<_> = CreateFormat::ALL.iter().map(|f| f.id()).collect();
    let presets: Vec<_> = Preset::ALL.iter().map(|p| p.id()).collect();
    let create = |id: &str| {
        cmd(id, "icon.archive.create")
            .undoable()
            .guarded()
            .signals(&["archive.job.active", "archive.job.count"])
            .keywords(&["압축", "압축하기", "zip", "compress", "archive"])
            .arg(paths())
            .arg(arg("format", one_of(&formats)))
            .arg(arg("preset", one_of(&presets)))
    };
    vec![
        extract("archive.extract.smart"),
        extract("archive.extract.here"),
        extract("archive.extract.to").arg(arg("dest", ArgKind::Path)),
        extract("archive.extract.open"),
        cmd("archive.extract.entries", "icon.archive.extract")
            .undoable()
            .guarded()
            .arg(path().required())
            .arg(arg("entries", list(ArgKind::Path)).required())
            .arg(arg("dest", ArgKind::Path).required())
            .arg(password())
            .arg(encoding())
            .arg(conflict()),
        cmd("archive.browse.open", "icon.archive").guarded().arg(path()).keywords(&[
            "압축 내용",
            "보기",
            "browse",
            "peek",
        ]),
        cmd("archive.browse.list", "icon.archive").arg(path().required()).arg(password()).arg(encoding()).hidden(),
        cmd("archive.verify.run", "icon.archive")
            .guarded()
            .arg(path())
            .arg(password())
            .keywords(&["검사", "test", "verify"]),
        create("archive.create.quick"),
        create("archive.create.custom")
            .arg(arg("dest", ArgKind::Path))
            .arg(password())
            .arg(arg("split_mb", ArgKind::Int { min: Some(0), max: Some(1 << 20) }))
            .arg(arg("each", ArgKind::Bool)),
        cmd("archive.job.show", "icon.archive").keywords(&["압축 진행", "progress", "jobs"]),
        cmd("archive.job.pause", "icon.archive").arg(arg("id", ArgKind::String)),
        cmd("archive.job.cancel", "icon.archive").arg(arg("id", ArgKind::String)),
        cmd("archive.job.reveal", "icon.archive").arg(arg("id", ArgKind::String)).hidden(),
        cmd("archive.password.manage", "icon.archive.lock").tier(Tier::Pro).keywords(&["저장된 암호", "password"]),
        cmd("archive.repair.run", "icon.archive")
            .guarded()
            .tier(Tier::Pro)
            .undoable()
            .arg(path())
            .arg(arg("dest", ArgKind::Path))
            .keywords(&["복구", "repair"]),
        cmd("archive.menu.enable", "icon.archive").keywords(&["우클릭", "Finder", "right click", "context menu"]),
        cmd("archive.association.set", "icon.archive")
            .guarded()
            .arg(arg("ext", list(one_of(&ASSOCIATIONS))))
            .keywords(&["기본 앱", "연결", "default app", "file association"]),
    ]
}

pub async fn handle(core: &Arc<Core>, inv: Invocation) -> CmdResult {
    let interactive = inv.origin.is_user_surface();
    match inv.command.as_str() {
        "archive.extract.smart" => extract(core, &inv, Mode::Smart).await,
        "archive.extract.here" => extract(core, &inv, Mode::Here).await,
        "archive.extract.to" => extract(core, &inv, Mode::To).await,
        "archive.extract.open" => extract(core, &inv, Mode::Open).await,
        "archive.extract.entries" => extract(core, &inv, Mode::Entries).await,
        "archive.browse.open" => {
            for p in paths(core, &inv).await? {
                browse::open(core, p, None).await?;
            }
            Ok(Done::ok())
        }
        "archive.browse.list" => {
            let p = paths(core, &inv).await?.remove(0);
            let l = core.list(p, secret(&inv), inv.str_arg("encoding").map(String::from)).await?;
            Ok(Done::ok().result(Core::listing_json(&l)))
        }
        "archive.verify.run" => {
            let p = paths(core, &inv).await?.remove(0);
            let name = file_name(&p);
            let r = core.verify(p, secret(&inv), interactive, is_rule(&inv)).await?;
            let t = Core::verified_text(&name, &r);
            let f = if r.rejected.is_empty() && !r.unterminated {
                Feedback::success("icon.archive", t)
            } else {
                Feedback::warning("icon.warning", t).with_action("archive.hud.details", "archive.job.show")
            };
            Ok(Done::ok()
                .feedback(f)
                .result(json!({ "status": "done", "entries": r.entries, "bytes": r.bytes, "damaged": rejected(&r), "warnings": warnings(&r) })))
        }
        "archive.create.quick" => {
            let req = create_req(core, &inv, paths(core, &inv).await?)?;
            create(core, vec![req]).await
        }
        "archive.create.custom" => custom(core, &inv).await,
        "archive.job.show" => {
            core.jobs.show();
            Ok(Done::ok())
        }
        "archive.job.pause" => match core.jobs.toggle_pause(inv.str_arg("id")) {
            Some(p) => Ok(Done::ok().result(json!({ "paused": p }))),
            None => Err(CommandError::failed("archive.error.no_job")),
        },
        "archive.job.cancel" => {
            if core.jobs.cancel(inv.str_arg("id")) {
                Ok(Done::ok())
            } else {
                Err(CommandError::failed("archive.error.no_job"))
            }
        }
        "archive.job.reveal" => {
            let last = match inv.str_arg("id") {
                Some(id) => core.results.lock().iter().find(|(j, _)| j == id).map(|(_, p)| p.clone()),
                None => core.last.lock().clone(),
            };
            core.reveal(&last.ok_or_else(|| CommandError::failed("archive.error.no_job"))?).await;
            Ok(Done::ok())
        }
        "archive.password.manage" => manage_passwords(core).await,
        "archive.repair.run" => {
            let p = paths(core, &inv).await?.remove(0);
            let r = core.repair(p, dest(&inv)?, interactive).await?;
            created(core, vec![r], vec![])
        }
        // 확장은 사용자가 시스템 설정에서 켠다. 켜는 화면까지만 데려간다 (FR-ARC-080).
        "archive.menu.enable" if core.ctx.env.platform.os == x_pal::OsKind::Macos => {
            let url = "x-apple.systempreferences:com.apple.ExtensionsPreferences\
                       ?extensionPointIdentifier=com.apple.FinderSync";
            core.ctx.env.shell.request(x_viewmodel::ShellRequest::OpenUrl { url: url.into() });
            Ok(Done::ok())
        }
        "archive.menu.enable" => Err(CommandError::failed("pal.common.unsupported")),
        "archive.association.set" => associate(core, &inv).await,
        other => Err(CommandError::UnknownCommand(other.into())),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Smart,
    Here,
    To,
    Open,
    Entries,
}

fn is_rule(inv: &Invocation) -> bool {
    matches!(inv.origin, Origin::Rule(_))
}

fn secret(inv: &Invocation) -> Option<Secret> {
    inv.str_arg("password").filter(|p| !p.is_empty()).map(Secret::new)
}

/// 받은 경로를 절대 경로로. 에이전트의 작업 폴더는 호출한 쪽과 무관하므로 상대 경로는 받지 않는다.
fn absolute(name: &str, s: &str) -> Res<PathBuf> {
    let p = match s.strip_prefix("~/") {
        Some(rest) => std::env::home_dir().map(|h| h.join(rest)),
        None => Some(PathBuf::from(s)),
    };
    p.filter(|p| p.is_absolute()).ok_or_else(|| CommandError::invalid(name, "archive.error.relative"))
}

fn dest(inv: &Invocation) -> Res<Option<PathBuf>> {
    inv.str_arg("dest").map(|d| absolute("dest", d)).transpose()
}

/// `path` 인자. 없으면 물을 수 있는 표면에서는 고르게 한다. 비어 있지 않은 목록을 돌려준다.
async fn paths(core: &Core, inv: &Invocation) -> Res<Vec<PathBuf>> {
    let given: Vec<&str> = match inv.args.get("path") {
        Some(ArgValue::List(v)) => v.iter().filter_map(ArgValue::as_str).collect(),
        Some(v) => v.as_str().into_iter().collect(),
        None => vec![],
    };
    if !given.is_empty() {
        return given.into_iter().map(|p| absolute("path", p)).collect();
    }
    if !inv.origin.is_user_surface() {
        return Err(CommandError::invalid("path", "error.arg.missing"));
    }
    if let Some(v) = selected(core, inv).await {
        return Ok(v);
    }
    core.asks.pick(false, "", vec![]).await.ok_or(CommandError::Cancelled)
}

/// 파일 관리자에서 고른 항목 (FR-ARC-085). 압축 파일이 필요한 커맨드에는 압축 파일만 준다.
/// 권한이 없거나 고른 것이 없으면 `None`이고, 부른 쪽이 파일 고르기로 넘어간다.
async fn selected(core: &Core, inv: &Invocation) -> Option<Vec<PathBuf>> {
    let s = core.ctx.blocking(|p| p.selection.read()).await.ok()?;
    let create = inv.command.as_str().starts_with("archive.create.");
    let v: Vec<PathBuf> = s
        .files
        .iter()
        .filter(|f| create || parts::looks_like_archive(f))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .collect();
    (!v.is_empty()).then_some(v)
}

/// 오래 걸리면 진행 창을 띄운다. 버리면 그만둔다.
struct ShowLater(tokio::task::JoinHandle<()>);

impl Drop for ShowLater {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn show_later(core: &Arc<Core>, inv: &Invocation) -> Option<ShowLater> {
    let jobs = core.jobs.clone();
    inv.origin.is_user_surface().then(|| {
        ShowLater(tokio::spawn(async move {
            tokio::time::sleep(SHOW_AFTER).await;
            jobs.show();
        }))
    })
}

fn rejected(r: &Report) -> Value {
    r.rejected.iter().map(|x| json!({ "name": x.name, "reason": Reason::id(x.reason) })).collect()
}

fn pairs<'a>(v: impl Iterator<Item = &'a (String, String)>) -> Value {
    v.map(|(a, b)| json!({ "from": a, "to": b })).collect()
}

/// 실패는 아니지만 알아야 할 것.
fn warnings(r: &Report) -> Vec<&'static str> {
    if r.unterminated { vec!["unterminated"] } else { vec![] }
}

/// §8.7의 결과 JSON.
fn extracted_json(x: &Extracted) -> Value {
    json!({
        "status": "done",
        "dest": text(&x.dest),
        "entries": x.report.entries,
        "bytes": x.report.bytes,
        "encoding": x.encoding.encoding,
        "encoding_confidence": x.encoding.confidence,
        "renamed": pairs(x.report.renamed.iter().chain(&x.published.renamed)),
        "skipped": x.report.skipped.iter().chain(&x.published.skipped).collect::<Vec<_>>(),
        "rejected": rejected(&x.report),
        "source_deleted": x.source_deleted,
        "warnings": warnings(&x.report),
    })
}

async fn extract(core: &Arc<Core>, inv: &Invocation, mode: Mode) -> CmdResult {
    let interactive = inv.origin.is_user_surface();
    let sources = paths(core, inv).await?;
    let to = match mode {
        Mode::To | Mode::Entries => match dest(inv)? {
            Some(d) => {
                core.used_dest(&d).await;
                Some(d)
            }
            None if interactive => {
                let start = sources[0].parent().map(text).unwrap_or_default();
                Some(core.pick_dest(&start).await.ok_or(CommandError::Cancelled)?)
            }
            None => return Err(CommandError::invalid("dest", "error.arg.missing")),
        },
        _ => None,
    };
    let cfg = core.cfg.read().extract.clone();
    let select = match inv.args.get("entries") {
        Some(ArgValue::List(v)) => Some(v.iter().filter_map(|e| e.as_str().map(String::from)).collect()),
        _ => None,
    };
    let arg_conflict = inv.str_arg("conflict").and_then(Conflict::from_id);
    let _show = show_later(core, inv);
    let runs = sources.iter().map(|path| {
        let beside = || path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let place = match (mode, &to) {
            (Mode::To, Some(d)) => Place::Smart(d.clone()),
            (Mode::Entries, Some(d)) => Place::Here(d.clone()),
            (Mode::Here, _) => Place::Here(beside()),
            _ => Place::Smart(beside()),
        };
        let req = ExtractReq {
            path: path.clone(),
            place,
            select: Option::clone(&select),
            password: secret(inv),
            encoding: inv.str_arg("encoding").map(String::from),
            conflict: Conflict::effective(arg_conflict, cfg.conflict, interactive),
            strict: inv.bool_arg("strict").unwrap_or(false),
            interactive,
            background: is_rule(inv),
            delete_source: inv.bool_arg("delete_source").unwrap_or(cfg.delete_source),
        };
        async move {
            match core.extract(req.clone()).await {
                // 쓸 수 없는 자리면 다른 위치를 고르게 한다 (specs/04 §11).
                Err(CommandError::Failed { reason }) if interactive && reason.key == "archive.error.dest" => {
                    let Some(d) = core.pick_dest("").await else { return Err(CommandError::Failed { reason }) };
                    let place = if matches!(req.place, Place::Here(_)) { Place::Here(d) } else { Place::Smart(d) };
                    core.extract(ExtractReq { place, ..req }).await
                }
                r => r,
            }
        }
    });
    // 하나가 실패해도 나머지는 계속한다 (FR-ARC-016). 동시에 도는 수는 대기열이 정한다.
    let results = futures::future::join_all(runs).await;

    let mut items = Vec::new();
    let mut ok = Vec::new();
    let mut errors = Vec::new();
    for (path, r) in sources.iter().zip(results) {
        match r {
            Ok(x) => {
                items.push(extracted_json(&x));
                ok.push(x);
            }
            Err(e) => {
                items.push(json!({
                    "status": if e == CommandError::Cancelled { "cancelled" } else { "failed" },
                    "path": text(path),
                    "error": core.ctx.env.localizer.render(&e.message()),
                }));
                errors.push(e);
            }
        }
    }
    let Some(first) = ok.first() else { return Err(errors.remove(0)) };

    *core.last.lock() = Some(first.dest.clone());
    if mode == Mode::Open || inv.bool_arg("open").unwrap_or(cfg.open_after) {
        core.reveal(&first.dest).await;
    }

    let refused: usize = ok.iter().map(|x| x.report.rejected.len()).sum();
    let entries: u64 = ok.iter().map(|x| x.report.entries).sum();
    let summary = if sources.len() > 1 {
        LocalizedText::new("archive.done.many").arg("ok", ok.len()).arg("failed", errors.len()).arg("n", entries)
    } else {
        core.extracted_text(first)
    };
    let f = if refused > 0 {
        let summary = core.ctx.env.localizer.render(&summary);
        let t = LocalizedText::new("archive.done.rejected").arg("summary", summary).arg("n", refused);
        Feedback::warning("icon.warning", t).with_action("archive.hud.details", "archive.job.show")
    } else if !errors.is_empty() {
        Feedback::warning("icon.warning", summary).with_action("archive.hud.details", "archive.job.show")
    } else if ok.iter().any(|x| x.report.unterminated) {
        let summary = core.ctx.env.localizer.render(&summary);
        let t = LocalizedText::new("archive.done.cut").arg("summary", summary);
        Feedback::warning("icon.warning", t).with_action("archive.hud.details", "archive.job.show")
    } else {
        Feedback::success("icon.archive.extract", summary).with_action("archive.hud.reveal", "archive.job.reveal")
    };
    let result = if sources.len() > 1 {
        json!({ "status": "done", "items": items, "failed": errors.len() })
    } else {
        items.remove(0)
    };
    let mut done = Done::ok().feedback(f).result(result);
    // 덮어썼거나 원본을 지운 실행은 되돌릴 수 없다 (§5).
    let reversible = ok.iter().all(|x| x.published.overwritten == 0 && !x.source_deleted);
    let made: Vec<String> = ok.iter().flat_map(|x| &x.published.created).map(|p| text(p)).collect();
    if reversible && !made.is_empty() {
        done = done.undo(trash_undo(core, "archive.undo.extract", made));
    }
    Ok(done)
}

/// 만든 것을 휴지통으로 옮기는 되돌리기. 그 사이에 사용자가 옮기거나 지운 것은 건너뛴다.
fn trash_undo(core: &Arc<Core>, label: &str, paths: Vec<String>) -> Undo {
    let ctx = core.ctx.clone();
    Undo::new(label, move || async move {
        ctx.blocking(move |p| {
            let left: Vec<String> = paths.into_iter().filter(|p| std::fs::symlink_metadata(p).is_ok()).collect();
            if left.is_empty() { Ok(()) } else { p.file_ops.trash(&left) }
        })
        .await?;
        Ok(())
    })
}

// ───────────────────────────── 압축 ─────────────────────────────

fn create_req(core: &Core, inv: &Invocation, paths: Vec<PathBuf>) -> Res<CreateReq> {
    let cfg = core.cfg.read().create.clone();
    let format = inv.str_arg("format").and_then(CreateFormat::from_id).unwrap_or_else(|| cfg.format());
    let split = inv.i64_arg("split_mb").map(|n| n.max(0) as u64);
    // 설정의 분할은 나눌 수 있는 형식에만 적용한다. 인자로 준 것은 그대로 두어 이유와 함께 실패한다.
    let split = split.unwrap_or(if format.supports_password() { cfg.split_mb } else { 0 });
    Ok(CreateReq {
        paths,
        dest: dest(inv)?,
        format,
        preset: inv.str_arg("preset").and_then(Preset::from_id).unwrap_or_else(|| cfg.preset()),
        password: secret(inv),
        encrypt_names: cfg.encrypt_names,
        split_bytes: split * 1_000_000,
        exclude: cfg.exclude,
        follow_symlinks: cfg.follow_symlinks,
        background: is_rule(inv),
    })
}

fn each(req: CreateReq) -> Vec<CreateReq> {
    req.paths.iter().map(|p| CreateReq { paths: vec![p.clone()], ..req.clone() }).collect()
}

async fn create(core: &Arc<Core>, reqs: Vec<CreateReq>) -> CmdResult {
    let (mut ok, mut errors) = (Vec::new(), Vec::new());
    for r in futures::future::join_all(reqs.into_iter().map(|r| core.create(r))).await {
        match r {
            Ok(c) => ok.push(c),
            Err(e) => errors.push(e),
        }
    }
    created(core, ok, errors)
}

fn created(core: &Arc<Core>, ok: Vec<Created>, mut errors: Vec<CommandError>) -> CmdResult {
    let Some(first) = ok.first() else { return Err(errors.remove(0)) };
    *core.last.lock() = first.files.first().cloned();
    let skipped: usize = ok.iter().map(|c| c.report.skipped.len() + c.report.rejected.len()).sum();
    let t = if ok.len() + errors.len() > 1 {
        LocalizedText::new("archive.done.create_many").arg("ok", ok.len()).arg("failed", errors.len())
    } else {
        Core::created_text(first)
    };
    let f = if skipped > 0 || !errors.is_empty() {
        let summary = core.ctx.env.localizer.render(&t);
        let t = LocalizedText::new("archive.done.skipped").arg("summary", summary).arg("n", skipped);
        Feedback::warning("icon.warning", t).with_action("archive.hud.details", "archive.job.show")
    } else {
        Feedback::success("icon.archive.create", t).with_action("archive.hud.reveal", "archive.job.reveal")
    };
    let mut items: Vec<Value> = ok
        .iter()
        .map(|c| {
            json!({
                "status": "done",
                "files": c.files.iter().map(|p| text(p)).collect::<Vec<_>>(),
                "entries": c.report.entries,
                "bytes": c.report.bytes,
                "renamed": pairs(c.report.renamed.iter()),
                "skipped": c.report.skipped,
                "rejected": rejected(&c.report),
            })
        })
        .collect();
    let result = if items.len() == 1 && errors.is_empty() {
        items.remove(0)
    } else {
        json!({ "status": "done", "items": items, "failed": errors.len() })
    };
    let made = ok.iter().flat_map(|c| &c.files).map(|p| text(p)).collect();
    Ok(Done::ok().feedback(f).result(result).undo(trash_undo(core, "archive.undo.create", made)))
}

/// 옵션 지정 압축 (FR-ARC-041).
async fn custom(core: &Arc<Core>, inv: &Invocation) -> CmdResult {
    let sources = paths(core, inv).await?;
    let req = create_req(core, inv, sources)?;
    let given = inv.args.keys().any(|k| k != "path");
    let (req, separate) = if inv.origin.is_user_surface() && !given {
        options(core, req).await?
    } else {
        (req, inv.bool_arg("each").unwrap_or(false))
    };
    let _show = show_later(core, inv);
    create(core, if separate { each(req) } else { vec![req] }).await
}

const SPLITS: [u64; 3] = [25, 100, 4095];

/// 옵션 창. 형식이 바뀌면 쓸 수 없는 칸을 감춘다.
async fn options(core: &Core, mut req: CreateReq) -> Res<(CreateReq, bool)> {
    let asks = &core.asks;
    let t = |k: &str| asks.text(k);
    let choice = |id: &str, value: &str, options: Vec<OptionVm>| FieldVm {
        options,
        live: true,
        ..field(id, FieldKind::Choice, t(&format!("archive.arg.{id}")), value)
    };
    let opt = |value: String, label: String| OptionVm { value, label, detail: vec![] };
    let many = req.paths.len() > 1;
    let mut dest = req.dest.clone().or_else(|| req.paths[0].parent().map(PathBuf::from)).unwrap_or_default();

    let build = |v: &dyn Fn(&str) -> String, dest: &Path| {
        let format = CreateFormat::from_id(&v("format")).unwrap_or(CreateFormat::Zip);
        let label = |id: &str| t(&format!("archive.arg.{id}"));
        let mut f = vec![
            choice(
                "format",
                format.id(),
                CreateFormat::ALL.iter().map(|f| opt(f.id().into(), f.id().into())).collect(),
            ),
            choice(
                "preset",
                &v("preset"),
                Preset::ALL.iter().map(|p| opt(p.id().into(), t(&format!("archive.preset.{}", p.id())))).collect(),
            ),
        ];
        if format.supports_password() {
            f.push(field("password", FieldKind::Secure, label("password"), ""));
            f.push(field("again", FieldKind::Secure, t("archive.create.again"), ""));
            if format == CreateFormat::SevenZ {
                f.push(field(
                    "encrypt_names",
                    FieldKind::Toggle,
                    t("archive.create.encrypt_names"),
                    v("encrypt_names"),
                ));
            } else {
                // ZIP은 이름을 가리지 못한다 (FR-ARC-046).
                f.push(field("zip_names", FieldKind::Info, String::new(), t("archive.create.zip_names")));
            }
            let mut sizes = vec![opt("0".into(), t("archive.create.no_split"))];
            sizes.extend(SPLITS.iter().map(|n| opt(n.to_string(), format!("{n} MB"))));
            sizes.push(opt("custom".into(), t("archive.create.split_custom")));
            f.push(choice("split_mb", &v("split_mb"), sizes));
            if v("split_mb") == "custom" {
                f.push(field("split_size", FieldKind::Text, t("archive.create.split_size"), v("split_size")));
            }
        }
        f.push(field("dest", FieldKind::Info, label("dest"), text(dest)));
        f.push(field("exclude", FieldKind::Text, t("archive.create.exclude"), v("exclude")));
        f.push(field("follow", FieldKind::Toggle, t("archive.create.follow"), v("follow")));
        if many {
            f.push(field("each", FieldKind::Toggle, label("each"), v("each")));
        }
        f
    };

    let split = req.split_bytes / 1_000_000;
    let known = split == 0 || SPLITS.contains(&split);
    // 지금까지 고른 값. 감춘 칸의 값도 기억해 형식을 되돌리면 다시 보인다. 암호는 담지 않는다.
    let mut values: std::collections::BTreeMap<String, String> = [
        ("format", req.format.id().to_string()),
        ("preset", req.preset.id().into()),
        ("encrypt_names", req.encrypt_names.to_string()),
        ("split_mb", if known { split.to_string() } else { "custom".into() }),
        ("split_size", if known { String::new() } else { split.to_string() }),
        ("exclude", req.exclude.join(", ")),
        ("follow", req.follow_symlinks.to_string()),
        ("each", "false".into()),
    ]
    .map(|(k, v)| (k.to_string(), v))
    .into();

    let get = |values: &std::collections::BTreeMap<String, String>, k: &str| values.get(k).cloned().unwrap_or_default();
    let mut d = asks.open(
        t("archive.create.title"),
        asks.render(
            LocalizedText::new(if many { "archive.create.message_many" } else { "archive.create.message" })
                .arg("name", file_name(&req.paths[0]))
                .arg("n", req.paths.len()),
        ),
        build(&|k| get(&values, k), &dest),
        &[
            ("cancel", "archive.button.cancel"),
            ("choose", "archive.create.choose_dest"),
            ("ok", "archive.create.start"),
        ],
    );
    loop {
        let r = d.next().await?;
        for (k, v) in &r.values {
            if k != "password" && k != "again" {
                values.insert(k.clone(), v.clone());
            }
        }
        let mut error = String::new();
        match r.button.as_str() {
            "choose" => {
                if let Some(p) = core.pick_dest(&text(&dest)).await {
                    dest = p;
                }
            }
            "ok" => {
                let format = CreateFormat::from_id(&get(&values, "format")).unwrap_or(req.format);
                let size = match get(&values, "split_mb").as_str() {
                    "custom" => {
                        get(&values, "split_size").trim().parse::<u64>().ok().filter(|n| *n > 0 && *n <= 1 << 20)
                    }
                    n => n.parse().ok(),
                };
                if r.get("password") != r.get("again") {
                    error = t("archive.create.mismatch");
                } else if format.supports_password() && size.is_none() {
                    error = t("archive.create.bad_split");
                } else {
                    let secure = format.supports_password();
                    req.format = format;
                    req.preset = Preset::from_id(&get(&values, "preset")).unwrap_or_default();
                    req.password = secret_of(r.get("password")).filter(|_| secure);
                    req.encrypt_names = get(&values, "encrypt_names") == "true";
                    req.split_bytes = size.filter(|_| secure).unwrap_or(0) * 1_000_000;
                    req.exclude = get(&values, "exclude")
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    req.follow_symlinks = get(&values, "follow") == "true";
                    req.dest = Some(dest);
                    return Ok((req, many && get(&values, "each") == "true"));
                }
            }
            _ => {}
        }
        let fields = build(&|k| get(&values, k), &dest);
        d.update(|vm| (vm.fields, vm.error) = (fields, error));
    }
}

fn secret_of(s: &str) -> Option<Secret> {
    (!s.is_empty()).then(|| Secret::new(s))
}

// ───────────────────────────── 암호·연결 ─────────────────────────────

fn password_field(list: &[SavedPassword]) -> String {
    format!("password-{}", list.len())
}

/// 저장된 암호 관리 (FR-ARC-057).
async fn manage_passwords(core: &Core) -> CmdResult {
    let asks = &core.asks;
    let t = |k: &str| asks.text(k);
    let mut list = core.ctx.blocking(|p| memory::passwords(p.secrets.as_ref())).await;
    let build = |list: &[SavedPassword]| {
        let mut saved = field("saved", FieldKind::Radio, t("archive.password.saved"), "");
        saved.options = list
            .iter()
            .enumerate()
            .map(|(i, p)| OptionVm { value: i.to_string(), label: p.label.clone(), detail: vec![] })
            .collect();
        vec![
            saved,
            field("label", FieldKind::Text, t("archive.password.label"), ""),
            // 목록이 바뀌면 칸의 ID도 바뀌어 셸이 들고 있던 암호가 지워진다.
            field(&password_field(list), FieldKind::Secure, t("archive.arg.password"), ""),
        ]
    };
    let mut d = asks.open(
        t("archive.password.manage"),
        asks.render(LocalizedText::new("archive.password.manage_message").arg("max", MAX_PASSWORDS)),
        build(&list),
        &[("close", "archive.button.close"), ("delete", "archive.button.delete"), ("add", "archive.button.add")],
    );
    loop {
        let r = match d.pressed().await {
            Ok(r) => r,
            // 닫기는 취소가 아니다. 바꾼 것은 이미 저장했다.
            Err(_) => return Ok(Done::ok()),
        };
        let mut next = list.clone();
        let mut error = String::new();
        if r.button == "delete" {
            match r.get("saved").parse::<usize>() {
                Ok(i) if i < next.len() => drop(next.remove(i)),
                _ => error = t("archive.password.pick_one"),
            }
        } else if next.len() >= MAX_PASSWORDS {
            error = t("archive.password.full");
        } else if let Some(password) = secret_of(r.get(&password_field(&list))) {
            let label = Some(r.get("label").trim()).filter(|l| !l.is_empty()).map(String::from);
            let label = label.unwrap_or_else(|| format!("{} {}", t("archive.arg.password"), next.len() + 1));
            next.push(SavedPassword { label, password, last_used: 0 });
        } else {
            error = t("archive.password.empty");
        }
        if error.is_empty() {
            let v = next.clone();
            match core.ctx.blocking(move |p| memory::save_passwords(p.secrets.as_ref(), &v)).await {
                Ok(()) => list = next,
                Err(_) => error = t("archive.password.save_failed"),
            }
        }
        let fields = build(&list);
        d.update(|vm| (vm.fields, vm.error) = (fields, error));
    }
}

/// 압축 파일을 두 번 눌렀을 때 X로 열기 (FR-ARC-081). 사용자가 고른 형식만 바꾼다.
async fn associate(core: &Core, inv: &Invocation) -> CmdResult {
    let chosen: Vec<String> = match inv.args.get("ext") {
        Some(ArgValue::List(v)) => v.iter().filter_map(|e| e.as_str().map(String::from)).collect(),
        _ if !inv.origin.is_user_surface() => return Err(CommandError::invalid("ext", "error.arg.missing")),
        _ => {
            let owned: Vec<bool> = core
                .ctx
                .blocking(|p| ASSOCIATIONS.iter().map(|e| p.file_ops.owns_extension(e).unwrap_or(false)).collect())
                .await;
            let fields = ASSOCIATIONS
                .iter()
                .zip(&owned)
                .map(|(e, own)| field(e, FieldKind::Toggle, format!(".{e}"), own.to_string()))
                .collect();
            let mut d = core.asks.open(
                core.asks.text("archive.association.title"),
                core.asks.text("archive.association.message"),
                fields,
                &[("cancel", "archive.button.cancel"), ("ok", "archive.button.ok")],
            );
            let r = d.pressed().await?;
            ASSOCIATIONS.iter().zip(owned).filter(|(e, own)| r.on(e) && !own).map(|(e, _)| e.to_string()).collect()
        }
    };
    let n = chosen.len();
    core.ctx.blocking(move |p| chosen.iter().try_for_each(|e| p.file_ops.claim_extension(e))).await?;
    let mut done = Done::ok().result(json!({ "changed": n }));
    if n > 0 {
        done = done
            .feedback(Feedback::success("icon.archive", LocalizedText::new("archive.association.done").arg("n", n)));
    }
    Ok(done)
}

// ───────────────────────────── 셸에서 온 파일 ─────────────────────────────

/// 문서 열기, 서비스 메뉴, 끌어다 놓기.
#[derive(Clone, Debug, Deserialize)]
pub struct Files {
    pub paths: Vec<String>,
    /// `open`(두 번 누름), `drop`(끌어다 놓기) 또는 커맨드 ID.
    pub action: String,
    /// ⌥를 누른 채 놓았다.
    #[serde(default)]
    pub option: bool,
}

/// 파일로 할 일을 고른다 (FR-ARC-080–082).
pub fn choose(f: &Files, open: OpenAction) -> &str {
    let archives = f.paths.iter().all(|p| parts::looks_like_archive(p) && !Path::new(p).is_dir());
    match f.action.as_str() {
        "open" => match open {
            OpenAction::Smart => "archive.extract.smart",
            OpenAction::Browse => "archive.browse.open",
            OpenAction::Here => "archive.extract.here",
        },
        "drop" => match (archives, f.option) {
            // 옵션이 있는 풀기는 위치를 고르는 것이다.
            (true, true) => "archive.extract.to",
            (true, false) => "archive.extract.smart",
            (false, true) => "archive.create.custom",
            (false, false) => "archive.create.quick",
        },
        id => id,
    }
}

pub async fn files(core: &Arc<Core>, f: Files) {
    if f.paths.is_empty() {
        return;
    }
    let id = choose(&f, core.cfg.read().open_action).to_string();
    // 셸이 부를 수 있는 것은 이 모듈의 파일 커맨드뿐이다.
    let Some(spec) = specs().into_iter().find(|s| s.id.as_str() == id && s.args.iter().any(|a| a.name == "path"))
    else {
        tracing::warn!("모르는 파일 동작");
        return;
    };
    let many = matches!(spec.args.iter().find(|a| a.name == "path"), Some(ArgSpec { kind: ArgKind::List { .. }, .. }));
    let all: Vec<ArgValue> = f.paths.into_iter().map(ArgValue::Str).collect();
    let calls = if many { vec![ArgValue::List(all)] } else { all };
    for path in calls {
        let inv = Invocation::new(id.as_str(), Origin::Panel).with_arg("path", path);
        let invoker = core.ctx.env.invoker.clone();
        core.ctx.tasks.spawn(async move {
            let _ = invoker.invoke(inv).await;
        });
    }
}

impl Core {
    /// 결과를 파일 관리자에서 보인다 (FR-ARC-013). 풀린 파일은 열지 않는다 (FR-ARC-078):
    /// 평범한 폴더만 열고, 파일과 앱 묶음처럼 확장자가 붙은 폴더는 그 자리만 보인다.
    pub async fn reveal(&self, p: &Path) {
        let p = p.to_path_buf();
        let plain = self
            .ctx
            .blocking({
                let p = p.clone();
                move |_| p.is_dir() && p.extension().is_none()
            })
            .await;
        let s = text(&p);
        if plain && self.ctx.blocking(move |pal| pal.files.open(&s)).await.is_ok() {
            return;
        }
        self.ctx.env.shell.request(ShellRequest::RevealFile { path: text(&p) });
    }

    pub fn show_notice(&self, key: &str) {
        self.show_error(&CommandError::failed(key));
    }
}
