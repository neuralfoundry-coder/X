//! 팔레트 밖의 일: 스니펫 확장과 붙여넣기, 선택 가져오기, 퀵링크 열기, 검색 제공자, 환율, 파일 감시.
//!
//! 클립보드를 잠깐 바꾸는 일(붙여넣기, 복사 합성)은 `inject` 잠금으로 한 번에 하나만 한다.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use notify::{RecursiveMode, Watcher};
use serde_json::json;
use x_core::{ArgValue, ArgValues, CommandError, Done, Feedback, Invocation};
use x_i18n::LocalizedText;
use x_pal::input::{HookMsg, Key};
use x_pal::{ClipContent, ClipSnapshot, Platform};
use x_viewmodel::{HudKind, ShellRequest};

use crate::expand::{Candidate, Expander, KeyEvent, Undo};
use crate::index::{Hit, RowData, Section, Source, Target, sort_hits};
use crate::instance::{MODULE, PASTE_DELAY, Shared, expand_home, text_clip};
use crate::palette::{ArgsState, Ask, Mode, PaletteState, PendingLink, SubKind};
use crate::quicklinks::{LinkFile, LinkKind, Quicklink, Values};
use crate::rates::{RateCache, RateError};
use crate::selection::Subject;
use crate::snippets::{RenderCtx, Rendered, Snippet, SnippetFile, Trigger, ends_in_hangul, render, uses_clipboard};

/// 붙여넣은 앱이 클립보드를 읽을 시간. 지나면 원래 내용을 되돌린다.
const RESTORE_DELAY: Duration = Duration::from_millis(250);
/// 복사 단축키를 합성한 뒤 클립보드가 바뀌기를 기다리는 시간.
const COPY_WAIT: Duration = Duration::from_millis(400);
/// 제공자 응답 시한 (§11).
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(2);
/// 확장이 이보다 늦으면 목록 아래쪽에 붙인다 (FR-LAU-048).
const EXT_DEADLINE: Duration = Duration::from_millis(300);
/// 이만큼 연달아 응답하지 않으면 경고를 보인다.
const PROVIDER_STRIKES: u32 = 3;
const PROVIDER_LIMIT: usize = 100;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InjectError {
    /// 비밀번호 입력란.
    Secure,
    /// 그사이 다른 키를 쳤다. 지울 글자 수를 믿을 수 없다.
    Moved,
    Os,
}

/// 활성 앱에 글을 넣는 한 묶음.
#[derive(Debug, Default)]
pub(crate) struct Inject {
    pub text: String,
    pub delete: usize,
    pub cursor_back: usize,
    /// 이 값이 `key_seq`와 다르면 그만둔다.
    pub seq: Option<u64>,
}

impl Shared {
    // ───────────────────────────── 스니펫·퀵링크 파일 ─────────────────────────────

    /// 두 파일을 다시 읽어 색인과 확장부에 반영한다. 블로킹이다.
    pub(crate) fn load_files(self: &Arc<Self>) {
        let dir = self.ctx.env.commands.config_dir();
        let snippets = SnippetFile::load(dir.as_deref());
        let links = LinkFile::load(dir.as_deref());
        for (file, n) in [("snippets.toml", snippets.errors.len()), ("quicklinks.toml", links.errors.len())] {
            if n > 0 {
                tracing::warn!(target: "launcher", "{file}: 읽지 못한 항목 {n}개");
            }
        }
        *self.snippets.write() = snippets;
        *self.links.write() = links;
        self.apply_files();
    }

    pub(crate) fn apply_files(self: &Arc<Self>) {
        // 잠금을 겹쳐 쥐지 않게 사본으로 넘긴다.
        let snippets = self.snippets.read().items.clone();
        let links = self.links.read().items.clone();
        *self.expander.lock() = Expander::new(&snippets);
        {
            let mut e = self.engine.write();
            e.set_snippets(&snippets);
            e.set_links(&links);
        }
        self.update_listener();
    }

    /// 편집기나 동기화로 바뀐 파일을 바로 반영한다 (FR-LAU-099).
    pub(crate) fn watch_files(self: &Arc<Self>) {
        let Some(dir) = self.ctx.env.commands.config_dir() else { return };
        if let Err(e) = self.try_watch(&dir) {
            tracing::warn!(target: "launcher", "설정 디렉터리를 감시하지 못했다: {e}");
        }
    }

    fn try_watch(self: &Arc<Self>, dir: &Path) -> notify::Result<()> {
        std::fs::create_dir_all(dir)?;
        let (tx, rx) = mpsc::channel::<()>();
        let mut w = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
            let ours =
                |p: &std::path::PathBuf| p.file_name().is_some_and(|n| n == "snippets.toml" || n == "quicklinks.toml");
            if ev.is_ok_and(|e| !e.kind.is_access() && e.paths.iter().any(ours)) {
                let _ = tx.send(());
            }
        })?;
        w.watch(dir, RecursiveMode::NonRecursive)?;
        let weak = Arc::downgrade(self);
        std::thread::Builder::new().name("x-launcher-files".into()).spawn(move || {
            while rx.recv().is_ok() {
                // 편집기는 여러 번에 나눠 쓴다. 조용해질 때까지 모은다.
                loop {
                    match rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(()) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                let Some(s) = weak.upgrade() else { return };
                s.load_files();
                s.after_async_result();
            }
        })?;
        *self.file_watch.lock() = Some(w);
        Ok(())
    }

    // ───────────────────────────── 자동 확장 ─────────────────────────────

    pub(crate) fn snippets_paused(&self) -> bool {
        self.snip_paused_until.lock().is_some_and(|t| self.now() < t)
    }

    /// 켜져 있고 키워드가 있을 때만 키 사본을 받는다. 그 밖에는 구독 자체를 해제한다 (§12).
    pub(crate) fn update_listener(self: &Arc<Self>) {
        let cfg = self.cfg();
        let want =
            cfg.enabled && cfg.snippets.auto_expand && !self.snippets_paused() && !self.expander.lock().is_empty();
        self.expander.lock().reset();
        let input = &self.ctx.env.input;
        if !want {
            if self.listening.swap(false, Ordering::SeqCst) {
                let _ = input.set_key_listener(None, Vec::new());
            }
            self.listen_blocked.store(false, Ordering::SeqCst);
            return;
        }
        let mut excluded: Vec<String> = cfg.snippets.exclude_apps.clone();
        excluded.extend(crate::config::DEFAULT_EXCLUDED_APPS.iter().map(|s| s.to_string()));
        excluded.push(x_i18n::BUNDLE_ID.to_string());
        let weak = Arc::downgrade(self);
        let r = input.set_key_listener(
            Some(Arc::new(move |m| {
                if let Some(s) = weak.upgrade() {
                    s.on_hook(m);
                }
            })),
            excluded,
        );
        self.listening.store(true, Ordering::SeqCst);
        self.listen_blocked.store(r.is_err(), Ordering::SeqCst);
        if r.is_err() {
            tracing::warn!(target: "launcher", "스니펫 자동 확장: 입력을 받을 수 없다");
        }
    }

    /// 허브의 소비 스레드에서 불린다 (훅 콜백 밖). 입력 내용은 확장부의 짧은 버퍼에만 남는다.
    pub(crate) fn on_hook(self: &Arc<Self>, msg: HookMsg) {
        let seq = self.key_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let ev = match msg {
            HookMsg::KeyReset => {
                self.expander.lock().reset();
                return;
            }
            HookMsg::Key { key, mods, repeat, context } => {
                let mut e = self.expander.lock();
                if self.visible.load(Ordering::SeqCst) {
                    e.reset();
                    return;
                }
                e.on_key(key, mods, repeat, context)
            }
            _ => return,
        };
        let s = self.clone();
        match ev {
            Some(KeyEvent::Expand(c)) => self.ctx.tasks.spawn(async move { s.expand(c, seq).await }),
            Some(KeyEvent::Undo(u)) => self.ctx.tasks.spawn(async move { s.undo_expansion(u, seq).await }),
            None => {}
        }
    }

    async fn expand(self: Arc<Self>, c: Candidate, seq: u64) {
        let Some(body) = self.snippets.read().items.get(c.index).map(|s| s.body.clone()) else { return };
        // 상태를 알 수 없으면 구분 문자 방식만 쓴다 (§8.6). 비밀번호 입력란에서는 아무것도 하지 않는다.
        let state = self.ctx.blocking(|p| p.text.input_state()).await.unwrap_or_default();
        if state.secure {
            self.expander.lock().reset();
            return;
        }
        let across = self.cfg.read().snippets.match_across_layouts;
        let Some(plan) = c.resolve(state.layout, across) else { return };
        let Some(r) = self.render_snippet(&body).await else { return };
        let mut text = r.text;
        let mut cursor_back = r.cursor_back;
        if let Some(d) = plan.delim {
            text.push(d);
            cursor_back += usize::from(cursor_back > 0);
        }
        let inserted = crate::snippets::graphemes(&text);
        let job = Inject { text, delete: plan.delete, cursor_back, seq: Some(seq) };
        match self.inject(job).await {
            Ok(()) => {
                // 커서가 본문 맨 앞이면 Backspace가 앞 글을 지운다. 취소로 다루지 않는다.
                if cursor_back < inserted && self.key_seq.load(Ordering::SeqCst) == seq {
                    self.expander.lock().arm_undo(Undo { typed: plan.typed, inserted, cursor_back });
                }
            }
            Err(e) => tracing::debug!(target: "launcher", "스니펫을 확장하지 않았다: {e:?}"),
        }
    }

    /// 방금 넣은 본문을 지우고 원래 키워드를 되돌린다 (FR-LAU-097). Backspace 한 번은 이미 앱에 전달됐다.
    async fn undo_expansion(self: Arc<Self>, u: Undo, seq: u64) {
        let _guard = self.inject.clone().lock_owned().await;
        let s = self.clone();
        let r = self
            .ctx
            .blocking(move |p| {
                if s.key_seq.load(Ordering::SeqCst) != seq {
                    return Ok(());
                }
                if u.cursor_back > 0 {
                    p.text.tap(Key::Right, u.cursor_back)?;
                }
                if u.inserted > 1 {
                    p.text.tap(Key::Backspace, u.inserted - 1)?;
                }
                p.text.type_text(&u.typed)
            })
            .await;
        if r.is_err() {
            tracing::debug!(target: "launcher", "스니펫 치환을 취소하지 못했다");
        }
    }

    async fn render_snippet(&self, body: &str) -> Option<Rendered> {
        let clipboard = if uses_clipboard(body) {
            self.ctx.blocking(|p| p.clipboard.read()).await.ok().and_then(|c| c.text).unwrap_or_default()
        } else {
            String::new()
        };
        let ctx = RenderCtx {
            now: chrono::Local::now().naive_local(),
            clipboard,
            weekdays: std::array::from_fn(|i| self.text(&format!("launcher.calc.weekday.{i}"))),
        };
        render(body, &ctx).ok()
    }

    /// 글을 활성 앱에 넣는다: 원래 클립보드를 떠 두고, 지우고, 붙여넣고, 되돌린다 (§8.6).
    /// 붙여넣은 직후 돌아온다. 클립보드 복원은 뒤에서 이어진다.
    pub(crate) async fn inject(self: &Arc<Self>, job: Inject) -> Result<(), InjectError> {
        let guard = self.inject.clone().lock_owned().await;
        // 사용자가 방금 복사한 것이 있으면 바꾸기 전에 기록한다.
        self.poll_clipboard().await;
        self.clip_busy.store(true, Ordering::SeqCst);
        let s = self.clone();
        let done = self
            .ctx
            .blocking(move |p| {
                if p.text.input_state().is_ok_and(|i| i.secure) {
                    return Err(InjectError::Secure);
                }
                let moved = || job.seq.is_some_and(|q| s.key_seq.load(Ordering::SeqCst) != q);
                let os = |_| InjectError::Os;
                let snap = p.clipboard.take_snapshot().ok();
                if moved() {
                    return Err(InjectError::Moved);
                }
                let content = ClipContent { transient: true, ..text_clip(&job.text) };
                // 되돌릴 수 없는 클립보드는 바꾸지 않고 글자를 직접 넣는다.
                let staged = match &snap {
                    Some(_) => p.clipboard.write(&content).and_then(|()| p.clipboard.change_count()).ok(),
                    None => None,
                };
                if moved() {
                    if let Some(sn) = &snap {
                        let _ = p.clipboard.restore(sn);
                    }
                    return Err(InjectError::Moved);
                }
                if job.delete > 0
                    && let Err(e) = p.text.tap(Key::Backspace, job.delete)
                {
                    if let Some(sn) = &snap {
                        let _ = p.clipboard.restore(sn);
                    }
                    return Err(os(e));
                }
                // 키워드를 이미 지웠으므로 붙여넣기가 안 되면 직접 넣는다.
                if staged.is_none() || p.text.paste().is_err() {
                    p.text.type_text(&job.text).map_err(os)?;
                }
                if job.cursor_back > 0 {
                    let _ = p.text.tap(Key::Left, job.cursor_back);
                }
                Ok(snap.zip(staged))
            })
            .await;
        match done {
            Ok(Some((snap, count))) => {
                let s = self.clone();
                self.ctx.tasks.spawn(async move {
                    tokio::time::sleep(RESTORE_DELAY).await;
                    s.restore_clipboard(snap, count).await;
                    drop(guard);
                });
                Ok(())
            }
            other => {
                self.settle_clipboard().await;
                other.map(|_| ())
            }
        }
    }

    /// 그사이 다른 내용이 복사되지 않았을 때만 되돌린다.
    async fn restore_clipboard(self: &Arc<Self>, snap: ClipSnapshot, count: u64) {
        let ours = self
            .ctx
            .blocking(move |p| {
                let same = p.clipboard.change_count().is_ok_and(|c| c == count);
                if same {
                    let _ = p.clipboard.restore(&snap);
                }
                same
            })
            .await;
        if ours {
            self.settle_clipboard().await;
        } else {
            // 새로 복사한 것은 감시부가 평소처럼 기록한다.
            self.clip_busy.store(false, Ordering::SeqCst);
        }
    }

    /// 지금 클립보드 상태를 X가 만든 것으로 표시하고 감시를 다시 연다 (FR-LAU-066, 074).
    async fn settle_clipboard(&self) {
        if let Ok(c) = self.ctx.blocking(|p| p.clipboard.change_count()).await {
            self.mark_own(c);
        }
        self.clip_busy.store(false, Ordering::SeqCst);
    }

    /// 팔레트에서 고른 스니펫 (FR-LAU-090).
    pub(crate) fn use_snippet(self: &Arc<Self>, name: &str, paste: bool, back: Option<String>) {
        let Some(sn) = self.snippets.read().items.iter().find(|s| s.name == name).cloned() else { return };
        let s = self.clone();
        self.ctx.tasks.spawn(async move {
            let Some(r) = s.render_snippet(&sn.body).await else { return };
            if !paste {
                s.write_clipboard(text_clip(&r.text), false, None);
                return;
            }
            // 팔레트가 숨고 이전 앱이 앞으로 올 때까지.
            let returned = s.focus_returned(back).await;
            tokio::time::sleep(PASTE_DELAY).await;
            let text = r.text.clone();
            if !returned
                || s.inject(Inject { text: r.text, cursor_back: r.cursor_back, ..Default::default() }).await.is_err()
            {
                s.write_clipboard_quiet(text_clip(&text)).await;
                s.hud(HudKind::Warning, &LocalizedText::new("launcher.clipboard.paste_manually"));
            }
        });
    }

    pub(crate) fn toggle_snippets_pause(self: &Arc<Self>, duration: Option<i64>) -> Done {
        let resumed = {
            let mut p = self.snip_paused_until.lock();
            if p.is_some_and(|t| self.now() < t) {
                *p = None;
                true
            } else {
                *p = Some(duration.filter(|d| *d > 0).map_or(i64::MAX, |d| self.now() + d));
                false
            }
        };
        if let (false, Some(d)) = (resumed, duration.filter(|d| *d > 0)) {
            let weak = Arc::downgrade(self);
            self.ctx.env.scheduler.after(
                Duration::from_secs(d as u64),
                Some(self.ctx.account.clone()),
                Arc::new(move || {
                    if let Some(s) = weak.upgrade()
                        && !s.snippets_paused()
                    {
                        *s.snip_paused_until.lock() = None;
                        s.ctx.env.bus.set("launcher.snippets.paused", json!(false));
                        s.update_listener();
                    }
                }),
            );
        }
        self.ctx.env.bus.set("launcher.snippets.paused", json!(!resumed));
        self.update_listener();
        let key = if resumed { "launcher.snippets.resumed" } else { "launcher.snippets.paused_hud" };
        Done::ok().feedback(Feedback::info("icon.launcher.pause", LocalizedText::new(key)))
    }

    // ───────────────────────────── 만들기 ─────────────────────────────

    /// 이름과 본문이 있으면 저장하고, 없으면 팔레트에서 묻는다.
    pub(crate) async fn create_snippet(self: &Arc<Self>, inv: &Invocation) -> x_core::CmdResult {
        let (Some(name), Some(body)) = (inv.str_arg("name"), inv.str_arg("text")) else {
            self.ask_args(
                "launcher.snippets.create",
                inv.args.clone(),
                vec![
                    Ask { name: "name", skippable: false },
                    Ask { name: "text", skippable: false },
                    Ask { name: "keyword", skippable: true },
                ],
            );
            return Ok(Done::ok());
        };
        let keyword = inv.str_arg("keyword").map(str::trim).filter(|k| !k.is_empty()).map(String::from);
        let expand = match inv.str_arg("expand") {
            Some("delimiter") => Trigger::Delimiter,
            Some(_) => Trigger::Immediate,
            // 한글로 끝나는 키워드는 구분 문자 방식만 된다 (FR-LAU-094).
            None if keyword.as_deref().is_some_and(ends_in_hangul) => Trigger::Delimiter,
            None => Trigger::Immediate,
        };
        let sn = Snippet { name: name.trim().into(), body: body.into(), keyword, tags: Vec::new(), expand };
        let s = self.clone();
        let saved = tokio::task::spawn_blocking(move || {
            let r = s.snippets.write().add(sn);
            if r.is_ok() {
                s.apply_files();
            }
            r
        })
        .await
        .map_err(|_| CommandError::failed("launcher.snippets.error.file"))?;
        match saved {
            Ok(warn) => Ok(Done::ok().feedback(match warn.first() {
                Some(w) => Feedback::warning("icon.launcher.snippet", w.message()),
                None => Feedback::success("icon.launcher.snippet", LocalizedText::new("launcher.snippets.saved")),
            })),
            Err(e) => Err(CommandError::Failed { reason: e.message() }),
        }
    }

    pub(crate) async fn create_link(self: &Arc<Self>, inv: &Invocation) -> x_core::CmdResult {
        let (Some(name), Some(url)) = (inv.str_arg("name"), inv.str_arg("url")) else {
            self.ask_args(
                "launcher.quicklink.create",
                inv.args.clone(),
                vec![
                    Ask { name: "url", skippable: false },
                    Ask { name: "name", skippable: false },
                    Ask { name: "keyword", skippable: true },
                ],
            );
            return Ok(Done::ok());
        };
        let link = Quicklink {
            name: name.trim().into(),
            url: url.trim().into(),
            keyword: inv.str_arg("keyword").map(str::trim).filter(|k| !k.is_empty()).map(String::from),
            ..Default::default()
        };
        // 여기서 직접 만든 링크는 확인을 거친 것으로 본다. 사람이 아닌 출처로 만든 것은 아니다.
        let trusted = inv.origin.is_user_surface();
        let s = self.clone();
        tokio::task::spawn_blocking(move || {
            s.links.write().add(link.clone())?;
            if trusted {
                s.trust_link(&link);
            }
            s.apply_files();
            Ok(())
        })
        .await
        .map_err(|_| CommandError::failed("launcher.quicklinks.error.file"))?
        .map_err(|e: crate::quicklinks::LinkError| CommandError::Failed { reason: e.message() })?;
        Ok(Done::ok()
            .feedback(Feedback::success("icon.launcher.link", LocalizedText::new("launcher.quicklinks.saved"))))
    }

    /// 팔레트의 인자 입력 단계를 바로 연다.
    pub(crate) fn ask_args(self: &Arc<Self>, id: &str, collected: ArgValues, ask: Vec<Ask>) {
        let Some(spec) = crate::commands().into_iter().find(|c| c.id.as_str() == id) else { return };
        let a = ArgsState {
            title: self.render(&spec.title),
            icon: spec.icon.clone(),
            row_id: format!("cmd:{id}"),
            spec: Arc::new(spec),
            collected,
            learn_query: String::new(),
            ask,
            ask_first: None,
        };
        self.open_palette(Some(String::new()), Mode::Args(a));
    }

    // ───────────────────────────── 퀵링크 ─────────────────────────────

    /// 웹 링크이고 넣을 값을 이미 알면 바로 열 주소.
    pub(crate) fn plain_web_url(&self, name: &str, query: &str) -> Option<String> {
        let links = self.links.read();
        let l = links.find(name)?;
        let simple = l.kind() == Some(LinkKind::Web) && l.app.is_none() && !l.uses("clipboard") && !l.uses("selection");
        simple.then(|| l.fill(&Values { query: query.into(), ..Default::default() }).ok()).flatten()
    }

    async fn resolve_link(self: &Arc<Self>, l: &Quicklink, query: &str) -> Result<String, LocalizedText> {
        let mut v = Values { query: query.to_string(), ..Default::default() };
        if l.uses("clipboard") {
            let c = self.ctx.blocking(|p| p.clipboard.read()).await;
            v.clipboard = c.ok().and_then(|c| c.text).unwrap_or_default();
        }
        if l.uses("selection") {
            v.selection = self.fetch_selection().await?.text();
        }
        l.fill(&v).map_err(|e| e.message())
    }

    fn link_key(l: &Quicklink) -> String {
        format!("{}\n{}\n{}", l.name, l.url, l.app.as_deref().unwrap_or_default())
    }

    fn trusted_links(&self) -> Vec<String> {
        let v = self.ctx.env.state.get(MODULE, "trusted_links");
        v.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    }

    pub(crate) fn trust_link(&self, l: &Quicklink) {
        let mut t = self.trusted_links();
        let k = Self::link_key(l);
        if !t.contains(&k) {
            t.push(k);
            self.ctx.env.state.set(MODULE, "trusted_links", json!(t));
        }
    }

    /// 퀵링크를 연다. 웹이 아닌 대상은 처음 한 번 확인을 받는다 (§12).
    pub(crate) async fn open_link(self: &Arc<Self>, name: &str, query: &str, user: bool) -> Result<(), LocalizedText> {
        let Some(l) = self.links.read().find(name).cloned() else {
            return Err(LocalizedText::new("launcher.quicklinks.error.missing").arg("name", name));
        };
        let url = self.resolve_link(&l, query).await?;
        if l.kind() != Some(LinkKind::Web) && !self.trusted_links().contains(&Self::link_key(&l)) {
            if !user {
                return Err(LocalizedText::new("launcher.quicklinks.error.unconfirmed"));
            }
            let pending = PendingLink { name: l.name.clone(), url };
            self.open_palette_with(Some(String::new()), Mode::Sub(SubKind::ConfirmLink), move |st| {
                st.pending_link = Some(pending);
            });
            return Ok(());
        }
        self.open_target(&l, url).await
    }

    pub(crate) async fn open_target(self: &Arc<Self>, l: &Quicklink, url: String) -> Result<(), LocalizedText> {
        let file = l.kind() == Some(LinkKind::File);
        let target = if file { expand_home(&url) } else { url };
        let opened = match (&l.app, file) {
            (Some(app), _) => {
                let app = app.clone();
                self.ctx.blocking(move |p| p.apps.open_with(&app, &target)).await
            }
            (None, true) => self.ctx.blocking(move |p| p.files.open(&target)).await,
            (None, false) => {
                self.ctx.env.shell.request(ShellRequest::OpenUrl { url: target });
                Ok(())
            }
        };
        opened.map_err(|_| LocalizedText::new("launcher.error.open"))
    }

    /// 주소를 복사한다 (열지 않는다).
    pub(crate) fn copy_link(self: &Arc<Self>, name: String, query: String) {
        let Some(l) = self.links.read().find(&name).cloned() else { return };
        let s = self.clone();
        self.ctx.tasks.spawn(async move {
            match s.resolve_link(&l, &query).await {
                Ok(url) => s.write_clipboard(text_clip(&url), false, None),
                Err(e) => s.hud(HudKind::Warning, &e),
            }
        });
    }

    // ───────────────────────────── 선택 가져오기 ─────────────────────────────

    /// 활성 앱의 선택 (FR-LAU-062, 066). 접근성으로 먼저 읽고, 안 되면 복사 단축키를 합성한다.
    pub(crate) async fn fetch_selection(self: &Arc<Self>) -> Result<Subject, LocalizedText> {
        let none = || LocalizedText::new("launcher.selection.unavailable");
        // 팔레트를 막 닫았으면 이전 앱이 앞으로 올 때까지 기다린다.
        let recent = self.palette.lock().closed_at.is_some_and(|t| t.elapsed() < Duration::from_millis(300));
        if recent {
            self.focus_returned(self.take_return_to()).await;
            tokio::time::sleep(PASTE_DELAY).await;
        }
        let state = self.ctx.blocking(|p| p.text.input_state()).await.unwrap_or_default();
        if state.secure {
            return Err(none());
        }
        if let Ok(sel) = self.ctx.blocking(|p| p.selection.read()).await
            && let Some(s) = Subject::classify(sel.text, sel.files)
        {
            return Ok(s);
        }
        let _guard = self.inject.clone().lock_owned().await;
        self.poll_clipboard().await;
        self.clip_busy.store(true, Ordering::SeqCst);
        let got = self.ctx.blocking(copy_selection).await;
        self.settle_clipboard().await;
        got.and_then(|c| Subject::classify(c.text, c.files)).ok_or_else(none)
    }

    pub(crate) async fn selection_actions(self: &Arc<Self>) {
        if self.visible.load(Ordering::SeqCst) {
            let mut st = self.palette.lock();
            self.hide(&mut st);
        }
        let got = self.fetch_selection().await;
        self.open_palette_with(Some(String::new()), Mode::Sub(SubKind::Selection), move |st| match got {
            Ok(s) => st.subject = Some(s),
            Err(e) => st.subject_note = Some(e),
        });
    }

    // ───────────────────────────── 검색 제공자 ─────────────────────────────

    /// 다른 모듈과 확장에게 묻는다 (FR-LAU-047, 048). 응답은 오는 대로 합친다.
    pub(crate) fn spawn_providers(self: &Arc<Self>, st: &PaletteState) {
        let rule = self.cfg.read().sources.providers();
        if !matches!(st.mode, Mode::Root) || !rule.enabled || !rule.in_root {
            return;
        }
        let q = st.query.trim().to_string();
        let generation = st.generation;
        for info in self.ctx.env.commands.providers() {
            let s = self.clone();
            let q = q.clone();
            self.ctx.tasks.spawn(async move {
                let started = Instant::now();
                let ask = s.ctx.env.commands.search(&info.id, &q, PROVIDER_LIMIT);
                let found = tokio::time::timeout(PROVIDER_TIMEOUT, ask).await;
                let label = s.render(&info.title);
                let hits = match found {
                    Ok(found) => {
                        s.provider_strikes.lock().remove(&info.id);
                        let cfg = s.cfg();
                        let opts = s.opts(&cfg, &Mode::Root);
                        let engine = s.engine.read();
                        let mut hits = engine.provider_hits((&info.id, &label), found, &q, &s.usage.lock(), &opts);
                        if !q.is_empty() {
                            sort_hits(&mut hits);
                        }
                        hits.truncate(rule.max_in_root);
                        if info.id.starts_with("ext.") && started.elapsed() > EXT_DEADLINE {
                            for h in &mut hits {
                                h.section = Section::LateProvider;
                                h.score = 0.0;
                            }
                        }
                        hits
                    }
                    Err(_) => {
                        let strikes = {
                            let mut m = s.provider_strikes.lock();
                            let n = m.entry(info.id.clone()).or_default();
                            *n += 1;
                            *n
                        };
                        if strikes < PROVIDER_STRIKES {
                            return;
                        }
                        vec![s.provider_warning(&info.id, &label)]
                    }
                };
                {
                    let mut st = s.palette.lock();
                    if st.generation != generation || !st.visible {
                        return;
                    }
                    st.provider_hits.insert(info.id.clone(), (generation, hits));
                }
                s.after_async_result();
            });
        }
    }

    fn provider_warning(&self, id: &str, label: &str) -> Hit {
        let data = RowData {
            id: format!("prov-warn:{id}"),
            source: Source::Provider,
            title: self.render(&LocalizedText::new("launcher.provider.no_response").arg("name", label)),
            subtitle: String::new(),
            icon: "icon.warning".into(),
            shortcut: String::new(),
            target: Target::None,
        };
        Hit::plain(Arc::new(data), 0.0, Section::LateProvider)
    }

    // ───────────────────────────── 환율 ─────────────────────────────

    /// 설정에 맞춰 환율을 켜거나 끈다. 꺼져 있으면 네트워크 요청도 타이머도 없다 (FR-LAU-103).
    pub(crate) async fn sync_rates(self: &Arc<Self>) {
        let cfg = self.cfg();
        if !cfg.enabled || !cfg.calculator.currency {
            if let Some(t) = self.rates_timer.lock().take() {
                self.ctx.env.scheduler.cancel(t);
            }
            *self.rates.write() = None;
            return;
        }
        let cache = RateCache::new(&self.ctx.env.cache_dir);
        if let Ok(t) = tokio::task::spawn_blocking(move || cache.load()).await {
            *self.rates.write() = t;
        }
        self.refresh_stale_rates().await;
        let mut timer = self.rates_timer.lock();
        if timer.is_none() {
            let weak = Arc::downgrade(self);
            // 받은 지 하루가 지났는지만 본다. 실패했으면 다음 시간에 다시 받는다.
            *timer = Some(self.ctx.env.scheduler.every(
                Duration::from_secs(3600),
                Some(self.ctx.account.clone()),
                Arc::new(move || {
                    if let Some(s) = weak.upgrade() {
                        let s2 = s.clone();
                        s.ctx.tasks.spawn(async move { s2.refresh_stale_rates().await });
                    }
                }),
            ));
        }
    }

    async fn refresh_stale_rates(self: &Arc<Self>) {
        let now = self.now();
        let fresh = self.rates.read().as_ref().is_some_and(|t| !t.is_stale(now));
        if !fresh && let Err(e) = self.fetch_rates().await {
            tracing::debug!(target: "launcher", "환율표: {e}");
        }
    }

    pub(crate) async fn fetch_rates(self: &Arc<Self>) -> Result<(), RateError> {
        let url = self.cfg.read().calculator.rates_url.clone();
        let now = self.now();
        let cache = RateCache::new(&self.ctx.env.cache_dir);
        let table = tokio::task::spawn_blocking(move || {
            let t = crate::rates::fetch(&url, now)?;
            if cache.save(&t).is_err() {
                tracing::warn!(target: "launcher", "환율표를 캐시하지 못했다");
            }
            Ok(t)
        })
        .await
        .map_err(|_| RateError::Network)??;
        *self.rates.write() = Some(table);
        self.after_async_result();
        Ok(())
    }

    pub(crate) async fn update_rates(self: &Arc<Self>) -> x_core::CmdResult {
        if !self.cfg.read().calculator.currency {
            return Err(CommandError::failed("launcher.calc.currency_off"));
        }
        match self.fetch_rates().await {
            Ok(()) => Ok(Done::ok()
                .feedback(Feedback::success("icon.launcher.calc", LocalizedText::new("launcher.calc.rates_updated")))),
            Err(RateError::NoProvider) => Err(CommandError::failed("launcher.calc.rates_no_provider")),
            Err(RateError::InsecureUrl) => Err(CommandError::failed("launcher.calc.rates_insecure")),
            Err(_) => Err(CommandError::failed("launcher.calc.rates_failed")),
        }
    }

    /// 인자 하나를 채워 커맨드를 부르는 도우미.
    pub(crate) fn invocation(id: &str, args: impl IntoIterator<Item = (&'static str, String)>) -> Invocation {
        let mut inv = Invocation::new(id.to_string(), x_core::Origin::Palette);
        inv.args = args.into_iter().map(|(k, v)| (k.to_string(), ArgValue::Str(v))).collect();
        inv
    }
}

/// 복사 단축키를 합성해 선택을 읽고 클립보드를 되돌린다. 되돌릴 수 없으면 시작하지 않는다.
fn copy_selection(p: &Platform) -> Option<ClipContent> {
    let snap = p.clipboard.take_snapshot().ok()?;
    let before = p.clipboard.change_count().ok()?;
    p.text.copy().ok()?;
    let until = Instant::now() + COPY_WAIT;
    while p.clipboard.change_count().ok()? == before {
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    // 암호 관리자가 숨김으로 표시한 내용은 읽지 않는다 (FR-LAU-074).
    let hidden = p.clipboard.formats().is_ok_and(|f| f.concealed);
    let got = if hidden { None } else { p.clipboard.read().ok() };
    let _ = p.clipboard.restore(&snap);
    got
}
