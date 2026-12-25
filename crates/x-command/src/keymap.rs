//! 단축키 표기, 기본 배정표, `keymap.toml` 해석 (specs/10 §6, §8.7).

use std::collections::{BTreeMap, HashMap};

use x_core::CommandId;
use x_pal::OsKind;
use x_pal::input::{Chord, Key, Mods};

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
    pub aliases: BTreeMap<String, CommandId>,
    pub exceptions: Vec<Exception>,
    pub issues: Vec<KeymapIssue>,
}

impl Keymap {
    /// 기본 배정 + `keymap.toml` (`[os.<os>.bindings]` 포함).
    /// `launcher_enabled`가 false면 팔레트 단축키를 최소 팔레트로 돌린다.
    pub fn build(file: &toml::Table, os: OsKind, launcher_enabled: bool) -> Keymap {
        let mut km = Keymap::default();
        let mut raw: BTreeMap<String, Vec<String>> =
            DEFAULT_BINDINGS.iter().map(|(c, k)| ((*c).to_string(), vec![(*k).to_string()])).collect();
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
        for (cmd, vals) in raw {
            let mut chords = Vec::new();
            for v in vals {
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
            .map(|(c, n)| (*c, n.iter().map(|(k, id)| (*k, id.clone())).collect()))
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
                map.insert(*c, slots.len() as u32);
                slots.push(cmd.clone());
            }
        }
        (map, slots)
    }

    pub fn passthrough(&self) -> Vec<(String, Option<Chord>)> {
        self.exceptions
            .iter()
            .flat_map(|e| e.apps.iter().flat_map(move |a| e.passthrough.iter().map(move |c| (a.clone(), *c))))
            .collect()
    }

    pub fn display_for(&self, cmd: &CommandId, os: OsKind) -> Option<String> {
        self.bindings.get(cmd).and_then(|c| c.first()).map(|c| format_chord_display(c, os))
    }

    /// 이 조합을 이미 쓰는 커맨드 (설정 창의 충돌 표시).
    pub fn conflict(&self, chord: &Chord, except: &CommandId) -> Option<CommandId> {
        self.bindings.iter().find(|(c, v)| *c != except && v.contains(chord)).map(|(c, _)| c.clone())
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
        assert_eq!(km.bindings.len(), DEFAULT_BINDINGS.len());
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
    fn reserved_combo_rejected() {
        let f: toml::Table = toml::from_str("[bindings]\n\"power.awake.toggle\" = \"Shift+Esc\"").unwrap();
        let km = Keymap::build(&f, OsKind::Macos, true);
        assert!(km.issues.iter().any(|i| matches!(i, KeymapIssue::Reserved { .. })));
    }
}
