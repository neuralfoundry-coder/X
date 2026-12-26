//! 단축키 표기, 기본 배정표, `keymap.toml` 해석 (specs/10 §6, §8.7).

use std::collections::{BTreeMap, HashMap};

use x_core::CommandId;
use x_i18n::LocalizedText;
use x_pal::input::{Chord, Key, Mods};
use x_pal::{KeyLayout, OsKind, SystemShortcut};

/// `Mod`, `Mod2`의 실제 조합 (specs/00 표).
pub fn mod_mods(os: OsKind) -> Mods {
    match os {
        OsKind::Macos => Mods::CTRL | Mods::ALT,
        _ => Mods::CTRL | Mods::ALT,
    }
}

pub fn mod2_mods(os: OsKind) -> Mods {
    mod_mods(os) | Mods::SHIFT
}

/// 마우스 버튼 조합 (FR-CMD-019). 3(가운데)–9만 배정할 수 있고 입력 모듈이 켜져 있을 때만 동작한다.
pub use x_pal::input::MouseChord;

/// `Mod+Mouse4` 해석.
pub fn parse_mouse_chord(s: &str, os: OsKind) -> Option<MouseChord> {
    let (mods, button) = match s.trim().rsplit_once('+') {
        Some((m, b)) => (m, b),
        None => ("", s.trim()),
    };
    let button = button.trim().to_ascii_lowercase().strip_prefix("mouse")?.parse().ok()?;
    if !(3..=9).contains(&button) {
        return None;
    }
    // 수식키 해석은 키보드와 같다.
    let mods = if mods.is_empty() { Mods::NONE } else { parse_chord(&format!("{mods}+A"), os)?.mods };
    Some(MouseChord { mods, button })
}

pub fn format_mouse_config(c: &MouseChord) -> String {
    let k = format_chord_config(&Chord { mods: c.mods, key: Key::A });
    format!("{}Mouse{}", &k[..k.len() - 1], c.button)
}

/// 트랙패드 쓸기 (FR-CMD-019). `Swipe3Left`처럼 손가락 수(3–5)와 방향을 적는다. 입력 모듈이 켜져 있을 때만 동작한다.
pub use x_pal::touch::{SwipeChord, SwipeDir};

const SWIPES: [(&str, SwipeDir); 4] =
    [("up", SwipeDir::Up), ("down", SwipeDir::Down), ("left", SwipeDir::Left), ("right", SwipeDir::Right)];

/// `Mod+Swipe3Left` 해석.
pub fn parse_swipe_chord(s: &str, os: OsKind) -> Option<SwipeChord> {
    use x_pal::touch::{MAX_FINGERS, MIN_FINGERS};
    let (mods, name) = s.trim().rsplit_once('+').unwrap_or(("", s.trim()));
    let name = name.trim().to_ascii_lowercase();
    let mut rest = name.strip_prefix("swipe")?.chars();
    let fingers = rest.next()?.to_digit(10)? as u8;
    let (_, dir) = SWIPES.into_iter().find(|(n, _)| *n == rest.as_str())?;
    let mods = if mods.is_empty() { Mods::NONE } else { parse_chord(&format!("{mods}+A"), os)?.mods };
    (MIN_FINGERS..=MAX_FINGERS).contains(&fingers).then_some(SwipeChord { mods, fingers, dir })
}

pub fn format_swipe_config(c: &SwipeChord) -> String {
    let k = format_chord_config(&Chord { mods: c.mods, key: Key::A });
    format!("{}Swipe{}{:?}", &k[..k.len() - 1], c.fingers, c.dir)
}

/// `Mod+Left`, `Cmd+Shift+4`, `⌥Space`, `Alt+Space` 해석.
pub fn parse_chord(s: &str, os: OsKind) -> Option<Chord> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // 기호 수식키 (⌘⌃⌥⇧) 접두
    let mut mods = Mods::NONE;
    let mut rest = s;
    loop {
        let mut chars = rest.chars();
        let m = match chars.next() {
            Some('⌘') => Mods::CMD,
            Some('⌃') => Mods::CTRL,
            Some('⌥') => Mods::ALT,
            Some('⇧') => Mods::SHIFT,
            _ => break,
        };
        mods = mods | m;
        rest = chars.as_str();
    }
    let parts: Vec<&str> = rest.split('+').map(str::trim).collect();
    // "Mod++" 같은 '+' 키
    let (mod_parts, key_part) = if rest.ends_with("++") {
        (&parts[..parts.len() - 2], "+")
    } else {
        let (k, m) = parts.split_last()?;
        (m, *k)
    };
    for p in mod_parts {
        mods = mods
            | match p.to_ascii_lowercase().as_str() {
                "mod" => mod_mods(os),
                "mod2" => mod2_mods(os),
                "cmd" | "command" | "super" | "win" | "meta" => Mods::CMD,
                "ctrl" | "control" => Mods::CTRL,
                "alt" | "option" | "opt" => Mods::ALT,
                "shift" => Mods::SHIFT,
                _ => return None,
            };
    }
    let key = Key::parse(key_part)?;
    if key.is_modifier() {
        return None;
    }
    Some(Chord { mods, key })
}

/// 설정 파일 표기로 (항상 수식키 이름으로 적는다).
pub fn format_chord_config(c: &Chord) -> String {
    let mut s = String::new();
    for (m, n) in [(Mods::CMD, "Cmd"), (Mods::CTRL, "Ctrl"), (Mods::ALT, "Alt"), (Mods::SHIFT, "Shift")] {
        if c.mods.contains(m) {
            s.push_str(n);
            s.push('+');
        }
    }
    s.push_str(&c.key.name());
    s
}

/// 화면 표시용 (`⌃⌥←`, `Ctrl+Alt+Left`).
pub fn format_chord_display(c: &Chord, os: OsKind) -> String {
    let key = match c.key {
        Key::Left => "←".to_string(),
        Key::Right => "→".to_string(),
        Key::Up => "↑".to_string(),
        Key::Down => "↓".to_string(),
        Key::Enter => {
            if os == OsKind::Macos {
                "↩".to_string()
            } else {
                "Enter".to_string()
            }
        }
        Key::Backspace => {
            if os == OsKind::Macos {
                "⌫".to_string()
            } else {
                "Backspace".to_string()
            }
        }
        Key::Space => "Space".to_string(),
        Key::Escape => "Esc".to_string(),
        k => k.name(),
    };
    if os == OsKind::Macos {
        let mut s = String::new();
        for (m, n) in [(Mods::CTRL, "⌃"), (Mods::ALT, "⌥"), (Mods::SHIFT, "⇧"), (Mods::CMD, "⌘")] {
            if c.mods.contains(m) {
                s.push_str(n);
            }
        }
        s + &key
    } else {
        let mut parts = Vec::new();
        for (m, n) in [(Mods::CTRL, "Ctrl"), (Mods::ALT, "Alt"), (Mods::SHIFT, "Shift"), (Mods::CMD, "Win")] {
            if c.mods.contains(m) {
                parts.push(n.to_string());
            }
        }
        parts.push(key);
        parts.join("+")
    }
}

/// 기본 단축키 배정표 (specs/10 §6 원본). 이 표에서만 관리한다.
pub const DEFAULT_BINDINGS: &[(&str, &str)] = &[
    ("launcher.palette.toggle", "Alt+Space"),
    ("launcher.clipboard.show", "Mod+V"),
    ("window.snap.left-half", "Mod+Left"),
    ("window.snap.right-half", "Mod+Right"),
    ("window.snap.top-half", "Mod+Up"),
    ("window.snap.bottom-half", "Mod+Down"),
    ("window.snap.top-left", "Mod+U"),
    ("window.snap.top-right", "Mod+I"),
    ("window.snap.bottom-left", "Mod+J"),
    ("window.snap.bottom-right", "Mod+K"),
    ("window.snap.first-third", "Mod+D"),
    ("window.snap.center-third", "Mod+F"),
    ("window.snap.last-third", "Mod+G"),
    ("window.snap.first-two-thirds", "Mod+E"),
    ("window.snap.last-two-thirds", "Mod+T"),
    ("window.snap.maximize", "Mod+Enter"),
    ("window.snap.center", "Mod+C"),
    ("window.snap.restore", "Mod+Backspace"),
    ("window.display.previous", "Mod2+Left"),
    ("window.display.next", "Mod2+Right"),
    ("window.radial.show", "Mod+Space"),
    ("menubar.hidden.toggle", "Mod+B"),
    ("power.awake.toggle", "Mod+A"),
    ("capture.screenshot.area", "Mod+1"),
    ("capture.screenshot.window", "Mod+2"),
    ("capture.screenshot.screen", "Mod+3"),
    ("capture.record.toggle", "Mod+4"),
    ("capture.text.recognize", "Mod+5"),
    ("monitor.panel.toggle", "Mod+M"),
    ("settings.window.open", "Mod+,"),
    ("command.history.undo", "Mod+Z"),
    ("command.history.repeat", "Mod+."),
    ("command.keymap.show", "Mod+/"),
];

/// macOS에서만 덮어쓰는 기본 배정. 여러 개면 모두 배정한다.
/// 정렬과 창 이동은 AutoAlignPanels, 6분할과 디스플레이는 Magnet의 조합을 그대로 쓴다.
pub const MAC_BINDINGS: &[(&str, &[&str])] = &[
    ("window.align.grid", &["Ctrl+Shift+P"]),
    ("window.align.columns", &["Ctrl+Shift+H"]),
    ("window.align.rows", &["Ctrl+Shift+V"]),
    ("window.align.stack", &["Ctrl+Shift+F"]),
    ("window.align.last", &["Ctrl+Shift+L"]),
    ("window.align.restore", &["Ctrl+Shift+Z"]),
    ("window.align.next-display", &["Ctrl+Shift+D"]),
    ("window.align.all-grid", &["Ctrl+Shift+Cmd+P"]),
    ("window.align.all-columns", &["Ctrl+Shift+Cmd+H"]),
    ("window.align.all-rows", &["Ctrl+Shift+Cmd+V"]),
    ("window.align.by-app", &["Ctrl+Shift+S"]),
    ("window.focus.left", &["Ctrl+Shift+Left"]),
    ("window.focus.right", &["Ctrl+Shift+Right"]),
    ("window.focus.up", &["Ctrl+Shift+Up"]),
    ("window.focus.down", &["Ctrl+Shift+Down"]),
    ("window.focus.slot-1", &["Ctrl+Alt+1"]),
    ("window.focus.slot-2", &["Ctrl+Alt+2"]),
    ("window.focus.slot-3", &["Ctrl+Alt+3"]),
    ("window.focus.slot-4", &["Ctrl+Alt+4"]),
    ("window.focus.read", &["Ctrl+Shift+R"]),
    ("window.focus.where", &["Ctrl+Shift+W"]),
    ("window.snap.center-two-thirds", &["Ctrl+Alt+R"]),
    ("window.snap.top-left-sixth", &["Ctrl+Alt+Cmd+U"]),
    ("window.snap.top-center-sixth", &["Ctrl+Alt+Cmd+I"]),
    ("window.snap.top-right-sixth", &["Ctrl+Alt+Cmd+O"]),
    ("window.snap.bottom-left-sixth", &["Ctrl+Alt+Cmd+J"]),
    ("window.snap.bottom-center-sixth", &["Ctrl+Alt+Cmd+K"]),
    ("window.snap.bottom-right-sixth", &["Ctrl+Alt+Cmd+L"]),
    ("window.snap.row-1", &["Ctrl+Alt+Cmd+1"]),
    ("window.snap.row-2", &["Ctrl+Alt+Cmd+2"]),
    ("window.snap.row-3", &["Ctrl+Alt+Cmd+3"]),
    ("window.snap.row-4", &["Ctrl+Alt+Cmd+4"]),
    ("window.display.previous", &["Ctrl+Alt+Cmd+Left", "Mod2+Left"]),
    ("window.display.next", &["Ctrl+Alt+Cmd+Right", "Mod2+Right"]),
    // 창 번호와 겹쳐 캡처를 옮긴다.
    ("capture.screenshot.area", &["Ctrl+Shift+1"]),
    ("capture.screenshot.window", &["Ctrl+Shift+2"]),
    ("capture.screenshot.screen", &["Ctrl+Shift+3"]),
    ("capture.record.toggle", &["Ctrl+Shift+4"]),
    ("capture.text.recognize", &["Ctrl+Shift+5"]),
];

/// 이 OS의 기본 배정.
pub fn default_bindings(os: OsKind) -> BTreeMap<&'static str, Vec<&'static str>> {
    let mut m: BTreeMap<_, _> = DEFAULT_BINDINGS.iter().map(|(c, k)| (*c, vec![*k])).collect();
    if os == OsKind::Macos {
        m.extend(MAC_BINDINGS.iter().map(|(c, k)| (*c, k.to_vec())));
    }
    m
}

/// 런처가 꺼져 있을 때 팔레트 단축키가 향하는 커맨드 (specs/10 §6).
pub const PALETTE_FALLBACK: &str = "command.palette.toggle";

/// 비상 해제 예약 조합에 쓰이는 키는 배정할 수 없다 (Shift+Esc 계열).
pub fn is_reserved(c: &Chord) -> bool {
    c.key == Key::Escape && c.mods.contains(Mods::SHIFT)
}

/// 앱별 예외 (FR-CMD-024).
#[derive(Clone, Debug, PartialEq)]
pub struct Exception {
    pub apps: Vec<String>,
    /// `None`이면 모든 단축키.
    pub passthrough: Vec<Option<Chord>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum KeymapIssue {
    /// 같은 조합이 여러 커맨드에 배정됨 (FR-CMD-021).
    Duplicate {
        chord: String,
        commands: Vec<String>,
    },
    Unparsable {
        command: String,
        value: String,
    },
    Reserved {
        command: String,
        value: String,
    },
}

/// 유효 단축키 표.
#[derive(Clone, Debug, Default)]
pub struct Keymap {
    pub bindings: BTreeMap<CommandId, Vec<Chord>>,
    /// 순차 단축키: 첫 조합 → 다음 키 → 커맨드 (FR-CMD-018).
    pub sequences: BTreeMap<Chord, BTreeMap<Key, CommandId>>,
    /// 마우스 버튼 배정. 입력 모듈이 켜져 있을 때만 유효하다.
    pub mouse: BTreeMap<CommandId, Vec<MouseChord>>,
    /// 트랙패드 쓸기 배정. 조건은 마우스와 같다.
    pub swipes: BTreeMap<CommandId, Vec<SwipeChord>>,
    pub aliases: BTreeMap<String, CommandId>,
    pub exceptions: Vec<Exception>,
    pub issues: Vec<KeymapIssue>,
    /// 문자 기준일 때의 자판 배열. 훅에 넘길 때만 물리 키로 바꾼다.
    pub layout: KeyLayout,
}

/// 키나 이름으로 찾은 결과 (FR-CMD-020).
#[derive(Clone, Debug, PartialEq)]
pub struct KeymapHit {
    pub command: CommandId,
    pub chord: Chord,
    /// 순차 단축키면 둘째 키.
    pub then: Option<Key>,
}

impl Keymap {
    /// 기본 배정 + `keymap.toml` (`[os.<os>.bindings]` 포함).
    /// `launcher_enabled`가 false면 팔레트 단축키를 최소 팔레트로 돌린다.
    pub fn build(file: &toml::Table, os: OsKind, launcher_enabled: bool) -> Keymap {
        let mut km = Keymap::default();
        let mut raw: BTreeMap<String, Vec<String>> = default_bindings(os)
            .into_iter()
            .map(|(c, k)| (c.into(), k.into_iter().map(String::from).collect()))
            .collect();
        let mut overlay = |t: Option<&toml::Value>| {
            if let Some(toml::Value::Table(b)) = t {
                for (cmd, v) in b {
                    let vals: Vec<String> = match v {
                        toml::Value::String(s) if s.is_empty() => vec![],
                        toml::Value::String(s) => vec![s.clone()],
                        toml::Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
                        _ => continue,
                    };
                    raw.insert(cmd.clone(), vals);
                }
            }
        };
        overlay(file.get("bindings"));
        overlay(file.get("os").and_then(|o| o.get(os.config_key())).and_then(|o| o.get("bindings")));
        if !launcher_enabled && let Some(v) = raw.remove("launcher.palette.toggle") {
            raw.entry(PALETTE_FALLBACK.to_string()).or_default().extend(v);
        }
        let mut by_chord: HashMap<Chord, Vec<String>> = HashMap::new();
        let mut by_mouse: BTreeMap<MouseChord, Vec<String>> = BTreeMap::new();
        let mut by_swipe: BTreeMap<SwipeChord, Vec<String>> = BTreeMap::new();
        for (cmd, vals) in raw {
            let mut chords = Vec::new();
            for v in vals {
                if let Some(m) = parse_mouse_chord(&v, os) {
                    by_mouse.entry(m).or_default().push(cmd.clone());
                    km.mouse.entry(CommandId::new(&cmd)).or_default().push(m);
                    continue;
                }
                if let Some(m) = parse_swipe_chord(&v, os) {
                    by_swipe.entry(m).or_default().push(cmd.clone());
                    km.swipes.entry(CommandId::new(&cmd)).or_default().push(m);
                    continue;
                }
                match parse_chord(&v, os) {
                    Some(c) if is_reserved(&c) => {
                        km.issues.push(KeymapIssue::Reserved { command: cmd.clone(), value: v })
                    }
                    Some(c) => {
                        by_chord.entry(c).or_default().push(cmd.clone());
                        chords.push(c);
                    }
                    None => km.issues.push(KeymapIssue::Unparsable { command: cmd.clone(), value: v }),
                }
            }
            if !chords.is_empty() {
                km.bindings.insert(CommandId::new(cmd), chords);
            }
        }
        for (first, nexts) in file.get("chords").and_then(|v| v.as_table()).into_iter().flatten() {
            let Some(chord) = parse_chord(first, os).filter(|c| !is_reserved(c)) else {
                km.issues.push(KeymapIssue::Unparsable { command: "[chords]".into(), value: first.clone() });
                continue;
            };
            for (key, cmd) in nexts.as_table().into_iter().flatten() {
                match (Key::parse(key), cmd.as_str()) {
                    (Some(k), Some(c)) => {
                        km.sequences.entry(chord).or_default().insert(k, CommandId::new(c));
                    }
                    _ => km.issues.push(KeymapIssue::Unparsable {
                        command: cmd.as_str().unwrap_or("[chords]").to_string(),
                        value: format!("{first} {key}"),
                    }),
                }
            }
            // 첫 조합이 단독 단축키와 겹치면 중복이다.
            if km.sequences.contains_key(&chord) {
                by_chord.entry(chord).or_default().push(format!("{first} …"));
            }
        }
        for (chord, cmds) in by_chord {
            if cmds.len() > 1 {
                km.issues.push(KeymapIssue::Duplicate { chord: format_chord_config(&chord), commands: cmds });
            }
        }
        let mouse = by_mouse.into_iter().map(|(m, cmds)| (format_mouse_config(&m), cmds));
        let swipes = by_swipe.into_iter().map(|(m, cmds)| (format_swipe_config(&m), cmds));
        for (chord, commands) in mouse.chain(swipes).filter(|(_, cmds)| cmds.len() > 1) {
            km.issues.push(KeymapIssue::Duplicate { chord, commands });
        }
        if let Some(toml::Value::Table(a)) = file.get("aliases") {
            for (alias, cmd) in a {
                if let Some(c) = cmd.as_str() {
                    km.aliases.insert(alias.to_lowercase(), CommandId::new(c));
                }
            }
        }
        if let Some(toml::Value::Array(ex)) = file.get("exceptions") {
            for e in ex {
                let apps: Vec<String> = e
                    .get("apps")
                    .and_then(|a| a.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                let pass: Vec<Option<Chord>> = e
                    .get("passthrough")
                    .and_then(|a| a.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str())
                            .filter_map(|s| if s == "*" { Some(None) } else { parse_chord(s, os).map(Some) })
                            .collect()
                    })
                    .unwrap_or_default();
                km.exceptions.push(Exception { apps, passthrough: pass });
            }
        }
        km
    }

    fn duplicates(&self) -> std::collections::HashSet<String> {
        self.issues
            .iter()
            .filter_map(|i| match i {
                KeymapIssue::Duplicate { chord, .. } => Some(chord.clone()),
                _ => None,
            })
            .collect()
    }

    /// 쓸 수 있는 순차 단축키. 순서가 훅의 앞 번호다.
    pub fn active_sequences(&self) -> Vec<(Chord, Vec<(Key, CommandId)>)> {
        let dup = self.duplicates();
        self.sequences
            .iter()
            .filter(|(c, _)| !dup.contains(&format_chord_config(c)))
            .map(|(c, n)| {
                let key = |k: &Key| crate::layout::physical_key(self.layout, *k);
                (self.physical(c), n.iter().map(|(k, id)| (key(k), id.clone())).collect())
            })
            .collect()
    }

    /// 중복 조합은 어느 쪽도 실행하지 않는다 (저장을 막는 것은 설정 창, 파일 편집은 경고).
    pub fn hook_map(&self) -> (HashMap<Chord, u32>, Vec<CommandId>) {
        let dup = self.duplicates();
        let mut map = HashMap::new();
        let mut slots = Vec::new();
        for (cmd, chords) in &self.bindings {
            for c in chords {
                if dup.contains(&format_chord_config(c)) {
                    continue;
                }
                map.insert(self.physical(c), slots.len() as u32);
                slots.push(cmd.clone());
            }
        }
        (map, slots)
    }

    pub fn passthrough(&self) -> Vec<(String, Option<Chord>)> {
        self.exceptions
            .iter()
            .flat_map(|e| {
                e.apps.iter().flat_map(move |a| {
                    e.passthrough.iter().map(move |c| (a.clone(), c.as_ref().map(|c| self.physical(c))))
                })
            })
            .collect()
    }

    pub fn display_for(&self, cmd: &CommandId, os: OsKind) -> Option<String> {
        self.bindings.get(cmd).and_then(|c| c.first()).map(|c| format_chord_display(c, os))
    }

    fn physical(&self, c: &Chord) -> Chord {
        Chord { mods: c.mods, key: crate::layout::physical_key(self.layout, c.key) }
    }

    /// 쓸 수 있는 마우스 배정. 중복은 어느 쪽도 쓰지 않는다. 입력 훅이 이 표로 판정한다.
    pub fn mouse_map(&self) -> BTreeMap<MouseChord, CommandId> {
        let dup = self.duplicates();
        self.mouse
            .iter()
            .flat_map(|(id, v)| v.iter().map(move |m| (*m, id.clone())))
            .filter(|(m, _)| !dup.contains(&format_mouse_config(m)))
            .collect()
    }

    /// 쓸 수 있는 쓸기 배정. 중복은 어느 쪽도 쓰지 않는다.
    pub fn swipe_map(&self) -> BTreeMap<SwipeChord, CommandId> {
        let dup = self.duplicates();
        self.swipes
            .iter()
            .flat_map(|(id, v)| v.iter().map(move |m| (*m, id.clone())))
            .filter(|(m, _)| !dup.contains(&format_swipe_config(m)))
            .collect()
    }

    /// 이 조합을 쓰는 OS 단축키 (FR-CMD-022).
    pub fn system_conflict<'a>(c: &Chord, sys: &'a [SystemShortcut]) -> Option<&'a SystemShortcut> {
        sys.iter().find(|s| s.chord == *c)
    }

    /// OS 단축키와 겹치는 배정 전부.
    pub fn system_conflicts(&self, sys: &[SystemShortcut]) -> Vec<(CommandId, Chord, LocalizedText)> {
        let first = self.sequences.iter().flat_map(|(c, n)| n.values().next().map(|id| (id, c)));
        self.bindings
            .iter()
            .flat_map(|(id, v)| v.iter().map(move |c| (id, c)))
            .chain(first)
            .filter_map(|(id, c)| Self::system_conflict(c, sys).map(|s| (id.clone(), *c, s.name.clone())))
            .collect()
    }

    /// "키로 찾기": 이 조합을 쓰는 커맨드. 순차 단축키의 첫 조합이면 이어지는 것을 모두 준다.
    pub fn find_by_chord(&self, c: &Chord) -> Vec<KeymapHit> {
        let direct = self.bindings.iter().filter(|(_, v)| v.contains(c)).map(|(id, _)| KeymapHit {
            command: id.clone(),
            chord: *c,
            then: None,
        });
        let seq = self.sequences.get(c).into_iter().flatten();
        direct.chain(seq.map(|(k, id)| KeymapHit { command: id.clone(), chord: *c, then: Some(*k) })).collect()
    }

    /// 이 조합을 이미 쓰는 커맨드 (설정 창의 충돌 표시).
    pub fn conflict(&self, chord: &Chord, except: &CommandId) -> Option<CommandId> {
        let direct = self.bindings.iter().find(|(c, v)| *c != except && v.contains(chord)).map(|(c, _)| c.clone());
        // 순차 단축키의 첫 조합도 이미 쓰는 것이다.
        direct.or_else(|| self.sequences.get(chord).and_then(|n| n.values().next().cloned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_cmd_018_sequences_parse_and_conflict() {
        let f: toml::Table = r#"
[chords]
"Mod+W" = { L = "window.snap.left-half", R = "window.snap.right-half" }
"Mod+Left" = { L = "window.snap.left-half" }
"#
        .parse()
        .unwrap();
        let km = Keymap::build(&f, OsKind::Macos, true);
        let seq = km.active_sequences();
        assert_eq!(seq.len(), 1, "단독 단축키와 겹치는 Mod+Left는 쓰지 않는다");
        assert_eq!(seq[0].1[0], (Key::L, CommandId::new("window.snap.left-half")));
        assert!(km.issues.iter().any(|i| matches!(i, KeymapIssue::Duplicate { .. })));
    }

    #[test]
    fn parse_forms() {
        let os = OsKind::Macos;
        assert_eq!(parse_chord("Mod+Left", os), Some(Chord { mods: Mods::CTRL | Mods::ALT, key: Key::Left }));
        assert_eq!(parse_chord("Cmd+Shift+4", os), Some(Chord { mods: Mods::CMD | Mods::SHIFT, key: Key::Num4 }));
        assert_eq!(parse_chord("⌥Space", os), Some(Chord { mods: Mods::ALT, key: Key::Space }));
        assert_eq!(parse_chord("Mod2+Right", os).unwrap().mods, Mods::CTRL | Mods::ALT | Mods::SHIFT);
        assert_eq!(parse_chord("Mod+,", os).unwrap().key, Key::Comma);
        assert_eq!(parse_chord("Hyper+X", os), None);
        assert_eq!(format_chord_display(&parse_chord("Mod+Left", os).unwrap(), os), "⌃⌥←");
    }

    /// specs/10 §6의 기본 배정에 중복이 없다.
    #[test]
    fn default_table_has_no_duplicates() {
        let km = Keymap::build(&toml::Table::new(), OsKind::Macos, true);
        assert!(km.issues.is_empty(), "{:?}", km.issues);
        assert_eq!(km.bindings.len(), default_bindings(OsKind::Macos).len());
    }

    /// FR-CMD-021: 내부 중복 감지.
    #[test]
    fn duplicate_detected() {
        let f: toml::Table = toml::from_str("[bindings]\n\"power.awake.toggle\" = \"Mod+Left\"").unwrap();
        let km = Keymap::build(&f, OsKind::Macos, true);
        assert!(km.issues.iter().any(|i| matches!(i, KeymapIssue::Duplicate { .. })));
        let (map, _) = km.hook_map();
        assert!(!map.contains_key(&parse_chord("Mod+Left", OsKind::Macos).unwrap()));
    }

    #[test]
    fn overrides_unbind_os_and_fallback() {
        let f: toml::Table = toml::from_str(
            r#"
[bindings]
"launcher.clipboard.show" = ""
"window.snap.left-half" = ["Mod+H", "Cmd+Shift+Left"]
[os.windows.bindings]
"launcher.palette.toggle" = "Ctrl+Space"
[aliases]
lh = "window.snap.left-half"
[[exceptions]]
apps = ["com.example.game"]
passthrough = ["Mod+Left", "*"]
"#,
        )
        .unwrap();
        let km = Keymap::build(&f, OsKind::Macos, false);
        assert!(!km.bindings.contains_key(&CommandId::new("launcher.clipboard.show")));
        assert_eq!(km.bindings[&CommandId::new("window.snap.left-half")].len(), 2);
        assert!(km.bindings.contains_key(&CommandId::new(PALETTE_FALLBACK)));
        assert_eq!(km.aliases["lh"], CommandId::new("window.snap.left-half"));
        assert_eq!(km.passthrough().len(), 2);
        let kw = Keymap::build(&f, OsKind::Windows, true);
        assert_eq!(
            kw.bindings[&CommandId::new("launcher.palette.toggle")][0],
            parse_chord("Ctrl+Space", OsKind::Windows).unwrap()
        );
    }

    #[test]
    fn fr_cmd_019_mouse_chords() {
        let os = OsKind::Macos;
        assert_eq!(parse_mouse_chord("Mouse4", os), Some(MouseChord { mods: Mods::NONE, button: 4 }));
        let m = parse_mouse_chord("Mod+Shift+mouse3", os).unwrap();
        assert_eq!((m.mods, m.button), (Mods::CTRL | Mods::ALT | Mods::SHIFT, 3));
        assert_eq!(parse_mouse_chord(&format_mouse_config(&m), os), Some(m));
        for bad in ["Mouse1", "Mouse2", "Mouse10", "Mouse", "Hyper+Mouse4", "Mod+M"] {
            assert_eq!(parse_mouse_chord(bad, os), None, "{bad}");
        }
        let f: toml::Table = r#"
[bindings]
"window.snap.left-half" = ["Mod+Left", "Mouse4"]
"window.snap.right-half" = "Mouse5"
"power.awake.toggle" = "Mouse5"
"#
        .parse()
        .unwrap();
        let km = Keymap::build(&f, os, true);
        let map = km.mouse_map();
        assert_eq!(map.len(), 1, "겹친 Mouse5는 어느 쪽도 쓰지 않는다");
        assert_eq!(map[&parse_mouse_chord("Mouse4", os).unwrap()].as_str(), "window.snap.left-half");
        assert!(km.bindings[&CommandId::new("window.snap.left-half")].len() == 1, "키보드 배정은 그대로");
        assert!(km.issues.iter().any(|i| matches!(i, KeymapIssue::Duplicate { chord, .. } if chord == "Mouse5")));
    }

    #[test]
    fn fr_cmd_019_swipe_chords() {
        let os = OsKind::Macos;
        let s = parse_swipe_chord("Mod+swipe4up", os).unwrap();
        assert_eq!((s.mods, s.fingers, s.dir), (Mods::CTRL | Mods::ALT, 4, SwipeDir::Up));
        assert_eq!(format_swipe_config(&s), "Ctrl+Alt+Swipe4Up");
        assert_eq!(parse_swipe_chord(&format_swipe_config(&s), os), Some(s));
        for bad in ["Swipe2Left", "Swipe6Left", "Swipe3", "Swipe3Diagonal", "Swipe", "Hyper+Swipe3Up", "S"] {
            assert_eq!(parse_swipe_chord(bad, os), None, "{bad}");
        }
        let f: toml::Table =
            "[bindings]\n\"a.b\" = \"Swipe3Left\"\n\"a.c\" = [\"Swipe3Up\", \"Mod+K\"]\n\"a.d\" = \"Swipe3Up\"\n\"a.e\" = \"Swipe9Up\"\n"
                .parse()
                .unwrap();
        let km = Keymap::build(&f, os, true);
        assert_eq!(km.swipe_map().into_values().collect::<Vec<_>>(), [CommandId::new("a.b")], "겹친 것은 쓰지 않는다");
        assert!(km.issues.iter().any(|i| matches!(i, KeymapIssue::Duplicate { chord, .. } if chord == "Swipe3Up")));
        assert!(km.issues.iter().any(|i| matches!(i, KeymapIssue::Unparsable { value, .. } if value == "Swipe9Up")));
    }

    #[test]
    fn fr_cmd_022_system_conflicts() {
        let os = OsKind::Macos;
        let sys = vec![SystemShortcut { name: "spotlight".into(), chord: parse_chord("Cmd+Space", os).unwrap() }];
        let f: toml::Table = "[bindings]\n\"power.awake.toggle\" = [\"Mod+A\", \"Cmd+Space\"]\n".parse().unwrap();
        let km = Keymap::build(&f, os, true);
        let c = km.system_conflicts(&sys);
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].0.as_str(), c[0].2.key.as_str()), ("power.awake.toggle", "spotlight"));
        assert!(Keymap::build(&toml::Table::new(), os, true).system_conflicts(&sys).is_empty());
    }

    /// 두 배열에서 같은 문자를 누르면 같은 커맨드가 나온다.
    #[test]
    fn character_mode_follows_layout() {
        let os = OsKind::Macos;
        let mut km = Keymap::build(&toml::Table::new(), os, true);
        let (us, slots) = km.hook_map();
        km.layout = KeyLayout::Dvorak;
        let (dv, dslots) = km.hook_map();
        assert_eq!((us.len(), &slots), (dv.len(), &dslots));
        let undo = |m: &HashMap<Chord, u32>, key| m[&Chord { mods: mod_mods(os), key }];
        assert_eq!(undo(&us, Key::Z), undo(&dv, Key::Slash), "드보락의 Z는 미국 배열의 / 자리다");
        assert_eq!(undo(&us, Key::Left), undo(&dv, Key::Left));
        assert_eq!(km.display_for(&"command.history.undo".into(), os).as_deref(), Some("⌃⌥Z"), "표시는 문자 그대로");
    }

    #[test]
    fn fr_cmd_020_find_by_key() {
        let os = OsKind::Macos;
        let f: toml::Table = "[chords]\n\"Mod+W\" = { L = \"window.snap.left-half\" }".parse().unwrap();
        let km = Keymap::build(&f, os, true);
        let hit = km.find_by_chord(&parse_chord("Mod+Z", os).unwrap());
        assert_eq!((hit.len(), hit[0].command.as_str()), (1, "command.history.undo"));
        let w = parse_chord("Mod+W", os).unwrap();
        assert_eq!(km.find_by_chord(&w)[0].then, Some(Key::L));
        assert!(km.conflict(&w, &"power.awake.toggle".into()).is_some(), "순차 단축키의 첫 조합도 이미 쓰는 것이다");
        assert!(km.find_by_chord(&parse_chord("Cmd+Q", os).unwrap()).is_empty());
    }

    #[test]
    fn reserved_combo_rejected() {
        let f: toml::Table = toml::from_str("[bindings]\n\"power.awake.toggle\" = \"Shift+Esc\"").unwrap();
        let km = Keymap::build(&f, OsKind::Macos, true);
        assert!(km.issues.iter().any(|i| matches!(i, KeymapIssue::Reserved { .. })));
    }
}
