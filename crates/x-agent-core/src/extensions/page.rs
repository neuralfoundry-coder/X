//! 설정 창의 확장 화면과 동의 창 (FR-SET-050, docs/10 §4.2).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::json;
use tokio::sync::{oneshot, watch};
use x_core::store::StateStore;
use x_core::*;
use x_i18n::LocalizedText;
use x_viewmodel::*;

use super::host::Turn;
use super::{Ext, Extensions, Record, call_perm, callable, dev_mode, plain, reload, signal_perm};
use crate::Agent;
use crate::core_views::button;
use crate::rows::{bytes, info, literal, row, run, section, toggle};

/// 확장의 창. 뒤에 요청 번호가 붙는다. 단추가 어느 요청에 대한 답인지 창 ID로 안다.
pub const SHEETS: &str = "extension-";
const CONSENT_SHEET: &str = "extension-consent:";
const ASK_SHEET: &str = "extension-command:";
/// 답이 없으면 거절로 본다.
const ASK_TIMEOUT: Duration = Duration::from_secs(600);
/// 앞 창을 닫고 다음 요청을 띄우기까지. 앞 창을 두 번 누른 것이 다음 창의 답이 되지 않게 한다.
const ASK_GAP: Duration = Duration::from_millis(600);
/// 사용자가 거절한 뒤, 화면의 이벤트(검색어 입력 등)가 시킨 일로는 다시 묻지 않는 시간.
const REFUSED_FOR: Duration = Duration::from_secs(60);
/// 확인 창에 보일 인자 값의 길이와 목록 항목의 수.
const SHOWN_CHARS: usize = 160;
const SHOWN_ITEMS: usize = 3;
const KEY: &str = "ext:";

/// 확인을 기다리는 요청들. 온 순서대로 하나씩 보인다.
#[derive(Default)]
pub(super) struct Asks {
    st: Mutex<AskState>,
    /// 차례나 떠 있는 창이 바뀔 때마다 는다.
    changed: watch::Sender<u64>,
}

#[derive(Default)]
struct AskState {
    next: u64,
    queue: VecDeque<Asking>,
    refused: HashMap<String, Instant>,
    /// 동의 창 하나: 창 ID, 확장, 그 창에서 보여 준 내용의 해시.
    consent: Option<(String, String, String)>,
}

struct Asking {
    sheet: String,
    ext: String,
    shown: bool,
    tx: Option<oneshot::Sender<bool>>,
}

impl Asks {
    fn bump(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn answer(&self, sheet: &str, ok: bool) {
        let mut st = self.st.lock();
        // 아직 보이지 않은 요청에는 답할 수 없다.
        if let Some(q) = st.queue.iter_mut().find(|q| q.sheet == sheet && q.shown)
            && let Some(tx) = q.tx.take()
        {
            let _ = tx.send(ok);
        }
    }
}

impl Extensions {
    /// 다른 창이 이 창의 자리를 차지했다. 사용자가 보지 못한 요청은 거절이다.
    pub fn sheet_covered(&self, sheet: &str) {
        self.asks.answer(sheet, false);
    }

    pub fn sheet_closed(&self) {
        self.asks.bump();
    }
}

fn command_title(a: &Agent, id: &str) -> String {
    let reg = a.dispatcher.registry();
    reg.get(&CommandId::new(id)).map_or_else(|| id.into(), |e| a.localizer.render(&e.spec.title))
}

/// 요청한 권한 한 줄씩: (권한, 이름, 설명). 부를 수 없는 것은 따로 돌려준다.
fn perms(a: &Agent, e: &Ext) -> (Vec<(String, String, String)>, Vec<String>) {
    let mut out = Vec::new();
    let mut closed = e.m.unsupported.clone();
    for c in &e.m.calls {
        if !callable(a, c) {
            closed.push(c.clone());
            continue;
        }
        let title = a.localizer.render(&LocalizedText::new("ext.perm.command").arg("command", command_title(a, c)));
        let asks = if plain(a, c) { "ext.perm.ask_targets" } else { "ext.perm.ask_always" };
        let desc = match takes_text(a, c) || !plain(a, c) {
            true => format!("{c} · {}", a.localizer.text(asks)),
            false => c.clone(),
        };
        out.push((call_perm(c), title, desc));
    }
    for s in e.m.signals.iter() {
        if s.starts_with("ui.") {
            closed.push(s.clone());
            continue;
        }
        let title = a.localizer.render(&LocalizedText::new("ext.perm.signal").arg("signal", s));
        out.push((signal_perm(s), title, String::new()));
    }
    (out, closed)
}

/// 경로나 주소를 받을 수 있는 커맨드인가.
fn takes_text(a: &Agent, id: &str) -> bool {
    let text = |k: &ArgKind| matches!(k, ArgKind::String | ArgKind::Path);
    let reg = a.dispatcher.registry();
    reg.get(&CommandId::new(id)).is_some_and(|e| {
        e.spec.args.iter().any(|x| match &x.kind {
            ArgKind::List { item } => text(item),
            k => text(k),
        })
    })
}

pub fn page(a: &Arc<Agent>, mut sections: Vec<SettingSectionVm>) -> SettingsPageVm {
    let t = |k: &str| a.localizer.text(k);
    let mut tools = vec![
        run(
            "settings.extensions.reveal",
            json!({}),
            t("ext.page.folder"),
            t("ext.page.folder_desc"),
            t("ext.page.open"),
        ),
        run(
            "settings.extensions.reload",
            json!({}),
            t("ext.page.reload"),
            t("ext.page.reload_desc"),
            t("ext.page.reload"),
        ),
    ];
    let on = dev_mode(a);
    if !on {
        tools.insert(0, info(t("ext.page.unsigned"), t("ext.page.unsigned_desc")));
    }
    sections.push(section("", tools));
    let list = a.extensions.list.read().clone();
    if on && list.is_empty() {
        sections.push(section("", vec![info(t("ext.page.empty"), String::new())]));
    }
    for e in list.values().filter(|_| on) {
        let id = &e.m.id;
        let desc = match e.rec.enabled {
            true if e.grew() => t("ext.page.grew"),
            true if e.changed() => t("ext.page.changed"),
            _ => e.m.description.clone(),
        };
        let mut rows = vec![
            toggle(format!("{KEY}{id}:on"), t("ext.page.enabled"), desc, e.on()),
            info(t("ext.page.version"), format!("{} · {id}", e.m.version)),
        ];
        let (perms, closed) = perms(a, e);
        if e.on() {
            rows.extend(perms.into_iter().map(|(p, title, desc)| {
                let on = e.allows(&p);
                toggle(format!("{KEY}{id}:{p}"), title, desc, on)
            }));
        }
        if !closed.is_empty() {
            rows.push(info(t("ext.page.unsupported"), closed.join(", ")));
        }
        sections.push(section(e.m.name.clone(), rows));
    }
    let issues = a.extensions.issues.read();
    if on && !issues.is_empty() {
        let rows = issues.iter().map(|(dir, why)| info(dir.clone(), a.localizer.render(why))).collect();
        sections.push(section(t("ext.page.issues"), rows));
    }
    SettingsPageVm { id: "extensions".into(), title: t("module.extensions.title"), sections, ..Default::default() }
}

fn save(a: &Arc<Agent>, id: &str, rec: &Record) {
    a.db.set(x_command::EXT_MODULE, id, json!(rec));
    reload(a);
}

/// `ext:<확장>:on` 또는 `ext:<확장>:<권한>`.
pub fn set_value(a: &Arc<Agent>, key: &str, v: &str) -> bool {
    let Some((id, what)) = key.strip_prefix(KEY).and_then(|k| k.split_once(':')) else { return false };
    let e = a.extensions.list.read().get(id).cloned();
    let (Some(e), true) = (e, dev_mode(a)) else { return true };
    let on = literal(v).and_then(|v| v.as_bool()) == Some(true);
    let mut rec = e.rec.clone();
    if what == "on" {
        if on {
            ask_consent(a, &e);
        } else {
            rec.enabled = false;
            forget_all(a, id);
            save(a, id, &rec);
        }
    } else if e.wants().contains(what) {
        if on {
            rec.revoked.remove(what);
            if let Some(c) = what.strip_prefix("command:") {
                trust_plain(a, id, c);
            }
        } else {
            rec.revoked.insert(what.into());
            forget(a, id, |c| call_perm(c) == what);
        }
        save(a, id, &rec);
    }
    true
}

/// 이 확장이 받아 둔 커맨드 허용을 지운다.
fn forget(a: &Agent, ext: &str, which: impl Fn(&str) -> bool) {
    for (k, src, c) in a.db.trust_list() {
        if k == "ext" && src == ext && which(&c) {
            a.db.trust_remove(&k, &src, &c);
        }
    }
}

/// 커맨드 허용과 함께, 캡처 모듈이 이 ID에 준 허용도 거둔다.
fn forget_all(a: &Agent, ext: &str) {
    forget(a, ext, |_| true);
    x_mod_capture::forget_external(a.db.as_ref(), &Origin::Extension(ext.into()));
}

fn trust_plain(a: &Agent, ext: &str, command: &str) {
    if callable(a, command)
        && plain(a, command)
        && let Err(e) = a.db.trust_add("ext", ext, command)
    {
        tracing::warn!(error = %e, "허용 기록 실패");
    }
}

/// 요청하는 권한을 모두 보이고 묻는다.
fn ask_consent(a: &Arc<Agent>, e: &Ext) {
    let t = |k: &str| a.localizer.text(k);
    let (perms, closed) = perms(a, e);
    let mut rows: Vec<SettingRowVm> =
        perms.into_iter().map(|(_, title, desc)| row("", title, desc, ControlVm::default())).collect();
    rows.push(info(t("ext.perm.storage"), bytes(e.m.storage)));
    if e.m.search {
        rows.push(row("", t("ext.perm.search"), t("ext.perm.search_desc"), ControlVm::default()));
    }
    if !closed.is_empty() {
        rows.push(info(t("ext.page.unsupported"), closed.join(", ")));
    }
    let sheet = {
        let mut st = a.extensions.asks.st.lock();
        st.next += 1;
        let sheet = format!("{CONSENT_SHEET}{}", st.next);
        st.consent = Some((sheet.clone(), e.m.id.clone(), e.digest.clone()));
        sheet
    };
    let text = match e.rec.enabled {
        true if e.grew() => "ext.consent.grew",
        true if e.changed() => "ext.consent.changed",
        _ => "ext.consent.text",
    };
    a.views.show_sheet(
        a,
        SheetVm {
            id: sheet,
            visible: true,
            title: a.localizer.render(&LocalizedText::new("ext.consent.title").arg("name", &e.m.name)),
            text: t(text),
            sections: vec![section(e.m.id.clone(), rows)],
            buttons: vec![button(a, "cancel", ButtonStyle::Cancel), button(a, "enable", ButtonStyle::Primary)],
            ..Default::default()
        },
    );
}

pub fn sheet_button(a: &Arc<Agent>, sheet: &str, b: &str) {
    a.views.close_sheet(a, sheet);
    if sheet.starts_with(ASK_SHEET) {
        a.extensions.asks.answer(sheet, b == "allow");
    } else {
        consent_button(a, sheet, b);
    }
}

fn consent_button(a: &Arc<Agent>, sheet: &str, b: &str) {
    // 지난 창의 단추는 지금 창의 답이 아니다.
    let Some((_, id, digest)) = a.extensions.asks.st.lock().consent.take_if(|c| c.0 == sheet) else { return };
    let e = a.extensions.list.read().get(&id).cloned();
    let Some(e) = e.filter(|_| b == "enable") else { return a.settings.refresh(a) };
    if e.digest != digest {
        // 보여 준 것과 다른 것이 그 자리에 있다. 새 내용으로 다시 묻는다.
        return ask_consent(a, &e);
    }
    forget_all(a, &id);
    for c in &e.m.calls {
        trust_plain(a, &id, c);
    }
    let rec = Record {
        enabled: true,
        seen: e.wants(),
        storage: e.m.storage,
        revoked: Default::default(),
        digest,
        folder: e.folder.clone(),
    };
    save(a, &id, &rec);
}

/// 가리거나 뒤집는 문자는 코드로 드러내고, 긴 값은 앞과 뒤를 남긴다: 경로는 끝이 중요하다.
fn shown(s: &str) -> String {
    let all: Vec<char> = s.chars().collect();
    let part = |c: &[char]| {
        c.iter().map(|c| if x_ipc::ext::hidden(*c) { c.escape_unicode().to_string() } else { c.to_string() }).collect()
    };
    if all.len() <= SHOWN_CHARS {
        return part(&all);
    }
    let (head, tail): (String, String) = (part(&all[..SHOWN_CHARS / 2]), part(&all[all.len() - SHOWN_CHARS / 2..]));
    format!("{head} … (+{}) … {tail}", all.len() - SHOWN_CHARS)
}

/// 넘기려는 인자를 모두 보인다. 민감한 값은 가린다.
fn given(a: &Agent, inv: &Invocation) -> Vec<SettingRowVm> {
    let value = |v: &ArgValue| match v {
        ArgValue::Str(s) => shown(s),
        ArgValue::Bool(b) => a.localizer.text(if *b { "ext.ask.yes" } else { "ext.ask.no" }),
        v => shown(&v.to_json().to_string()),
    };
    let reg = a.dispatcher.registry();
    let specs = reg.get(&inv.command).map(|e| e.spec.args.as_slice()).unwrap_or_default();
    let line = |(k, v): (&String, &ArgValue)| {
        let spec = specs.iter().find(|s| s.name == *k);
        let label = spec.map_or_else(|| shown(k), |s| a.localizer.render(&s.label));
        let text = match v {
            _ if spec.is_none_or(|s| s.sensitive) => "••••••".into(),
            ArgValue::List(l) => {
                let mut t: Vec<String> = l.iter().take(SHOWN_ITEMS).map(value).collect();
                if l.len() > SHOWN_ITEMS {
                    let more = LocalizedText::new("command.confirm.more").arg("n", l.len() - SHOWN_ITEMS);
                    t.push(a.localizer.render(&more));
                }
                t.join("\n")
            }
            v => value(v),
        };
        info(label, text)
    };
    inv.args.iter().map(line).collect()
}

/// 줄에서 빠지고, 떠 있던 창을 닫는다.
struct Leave<'a>(&'a Arc<Agent>, String);

impl Drop for Leave<'_> {
    fn drop(&mut self) {
        self.0.extensions.asks.st.lock().queue.retain(|q| q.sheet != self.1);
        self.0.views.close_sheet(self.0, &self.1);
        self.0.extensions.asks.bump();
    }
}

/// 확인이 필요한 호출을 이번 한 번만 허락받는다. 기다리는 동안 확장의 시한은 멈춘다.
pub(super) async fn ask_command(a: &Arc<Agent>, e: &Ext, inv: &Invocation, turn: &Turn) -> bool {
    let asks = &a.extensions.asks;
    let ext = &e.m.id;
    let sheet = {
        let mut st = asks.st.lock();
        // 한 번 거절한 일에서는 다시 묻지 않는다. 확장이 스스로 부른 일로는 한동안 묻지 않는다.
        let tired = !turn.explicit && st.refused.get(ext).is_some_and(|at| at.elapsed() < REFUSED_FOR);
        if tired || turn.refused.load(Ordering::SeqCst) || st.queue.iter().any(|q| q.ext == *ext) {
            return false;
        }
        st.next += 1;
        format!("{ASK_SHEET}{}", st.next)
    };
    let command = command_title(a, inv.command.as_str());
    let text = LocalizedText::new("ext.ask.text").arg("name", &e.m.name).arg("command", &command);
    let vm = SheetVm {
        id: sheet.clone(),
        visible: true,
        title: a.localizer.render(&LocalizedText::new("ext.ask.title").arg("name", &e.m.name)),
        text: a.localizer.render(&text),
        sections: vec![section(format!("{} · {ext}", inv.command), given(a, inv))],
        // Return으로 눌리지 않는다. 확장이 띄운 창이 사용자가 치던 Enter를 답으로 받지 않게 한다.
        buttons: vec![button(a, "cancel", ButtonStyle::Cancel), button(a, "allow", ButtonStyle::Normal)],
        ..Default::default()
    };
    let _paused = turn.wait_for_user();
    let (tx, rx) = oneshot::channel();
    let _leave = Leave(a, sheet.clone());
    asks.st.lock().queue.push_back(Asking { sheet: sheet.clone(), ext: ext.clone(), shown: false, tx: Some(tx) });
    let ask = async {
        let mut changed = asks.changed.subscribe();
        while !show(a, &sheet, &vm) {
            let _ = changed.changed().await;
            tokio::time::sleep(ASK_GAP).await;
            changed.mark_unchanged();
        }
        rx.await.unwrap_or(false)
    };
    let ok = tokio::time::timeout(ASK_TIMEOUT, ask).await.unwrap_or(false);
    if !ok {
        turn.refused.store(true, Ordering::SeqCst);
        asks.st.lock().refused.insert(ext.clone(), Instant::now());
    }
    ok
}

/// 차례가 됐고 다른 창이 없으면 띄운다. 떠 있는 창을 밀어내지 않는다.
fn show(a: &Agent, sheet: &str, vm: &SheetVm) -> bool {
    {
        let mut st = a.extensions.asks.st.lock();
        let Some(q) = st.queue.front_mut().filter(|q| q.sheet == sheet) else { return false };
        if a.views.sheet_open() {
            return false;
        }
        q.shown = true;
    }
    a.views.show_sheet(a, vm.clone());
    true
}
