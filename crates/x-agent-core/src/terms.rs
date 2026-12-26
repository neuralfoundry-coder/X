//! 이용약관 동의 (specs/11 §4.12). 동의하기 전에는 어떤 기능도 시작하지 않는다.
//!
//! 부팅은 동의할 때까지 기다리고, 그동안 들어온 커맨드와 화면 의도는 모두 약관 창으로 돌린다.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use x_core::store::StateStore;
use x_i18n::{Lang, LocalizedText};
use x_viewmodel::ShellRequest;
use x_viewmodel::core_views::{ButtonStyle, SheetButtonVm, SheetVm};

use crate::Agent;
use crate::rows::{section, toggle};

/// 약관의 판. 중요한 내용이 바뀌면 올린다. 그러면 모두에게 다시 묻는다.
pub const VERSION: u32 = 1;
pub const SHEET: &str = "terms";
const KEY: &str = "terms";
const KO: &str = include_str!("../../../TERMS.ko.md");
const EN: &str = include_str!("../../../TERMS.md");

/// 동의한 기록. 이 기기에만 남는다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accepted {
    pub version: u32,
    pub at: i64,
}

#[derive(Debug, Default)]
pub struct Terms {
    /// 동의를 기다리는 중.
    pending: AtomicBool,
    checked: Mutex<bool>,
    accepted: tokio::sync::Notify,
}

pub fn accepted(a: &Agent) -> Option<Accepted> {
    let v = StateStore::get(a.db.as_ref(), "settings", KEY)?;
    serde_json::from_value::<Accepted>(v).ok().filter(|t| t.version >= VERSION)
}

/// 약관 본문. 우리말과 영어만 원문이 있고, 다른 언어는 영어를 보인다. 제목과 표시 기호는 화면에 맞게 다듬는다.
fn body(lang: Lang) -> String {
    let src = if lang == Lang::Ko { KO } else { EN };
    let lines = src.lines().filter(|l| !l.starts_with("# "));
    let plain = lines.map(|l| {
        let l = l.trim_start_matches('#').trim_start().replace("**", "");
        l.strip_prefix("- ").map_or(l.clone(), |t| format!("• {t}"))
    });
    // 다른 언어의 문서로 가는 링크는 앱 안에서 뜻이 없다.
    plain.map(|l| l.split(" · [").next().unwrap_or_default().to_string()).collect::<Vec<_>>().join("\n").trim().into()
}

impl Terms {
    pub fn pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    /// 동의가 필요하면 막고 `true`를 돌려준다.
    pub(crate) fn require(&self, a: &Arc<Agent>) -> bool {
        if accepted(a).is_some() {
            return false;
        }
        self.pending.store(true, Ordering::SeqCst);
        let me = Arc::downgrade(a);
        let again = move || {
            if let Some(a) = me.upgrade() {
                insist(&a);
            }
        };
        a.dispatcher.set_locked(Some((LocalizedText::new("terms.required"), Arc::new(again))));
        true
    }

    pub(crate) async fn wait(&self) {
        while self.pending() {
            self.accepted.notified().await;
        }
    }
}

/// 약관 창을 띄운다. 이미 동의했으면 읽기만 한다.
pub fn show(a: &Agent) {
    let t = |k: &str| a.localizer.text(&format!("terms.{k}"));
    let done = accepted(a);
    let ok = *a.terms.checked.lock();
    let button = |id: &str, style, enabled| SheetButtonVm { id: id.into(), label: t(id), style, enabled };
    let (text, sections, buttons) = match done {
        Some(d) => {
            let on = chrono::DateTime::from_timestamp(d.at, 0)
                .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string());
            let text = LocalizedText::new("terms.accepted_on").arg("date", on.unwrap_or_default());
            (a.localizer.render(&text), vec![], vec![button("close", ButtonStyle::Cancel, true)])
        }
        None => (
            t("intro"),
            vec![section("", vec![toggle("agree", t("agree"), t("agree_desc"), ok)])],
            vec![button("decline", ButtonStyle::Cancel, true), button("accept", ButtonStyle::Primary, ok)],
        ),
    };
    a.views.show_sheet(
        a,
        SheetVm {
            id: SHEET.into(),
            visible: true,
            title: t("title"),
            text,
            code: Some(body(a.localizer.lang())),
            prose: true,
            sections,
            buttons,
            ..Default::default()
        },
    );
}

/// 동의 전에 다른 일을 하려 했다. 가려져 있을 수 있는 약관 창을 다시 앞에 띄운다.
pub fn insist(a: &Agent) {
    a.views.close_sheet(a, SHEET);
    show(a);
}

pub fn set_value(a: &Agent, key: &str, value: &str) {
    if key == "agree" {
        *a.terms.checked.lock() = value.trim() == "true";
        show(a);
    }
}

pub fn press(a: &Arc<Agent>, button: &str) {
    if !a.terms.pending() {
        return a.views.close_sheet(a, SHEET);
    }
    match button {
        "accept" if *a.terms.checked.lock() => {
            let now = Accepted { version: VERSION, at: x_core::unix_now() };
            StateStore::set(a.db.as_ref(), "settings", KEY, json!(now));
            a.views.close_sheet(a, SHEET);
            a.dispatcher.set_locked(None);
            a.terms.pending.store(false, Ordering::SeqCst);
            a.terms.accepted.notify_waiters();
            a.terms.accepted.notify_one();
        }
        "accept" => show(a),
        // 동의하지 않거나 창을 닫으면 끝낸다. 다음에 켜면 다시 묻는다.
        _ => {
            a.views.close_sheet(a, SHEET);
            a.shell.request(ShellRequest::Quit);
        }
    }
}
