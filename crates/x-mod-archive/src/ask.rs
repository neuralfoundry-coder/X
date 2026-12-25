//! 사용자에게 묻기 (specs/04 §8.1). 창의 내용과 값의 검사는 모두 여기서 정한다.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use serde::Deserialize;
use tokio::sync::mpsc;
use x_core::{CommandError, ModuleContext};
use x_i18n::LocalizedText;
use x_ipc::archive::{EncodingReport, OTHERS, Secret};
use x_viewmodel::archive::*;

use crate::config::Conflict;

/// 셸이 돌려준 것.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Reply {
    pub id: u64,
    /// 누른 버튼. 값만 바뀌었으면 비어 있다.
    #[serde(default)]
    pub button: String,
    #[serde(default)]
    pub values: BTreeMap<String, String>,
    /// 고르기 창의 결과. 비어 있으면 취소다.
    #[serde(default)]
    pub paths: Vec<String>,
}

/// 암호 창의 값에는 암호가 들어 있다 (FR-ARC-058).
impl Drop for Reply {
    fn drop(&mut self) {
        self.values.values_mut().for_each(zeroize::Zeroize::zeroize);
    }
}

impl Reply {
    pub fn on(&self, k: &str) -> bool {
        self.values.get(k).is_some_and(|v| v == "true")
    }
    pub fn get(&self, k: &str) -> &str {
        self.values.get(k).map_or("", String::as_str)
    }
}

#[derive(Default)]
struct Waiting {
    next: AtomicU64,
    open: Mutex<HashMap<u64, mpsc::UnboundedSender<Reply>>>,
}

/// 떠 있는 창들.
#[derive(Clone)]
pub struct Asks {
    ctx: ModuleContext,
    waiting: Arc<Waiting>,
}

/// 떠 있는 창 하나. 버리면 닫힌다.
pub struct Dialog {
    asks: Asks,
    vm: DialogVm,
    rx: mpsc::UnboundedReceiver<Reply>,
}

impl Drop for Dialog {
    fn drop(&mut self) {
        self.asks.waiting.open.lock().remove(&self.vm.id);
        self.vm.visible = false;
        // 암호가 남지 않게 값은 비워 보낸다.
        self.vm.fields.clear();
        self.asks.send(VIEW_DIALOG, &self.vm);
    }
}

impl Dialog {
    pub fn update(&mut self, f: impl FnOnce(&mut DialogVm)) {
        f(&mut self.vm);
        self.asks.send(VIEW_DIALOG, &self.vm);
    }

    /// 버튼을 누르거나 `live` 값이 바뀔 때까지 기다린다. 취소 버튼은 [`CommandError::Cancelled`]다.
    pub async fn next(&mut self) -> Result<Reply, CommandError> {
        let r = self.rx.recv().await.ok_or(CommandError::Cancelled)?;
        // 다시 그릴 때 입력한 값이 사라지지 않게 한다. 암호는 화면 쪽에만 둔다.
        for f in &mut self.vm.fields {
            if let Some(v) = r.values.get(&f.id)
                && f.kind != FieldKind::Secure
            {
                f.value = v.clone();
            }
        }
        if self.vm.buttons.iter().any(|b| b.cancel && b.id == r.button) {
            return Err(CommandError::Cancelled);
        }
        Ok(r)
    }

    /// 버튼이 눌릴 때까지.
    pub async fn pressed(&mut self) -> Result<Reply, CommandError> {
        loop {
            let r = self.next().await?;
            if !r.button.is_empty() {
                return Ok(r);
            }
        }
    }
}

pub fn field(id: &str, kind: FieldKind, label: String, value: impl Into<String>) -> FieldVm {
    FieldVm { id: id.into(), kind, label, value: value.into(), options: Vec::new(), live: false }
}

impl Asks {
    pub fn new(ctx: ModuleContext) -> Self {
        Self { ctx, waiting: Arc::default() }
    }

    pub fn text(&self, key: &str) -> String {
        self.ctx.env.localizer.text(key)
    }

    pub fn render(&self, t: LocalizedText) -> String {
        self.ctx.env.localizer.render(&t)
    }

    pub fn send(&self, kind: &str, vm: &impl serde::Serialize) {
        if let Ok(v) = serde_json::to_value(vm) {
            self.ctx.env.shell.view(kind, v);
        }
    }

    pub fn next_id(&self) -> u64 {
        self.waiting.next.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// 셸의 답을 기다리는 창에 넘긴다.
    pub fn reply(&self, r: Reply) {
        let tx = self.waiting.open.lock().get(&r.id).cloned();
        if let Some(tx) = tx {
            let _ = tx.send(r);
        }
    }

    fn wait(&self) -> (u64, mpsc::UnboundedReceiver<Reply>) {
        let id = self.next_id();
        let (tx, rx) = mpsc::unbounded_channel();
        self.waiting.open.lock().insert(id, tx);
        (id, rx)
    }

    /// `buttons`: (ID, 사전 키). 첫 번째는 취소, 마지막은 기본 버튼이다.
    pub fn open(&self, title: String, message: String, fields: Vec<FieldVm>, buttons: &[(&str, &str)]) -> Dialog {
        let (id, rx) = self.wait();
        let last = buttons.len().saturating_sub(1);
        let buttons = buttons
            .iter()
            .enumerate()
            .map(|(i, (b, key))| ButtonVm {
                id: b.to_string(),
                label: self.text(key),
                default: i == last && last > 0,
                cancel: i == 0,
            })
            .collect();
        let vm = DialogVm { id, visible: true, title, message, error: String::new(), fields, buttons };
        self.send(VIEW_DIALOG, &vm);
        Dialog { asks: self.clone(), vm, rx }
    }

    /// 폴더나 파일을 고르게 한다. 취소하면 `None`.
    pub async fn pick(&self, folder: bool, start: &str, recent: Vec<String>) -> Option<Vec<PathBuf>> {
        let (id, mut rx) = self.wait();
        let k = if folder { "folder" } else { "files" };
        self.send(
            VIEW_PICK,
            &PickVm {
                id,
                folder,
                title: self.text(&format!("archive.pick.{k}")),
                button: self.text(&format!("archive.pick.{k}_button")),
                start: start.into(),
                recent,
                recent_label: self.text("archive.pick.recent"),
            },
        );
        let r = rx.recv().await;
        self.waiting.open.lock().remove(&id);
        r.map(|mut r| std::mem::take(&mut r.paths).into_iter().map(PathBuf::from).collect::<Vec<_>>())
            .filter(|p| !p.is_empty())
    }

    /// 암호 (FR-ARC-055, 056). (암호, 키체인에 저장)
    pub async fn password(
        &self,
        name: &str,
        wrong: bool,
        tried: u32,
        offer_save: bool,
    ) -> Result<(Secret, bool), CommandError> {
        let mut fields = vec![field("password", FieldKind::Secure, self.text("archive.arg.password"), "")];
        if offer_save {
            fields.push(field("save", FieldKind::Toggle, self.text("archive.password.save"), "false"));
        }
        let mut message = self.render(LocalizedText::new("archive.password.message").arg("name", name));
        if tried > 0 {
            message.push('\n');
            message.push_str(&self.render(LocalizedText::new("archive.password.tried").arg("n", tried)));
        }
        let mut d = self.open(
            self.text("archive.password.title"),
            message,
            fields,
            &[("cancel", "archive.button.cancel"), ("ok", "archive.button.ok")],
        );
        if wrong {
            let e = self.text("archive.password.wrong");
            d.update(|vm| vm.error = e);
        }
        loop {
            let r = d.pressed().await?;
            if !r.get("password").is_empty() {
                return Ok((Secret::new(r.get("password")), r.on("save")));
            }
        }
    }

    /// 압축 폭탄 한도 (FR-ARC-074). 계속하면 참.
    pub async fn limit(&self, archive: u64, written: u64, entries: u64) -> bool {
        let ratio = written.checked_div(archive).unwrap_or(0);
        let message = LocalizedText::new("archive.limit.message")
            .arg("archive", size(archive))
            .arg("written", size(written))
            .arg("ratio", ratio)
            .arg("entries", entries);
        // 기본 버튼도 중단이어야 하므로 계속은 가운데 둔다.
        let mut d = self.open(
            self.text("archive.limit.title"),
            self.render(message),
            vec![],
            &[
                ("cancel", "archive.button.cancel"),
                ("continue", "archive.limit.continue"),
                ("stop", "archive.limit.stop"),
            ],
        );
        matches!(d.pressed().await, Ok(r) if r.button == "continue")
    }

    /// 겹치는 이름 하나 (FR-ARC-015). (정책, 남은 항목에 모두 적용)
    pub async fn conflict(&self, name: &str, more: usize) -> Result<(Conflict, bool), CommandError> {
        let fields = if more > 0 {
            vec![field("all", FieldKind::Toggle, self.text("archive.conflict.all"), "false")]
        } else {
            vec![]
        };
        let mut d = self.open(
            self.text("archive.conflict.title"),
            self.render(LocalizedText::new("archive.conflict.message").arg("name", name)),
            fields,
            &[
                ("cancel", "archive.button.cancel"),
                ("overwrite", "archive.conflict.overwrite"),
                ("skip", "archive.conflict.skip"),
                ("rename", "archive.conflict.rename"),
            ],
        );
        let r = d.pressed().await?;
        Ok((Conflict::from_id(&r.button).unwrap_or(Conflict::Rename), r.on("all")))
    }

    pub fn encoding_label(&self, id: &str) -> String {
        let k = format!("archive.encoding.{id}");
        let t = self.text(&k);
        if t == k { id.to_string() } else { t }
    }

    /// 인코딩 선택지. 후보를 점수 순으로, 그다음 나머지를 놓는다.
    pub fn encodings(&self, r: &EncodingReport) -> Vec<OptionVm> {
        let mut v: Vec<OptionVm> = r
            .candidates
            .iter()
            .map(|c| OptionVm {
                value: c.encoding.clone(),
                label: self.encoding_label(&c.encoding),
                detail: c.samples.clone(),
            })
            .collect();
        for o in x_ipc::archive::CANDIDATES.iter().chain(&OTHERS) {
            if !v.iter().any(|x| x.value == *o) {
                v.push(OptionVm { value: o.to_string(), label: self.encoding_label(o), detail: Vec::new() });
            }
        }
        v
    }

    /// 인코딩 미리보기 (FR-ARC-023, 024). 고르기는 부르는 쪽이 [`Dialog::next`]로 받는다.
    pub fn encoding(&self, r: &EncodingReport) -> Dialog {
        let all = self.encodings(r);
        let (main, other): (Vec<_>, Vec<_>) = all.into_iter().partition(|o| !o.detail.is_empty());
        let mut top = field("encoding", FieldKind::Radio, self.text("archive.arg.encoding"), &r.encoding);
        top.options = main;
        top.live = true;
        let mut rest = field("other", FieldKind::Choice, self.text("archive.encoding.other"), "");
        rest.options = other;
        rest.live = true;
        let remember = field("remember", FieldKind::Toggle, self.text("archive.encoding.remember"), "true");
        self.open(
            self.text("archive.encoding.title"),
            self.text("archive.encoding.message"),
            vec![top, rest, remember],
            &[("cancel", "archive.button.cancel"), ("ok", "archive.encoding.extract")],
        )
    }
}

/// `1.5 GB`. Finder처럼 10진 단위를 쓴다.
pub fn size(n: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if n < 1000 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1000.0;
    let mut u = 0;
    while v >= 999.95 && u + 1 < UNITS.len() {
        v /= 1000.0;
        u += 1;
    }
    let n = if v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") };
    format!("{} {}", n.strip_suffix(".0").unwrap_or(&n), UNITS[u])
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes() {
        for (n, want) in [(0, "0 B"), (999, "999 B"), (1000, "1 KB"), (1500, "1.5 KB"), (3_328_599_654, "3.3 GB")] {
            assert_eq!(super::size(n), want);
        }
        assert_eq!(super::size(999_999), "1 MB");
    }
}
