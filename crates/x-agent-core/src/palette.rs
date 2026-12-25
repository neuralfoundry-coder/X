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
                    let _ = a.invoke_async(&id, serde_json::json!({}), Origin::Palette, false).await;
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
        let forms = x_hangul::query_forms(&q, true, true);
        let entries = crate::status::LateCatalog::default();
        entries.bind(a);
        let mut scored: Vec<(f32, RowVm)> = entries
            .entries()
            .into_iter()
            .filter_map(|e| {
                let title = a.localizer.render(&e.spec.title);
                let mut names = a.localizer.all_langs(&e.spec.title);
                names.extend(e.spec.keywords.iter().cloned());
                names.extend(e.aliases.iter().cloned());
                names.push(e.spec.id.to_string());
                let score = if forms.is_empty() {
                    0.1
                } else {
                    names
                        .iter()
                        .map(|n| {
                            let k = x_hangul::SearchKeys::new(n);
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
                        })
                        .fold(0.0f32, f32::max)
                };
                (score > 0.0).then(|| {
                    (
                        score,
                        RowVm {
                            id: e.spec.id.to_string(),
                            icon: e.spec.icon.clone(),
                            title,
                            subtitle: a.localizer.render(&e.spec.description),
                            source: a.localizer.text("palette.source.command"),
                            shortcut: e.shortcut.unwrap_or_default(),
                            disabled_reason: e.disabled_reason.map(|r| a.localizer.render(&r)),
                            ..Default::default()
                        },
                    )
                })
            })
            .collect();
        scored.sort_by(|x, y| y.0.total_cmp(&x.0).then_with(|| x.1.title.cmp(&y.1.title)));
        let mut s = self.state.lock();
        s.rows = scored.into_iter().take(MAX_ROWS).map(|(_, r)| r).collect();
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
            handoff: false,
        };
        drop(s);
        a.shell.palette(vm);
    }
}
