//! 파일 찾기 창 (specs/05 §4.10): 볼륨 고르기, 조건, 여러 개 골라 휴지통으로 옮기기.
//!
//! X 패널은 다른 곳을 누르면 닫히므로 늘 따로 뜬 창에서 보인다. 지우기는 휴지통으로 옮기는 것뿐이다.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use x_core::sampler::{Group, Groups};
use x_core::{ArgValue, CmdResult, CommandError, Done, Feedback, Invocation, Origin};
use x_i18n::LocalizedText;
use x_pal::{DiskRules, PalError, Platform};
use x_viewmodel::Level;
use x_viewmodel::sheet::{SHEET_CLOSED, SheetButtonVm, SheetRowVm, SheetSearchVm, SheetSectionVm, SheetTabVm, SheetVm};

use crate::actions::{missing, wrong};
use crate::files::{Age, Found, Hit, Kind, KindFilter, MIN_MB, Query, Scan, Sort};
use crate::instance::Inner;
use crate::metrics::{VolumeReading, human_bytes};

pub const SHEET: &str = "monitor.files";
pub const INTENT: &str = "monitor.files.intent";
/// 창에 보이는 최대 줄 수. 더 있으면 조건을 좁히라고 알린다.
const MAX_ROWS: usize = 100;
/// 훑는 동안 화면을 다시 그리는 간격.
const TICK: Duration = Duration::from_millis(700);
const MB: u64 = 1 << 20;

/// 돌고 있는 훑기. 버리면 멈춘다.
struct Running(Arc<Scan>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// 열려 있는 파일 찾기 창.
pub(crate) struct Browse {
    /// 훑기마다 다른 번호. 앞선 목록에서 온 조작을 가려낸다.
    turn: u64,
    volume: VolumeReading,
    volumes: Vec<(String, String)>,
    scan: Running,
    query: Query,
    picked: BTreeSet<u32>,
    confirm: Option<Vec<Hit>>,
    /// 이 창에서 휴지통으로 옮긴 것이 있다.
    trashed: bool,
    drawn: u64,
    shown: u64,
}

/// 휴지통으로 옮길 것 하나. `seen`은 화면에 보인 상태로, 그 사이 달라졌으면 옮기지 않는다.
struct Target {
    path: String,
    seen: Option<Hit>,
}

#[derive(Default)]
struct Moved {
    done: Vec<Target>,
    failed: Vec<(String, LocalizedText)>,
}

/// 복제본처럼 다른 파일과 자리를 나눠 쓰는 것에 실제로 늘 크기를 적는다. 화면에 낼 줄만 묻는다.
fn measure(p: &Platform, hits: &mut [Hit]) {
    for h in hits.iter_mut().filter(|h| !h.dir && h.frees.is_none()) {
        // 크기를 적는 단위가 달라 조금 어긋날 수 있다. 뚜렷이 작을 때만 알린다.
        h.frees = p.file_ops.exclusive_bytes(&h.path).filter(|b| *b < h.bytes / 10 * 9);
    }
}

/// 링크를 지난 경로를 실제 자리로 바꾼다. 항목 자신이 링크인 것은 따라가지 않는다.
fn resolve(path: &str) -> Option<String> {
    let p = Path::new(path);
    if !p.is_absolute() || p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    let real = p.parent()?.canonicalize().ok()?.join(p.file_name()?);
    let s = real.to_str()?;
    Some(s.strip_prefix(r"\\?\").unwrap_or(s).to_string())
}

/// 하나씩 다시 확인하고 옮긴다. 하나가 실패해도 나머지는 계속한다.
fn trash(p: &Platform, targets: Vec<Target>, rules: &[DiskRules]) -> Moved {
    let mut out = Moved::default();
    for t in targets {
        let one = || -> Result<(), LocalizedText> {
            let key = |k: &str| LocalizedText::new(format!("monitor.files.error.{k}"));
            let real = resolve(&t.path).ok_or_else(|| key("gone"))?;
            if rules.is_empty() || !rules.iter().all(|r| r.removable(&real)) {
                return Err(key("protected"));
            }
            let now = p.file_ops.disk_item(&real).map_err(|_| key("gone"))?;
            if let Some(h) = &t.seen
                && (h.dir != now.is_dir || !h.dir && (h.bytes, h.modified) != (now.bytes, now.modified))
            {
                return Err(key("changed"));
            }
            p.file_ops.trash(&[real]).map_err(|e| match e {
                PalError::NotFound => key("gone"),
                PalError::Unsupported { reason } => reason,
                _ => key("denied"),
            })
        };
        match one() {
            Ok(()) => out.done.push(t),
            Err(why) => out.failed.push((t.path, why)),
        }
    }
    out
}

fn items(h: &Hit, removable: bool) -> Value {
    json!({ "path": h.path, "name": h.name, "folder": h.dir, "bytes": h.bytes, "modified": h.modified, "frees": h.frees, "removable": removable })
}

fn size(b: u64) -> String {
    human_bytes(b as f64, false)
}

impl Inner {
    async fn disk_volumes(&self) -> Vec<VolumeReading> {
        self.current(Groups::from([Group::DiskSpace])).await.volumes.unwrap_or_default()
    }

    /// OS가 지키라는 것에 X 자신의 자료와 실행 파일을 더한다.
    async fn rules(&self, mount: String) -> Result<DiskRules, CommandError> {
        let mut r = self.ctx.blocking(move |p| p.file_ops.disk_rules(&mount)).await?;
        let own = [Some(self.ctx.env.data_dir.clone()), std::env::current_exe().ok()];
        r.locked.extend(own.into_iter().flatten().map(|p| p.to_string_lossy().into_owned()));
        Ok(r)
    }

    /// 이름, 식별자, 마운트된 자리로 볼륨을 찾는다. 없으면 시스템 볼륨.
    fn pick_volume(list: &[VolumeReading], want: &str) -> Result<VolumeReading, CommandError> {
        let hit = match want {
            "" => list.iter().find(|v| !v.removable).or(list.first()),
            w => list.iter().find(|v| v.id == w || v.mount == w || v.name == w),
        };
        hit.filter(|v| !v.mount.is_empty()).cloned().ok_or_else(|| CommandError::failed("monitor.files.error.volume"))
    }

    fn query_of(inv: &Invocation) -> Result<Query, CommandError> {
        fn one<T: Default>(inv: &Invocation, k: &str, f: impl Fn(&str) -> Option<T>) -> Result<T, CommandError> {
            inv.str_arg(k).map_or(Ok(T::default()), |v| f(v).ok_or_else(|| wrong(k)))
        }
        Ok(Query {
            text: inv.str_arg("query").unwrap_or_default().chars().take(200).collect(),
            kind: one(inv, "kind", KindFilter::parse)?,
            min_bytes: inv.i64_arg("min-size").map_or(0, |m| (m.max(0) as u64).saturating_mul(MB)),
            age: one(inv, "age", Age::parse)?,
            sort: one(inv, "sort", Sort::parse)?,
            hidden: inv.bool_arg("hidden").unwrap_or(false),
        })
    }

    /// `monitor.files.find`: 화면에서 부르면 창을 열고, 아니면 끝까지 훑어 결과를 돌려준다.
    pub async fn find_files(&self, inv: &Invocation, shows: bool) -> CmdResult {
        let q = Self::query_of(inv)?;
        let want = inv.str_arg("volume").unwrap_or_default();
        if shows {
            return self.open_files(want, q).await;
        }
        let limit = inv.i64_arg("limit").unwrap_or(100).clamp(1, 1000) as usize;
        let v = Self::pick_volume(&self.disk_volumes().await, want)?;
        let scan = Arc::new(Scan::new(&v.mount, self.rules(v.mount.clone()).await?));
        let run = Running(scan.clone());
        let (now, account) = (self.now(), self.ctx.account.clone());
        let out = self
            .ctx
            .blocking(move |p| {
                scan.run(&*p.file_ops, &account);
                let mut f = scan.index.lock().find(&q, now, limit);
                measure(p, &mut f.hits);
                let i = scan.index.lock();
                let list: Vec<Value> = f.hits.iter().map(|h| items(h, scan.rules.removable(&h.path))).collect();
                json!({
                    "volume": v.mount, "count": f.count, "bytes": f.bytes, "hidden": f.hidden,
                    "unread": i.unread, "limited": scan.rules.limited, "truncated": i.truncated, "items": list,
                })
            })
            .await;
        drop(run);
        Ok(Done::ok().result(out))
    }

    /// `monitor.files.trash`: 경로로 받은 것을 휴지통으로 옮긴다. 확인은 디스패처가 받았다.
    pub async fn trash_named(&self, inv: &Invocation) -> CmdResult {
        let paths: Vec<String> = match inv.args.get("paths") {
            Some(ArgValue::List(l)) => l.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
            Some(v) => v.as_str().map(String::from).into_iter().collect(),
            None => return Err(missing("paths")),
        };
        if paths.is_empty() {
            return Err(missing("paths"));
        }
        let mut rules = Vec::new();
        for v in self.disk_volumes().await.into_iter().filter(|v| !v.mount.is_empty()) {
            rules.push(self.rules(v.mount).await?);
        }
        let targets = paths.into_iter().map(|path| Target { path, seen: None }).collect();
        let moved = self.ctx.blocking(move |p| trash(p, targets, &rules)).await;
        self.report(&moved, None)
    }

    fn report(&self, m: &Moved, bytes: Option<u64>) -> CmdResult {
        if let (true, Some((_, why))) = (m.done.is_empty(), m.failed.first()) {
            return Err(CommandError::Failed { reason: why.clone() });
        }
        let key = match (bytes, m.failed.is_empty()) {
            (Some(_), true) => "monitor.files.moved",
            (None, true) => "monitor.files.moved_plain",
            (_, false) => "monitor.files.moved_some",
        };
        let mut t =
            LocalizedText::new(key).arg("n", m.done.len().to_string()).arg("failed", m.failed.len().to_string());
        t = t.arg("size", size(bytes.unwrap_or(0)));
        if let Some((_, why)) = m.failed.first() {
            t = t.arg("reason", self.ctx.env.localizer.render(why));
        }
        let icon = "icon.monitor.files";
        let f = if m.failed.is_empty() { Feedback::success(icon, t) } else { Feedback::warning(icon, t) };
        let failed: Vec<Value> =
            m.failed.iter().map(|(p, w)| json!({ "path": p, "reason": self.ctx.env.localizer.render(w) })).collect();
        Ok(Done::ok().feedback(f).result(json!({ "moved": m.done.len(), "bytes": bytes, "failed": failed })))
    }

    // ───────────────────────────── 창 ─────────────────────────────

    pub async fn open_files(&self, volume: &str, query: Query) -> CmdResult {
        let volumes = self.disk_volumes().await;
        let v = Self::pick_volume(&volumes, volume)?;
        let scan = Arc::new(Scan::new(&v.mount, self.rules(v.mount.clone()).await?));
        let turn = {
            let mut s = self.s.lock();
            let old = s.files.take();
            let (turn, drawn, shown, trashed) =
                old.as_ref().map_or((1, 0, 0, false), |b| (b.turn + 1, b.drawn, b.shown, b.trashed));
            let volumes = volumes.iter().filter(|v| !v.mount.is_empty()).map(|v| (v.id.clone(), v.name.clone()));
            s.files = Some(Browse {
                turn,
                volumes: volumes.collect(),
                volume: v,
                scan: Running(scan.clone()),
                query,
                picked: BTreeSet::new(),
                confirm: None,
                trashed,
                drawn,
                shown,
            });
            turn
        };
        let (me, job) = (self.arc(), scan.clone());
        self.ctx.tasks.spawn(async move {
            let account = me.ctx.account.clone();
            me.ctx.blocking(move |p| job.run(&*p.file_ops, &account)).await;
            me.draw_files().await;
        });
        let me = self.arc();
        self.ctx.tasks.spawn(async move {
            loop {
                tokio::time::sleep(TICK).await;
                let on = me.s.lock().files.as_ref().is_some_and(|b| b.turn == turn);
                if !on || scan.finished() {
                    break;
                }
                me.draw_files().await;
            }
        });
        self.draw_files().await;
        Ok(Done::ok())
    }

    pub fn close_files(&self) {
        if self.s.lock().files.take().is_some() {
            self.show(SheetVm::hidden(SHEET));
        }
    }

    pub fn redraw_files(&self) {
        if self.s.lock().files.is_some() {
            let me = self.arc();
            self.ctx.tasks.spawn(async move { me.draw_files().await });
        }
    }

    /// 목록을 거르는 일은 큰 볼륨에서 수십 ms가 걸려 블로킹 풀에서 한다.
    pub async fn draw_files(&self) {
        let (scan, query, turn, drawn) = {
            let mut s = self.s.lock();
            let Some(b) = &mut s.files else { return };
            b.drawn += 1;
            (b.scan.0.clone(), b.query.clone(), b.turn, b.drawn)
        };
        let now = self.now();
        let (found, bytes_picked) = {
            let picked = self.s.lock().files.as_ref().map(|b| b.picked.clone()).unwrap_or_default();
            self.ctx
                .blocking(move |p| {
                    let i = scan.index.lock();
                    let picked = i.outermost(picked.into_iter());
                    let mut f = i.find(&query, now, MAX_ROWS);
                    // 파일을 묻는 동안 훑기를 막지 않는다.
                    drop(i);
                    measure(p, &mut f.hits);
                    (f, picked.iter().map(|h| h.bytes).sum::<u64>())
                })
                .await
        };
        let vm = {
            let mut s = self.s.lock();
            let Some(b) = s.files.as_mut().filter(|b| b.turn == turn && b.shown < drawn) else { return };
            b.shown = drawn;
            self.files_vm(b, &found, bytes_picked, now)
        };
        self.show(vm);
    }

    fn files_vm(&self, b: &Browse, f: &Found, bytes_picked: u64, now: i64) -> SheetVm {
        let loc = &self.ctx.env.localizer;
        let tr = |k: &str| loc.text(&format!("monitor.files.{k}"));
        let tra = |k: &str, args: &[(&str, &str)]| {
            let t = args.iter().fold(LocalizedText::new(format!("monitor.files.{k}")), |t, (k, v)| t.arg(*k, *v));
            loc.render(&t)
        };
        let mut vm = SheetVm {
            icon: "icon.monitor.files".into(),
            title: tra("title", &[("volume", &b.volume.name)]),
            value: loc.render(&LocalizedText::new("monitor.disk.free").arg("size", size(b.volume.free_bytes))),
            wide: true,
            ..SheetVm::new(SHEET, INTENT)
        };
        if let Some(list) = &b.confirm {
            let total = size(list.iter().map(|h| h.bytes).sum());
            vm.value = total.clone();
            vm.level = Level::Warning;
            vm.subtitle = tra("confirm", &[("n", &list.len().to_string()), ("size", &total)]);
            let rows = list.iter().take(MAX_ROWS).map(|h| self.file_row(h, now)).collect();
            vm.sections = vec![SheetSectionVm { title: String::new(), rows }];
            vm.note = tr(if list.iter().any(|h| h.dir) { "confirm_folder" } else { "confirm_note" });
            vm.buttons = vec![
                SheetButtonVm::new("confirm.cancel", loc.text("monitor.action.cancel")),
                SheetButtonVm::new("confirm.ok", tr("move")).destructive(),
            ];
            return vm;
        }
        let index = b.scan.0.index.lock();
        let (seen, unread, truncated) = (index.seen(), index.unread, index.truncated);
        drop(index);
        let found = tra("found", &[("n", &f.count.to_string()), ("size", &size(f.bytes))]);
        let found = if b.query.kind == KindFilter::Only(Kind::Folder) {
            tra("found_folders", &[("n", &f.count.to_string())])
        } else {
            found
        };
        let done = b.scan.0.finished();
        vm.subtitle = if done { found } else { format!("{} · {found}", tra("scanning", &[("n", &seen.to_string())])) };
        if f.count as usize > f.hits.len() {
            vm.subtitle = format!("{} · {}", vm.subtitle, tra("first", &[("n", &f.hits.len().to_string())]));
        }

        let mut tab = |group: &str, id: &str, label: String, selected: bool| {
            let (id, group) = (format!("{group}:{id}"), group.to_string());
            vm.tabs.push(SheetTabVm { id, group, label, selected, locked: false });
        };
        if b.volumes.len() > 1 {
            b.volumes.iter().for_each(|(id, name)| tab("volume", id, name.clone(), *id == b.volume.id));
        }
        for id in KindFilter::IDS {
            tab("kind", id, tr(&format!("kind.{id}")), b.query.kind.id() == *id);
        }
        for m in MIN_MB {
            let label = if m == 0 { tr("any_size") } else { tra("at_least", &[("size", &size(m * MB))]) };
            tab("min", &m.to_string(), label, b.query.min_bytes == m * MB);
        }
        for id in Age::IDS {
            tab("age", id, tr(&format!("age.{id}")), b.query.age.id() == *id);
        }
        for (id, s) in Sort::ALL {
            tab("sort", id, tr(&format!("sort.{id}")), b.query.sort == s);
        }
        vm.search = Some(SheetSearchVm { id: "search".into(), value: b.query.text.clone(), placeholder: tr("search") });

        let rules = &b.scan.0.rules;
        let rows: Vec<SheetRowVm> = f
            .hits
            .iter()
            .map(|h| {
                let mut r = self.file_row(h, now);
                r.id = format!("pick:{}:{}", b.turn, h.id);
                if rules.removable(&h.path) {
                    r.check = Some(b.picked.contains(&h.id));
                } else {
                    r.subtitle = format!("{} · {}", tr("protected"), r.subtitle);
                }
                r.actions = vec![SheetButtonVm::new(format!("reveal:{}:{}", b.turn, h.id), tr("reveal"))];
                r
            })
            .collect();
        let empty = rows.is_empty();
        vm.sections = vec![SheetSectionVm { title: String::new(), rows }];

        let mut notes = Vec::new();
        if empty && done {
            notes.push(tr("none"));
        }
        if f.hidden > 0 {
            notes.push(tra("hidden_left_out", &[("n", &f.hidden.to_string())]));
        }
        if rules.limited {
            notes.push(tr("limited"));
        } else if unread > 0 && done {
            notes.push(tra("unread", &[("n", &unread.to_string())]));
        }
        if truncated {
            notes.push(tr("truncated"));
        }
        if b.trashed {
            notes.push(tr("trash_note"));
        }
        vm.note = notes.join("\n");

        vm.buttons = if b.picked.is_empty() {
            vec![SheetButtonVm::new("all", tr("select_all"))]
        } else {
            let n = b.picked.len().to_string();
            vec![
                SheetButtonVm::new("trash", tra("trash", &[("n", &n), ("size", &size(bytes_picked))])).destructive(),
                SheetButtonVm::new("none", tr("select_none")),
            ]
        };
        vm.buttons.push(SheetButtonVm::new("hidden", tr(if b.query.hidden { "hide_hidden" } else { "show_hidden" })));
        if done {
            vm.buttons.push(SheetButtonVm::new("rescan", tr("rescan")));
        }
        if rules.limited {
            vm.buttons.push(SheetButtonVm::new("access", tr("access")));
        }
        if b.trashed {
            vm.buttons.push(SheetButtonVm::new("empty-trash", tr("empty_trash")).destructive());
        }
        vm
    }

    /// 이름, 있는 폴더, 수정한 때, 크기. 때는 지금에서 얼마나 지났는지로 적는다.
    fn file_row(&self, h: &Hit, now: i64) -> SheetRowVm {
        let days = (now - h.modified).max(0) / 86_400;
        let (key, n) = match days {
            0 => ("today", 0),
            1..=59 => ("days", days),
            60..=729 => ("months", days / 30),
            _ => ("years", days / 365),
        };
        let ago = LocalizedText::new(format!("monitor.files.ago.{key}")).arg("n", n.to_string());
        let ago = self.ctx.env.localizer.render(&ago);
        let dir = h.path.rfind(['/', '\\']).map_or("", |i| &h.path[..i.max(1)]);
        let mut r = SheetRowVm::new(format!("file:{}", h.id), &h.name, size(h.bytes));
        r.icon = if h.kind == Kind::Folder { "icon.folder".into() } else { String::new() };
        r.subtitle = format!("{} · {ago}", shorten(dir, 80));
        if let Some(b) = h.frees {
            let t = LocalizedText::new("monitor.files.frees").arg("size", size(b));
            r.subtitle = format!("{} · {}", r.subtitle, self.ctx.env.localizer.render(&t));
        }
        r
    }

    pub async fn files_intent(&self, id: &str, value: &str) -> CmdResult {
        let (verb, rest) = id.split_once(':').unwrap_or((id, ""));
        // 다른 볼륨으로 바꾸거나 다시 훑는 일은 새 목록을 만든다. 조건은 그대로 둔다.
        if matches!(verb, "volume" | "rescan") {
            let (now, q) = match &self.s.lock().files {
                Some(b) => (b.volume.id.clone(), b.query.clone()),
                None => return Err(CommandError::Ignored),
            };
            return self.open_files(if verb == "volume" { rest } else { &now }, q).await;
        }
        match verb {
            SHEET_CLOSED => {
                self.close_files();
                return Ok(Done::ok());
            }
            "access" => return self.call("settings.permissions.show", &[("permission", "full-disk-access")]).await,
            "empty-trash" => return self.call("launcher.system.empty-trash", &[]).await,
            "reveal" => {
                let path = {
                    let s = self.s.lock();
                    let b = s.files.as_ref().ok_or(CommandError::Ignored)?;
                    let path = b.row(rest).and_then(|id| b.scan.0.index.lock().hit(id)).map(|h| h.path);
                    path.ok_or(CommandError::Ignored)?
                };
                self.ctx.blocking(move |p| p.files.reveal(&path)).await?;
                return Ok(Done::ok());
            }
            "all" => {
                let (scan, q, now) = {
                    let s = self.s.lock();
                    let b = s.files.as_ref().ok_or(CommandError::Ignored)?;
                    (b.scan.0.clone(), b.query.clone(), self.now())
                };
                let job = scan.clone();
                let ids: Vec<u32> = self
                    .ctx
                    .blocking(move |_| {
                        let f = job.index.lock().find(&q, now, MAX_ROWS);
                        f.hits.iter().filter(|h| job.rules.removable(&h.path)).map(|h| h.id).collect()
                    })
                    .await;
                if let Some(b) = self.s.lock().files.as_mut().filter(|b| Arc::ptr_eq(&b.scan.0, &scan)) {
                    b.picked.extend(ids);
                }
            }
            "trash" => {
                let (scan, picked) = {
                    let s = self.s.lock();
                    let b = s.files.as_ref().ok_or(CommandError::Ignored)?;
                    (b.scan.0.clone(), b.picked.clone())
                };
                let job = scan.clone();
                let ask = move |p: &Platform| {
                    let mut list = job.index.lock().outermost(picked.into_iter());
                    let shown = list.len().min(MAX_ROWS);
                    measure(p, &mut list[..shown]);
                    list
                };
                let list = self.ctx.blocking(ask).await;
                if let Some(b) = self.s.lock().files.as_mut().filter(|b| Arc::ptr_eq(&b.scan.0, &scan)) {
                    b.confirm = (!list.is_empty()).then_some(list);
                }
            }
            "confirm.ok" => return self.trash_picked().await,
            _ => {
                let mut s = self.s.lock();
                let b = s.files.as_mut().ok_or(CommandError::Ignored)?;
                b.change(verb, rest, value)?;
            }
        }
        self.draw_files().await;
        Ok(Done::ok())
    }

    /// 다른 모듈의 일은 커맨드로 부른다. 확인도 그 커맨드가 받는다.
    async fn call(&self, command: &str, args: &[(&str, &str)]) -> CmdResult {
        let inv = args
            .iter()
            .fold(Invocation::new(command, Origin::Panel), |i, (k, v)| i.with_arg(k, ArgValue::Str(v.to_string())));
        let env = self.ctx.env.clone();
        self.ctx.env.runtime.spawn(async move {
            let _ = env.invoker.invoke(inv).await;
        });
        Ok(Done::ok())
    }

    async fn trash_picked(&self) -> CmdResult {
        let (scan, list) = {
            let mut s = self.s.lock();
            let b = s.files.as_mut().ok_or(CommandError::Ignored)?;
            (b.scan.0.clone(), b.confirm.take().ok_or(CommandError::Ignored)?)
        };
        let targets = list.into_iter().map(|h| Target { path: h.path.clone(), seen: Some(h) }).collect();
        let job = scan.clone();
        let moved = self
            .ctx
            .blocking(move |p| {
                let m = trash(p, targets, std::slice::from_ref(&job.rules));
                let ids: Vec<u32> = m.done.iter().filter_map(|t| t.seen.as_ref()).map(|h| h.id).collect();
                job.index.lock().remove(&ids);
                m
            })
            .await;
        let bytes = moved.done.iter().filter_map(|t| t.seen.as_ref()).map(|h| h.bytes).sum();
        if let Some(b) = self.s.lock().files.as_mut().filter(|b| Arc::ptr_eq(&b.scan.0, &scan)) {
            let index = scan.index.lock();
            b.picked.retain(|id| index.hit(*id).is_some());
            b.trashed |= !moved.done.is_empty();
        }
        self.draw_files().await;
        self.report(&moved, Some(bytes))
    }
}

impl Browse {
    /// `<훑기 번호>:<항목>`. 앞선 목록의 번호면 없다.
    fn row(&self, rest: &str) -> Option<u32> {
        let (turn, id) = rest.split_once(':')?;
        (turn.parse() == Ok(self.turn)).then(|| id.parse().ok()).flatten()
    }

    fn change(&mut self, verb: &str, rest: &str, value: &str) -> Result<(), CommandError> {
        let bad = || wrong("id");
        match verb {
            "search" => self.query.text = value.chars().take(200).collect(),
            "kind" => self.query.kind = KindFilter::parse(rest).ok_or_else(bad)?,
            "min" => {
                let m = rest.parse::<u64>().ok().filter(|m| MIN_MB.contains(m)).ok_or_else(bad)?;
                self.query.min_bytes = m * MB;
            }
            "age" => self.query.age = Age::parse(rest).ok_or_else(bad)?,
            "sort" => self.query.sort = Sort::parse(rest).ok_or_else(bad)?,
            "hidden" => self.query.hidden = !self.query.hidden,
            "pick" => {
                let id = self.row(rest).ok_or(CommandError::Ignored)?;
                let hit = self.scan.0.index.lock().hit(id).ok_or(CommandError::Ignored)?;
                if value != "true" {
                    self.picked.remove(&id);
                } else if self.scan.0.rules.removable(&hit.path) {
                    self.picked.insert(id);
                } else {
                    return Err(CommandError::failed("monitor.files.error.protected"));
                }
            }
            "none" => self.picked.clear(),
            "confirm.cancel" => self.confirm = None,
            _ => return Err(bad()),
        }
        Ok(())
    }
}

/// 긴 경로는 가운데를 줄인다. 앞은 어느 볼륨인지, 뒤는 어느 폴더인지 알려 준다.
fn shorten(s: &str, max: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    if c.len() <= max {
        return s.to_string();
    }
    let (head, tail) = (max / 3, max - max / 3 - 1);
    c[..head].iter().chain(&['…']).chain(&c[c.len() - tail..]).collect()
}
