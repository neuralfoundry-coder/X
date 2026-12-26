//! 확장이 띄운 화면 (FR-LAU-048, docs/10 §5.1). 확장이 보낸 자료를 내장 화면과 같은 줄로 그리고, 사용자가 한 일을 돌려준다.

use std::sync::Arc;

use x_core::bus::CoreEvent;
use x_core::ext_view::{ExtAction, ExtEvent, ExtView, SIGNAL_EXT_EVENT};
use x_i18n::LocalizedText;
use x_viewmodel::PaletteMode;

use crate::index::{Hit, RowData, Section, Source, Target};
use crate::instance::Shared;
use crate::palette::{Mode, PaletteState, SubKind};

/// 화면 제목에 보일 확장 이름과 확장이 정한 제목의 글자 수.
const MAX_NAME: usize = 40;
const MAX_TITLE: usize = 60;

impl Shared {
    /// 확장의 새 화면을 띄우거나 바꾼다. `null`이면 닫는다.
    pub(crate) fn show_extension(self: &Arc<Self>, value: serde_json::Value) {
        let shown = |st: &PaletteState| st.visible && matches!(st.mode, Mode::Sub(SubKind::Extension));
        let Ok(view) = serde_json::from_value::<Option<ExtView>>(value) else { return };
        {
            let mut st = self.palette.lock();
            if shown(&st) {
                let same = view.as_ref().is_some_and(|v| st.ext.as_ref().is_some_and(|o| o.ext == v.ext));
                match view {
                    Some(v) if same => {
                        let keep = st.selected_hit().map(|h| h.data.id.clone());
                        st.ext = Some(v);
                        self.recompute(&mut st);
                        // 확장이 목록을 다시 보내도 고른 줄을 잃지 않는다.
                        let at = keep.and_then(|id| st.hits.iter().position(|h| h.data.id == id));
                        st.selected = at.filter(|_| st.user_moved).unwrap_or(0);
                        st.clamp_window();
                        self.push_vm(&st);
                        return;
                    }
                    None => {
                        st.ext = None;
                        self.hide(&mut st);
                        return;
                    }
                    Some(_) => {}
                }
            }
            if view.is_none() {
                return;
            }
        }
        self.open_palette_with(Some(String::new()), Mode::Sub(SubKind::Extension), |st| st.ext = view);
    }

    pub(crate) fn tell_extension(&self, st: &PaletteState, what: impl FnOnce(&ExtView, &str) -> Option<ExtAction>) {
        if !matches!(st.mode, Mode::Sub(SubKind::Extension)) {
            return;
        }
        if let Some(v) = &st.ext
            && let Some(action) = what(v, &st.query)
        {
            let value = serde_json::json!(ExtEvent { ext: v.ext.clone(), action });
            self.ctx.env.bus.emit(CoreEvent::Signal { id: SIGNAL_EXT_EVENT.into(), value });
        }
    }

    /// 확장 화면을 떠난다. 인스턴스를 내릴 수 있게 알리고, 받은 내용을 버린다.
    pub(crate) fn leave_extension(&self, st: &mut PaletteState) {
        if matches!(st.mode, Mode::Sub(SubKind::Extension)) {
            self.tell_extension(st, |_, _| Some(ExtAction::Close));
            st.ext = None;
            st.mode = Mode::Root;
            st.query.clear();
            st.hits.clear();
        }
    }

    pub(crate) fn extension_mode(&self, st: &PaletteState) -> (PaletteMode, String) {
        let Some(v) = &st.ext else {
            return (PaletteMode::Sub { title: self.text(SubKind::Extension.title_key()) }, String::new());
        };
        // 다른 앱이나 X의 화면인 척하지 못하게 확장 이름을 늘 붙인다.
        // 좁은 자리에서는 뒤가 잘리므로 이름이 앞이고, 제목은 짧게 자른다.
        let cut = |s: &str, max: usize| match s.char_indices().nth(max) {
            Some((at, _)) => format!("{}…", &s[..at]),
            None => s.to_string(),
        };
        let name = cut(&v.name, MAX_NAME);
        let title = if v.title.is_empty() { name } else { format!("{name} · {}", cut(&v.title, MAX_TITLE)) };
        let hint = match v.placeholder.as_str() {
            "" => self.text(SubKind::Extension.placeholder_key()),
            p => p.to_string(),
        };
        (PaletteMode::Sub { title }, hint)
    }

    pub(crate) fn extension_rows(&self, st: &PaletteState, q: &str) -> (Vec<Hit>, Option<LocalizedText>) {
        let Some(v) = &st.ext else { return (Vec::new(), None) };
        let row = |id: &str, title: &str, subtitle: &str| {
            let data = RowData {
                id: format!("ext:{id}"),
                source: Source::Provider,
                title: title.into(),
                subtitle: subtitle.into(),
                icon: "icon.app".into(),
                shortcut: String::new(),
                target: Target::ExtItem { id: id.into() },
            };
            Hit::plain(Arc::new(data), 0.0, Section::Actions)
        };
        if v.body.is_some() {
            return (vec![row("", &v.title, "")], None);
        }
        let rows: Vec<Hit> = v.items.iter().map(|i| row(&i.id, &i.title, &i.subtitle)).collect();
        let hits = if v.live { rows } else { self.filter_rows(rows, q) };
        let msg = hits.is_empty().then(|| LocalizedText::new("launcher.extension.empty"));
        (hits, msg)
    }
}
