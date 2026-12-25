//! 최소 팔레트 (FR-CMD-011, FR-LAU-012): 런처가 꺼져 있거나 안전 모드일 때 커맨드 검색만 한다.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use x_core::{CommandCatalog, Origin};
use x_viewmodel::{HintVm, PaletteIntent, PaletteMode, PaletteVm, RowVm, SectionVm};

use crate::Agent;

#[derive(Default)]
pub struct MinimalPalette {
    generation: AtomicU64,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    visible: bool,
    query: String,
    rows: Vec<RowVm>,
    selected: usize,
}

const MAX_ROWS: usize = 8;
const ITEM_ROW: &str = "menubar.item:";

impl MinimalPalette {
    pub fn toggle(&self, a: &Arc<Agent>) {
        let visible = !self.state.lock().visible;
        {
            let mut s = self.state.lock();
            s.visible = visible;
            s.query.clear();
            s.selected = 0;
        }
        if visible {
            self.generation.store(x_viewmodel::next_palette_epoch(), Ordering::SeqCst);
            self.search(a);
        }
        self.push(a);
    }

    pub async fn intent(&self, a: &Arc<Agent>, json: serde_json::Value) {
        let Ok(intent) = serde_json::from_value::<PaletteIntent>(json) else { return };
        match intent {
            PaletteIntent::QueryChanged { text, .. } => {
                self.state.lock().query = text;
                self.search(a);
            }
            PaletteIntent::Move { delta } => {
                let mut s = self.state.lock();
                let n = s.rows.len().max(1) as i64;
                s.selected = ((s.selected as i64 + delta as i64).rem_euclid(n)) as usize;
            }
            PaletteIntent::Activate { .. } | PaletteIntent::ActivateRow { .. } => {
                let id = {
                    let mut s = self.state.lock();
                    let id = match &intent {
                        PaletteIntent::ActivateRow { id } => Some(id.clone()),
                        _ => s.rows.get(s.selected).map(|r| r.id.clone()),
                    };
                    s.visible = false;
                    id
                };
                self.push(a);
                if let Some(id) = id {
                    // 메뉴바 항목 행: 커맨드의 `item` 인자를 골라 둔 것이다 (FR-MNB-050).
                    let (cmd, args) = match id.strip_prefix(ITEM_ROW) {
                        Some(item) => ("menubar.item.activate", serde_json::json!({ "item": item })),
                        None => (id.as_str(), serde_json::json!({})),
                    };
                    let _ = a.invoke_async(cmd, args, Origin::Palette, false).await;
                }
                return;
            }
            PaletteIntent::Back | PaletteIntent::Close => {
                self.state.lock().visible = false;
            }
            _ => {}
        }
        self.push(a);
    }

    fn search(&self, a: &Arc<Agent>) {
        let q = self.state.lock().query.clone();
        let mut rows = find_commands(a, &q, MAX_ROWS);
        rows.extend(menubar_rows(a, &q));
        rows.truncate(MAX_ROWS);
        let mut s = self.state.lock();
        s.rows = rows;
        s.selected = 0;
    }

    fn push(&self, a: &Arc<Agent>) {
        let g = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let s = self.state.lock();
        let vm = PaletteVm {
            generation: g,
            visible: s.visible,
            query: s.query.clone(),
            placeholder: a.localizer.text("palette.placeholder.commands"),
            mode: PaletteMode::Root,
            sections: vec![SectionVm { title: a.localizer.text("palette.source.command"), rows: s.rows.clone() }],
            selected: s.selected as u32,
            total: s.rows.len() as u32,
            preview: None,
            footer: vec![HintVm { keys: "↵".into(), label: a.localizer.text("palette.hint.run") }],
            message: s.rows.is_empty().then(|| a.localizer.text("palette.empty")),
            actions: None,
            keep_on_blur: false,
            on_pointer_display: false,
        };
        drop(s);
        a.shell.palette(vm);
    }
}

/// 메뉴바 항목. 커맨드 결과 뒤에 붙인다.
fn menubar_rows(a: &Agent, q: &str) -> Vec<RowVm> {
    let forms = x_hangul::query_forms(q, true, true);
    let items = a.manager.env().bus.get(x_mod_menubar::CANDIDATES_SIGNAL).filter(|_| !forms.is_empty());
    let mut scored = Vec::new();
    for c in items.as_ref().and_then(|v| v.as_array()).into_iter().flatten() {
        let text = |k: &str| c[k].as_str().unwrap_or_default().to_string();
        let best = score(&forms, &text("label")).max(score(&forms, &text("detail")));
        if best > 0.0 {
            let row = RowVm {
                id: format!("{ITEM_ROW}{}", text("value")),
                icon: "icon.menubar".into(),
                title: text("label"),
                subtitle: text("detail"),
                source: a.localizer.text("module.menubar.title"),
                ..Default::default()
            };
            scored.push((best, row));
        }
    }
    scored.sort_by(|x, y| y.0.total_cmp(&x.0));
    scored.into_iter().map(|(_, r)| r).collect()
}

/// 이름 하나가 질의에 맞는 정도. 앞에서 맞으면 1, 안에 있으면 0.6.
fn score(forms: &[x_hangul::QueryForm], name: &str) -> f32 {
    let k = x_hangul::SearchKeys::new(name);
    forms
        .iter()
        .map(|f| {
            let hay = match f.kind {
                x_hangul::FormKind::Text => &k.text,
                x_hangul::FormKind::Jamo => &k.jamo,
                x_hangul::FormKind::Choseong => &k.choseong,
            };
            let s = if hay.starts_with(&f.text) {
                1.0
            } else if hay.contains(&f.text) {
                0.6
            } else {
                0.0
            };
            s * f.multiplier
        })
        .fold(0.0f32, f32::max)
}

pub(crate) fn matches(forms: &[x_hangul::QueryForm], name: &str) -> bool {
    score(forms, name) > 0.0
}

/// 커맨드 검색. 최소 팔레트와 패널 검색란이 함께 쓴다 (FR-CMD-011, 063).
pub(crate) fn find_commands(a: &Arc<Agent>, query: &str, limit: usize) -> Vec<RowVm> {
    let forms = x_hangul::query_forms(query, true, true);
    let entries = crate::status::LateCatalog::default();
    entries.bind(a);
    let mut scored: Vec<(f32, RowVm)> = entries
        .entries()
        .into_iter()
        .filter_map(|e| {
            let title = a.localizer.render(&e.spec.title);
            let s = if forms.is_empty() {
                0.1
            } else {
                let mut names = a.localizer.all_langs(&e.spec.title);
                names.extend(e.spec.keywords.iter().cloned());
                names.push(e.spec.id.to_string());
                let named = names.iter().map(|n| score(&forms, n)).fold(0.0f32, f32::max);
                // 사용자가 붙인 별칭이 맞으면 가장 먼저 보인다 (FR-CMD-005).
                let alias = e.aliases.iter().map(|n| score(&forms, n)).fold(0.0f32, f32::max);
                let exact = e.aliases.iter().any(|n| n.eq_ignore_ascii_case(query.trim()));
                if exact { 3.0 } else { named.max(alias) }
            };
            (s > 0.0).then(|| {
                let row = RowVm {
                    id: e.spec.id.to_string(),
                    icon: e.spec.icon.clone(),
                    title,
                    subtitle: a.localizer.render(&e.spec.description),
                    source: a.localizer.text("palette.source.command"),
                    shortcut: e.shortcut.unwrap_or_default(),
                    disabled_reason: e.disabled_reason.map(|r| a.localizer.render(&r)),
                    ..Default::default()
                };
                (s, row)
            })
        })
        .collect();
    scored.sort_by(|x, y| y.0.total_cmp(&x.0).then_with(|| x.1.title.cmp(&y.1.title)));
    scored.into_iter().take(limit).map(|(_, r)| r).collect()
}
