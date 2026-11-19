//! 팔레트 상태와 결과별 액션 (FR-LAU-001–012, 022, 060, §7.2).

use std::sync::Arc;
use std::time::Instant;

use x_core::{ArgValues, CommandSpec};
use x_i18n::LocalizedText;
use x_pal::OsKind;

use crate::index::{Hit, Target};

/// 한 번에 뷰 모델에 싣는 행 수 (§8.2-6).
pub const PAGE: usize = 12;
/// 늦은 결과가 순서를 바꿀 수 있는 시간 (FR-LAU-022).
pub const LATE_MS: u128 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubKind {
    Clipboard,
    Files,
    Windows,
}

impl SubKind {
    pub fn title_key(self) -> &'static str {
        match self {
            SubKind::Clipboard => "launcher.sub.clipboard",
            SubKind::Files => "launcher.sub.files",
            SubKind::Windows => "launcher.sub.windows",
        }
    }
    pub fn placeholder_key(self) -> &'static str {
        match self {
            SubKind::Clipboard => "launcher.clipboard.placeholder",
            SubKind::Files => "launcher.files.placeholder",
            SubKind::Windows => "launcher.windows.placeholder",
        }
    }
}

/// 인자 입력 단계 (FR-LAU-007).
#[derive(Clone, Debug)]
pub struct ArgsState {
    pub spec: Arc<CommandSpec>,
    pub title: String,
    pub icon: String,
    pub row_id: String,
    pub collected: ArgValues,
    /// 학습 기록용 질의 (인자 부분 제외).
    pub learn_query: String,
}

#[derive(Clone, Debug)]
pub enum Mode {
    Root,
    Args(ArgsState),
    Sub(SubKind),
}

#[derive(Clone, Debug, Default)]
pub struct ActionsState {
    pub selected: usize,
    pub filter: String,
}

#[derive(Debug)]
pub struct PaletteState {
    pub visible: bool,
    pub generation: u64,
    pub query: String,
    pub mode: Mode,
    /// 구획 순서로 정렬된 전체 결과.
    pub hits: Vec<Hit>,
    pub selected: usize,
    pub window_start: usize,
    pub actions: Option<ActionsState>,
    pub user_moved: bool,
    pub query_at: Instant,
    pub closed_at: Option<Instant>,
    pub message: Option<LocalizedText>,
    /// 비동기 파일 결과 (세대, 결과).
    pub file_hits: Option<(u64, Vec<Hit>)>,
}

impl Default for PaletteState {
    fn default() -> Self {
        Self {
            visible: false,
            generation: 0,
            query: String::new(),
            mode: Mode::Root,
            hits: Vec::new(),
            selected: 0,
            window_start: 0,
            actions: None,
            user_moved: false,
            query_at: Instant::now(),
            closed_at: None,
            message: None,
            file_hits: None,
        }
    }
}

impl PaletteState {
    pub fn selected_hit(&self) -> Option<&Hit> {
        self.hits.get(self.selected)
    }

    /// 선택이 보이도록 창 위치를 맞춘다.
    pub fn clamp_window(&mut self) {
        if self.hits.is_empty() {
            self.selected = 0;
            self.window_start = 0;
            return;
        }
        self.selected = self.selected.min(self.hits.len() - 1);
        if self.selected < self.window_start {
            self.window_start = self.selected;
        }
        if self.selected >= self.window_start + PAGE {
            self.window_start = self.selected + 1 - PAGE;
        }
    }

    /// 늦게 온 결과를 합친다 (FR-LAU-022). 사용자가 선택을 옮겼거나 100 ms가 지났으면
    /// 선택 행까지의 순서를 고정하고 그 아래에만 끼운다.
    pub fn merge_late(&mut self, fresh: Vec<Hit>) {
        let frozen = self.user_moved || self.query_at.elapsed().as_millis() > LATE_MS;
        if !frozen || self.hits.is_empty() {
            self.hits = fresh;
            if !self.user_moved {
                self.selected = 0;
                self.window_start = 0;
            }
            self.clamp_window();
            return;
        }
        let keep = (self.selected + 1).min(self.hits.len());
        let head: Vec<Hit> = self.hits[..keep].to_vec();
        let mut out = head.clone();
        out.extend(fresh.into_iter().filter(|h| !head.iter().any(|k| k.data.id == h.data.id)));
        self.hits = out;
        self.clamp_window();
    }
}

/// 결과별 액션 (§7.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Run,
    CopyId,
    HideResult,
    Forget,
    Open,
    Reveal,
    CopyPath,
    Quit,
    ForceQuit,
    Focus,
    Paste,
    PastePlain,
    Copy,
    Pin,
    Unpin,
    Delete,
    CopyResult,
    PasteResult,
    CopyWithExpr,
    OpenUrl,
    CopyUrl,
    Choose,
}

impl Action {
    pub fn label_key(self) -> &'static str {
        match self {
            Action::Run => "launcher.action.run",
            Action::CopyId => "launcher.action.copy_id",
            Action::HideResult => "launcher.action.hide",
            Action::Forget => "launcher.action.forget",
            Action::Open => "launcher.action.open",
            Action::Reveal => "launcher.action.reveal",
            Action::CopyPath => "launcher.action.copy_path",
            Action::Quit => "launcher.action.quit",
            Action::ForceQuit => "launcher.action.force_quit",
            Action::Focus => "launcher.action.focus",
            Action::Paste => "launcher.action.paste",
            Action::PastePlain => "launcher.action.paste_plain",
            Action::Copy => "launcher.action.copy",
            Action::Pin => "launcher.action.pin",
            Action::Unpin => "launcher.action.unpin",
            Action::Delete => "launcher.action.delete",
            Action::CopyResult => "launcher.action.copy",
            Action::PasteResult => "launcher.action.paste",
            Action::CopyWithExpr => "launcher.action.copy_with_expr",
            Action::OpenUrl => "launcher.action.open",
            Action::CopyUrl => "launcher.action.copy_url",
            Action::Choose => "launcher.action.choose",
        }
    }

    pub fn id(self) -> String {
        format!("{self:?}").to_lowercase()
    }
}

/// 결과의 액션 목록. 0번이 Enter, 1번이 ⌘Enter다 (FR-LAU-060).
pub fn actions_for(hit: &Hit, paste_default: bool, pinned: bool) -> Vec<Action> {
    match &hit.data.target {
        Target::Command { .. } => vec![Action::Run, Action::CopyId, Action::HideResult, Action::Forget],
        Target::App { .. } => {
            vec![Action::Open, Action::Reveal, Action::Quit, Action::ForceQuit, Action::HideResult, Action::Forget]
        }
        Target::File { .. } => vec![Action::Open, Action::Reveal, Action::CopyPath],
        Target::Window { .. } => vec![Action::Focus],
        Target::Clip { .. } => {
            let pin = if pinned { Action::Unpin } else { Action::Pin };
            if paste_default {
                vec![Action::Paste, Action::PastePlain, Action::Copy, pin, Action::Delete]
            } else {
                vec![Action::Copy, Action::PastePlain, Action::Paste, pin, Action::Delete]
            }
        }
        Target::Calc { .. } => vec![Action::CopyResult, Action::PasteResult, Action::CopyWithExpr],
        Target::Fallback { target, .. } if target.starts_with("quicklink:") => {
            vec![Action::OpenUrl, Action::CopyUrl]
        }
        Target::Fallback { .. } => vec![Action::Run],
        Target::ArgValue { .. } => vec![Action::Choose],
        Target::None => Vec::new(),
    }
}

/// 창 안 단축키 표시 (FR-LAU-060).
pub fn action_shortcut(os: OsKind, index: usize, action: Action) -> String {
    let m = if os == OsKind::Macos { "⌘" } else { "Ctrl+" };
    match (index, action) {
        (0, _) => "↵".into(),
        (1, _) => format!("{m}↵"),
        (_, Action::CopyId | Action::CopyPath | Action::CopyUrl | Action::CopyWithExpr) => format!("{m}⇧C"),
        (_, Action::Delete) => format!("{m}⌫"),
        (_, Action::Pin | Action::Unpin) => format!("{m}⇧P"),
        (_, Action::Reveal) => format!("{m}⇧F"),
        _ => String::new(),
    }
}

/// 내장 웹 검색 퀵링크 (FR-LAU-050, 107의 기본 목록 일부). 사용자 퀵링크는 M2.
pub fn builtin_quicklink(name: &str) -> Option<(&'static str, &'static str)> {
    Some(match name {
        "google" => ("Google", "https://www.google.com/search?q={query}"),
        "naver" => ("NAVER", "https://search.naver.com/search.naver?query={query}"),
        "youtube" => ("YouTube", "https://www.youtube.com/results?search_query={query}"),
        "duckduckgo" => ("DuckDuckGo", "https://duckduckgo.com/?q={query}"),
        _ => return None,
    })
}

/// URL 인코딩 (RFC 3986 비예약 문자 외 모두).
pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn quicklink_url(name: &str, query: &str) -> Option<String> {
    builtin_quicklink(name).map(|(_, t)| t.replace("{query}", &url_encode(query)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_encoding() {
        assert_eq!(url_encode("a b&c"), "a%20b%26c");
        assert_eq!(url_encode("한"), "%ED%95%9C");
        assert_eq!(quicklink_url("google", "x y").unwrap(), "https://www.google.com/search?q=x%20y");
    }
}
