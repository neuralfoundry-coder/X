//! 팔레트 상태와 결과별 액션 (FR-LAU-001–012, 022, 060, §7.2).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use x_core::args::first_missing;
use x_core::ext_view::ExtView;
use x_core::{ArgSpec, ArgValues, CommandSpec};
use x_i18n::LocalizedText;
use x_pal::{FileInfo, OsKind};

use crate::clipboard::ClipMeta;
use crate::index::{Apply, Hit, Scan, Target};
use crate::selection::Subject;

/// 한 번에 뷰 모델에 싣는 행 수 (§8.2-6).
pub const PAGE: usize = 9;
/// 늦은 결과가 순서를 바꿀 수 있는 시간 (FR-LAU-022).
pub const LATE_MS: u128 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubKind {
    Clipboard,
    Files,
    Windows,
    Snippets,
    /// 선택한 대상에 적용할 액션 (FR-LAU-062, 065).
    Selection,
    /// 선택한 파일을 열 앱 고르기.
    OpenWith,
    /// 처음 여는 비웹 링크 확인 (§12).
    ConfirmLink,
    /// 숨긴 결과 되돌리기 (FR-LAU-027).
    Hidden,
    /// 확장이 띄운 화면 (FR-LAU-048).
    Extension,
}

impl SubKind {
    pub fn title_key(self) -> &'static str {
        match self {
            SubKind::Clipboard => "launcher.sub.clipboard",
            SubKind::Files => "launcher.sub.files",
            SubKind::Windows => "launcher.sub.windows",
            SubKind::Snippets => "launcher.sub.snippets",
            SubKind::Selection => "launcher.sub.selection",
            SubKind::OpenWith => "launcher.sub.open_with",
            SubKind::ConfirmLink => "launcher.sub.confirm_link",
            SubKind::Hidden => "launcher.sub.hidden",
            SubKind::Extension => "launcher.sub.extension",
        }
    }
    pub fn placeholder_key(self) -> &'static str {
        match self {
            SubKind::Clipboard => "launcher.clipboard.placeholder",
            SubKind::Files => "launcher.files.placeholder",
            SubKind::Windows => "launcher.windows.placeholder",
            SubKind::Snippets => "launcher.snippets.placeholder",
            SubKind::Selection | SubKind::ConfirmLink => "launcher.hint.actions_placeholder",
            SubKind::OpenWith => "launcher.selection.app_placeholder",
            SubKind::Hidden => "launcher.hidden.placeholder",
            SubKind::Extension => "launcher.extension.placeholder",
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
    /// 필수 인자를 다 받은 뒤 더 물을 인자 (스니펫 이름, 키워드 …).
    pub ask: Vec<Ask>,
    /// Tab으로 들어왔을 때 먼저 물을 인자. 건너뛸 수 있다.
    pub ask_first: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Ask {
    pub name: &'static str,
    pub skippable: bool,
}

impl ArgsState {
    /// 다음에 받을 인자와 건너뛸 수 있는지.
    pub fn next(&self) -> Option<(&ArgSpec, bool)> {
        if let Some(s) = first_missing(&self.spec.args, &self.collected) {
            return Some((s, false));
        }
        if let Some(s) = self.ask_first.as_ref().and_then(|n| self.spec.args.iter().find(|s| s.name == *n)) {
            return Some((s, true));
        }
        self.ask
            .iter()
            .filter(|a| !self.collected.contains_key(a.name))
            .find_map(|a| self.spec.args.iter().find(|s| s.name == a.name).map(|s| (s, a.skippable)))
    }
}

/// 확인을 기다리는 링크.
#[derive(Clone, Debug)]
pub struct PendingLink {
    pub name: String,
    pub url: String,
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
    /// 방금 실행한 커맨드가 실패한 이유. 입력을 고치면 사라진다.
    pub failure: Option<LocalizedText>,
    /// 비동기 파일 결과 (세대, 결과).
    pub file_hits: Option<(u64, Vec<Hit>)>,
    /// 진행 중인 메모리 검색 (FR-LAU-021).
    pub scan: Option<Scan>,
    /// 이어 돌리는 작업이 떠 있는 세대.
    pub scanning: Option<u64>,
    /// 클립보드 전체 검색 결과 (세대, 결과).
    pub clips: Option<(u64, Vec<ClipMeta>)>,
    /// 제공자별 결과 (세대, 결과).
    pub provider_hits: BTreeMap<String, (u64, Vec<Hit>)>,
    /// 선택한 파일의 미리보기 정보.
    pub file_info: Option<(String, FileInfo)>,
    /// 범용 액션의 대상. 화면을 나가면 버린다.
    pub subject: Option<Subject>,
    /// 대상을 가져오지 못한 이유.
    pub subject_note: Option<LocalizedText>,
    pub pending_link: Option<PendingLink>,
    /// 확장이 마지막으로 보낸 화면.
    pub ext: Option<ExtView>,
    /// 닫으면서 다른 앱을 앞으로 가져온다. 셸은 이전 앱으로 포커스를 돌려주지 않는다.
    pub handoff: bool,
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
            failure: None,
            file_hits: None,
            scan: None,
            scanning: None,
            clips: None,
            provider_hits: BTreeMap::new(),
            file_info: None,
            subject: None,
            subject_note: None,
            pending_link: None,
            ext: None,
            handoff: false,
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
        // 자리는 지키되 내용은 새로 계산한 것으로 바꾼다 (가림, 고정 상태 등이 바로 반영된다).
        let current = |h: &Hit| fresh.iter().find(|f| f.data.id == h.data.id).unwrap_or(h).clone();
        let head: Vec<Hit> = self.hits[..keep].iter().map(current).collect();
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
    OpenWith,
    /// 범용 액션 화면으로 (FR-LAU-065).
    Universal,
    SaveSnippet,
    Edit,
    Unhide,
    CopyHex,
    CopyRgb,
    CopyHsl,
    AssignShortcut,
    Close,
    Minimize,
    /// 고른 창에 창 모듈의 배치 커맨드를 쓴다.
    Snap(&'static str),
    /// 제공자가 정의한 보조 액션.
    Extra(usize),
}

/// 창 결과의 액션 패널에 내는 배치 커맨드 (§7.2).
pub const WINDOW_SNAPS: [&str; 3] = ["window.snap.left-half", "window.snap.right-half", "window.snap.maximize"];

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
            Action::OpenWith => "launcher.action.open_with",
            Action::Universal => "launcher.action.universal",
            Action::SaveSnippet => "launcher.action.save_snippet",
            Action::Edit => "launcher.action.edit",
            Action::Unhide => "launcher.action.unhide",
            Action::CopyHex => "launcher.action.copy_hex",
            Action::CopyRgb => "launcher.action.copy_rgb",
            Action::CopyHsl => "launcher.action.copy_hsl",
            Action::AssignShortcut => "launcher.action.assign_shortcut",
            Action::Close => "launcher.action.close",
            Action::Minimize => "launcher.action.minimize",
            // 이름은 제공자나 커맨드가 준다.
            Action::Extra(_) | Action::Snap(_) => "launcher.action.run",
        }
    }

    pub fn id(self) -> String {
        format!("{self:?}").to_lowercase()
    }
}

/// 클립보드 항목의 상태.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClipState {
    pub pinned: bool,
    pub color: bool,
    /// 글이나 파일이라 범용 액션을 쓸 수 있다.
    pub has_subject: bool,
}

/// 결과의 액션 목록. 0번이 Enter, 1번이 ⌘Enter다 (FR-LAU-060).
pub fn actions_for(hit: &Hit, paste_default: bool, clip: ClipState) -> Vec<Action> {
    match &hit.data.target {
        Target::Command { .. } => {
            vec![Action::Run, Action::CopyId, Action::AssignShortcut, Action::HideResult, Action::Forget]
        }
        Target::App { .. } => {
            vec![Action::Open, Action::Reveal, Action::Quit, Action::ForceQuit, Action::HideResult, Action::Forget]
        }
        Target::File { .. } => {
            vec![Action::Open, Action::OpenWith, Action::Reveal, Action::CopyPath, Action::Universal]
        }
        Target::Window { .. } => vec![Action::Focus, Action::Close, Action::Minimize],
        Target::Clip { .. } => {
            let mut v = if paste_default {
                vec![Action::Paste, Action::PastePlain, Action::Copy]
            } else {
                vec![Action::Copy, Action::PastePlain, Action::Paste]
            };
            if clip.color {
                v.extend([Action::CopyHex, Action::CopyRgb, Action::CopyHsl]);
            }
            v.push(if clip.pinned { Action::Unpin } else { Action::Pin });
            v.push(Action::Delete);
            if clip.has_subject {
                v.extend([Action::SaveSnippet, Action::Universal]);
            }
            v
        }
        Target::Snippet { .. } => vec![
            Action::Paste,
            Action::Copy,
            Action::Edit,
            Action::Delete,
            Action::Universal,
            Action::HideResult,
            Action::Forget,
        ],
        Target::Link { .. } => {
            vec![Action::OpenUrl, Action::CopyUrl, Action::Edit, Action::Delete, Action::HideResult, Action::Forget]
        }
        Target::Url { .. } => vec![Action::OpenUrl, Action::CopyUrl, Action::Universal],
        Target::Provider { actions, .. } => std::iter::once(Action::Run)
            .chain((0..actions.len()).map(Action::Extra))
            .chain([Action::HideResult, Action::Forget])
            .collect(),
        Target::Calc { .. } => vec![Action::CopyResult, Action::PasteResult, Action::CopyWithExpr],
        Target::Fallback { target, .. } if target.starts_with("quicklink:") => {
            vec![Action::OpenUrl, Action::CopyUrl]
        }
        Target::Fallback { .. } | Target::Apply(_) => vec![Action::Run],
        Target::ArgValue { .. } | Target::SkipArg => vec![Action::Choose],
        Target::Hidden { .. } => vec![Action::Unhide],
        Target::ExtItem { .. } => vec![Action::Run],
        Target::None => Vec::new(),
    }
}

impl Apply {
    /// 범용 액션의 이름과 아이콘. 퀵링크와 앱은 자기 이름을 쓴다.
    pub fn label(&self) -> (&'static str, &'static str) {
        match self {
            Apply::Link(_) => ("launcher.selection.link", "icon.launcher.link"),
            Apply::SaveSnippet => ("launcher.action.save_snippet", "icon.launcher.snippet"),
            Apply::SaveLink => ("launcher.selection.save_link", "icon.launcher.link"),
            Apply::Calculate { .. } => ("launcher.selection.calculate", "icon.launcher.calc"),
            Apply::OpenUrl | Apply::OpenFiles => ("launcher.action.open", "icon.launcher.open"),
            Apply::CopyText => ("launcher.action.copy", "icon.launcher.clipboard"),
            Apply::OpenWith => ("launcher.action.open_with", "icon.launcher.app"),
            Apply::OpenIn(_) => ("launcher.action.open", "icon.launcher.app"),
            Apply::Reveal => ("launcher.action.reveal", "icon.launcher.folder"),
            Apply::ConfirmLink => ("launcher.action.open", "icon.launcher.link"),
            Apply::Cancel => ("launcher.action.cancel", "icon.launcher.close"),
        }
    }
}

/// 창 안 단축키 표시 (FR-LAU-060).
pub fn action_shortcut(os: OsKind, index: usize, action: Action) -> String {
    let m = if os == OsKind::Macos { "⌘" } else { "Ctrl+" };
    match (index, action_key(action)) {
        (0, _) => "↵".into(),
        (1, _) => format!("{m}↵"),
        (_, Some(k)) => format!("{m}{k}"),
        _ => String::new(),
    }
}

/// `⌘`(`Ctrl`)와 함께 누르는 액션의 키. 셸이 [`x_viewmodel::PaletteIntent::Shortcut`]으로 그대로 보낸다.
pub fn action_key(action: Action) -> Option<&'static str> {
    match action {
        Action::CopyId | Action::CopyPath | Action::CopyUrl | Action::CopyWithExpr => Some("⇧C"),
        Action::Delete => Some("⌫"),
        Action::Pin | Action::Unpin => Some("⇧P"),
        Action::Reveal => Some("⇧F"),
        _ => None,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_encoding() {
        assert_eq!(url_encode("a b&c"), "a%20b%26c");
        assert_eq!(url_encode("한"), "%ED%95%9C");
    }
}
