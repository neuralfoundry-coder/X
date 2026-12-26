//! 최소 팔레트 (FR-CMD-011, FR-LAU-012): 런처가 꺼져 있거나 안전 모드일 때 커맨드 검색만 한다.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use x_core::{ArgKind, ArgSpec, CommandCatalog, CommandId, Origin};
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
    /// 필수 인자를 받는 중인 커맨드.
    filling: Option<Filling>,
    error: Option<String>,
}

struct Filling {
    command: CommandId,
    title: String,
    args: serde_json::Map<String, serde_json::Value>,
    /// 남은 필수 인자. 맨 앞을 받는다.
    pending: Vec<ArgSpec>,
}

const MAX_ROWS: usize = 9;
/// 이보다 늦게 실패하면 팔레트를 다시 열지 않는다.
const REOPEN_WITHIN: std::time::Duration = std::time::Duration::from_secs(2);
const ITEM_ROW: &str = "menubar.item:";

impl MinimalPalette {
    pub fn toggle(&self, a: &Arc<Agent>) {
        let visible = !self.state.lock().visible;
        {
            let mut s = self.state.lock();
            s.visible = visible;
            s.query.clear();
            s.selected = 0;
            (s.filling, s.error) = (None, None);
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
                {
                    let mut s = self.state.lock();
                    (s.query, s.error) = (text, None);
                }
                self.search(a);
            }
            PaletteIntent::Move { delta } => {
                let mut s = self.state.lock();
                let n = s.rows.len().max(1) as i64;
                s.selected = ((s.selected as i64 + delta as i64).rem_euclid(n)) as usize;
            }
            PaletteIntent::Activate { .. } | PaletteIntent::ActivateRow { .. }
                if self.state.lock().filling.is_some() =>
            {
                let row = match &intent {
                    PaletteIntent::ActivateRow { id } => Some(id.clone()),
                    _ => None,
                };
                return self.fill(a, row).await;
            }
            PaletteIntent::Activate { .. } | PaletteIntent::ActivateRow { .. } => {
                let id = {
                    let s = self.state.lock();
                    match &intent {
                        PaletteIntent::ActivateRow { id } => Some(id.clone()),
                        _ => s.rows.get(s.selected).map(|r| r.id.clone()),
                    }
                };
                if id.as_deref().is_some_and(|id| self.ask_args(a, id)) {
                    return;
                }
                self.state.lock().visible = false;
                self.push(a);
                if let Some(id) = id {
                    // 메뉴바 항목 행: 커맨드의 `item` 인자를 골라 둔 것이다 (FR-MNB-050).
                    let (cmd, args) = match id.strip_prefix(ITEM_ROW) {
                        Some(item) => ("menubar.item.activate", serde_json::json!({ "item": item })),
                        None => (id.as_str(), serde_json::json!({})),
                    };
                    self.run(a, cmd, args).await;
                }
                return;
            }
            PaletteIntent::Back if self.state.lock().filling.is_some() => {
                {
                    let mut s = self.state.lock();
                    (s.filling, s.error) = (None, None);
                    s.query.clear();
                    // 런처가 켜져 있으면 돌아갈 목록이 런처의 것이다.
                    s.visible = !a.manager.is_available("launcher");
                }
                self.search(a);
            }
            PaletteIntent::Back | PaletteIntent::Close => {
                let mut s = self.state.lock();
                (s.visible, s.filling) = (false, None);
            }
            _ => {}
        }
        self.push(a);
    }

    pub fn is_filling(&self) -> bool {
        let s = self.state.lock();
        s.visible && s.filling.is_some()
    }

    /// 필수 인자가 있는 커맨드면 받는 화면으로 바꾸고 true (FR-CMD-011).
    pub fn ask_args(&self, a: &Arc<Agent>, id: &str) -> bool {
        let command = CommandId::new(id);
        let reg = a.dispatcher.registry();
        let Some(spec) = reg.get(&command).map(|e| &e.spec) else { return false };
        let pending: Vec<_> = spec.args.iter().filter(|x| x.required && x.default.is_none()).cloned().collect();
        if pending.is_empty() || a.dispatcher.availability(&command).is_err() {
            return false;
        }
        let title = a.localizer.render(&spec.title);
        {
            let mut s = self.state.lock();
            if !s.visible {
                self.generation.store(x_viewmodel::next_palette_epoch(), Ordering::SeqCst);
            }
            s.visible = true;
            s.query.clear();
            s.error = None;
            s.filling = Some(Filling { command, title, args: Default::default(), pending });
        }
        self.search(a);
        self.push(a);
        true
    }

    /// 입력한 글자나 고른 값을 인자로 받는다. 틀리면 이유를 보이고 그대로 둔다.
    async fn fill(&self, a: &Arc<Agent>, row: Option<String>) {
        let ready = {
            let mut s = self.state.lock();
            let typed = row.or_else(|| s.rows.get(s.selected).map(|r| r.id.clone())).unwrap_or_else(|| s.query.clone());
            let Some(f) = s.filling.as_mut() else { return };
            let spec = &f.pending[0];
            match x_core::args::parse_value(&spec.kind, typed.trim()).filter(|_| !typed.trim().is_empty()) {
                Some(v) => {
                    f.args.insert(spec.name.clone(), v.to_json());
                    f.pending.remove(0);
                    let done = f.pending.is_empty();
                    s.query.clear();
                    if done { s.filling.take() } else { None }
                }
                None => {
                    let label = a.localizer.render(&spec.label);
                    let t = x_i18n::LocalizedText::new("palette.bad_value").arg("arg", label);
                    s.error = Some(a.localizer.render(&t));
                    None
                }
            }
        };
        if let Some(f) = ready {
            self.state.lock().visible = false;
            self.push(a);
            self.run(a, f.command.as_str(), f.args.into()).await;
            return;
        }
        self.search(a);
        self.push(a);
    }

    /// 숨긴 채 실행하고, 실패하면 입력하던 그대로 다시 열어 이유를 보인다 (FR-CMD-031).
    async fn run(&self, a: &Arc<Agent>, cmd: &str, args: serde_json::Value) {
        let mut inv = x_core::Invocation::new(cmd, Origin::Palette);
        inv.args = a.args_from(cmd, args);
        inv.context.shows_errors = true;
        let began = std::time::Instant::now();
        let Err(e) = a.dispatcher.run(inv).await else { return };
        if e.needs_hud() {
            return;
        }
        // 한참 뒤에 실패했으면 하던 일 위로 팔레트를 띄우지 않고 HUD로 알린다.
        if self.state.lock().visible || began.elapsed() > REOPEN_WITHIN {
            return a.hud.show(&x_core::Feedback::warning("icon.warning", e.message()));
        }
        {
            let mut s = self.state.lock();
            s.visible = true;
            s.error = Some(a.localizer.render(&e.message()));
        }
        self.generation.store(x_viewmodel::next_palette_epoch(), Ordering::SeqCst);
        self.search(a);
        self.push(a);
    }

    fn search(&self, a: &Arc<Agent>) {
        let q = self.state.lock().query.clone();
        {
            let mut s = self.state.lock();
            if let Some(f) = &s.filling {
                let values = match &f.pending[0].kind {
                    ArgKind::Enum { values } => values.clone(),
                    ArgKind::Bool => vec!["true".into(), "false".into()],
                    _ => vec![],
                };
                let q = q.trim().to_lowercase();
                let row =
                    |v: String| RowVm { id: v.clone(), title: v, icon: "icon.command".into(), ..Default::default() };
                s.rows = values.into_iter().filter(|v| v.to_lowercase().contains(&q)).map(row).collect();
                s.selected = 0;
                return;
            }
        }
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
        let label = s.filling.as_ref().map(|f| a.localizer.render(&f.pending[0].label));
        let vm = PaletteVm {
            generation: g,
            visible: s.visible,
            query: s.query.clone(),
            placeholder: match label {
                Some(ref l) => l.clone(),
                None => a.localizer.text("palette.placeholder.commands"),
            },
            sections: vec![SectionVm {
                title: label.clone().unwrap_or_else(|| a.localizer.text("palette.source.command")),
                rows: s.rows.clone(),
            }],
            mode: match (&s.filling, label.clone()) {
                (Some(f), Some(arg_label)) => PaletteMode::Args { chip: f.title.clone(), arg_label },
                _ => PaletteMode::Root,
            },
            selected: s.selected as u32,
            total: s.rows.len() as u32,
            preview: None,
            footer: vec![HintVm { keys: "↵".into(), label: a.localizer.text("palette.hint.run") }],
            message: match &s.error {
                Some(e) => Some(e.clone()),
                None => (s.rows.is_empty() && s.filling.is_none()).then(|| a.localizer.text("palette.empty")),
            },
            actions: None,
            keep_on_blur: false,
            on_pointer_display: false,
            handoff: false,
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
