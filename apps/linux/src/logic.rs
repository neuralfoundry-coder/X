//! 셸의 계산. 화면 라이브러리와 OS를 모른다.

use std::ffi::OsString;

use serde_json::{Map, Value, json};
use x_viewmodel::overlay::*;

// ───────────── 드래그 스냅 (specs/02 §7) ─────────────

/// 누르고 있는 수식키.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub cmd: bool,
}

impl Held {
    pub fn any(self) -> bool {
        self != Self::default()
    }

    /// `other`가 누른 것을 모두 누르고 있는가.
    pub fn contains(self, o: Self) -> bool {
        (self.shift || !o.shift) && (self.ctrl || !o.ctrl) && (self.alt || !o.alt) && (self.cmd || !o.cmd)
    }

    fn all_named(self, names: &[String]) -> bool {
        !names.is_empty()
            && names.iter().all(|n| match n.as_str() {
                "shift" => self.shift,
                "ctrl" => self.ctrl,
                "alt" => self.alt,
                "cmd" => self.cmd,
                _ => false,
            })
    }
}

fn contains(r: &RectVm, (x, y): (i32, i32)) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

/// 코어가 미리 계산한 표를 포인터와 대조한다. 프레임마다 돌고 코어를 부르지 않는다.
#[derive(Debug, Default)]
pub struct ZoneTracker {
    table: ZoneTableVm,
    session: Option<DragSessionVm>,
    /// 머무르는 중인 영역과 들어온 시각 (ms).
    candidate: Option<(u16, u64)>,
    shown: Option<usize>,
    outlined: bool,
}

impl ZoneTracker {
    pub fn set_table(&mut self, t: ZoneTableVm) {
        *self = Self { table: t, ..Default::default() };
    }

    /// 표와 세대가 다르면 시작하지 않는다.
    pub fn begin(&mut self, s: DragSessionVm) -> bool {
        self.end();
        let ok = s.generation == self.table.generation;
        self.session = ok.then_some(s);
        ok
    }

    pub fn active(&self) -> bool {
        self.session.is_some()
    }

    pub fn end(&mut self) {
        (self.session, self.candidate, self.shown, self.outlined) = (None, None, None, false);
    }

    /// 그릴 것이 바뀌었으면 참.
    pub fn track(&mut self, at: (i32, i32), held: Held, now_ms: u64) -> bool {
        if self.session.is_none() {
            return false;
        }
        let before = (self.shown, self.outlined);
        let has_layer = self.table.zones.iter().any(|z| z.layer == LayerVm::Modifier);
        self.outlined = has_layer && held.all_named(&self.table.modifiers);
        let layer = if self.outlined { LayerVm::Modifier } else { LayerVm::Base };
        // 앞에 있는 영역이 이긴다.
        match self.table.zones.iter().position(|z| z.layer == layer && contains(&z.trigger, at)) {
            None => (self.candidate, self.shown) = (None, None),
            Some(i) => {
                let z = &self.table.zones[i];
                let since = match self.candidate {
                    Some((id, t)) if id == z.id => t,
                    _ => now_ms,
                };
                self.candidate = Some((z.id, since));
                let ready = now_ms.saturating_sub(since) >= u64::from(z.dwell_ms);
                if ready {
                    self.shown = Some(i);
                } else if self.shown != Some(i) {
                    self.shown = None;
                }
            }
        }
        before != (self.shown, self.outlined)
    }

    pub fn shown(&self) -> Option<&OverlayZoneVm> {
        self.table.zones.get(self.shown?)
    }

    pub fn outlines(&self) -> Vec<RectVm> {
        if !self.outlined {
            return Vec::new();
        }
        self.table.zones.iter().filter(|z| z.outline).map(|z| z.preview).collect()
    }

    pub fn motion(&self) -> &str {
        &self.table.motion
    }

    /// 버튼을 뗐다. 부를 커맨드와 인자.
    pub fn release(&mut self) -> Option<(String, Value)> {
        let s = self.session.take()?;
        let r = match self.shown() {
            Some(z) => (z.command.clone(), json!({"generation": s.generation, "zone": z.id})),
            None => (s.command, json!({"generation": s.generation})),
        };
        self.end();
        Some(r)
    }
}

// ───────────── 방사형 메뉴 ─────────────

/// 가운데에서 `(dx, dy)` 떨어진 곳의 항목. 항목은 오른쪽에서 시계 방향이다(y는 아래가 양수).
pub fn radial_pick(dx: f64, dy: f64, dead_zone: f64, items: &[RadialItemVm]) -> Option<usize> {
    if items.is_empty() || dx.hypot(dy) < dead_zone {
        return None;
    }
    let n = items.len() as f64;
    let i = (dy.atan2(dx) / std::f64::consts::TAU * n).round().rem_euclid(n) as usize % items.len();
    items[i].enabled.then_some(i)
}

// ───────────── 격자 편집기 ─────────────

type Px = (f64, f64, f64, f64);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    /// 누른 칸, 누른 곳, 새로 만들고 있는 영역.
    New {
        cell: (u8, u8),
        at: (f64, f64),
        zone: Option<usize>,
    },
    Edge {
        zone: usize,
        left: bool,
        right: bool,
        top: bool,
        bottom: bool,
    },
}

/// 칸 단위 영역의 편집 상태. 저장할 때 코어가 검증한다.
#[derive(Clone, Debug, Default)]
pub struct Grid {
    pub columns: u8,
    pub rows: u8,
    pub gap: f64,
    pub outer: f64,
    pub zones: Vec<[u8; 4]>,
    pub selected: Option<usize>,
    pub size: (f64, f64),
    drag: Option<Drag>,
}

/// 이만큼 끌어야 새 영역이다. 그보다 짧으면 고르기다.
const DRAG_START: f64 = 4.0;

impl Grid {
    pub fn new(vm: &GridEditorVm, size: (f64, f64)) -> Self {
        Self {
            columns: vm.columns.max(1),
            rows: vm.rows.max(1),
            gap: vm.gap.into(),
            outer: vm.gap_outer.into(),
            zones: vm.zones.clone(),
            selected: None,
            size,
            drag: None,
        }
    }

    /// 격자를 바꾼다. 밖으로 나간 부분은 자른다.
    pub fn resize(&mut self, columns: u8, rows: u8) {
        (self.columns, self.rows) = (columns.max(1), rows.max(1));
        let (c, r) = (self.columns, self.rows);
        self.zones.retain(|z| z[0] < c && z[1] < r);
        for z in &mut self.zones {
            z[2] = z[2].min(c - z[0]);
            z[3] = z[3].min(r - z[1]);
        }
        self.selected = self.selected.filter(|s| *s < self.zones.len());
        self.drag = None;
    }

    /// 영역의 화면 사각형 `(x, y, w, h)`.
    pub fn rect(&self, z: [u8; 4]) -> Px {
        let [c, r, w, h] = z.map(f64::from);
        let (cols, rows) = (f64::from(self.columns), f64::from(self.rows));
        let cw = (self.size.0 - self.outer * 2.0 - self.gap * (cols - 1.0)) / cols;
        let ch = (self.size.1 - self.outer * 2.0 - self.gap * (rows - 1.0)) / rows;
        (
            self.outer + c * (cw + self.gap),
            self.outer + r * (ch + self.gap),
            cw * w + self.gap * (w - 1.0),
            ch * h + self.gap * (h - 1.0),
        )
    }

    fn cell(&self, p: (f64, f64)) -> (u8, u8) {
        let at =
            |v: f64, size: f64, n: u8| ((v / size.max(1.0) * f64::from(n)) as i64).clamp(0, i64::from(n) - 1) as u8;
        (at(p.0, self.size.0, self.columns), at(p.1, self.size.1, self.rows))
    }

    pub fn press(&mut self, p: (f64, f64), handle: f64) {
        for (i, z) in self.zones.iter().enumerate().rev() {
            let (x, y, w, h) = self.rect(*z);
            let inside = p.0 >= x - handle && p.0 <= x + w + handle && p.1 >= y - handle && p.1 <= y + h + handle;
            let near = |a: f64, b: f64| (a - b).abs() <= handle;
            let (left, right, top, bottom) = (near(p.0, x), near(p.0, x + w), near(p.1, y), near(p.1, y + h));
            if inside && (left || right || top || bottom) {
                self.selected = Some(i);
                self.drag = Some(Drag::Edge { zone: i, left, right, top, bottom });
                return;
            }
        }
        self.selected = self.zones.iter().rposition(|z| {
            let (x, y, w, h) = self.rect(*z);
            p.0 >= x && p.0 < x + w && p.1 >= y && p.1 < y + h
        });
        self.drag = Some(Drag::New { cell: self.cell(p), at: p, zone: None });
    }

    /// 바뀌었으면 참.
    pub fn drag_to(&mut self, p: (f64, f64)) -> bool {
        let (c, r) = self.cell(p);
        match &mut self.drag {
            None => false,
            Some(Drag::New { cell: (c0, r0), at, zone }) => {
                if zone.is_none() && (p.0 - at.0).hypot(p.1 - at.1) < DRAG_START {
                    return false;
                }
                let z = [c.min(*c0), r.min(*r0), c.abs_diff(*c0) + 1, r.abs_diff(*r0) + 1];
                let i = *zone.get_or_insert_with(|| {
                    self.zones.push(z);
                    self.zones.len() - 1
                });
                self.zones[i] = z;
                self.selected = Some(i);
                true
            }
            Some(Drag::Edge { zone, left, right, top, bottom }) => {
                let Some(z) = self.zones.get_mut(*zone) else { return false };
                let old = *z;
                let pull = |start: &mut u8, len: &mut u8, to: u8, low: bool, high: bool| {
                    let end = *start + *len;
                    if low {
                        *start = to.min(end - 1);
                        *len = end - *start;
                    } else if high {
                        *len = (to + 1).saturating_sub(*start).max(1);
                    }
                };
                let [zc, zr, zw, zh] = z;
                pull(zc, zw, c, *left, *right);
                pull(zr, zh, r, *top, *bottom);
                *z != old
            }
        }
    }

    pub fn release(&mut self) {
        self.drag = None;
    }

    pub fn remove_selected(&mut self) {
        if let Some(i) = self.selected.take().filter(|i| *i < self.zones.len()) {
            self.zones.remove(i);
        }
    }

    /// 저장 커맨드의 `definition` (JSON 문자열).
    pub fn definition(&self, name: &str) -> String {
        json!({
            "name": name, "columns": self.columns, "rows": self.rows, "zones": self.zones,
            "gap": self.gap as i64, "gap_outer": self.outer as i64,
        })
        .to_string()
    }
}

// ───────────── 패널 타일 ─────────────

/// 타일 크기 `(칸, 줄)`를 왼쪽 위부터 빈칸에 채운다 (FR-CMD-061). `(열, 행, 칸, 줄)`.
pub fn place_tiles(sizes: &[(u8, u8)], columns: usize) -> Vec<(usize, usize, usize, usize)> {
    let mut used = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (w, h) in sizes {
        let (w, h) = (usize::from(*w).clamp(1, columns), usize::from(*h).max(1));
        let cells = |c: usize, r: usize| (r..r + h).flat_map(move |y| (c..c + w).map(move |x| (x, y)));
        let at = (0..)
            .map(|i| (i % columns, i / columns))
            .find(|(c, r)| c + w <= columns && cells(*c, *r).all(|k| !used.contains(&k)));
        let (c, r) = at.unwrap_or_default();
        used.extend(cells(c, r));
        out.push((c, r, w, h));
    }
    out
}

// ───────────── URL ─────────────

/// `x://`로 온 요청.
#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    /// `x://run/<커맨드>?k=v` (FR-CMD-014)
    Run { command: String, args: Value },
    /// `x://settings/<경로>` (FR-SET-052)
    Settings { path: String },
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `x-agent --files <동작> <파일…>`. 파일 관리자의 메뉴가 부른다 (FR-ARC-080).
/// 어떤 동작이 되는지는 압축 모듈이 가린다.
pub fn file_action(args: &[OsString]) -> Option<(&str, &[OsString])> {
    match args {
        [_, flag, action, paths @ ..] if flag == "--files" && !paths.is_empty() => Some((action.to_str()?, paths)),
        _ => None,
    }
}

pub fn parse_link(url: &str) -> Option<Link> {
    let rest = url.strip_prefix("x://")?.split('#').next()?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (host, path) = path.split_once('/').unwrap_or((path, ""));
    let path = decode(path.trim_matches('/'));
    match host {
        "run" if !path.is_empty() => {
            let args: Map<String, Value> = query
                .split('&')
                .filter(|p| !p.is_empty())
                .map(|p| p.split_once('=').unwrap_or((p, "")))
                .map(|(k, v)| (decode(k), Value::String(decode(v))))
                .collect();
            Some(Link::Run { command: path, args: Value::Object(args) })
        }
        // `x://settings/search?q=말`은 찾는 말을 함께 넘긴다.
        "settings" => {
            let q = query.split('&').find_map(|p| p.strip_prefix("q=")).filter(|_| path == "search");
            Some(Link::Settings { path: q.map_or(path.clone(), |q| format!("search?q={}", decode(q))) })
        }
        _ => None,
    }
}

// ───────────── 설정 값 ─────────────

/// TOML 문자열 리터럴.
pub fn toml_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 쉼표로 나눈 글 → TOML 배열.
pub fn toml_list(s: &str) -> String {
    let items: Vec<String> = s.split(',').map(str::trim).filter(|v| !v.is_empty()).map(toml_string).collect();
    format!("[{}]", items.join(", "))
}

/// 정수 단위면 소수점 없이 쓴다.
pub fn number(v: f64, step: f64) -> String {
    if step.fract() == 0.0 && v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v}") }
}

// ───────────── 아이콘 ─────────────

/// 의미 아이콘 이름 → freedesktop 상징 아이콘. 없으면 접두어 단위로 가장 가까운 것을 쓴다.
/// 앞에 있는 것부터 테마에 있는 것을 고른다.
pub fn icon_names(name: &str) -> &'static [&'static str] {
    let mut n = name;
    loop {
        if let Some((_, v)) = ICONS.iter().find(|(k, _)| *k == n) {
            return v;
        }
        match n.rsplit_once('.') {
            Some((head, _)) if head != "icon" => n = head,
            _ => return &["application-x-executable-symbolic"],
        }
    }
}

const ICONS: &[(&str, &[&str])] = &[
    ("icon.app", &["application-x-executable-symbolic"]),
    ("icon.x", &["view-app-grid-symbolic"]),
    ("icon.command", &["system-run-symbolic"]),
    ("icon.command.undo", &["edit-undo-symbolic"]),
    ("icon.window", &["focus-windows-symbolic"]),
    ("icon.window.maximize", &["window-maximize-symbolic"]),
    ("icon.window.center", &["view-fullscreen-symbolic"]),
    ("icon.window.restore", &["window-restore-symbolic"]),
    ("icon.window.display", &["video-display-symbolic"]),
    ("icon.window.quarter", &["view-grid-symbolic"]),
    ("icon.window.third", &["view-dual-symbolic"]),
    ("icon.window.snap-left", &["go-previous-symbolic"]),
    ("icon.window.snap-right", &["go-next-symbolic"]),
    ("icon.window.snap-top", &["go-up-symbolic"]),
    ("icon.window.snap-bottom", &["go-down-symbolic"]),
    ("icon.window.left-half", &["go-previous-symbolic"]),
    ("icon.window.right-half", &["go-next-symbolic"]),
    ("icon.window.top-half", &["go-up-symbolic"]),
    ("icon.window.bottom-half", &["go-down-symbolic"]),
    ("icon.window.top-left", &["go-top-symbolic"]),
    ("icon.window.top-right", &["go-top-symbolic"]),
    ("icon.window.bottom-left", &["go-bottom-symbolic"]),
    ("icon.window.bottom-right", &["go-bottom-symbolic"]),
    ("icon.window.zone", &["view-grid-symbolic"]),
    ("icon.window.layout-save", &["document-save-symbolic"]),
    ("icon.window.layout-apply", &["view-restore-symbolic"]),
    ("icon.power", &["battery-full-charging-symbolic"]),
    ("icon.power.awake", &["weather-clear-symbolic"]),
    ("icon.power.awake-off", &["weather-clear-night-symbolic"]),
    ("icon.power.battery", &["battery-good-symbolic"]),
    ("icon.power.charge-reset", &["edit-undo-symbolic"]),
    ("icon.menubar", &["view-more-horizontal-symbolic"]),
    ("icon.input", &["input-mouse-symbolic"]),
    ("icon.monitor", &["utilities-system-monitor-symbolic", "power-profile-performance-symbolic"]),
    ("icon.monitor.cpu", &["power-profile-performance-symbolic"]),
    ("icon.monitor.fan", &["weather-windy-symbolic"]),
    ("icon.monitor.power", &["ac-adapter-symbolic"]),
    ("icon.monitor.history", &["document-open-recent-symbolic"]),
    ("icon.monitor.memory", &["media-flash-symbolic"]),
    ("icon.monitor.network", &["network-transmit-receive-symbolic", "network-wired-symbolic"]),
    ("icon.monitor.disk", &["drive-harddisk-symbolic"]),
    ("icon.monitor.battery", &["battery-good-symbolic"]),
    ("icon.monitor.temperature", &["temperature-symbolic", "weather-severe-alert-symbolic"]),
    ("icon.monitor.process", &["view-list-symbolic"]),
    ("icon.monitor.files", &["folder-saved-search-symbolic", "system-search-symbolic"]),
    ("icon.folder", &["folder-symbolic"]),
    ("icon.monitor.alert", &["preferences-system-notifications-symbolic"]),
    ("icon.launcher", &["system-search-symbolic"]),
    ("icon.launcher.clipboard", &["edit-paste-symbolic"]),
    ("icon.launcher.calculator", &["accessories-calculator-symbolic"]),
    ("icon.launcher.file", &["text-x-generic-symbolic"]),
    ("icon.launcher.folder", &["folder-symbolic"]),
    ("icon.launcher.web", &["web-browser-symbolic"]),
    ("icon.settings", &["preferences-system-symbolic"]),
    ("icon.context", &["applications-engineering-symbolic"]),
    ("icon.context.profile", &["avatar-default-symbolic"]),
    ("icon.context.log", &["view-list-symbolic"]),
    ("icon.capture", &["camera-photo-symbolic"]),
    ("icon.capture.area", &["edit-select-symbolic", "selection-mode-symbolic"]),
    ("icon.capture.screen", &["video-display-symbolic"]),
    ("icon.capture.window", &["focus-windows-symbolic"]),
    ("icon.capture.scroll", &["view-continuous-symbolic"]),
    ("icon.capture.record", &["media-record-symbolic"]),
    ("icon.capture.pause", &["media-playback-pause-symbolic"]),
    ("icon.capture.stop", &["media-playback-stop-symbolic"]),
    ("icon.capture.color", &["color-select-symbolic"]),
    ("icon.capture.ruler", &["document-page-setup-symbolic"]),
    ("icon.capture.text", &["insert-text-symbolic"]),
    ("icon.capture.copy", &["edit-copy-symbolic"]),
    ("icon.capture.save", &["document-save-symbolic"]),
    ("icon.capture.edit", &["document-edit-symbolic"]),
    ("icon.capture.pin", &["view-pin-symbolic"]),
    ("icon.capture.pin-off", &["view-conceal-symbolic"]),
    ("icon.capture.close", &["window-close-symbolic"]),
    ("icon.capture.upload", &["document-send-symbolic"]),
    ("icon.capture.reveal", &["folder-open-symbolic", "folder-symbolic"]),
    ("icon.capture.history", &["document-open-recent-symbolic"]),
    ("icon.capture.keep", &["bookmark-new-symbolic"]),
    ("icon.capture.repeat", &["view-refresh-symbolic"]),
    ("icon.capture.redo", &["edit-redo-symbolic"]),
    ("icon.capture.undo", &["edit-undo-symbolic"]),
    ("icon.capture.plus", &["zoom-in-symbolic"]),
    ("icon.capture.minus", &["zoom-out-symbolic"]),
    ("icon.capture.bold", &["format-text-bold-symbolic"]),
    ("icon.capture.fill", &["media-playback-stop-symbolic"]),
    ("icon.capture.front", &["go-top-symbolic"]),
    ("icon.capture.back", &["go-bottom-symbolic"]),
    ("icon.capture.duplicate", &["edit-copy-symbolic"]),
    ("icon.capture.redact", &["edit-find-replace-symbolic"]),
    ("icon.archive", &["package-x-generic-symbolic"]),
    ("icon.archive.lock", &["system-lock-screen-symbolic"]),
    ("icon.archive.link", &["insert-link-symbolic"]),
    ("icon.system", &["computer-symbolic"]),
    ("icon.system.lock", &["system-lock-screen-symbolic"]),
    ("icon.system.sleep", &["weather-clear-night-symbolic"]),
    ("icon.system.mute", &["audio-volume-muted-symbolic"]),
    ("icon.system.restart", &["system-reboot-symbolic"]),
    ("icon.system.shutdown", &["system-shutdown-symbolic"]),
    ("icon.system.logout", &["system-log-out-symbolic"]),
    ("icon.system.trash", &["user-trash-symbolic"]),
    ("icon.warning", &["dialog-warning-symbolic"]),
    ("icon.error", &["dialog-error-symbolic"]),
    ("icon.success", &["object-select-symbolic"]),
    ("icon.info", &["dialog-information-symbolic"]),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_cmd_061_tiles_fill_the_first_gap() {
        let p = place_tiles(&[(2, 1), (2, 2), (1, 1), (1, 1), (9, 0)], 3);
        assert_eq!(p, [(0, 0, 2, 1), (0, 1, 2, 2), (2, 0, 1, 1), (2, 1, 1, 1), (0, 3, 3, 1)]);
    }

    fn r(x: i32, y: i32, w: i32, h: i32) -> RectVm {
        RectVm { x, y, w, h }
    }

    fn zone(id: u16, layer: LayerVm, trigger: RectVm, dwell_ms: u16) -> OverlayZoneVm {
        let command = "window.snap.commit".to_string();
        OverlayZoneVm {
            id,
            layer,
            trigger,
            preview: r(0, 0, 50, 50),
            dwell_ms,
            outline: true,
            label: String::new(),
            command,
        }
    }

    fn table() -> ZoneTableVm {
        ZoneTableVm {
            generation: 3,
            zones: vec![
                zone(1, LayerVm::Base, r(0, 0, 10, 100), 0),
                zone(2, LayerVm::Base, r(0, 0, 100, 10), 100),
                zone(9, LayerVm::Modifier, r(0, 0, 100, 100), 0),
            ],
            modifiers: vec!["shift".into()],
            motion: "system".into(),
        }
    }

    fn session(generation: u64) -> DragSessionVm {
        DragSessionVm { generation, phase: SessionPhase::Begin, command: "window.snap.cancel".into() }
    }

    #[test]
    fn fr_win_032_drag_overlay_follows_the_table() {
        let mut t = ZoneTracker::default();
        t.set_table(table());
        assert!(!t.begin(session(2)), "옛 세대는 무시한다");
        assert!(!t.track((5, 5), Held::default(), 0));
        assert!(t.begin(session(3)));
        assert!(t.track((5, 5), Held::default(), 0));
        assert_eq!(t.shown().unwrap().id, 1, "앞에 있는 영역이 이긴다");
        assert!(!t.track((5, 6), Held::default(), 1), "같은 영역이면 다시 그리지 않는다");
        // 머무름이 필요한 영역.
        assert!(t.track((50, 5), Held::default(), 10));
        assert!(t.shown().is_none());
        assert!(!t.track((51, 5), Held::default(), 109));
        assert!(t.track((52, 5), Held::default(), 110));
        assert_eq!(t.shown().unwrap().id, 2);
        // 수식키 레이어.
        let shift = Held { shift: true, ..Default::default() };
        assert!(t.track((52, 5), shift, 111));
        assert_eq!((t.shown().unwrap().id, t.outlines().len()), (9, 3));
        let (cmd, args) = t.release().unwrap();
        assert_eq!((cmd.as_str(), args), ("window.snap.commit", json!({"generation": 3, "zone": 9})));
        assert!(t.release().is_none() && t.outlines().is_empty());
        // 영역 밖에서 놓으면 세션의 커맨드.
        t.begin(session(3));
        t.track((90, 90), Held::default(), 0);
        assert_eq!(t.release().unwrap(), ("window.snap.cancel".into(), json!({"generation": 3})));
    }

    #[test]
    fn radial_items_go_clockwise_from_the_right() {
        let item = |enabled| RadialItemVm { title: String::new(), icon: String::new(), preview: None, enabled };
        let mut items = vec![item(true); 8];
        items[4] = item(false);
        let pick = |x, y| radial_pick(x, y, 20.0, &items);
        assert_eq!(pick(5.0, 5.0), None);
        assert_eq!([pick(50.0, 0.0), pick(50.0, 50.0), pick(0.0, 50.0)], [Some(0), Some(1), Some(2)]);
        assert_eq!([pick(0.0, -50.0), pick(50.0, -1.0), pick(-50.0, 0.0)], [Some(6), Some(0), None]);
        assert_eq!(radial_pick(50.0, 0.0, 1.0, &[]), None);
    }

    fn grid() -> Grid {
        Grid { columns: 4, rows: 2, size: (400.0, 200.0), ..Default::default() }
    }

    #[test]
    fn grid_editor_draws_resizes_and_clips() {
        let mut g = grid();
        g.press((10.0, 10.0), 8.0);
        assert!(!g.drag_to((12.0, 11.0)), "누르기만 하면 만들지 않는다");
        assert!(g.drag_to((150.0, 150.0)));
        g.release();
        assert_eq!(g.zones, [[0, 0, 2, 2]]);
        // 오른쪽 가장자리를 끌어 넓힌다.
        g.press((200.0, 100.0), 8.0);
        g.drag_to((350.0, 100.0));
        g.release();
        assert_eq!(g.zones, [[0, 0, 4, 2]]);
        // 왼쪽을 끝 너머로 끌어도 한 칸은 남는다.
        g.press((0.0, 100.0), 8.0);
        g.drag_to((399.0, 100.0));
        g.release();
        assert_eq!(g.zones, [[3, 0, 1, 2]]);
        g.zones.push([0, 0, 3, 1]);
        g.resize(2, 1);
        assert_eq!(g.zones, [[0, 0, 2, 1]]);
        g.press((100.0, 100.0), 8.0);
        g.release();
        assert_eq!(g.selected, Some(0));
        let v: Value = serde_json::from_str(&g.definition("내 \"격자\"")).unwrap();
        assert_eq!((&v["name"], &v["zones"]), (&json!("내 \"격자\""), &json!([[0, 0, 2, 1]])));
        g.remove_selected();
        assert!(g.zones.is_empty());
    }

    #[test]
    fn fr_cmd_014_links_become_commands() {
        let l = parse_link("x://run/window.left-half?name=%ED%95%9C%20%EA%B8%80&flag").unwrap();
        let args = json!({"name": "한 글", "flag": ""});
        assert_eq!(l, Link::Run { command: "window.left-half".into(), args });
        assert_eq!(parse_link("x://settings/window/gap"), Some(Link::Settings { path: "window/gap".into() }));
        assert_eq!(
            parse_link("x://settings/search?q=%ED%95%9C+a"),
            Some(Link::Settings { path: format!("search?q={}", decode("%ED%95%9C+a")) })
        );
        assert_eq!(parse_link("x://settings"), Some(Link::Settings { path: String::new() }));
        for bad in ["x://run/", "https://run/a", "x://other/a", "x:run/a", ""] {
            assert_eq!(parse_link(bad), None, "{bad}");
        }
        // 깨진 % 표기는 그대로 둔다.
        assert_eq!(parse_link("x://settings/a%zz%4"), Some(Link::Settings { path: "a%zz%4".into() }));
    }

    #[test]
    fn values_become_toml() {
        assert_eq!(toml_string("a\"b\\c\n\u{1}"), "\"a\\\"b\\\\c\\n\\u0001\"");
        assert_eq!(toml_list(" a, b ,,"), "[\"a\", \"b\"]");
        assert_eq!([number(8.0, 1.0), number(1.5, 0.1), number(2.0, 0.5)], ["8", "1.5", "2"]);
    }

    #[test]
    fn icons_fall_back_to_the_nearest_name() {
        assert_eq!(icon_names("icon.window.quarter.first"), ["view-grid-symbolic"]);
        assert_eq!(icon_names("icon.unknown.thing"), ["application-x-executable-symbolic"]);
        assert_eq!(icon_names(""), ["application-x-executable-symbolic"]);
    }
}
