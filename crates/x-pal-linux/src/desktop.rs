//! 설치된 앱의 데스크톱 항목 (freedesktop Desktop Entry). 앱 목록과 창·프로세스의 앱 식별에 함께 쓴다.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::RwLock;

use crate::util::{Roots, entries, file_name};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    /// 파일 이름에서 `.desktop`을 뺀 것 (`org.gnome.Nautilus`).
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    /// (언어, 이름)
    pub names: Vec<(String, String)>,
    pub icon: String,
    /// 자리표시(`%F`)를 뺀 실행 인자.
    pub argv: Vec<String>,
    pub cwd: String,
    pub wm_class: String,
    pub terminal: bool,
    pub dbus: bool,
    /// 목록에 보일 앱인가.
    pub shown: bool,
}

/// 문자열 값의 이스케이프 (`\s`, `\n`, `\t`, `\r`, `\\`).
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(o) => out.extend(['\\', o]),
            None => out.push('\\'),
        }
    }
    out
}

/// `Exec` 값을 인자로 나눈다. 셸을 거치지 않으므로 셸 문법은 뜻이 없다.
fn split_exec(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted, mut started) = (Vec::new(), String::new(), false, false);
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => cur.extend(it.next()),
            c if c.is_whitespace() && !quoted => {
                if started {
                    out.push(std::mem::take(&mut cur));
                }
                started = false;
            }
            '%' => {
                // `%%`만 글자다. 파일·주소·아이콘 자리표시는 넘길 것이 없으므로 뺀다.
                if it.next() == Some('%') {
                    cur.push('%');
                    started = true;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// `[Desktop Entry]` 구획만 읽는다. 앱이 아니면 `None`.
pub fn parse(id: &str, path: &Path, text: &str, desktops: &[String]) -> Option<Entry> {
    let mut e = Entry { id: id.into(), path: path.into(), shown: true, ..Default::default() };
    let mut kv: HashMap<&str, &str> = HashMap::new();
    let body = text.lines().skip_while(|l| l.trim() != "[Desktop Entry]").skip(1).take_while(|l| !l.starts_with('['));
    for l in body.filter(|l| !l.starts_with('#')) {
        let Some((k, v)) = l.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k.strip_prefix("Name[").and_then(|r| r.strip_suffix(']')) {
            Some(lang) => e.names.push((lang.to_string(), unescape(v))),
            None => {
                kv.entry(k).or_insert(v);
            }
        }
    }
    if kv.get("Type").copied() != Some("Application") {
        return None;
    }
    let get = |k: &str| kv.get(k).map(|v| unescape(v)).unwrap_or_default();
    let on = |k: &str| kv.get(k).copied() == Some("true");
    let listed = |k: &str| kv.get(k).map(|v| v.split(';').any(|d| desktops.iter().any(|c| c == d)));
    e.name = get("Name");
    e.icon = get("Icon");
    e.argv = split_exec(&get("Exec"));
    e.cwd = get("Path");
    e.wm_class = get("StartupWMClass");
    e.terminal = on("Terminal");
    e.dbus = on("DBusActivatable");
    e.shown = !on("NoDisplay")
        && !on("Hidden")
        && listed("OnlyShowIn") != Some(false)
        && listed("NotShowIn") != Some(true)
        && !e.name.is_empty()
        && (e.dbus || !e.argv.is_empty())
        && kv.get("TryExec").is_none_or(|t| crate::util::which(&unescape(t)).is_some());
    Some(e)
}

#[derive(Default)]
struct Table {
    entries: Vec<Entry>,
    by_id: HashMap<String, usize>,
    /// 소문자 창 클래스 → 항목.
    by_class: HashMap<String, usize>,
    by_exe: HashMap<String, usize>,
}

/// 여러 앱이 같은 실행 파일을 쓰면 무엇인지 알 수 없는 것들.
const INTERPRETERS: [&str; 10] =
    ["sh", "bash", "env", "python3", "python", "flatpak", "snap", "gjs", "java", "electron"];

impl Table {
    fn build(entries: Vec<Entry>) -> Self {
        let mut t = Table::default();
        for (i, e) in entries.iter().enumerate() {
            t.by_id.insert(e.id.clone(), i);
            for c in [e.wm_class.as_str(), e.id.as_str(), e.id.rsplit('.').next().unwrap_or("")] {
                if !c.is_empty() {
                    let slot = t.by_class.entry(c.to_lowercase()).or_insert(i);
                    // StartupWMClass로 직접 밝힌 앱이 이름만 같은 앱을 이긴다.
                    if c == e.wm_class {
                        *slot = i;
                    }
                }
            }
            if let Some(exe) = e.argv.first().map(|a| file_name(Path::new(a)))
                && !INTERPRETERS.contains(&exe.as_str())
            {
                let slot = t.by_exe.entry(exe).or_insert(i);
                if e.shown && !entries[*slot].shown {
                    *slot = i;
                }
            }
        }
        t.entries = entries;
        t
    }
}

/// 앱 색인. 처음 쓸 때 읽고 [`AppIndex::reload`]로 갱신한다.
pub struct AppIndex {
    roots: Roots,
    table: RwLock<Option<Arc<Table>>>,
}

impl AppIndex {
    pub fn new(roots: Roots) -> Self {
        Self { roots, table: RwLock::new(None) }
    }

    pub fn dirs(&self) -> Vec<PathBuf> {
        std::iter::once(&self.roots.data_home).chain(&self.roots.data_dirs).map(|d| d.join("applications")).collect()
    }

    fn table(&self) -> Arc<Table> {
        if let Some(t) = &*self.table.read() {
            return t.clone();
        }
        self.reload()
    }

    fn scan(&self) -> Vec<Entry> {
        let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .split(':')
            .filter(|d| !d.is_empty())
            .map(String::from)
            .collect();
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        for base in self.dirs() {
            let mut stack = vec![base.clone()];
            while let Some(dir) = stack.pop() {
                for p in entries(&dir) {
                    if p.is_dir() {
                        stack.push(p);
                        continue;
                    }
                    let Some(rel) = p.strip_prefix(&base).ok().and_then(|r| r.to_str()) else { continue };
                    let Some(id) = rel.strip_suffix(".desktop") else { continue };
                    let id = id.replace('/', "-");
                    // 앞 폴더의 항목이 뒤 폴더의 같은 ID를 가린다.
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    if let Some(e) = std::fs::read_to_string(&p).ok().and_then(|t| parse(&id, &p, &t, &desktops)) {
                        out.push(e);
                    }
                }
            }
        }
        out
    }

    fn reload(&self) -> Arc<Table> {
        let t = Arc::new(Table::build(self.scan()));
        *self.table.write() = Some(t.clone());
        t
    }

    /// 다음에 쓸 때 다시 읽게 한다.
    pub fn invalidate(&self) {
        *self.table.write() = None;
    }

    pub fn shown(&self) -> Vec<Entry> {
        self.table().entries.iter().filter(|e| e.shown).cloned().collect()
    }

    pub fn get(&self, id: &str) -> Option<Entry> {
        let t = self.table();
        t.by_id.get(id).map(|i| t.entries[*i].clone())
    }

    pub fn contains(&self, id: &str) -> bool {
        self.table().by_id.contains_key(id)
    }

    pub fn visible(&self, id: &str) -> bool {
        self.get(id).is_some_and(|e| e.shown)
    }

    pub fn by_exe(&self, exe: &str) -> Option<String> {
        let t = self.table();
        t.by_exe.get(exe).map(|i| t.entries[*i].id.clone())
    }

    /// 창 클래스(X11 `WM_CLASS`, Wayland `app_id`)의 앱. 모르는 창은 클래스를 그대로 쓴다.
    pub fn by_class(&self, class: &str, instance: &str) -> String {
        let t = self.table();
        [class, instance]
            .iter()
            .find_map(|c| t.by_class.get(&c.to_lowercase()))
            .map(|i| t.entries[*i].id.clone())
            .unwrap_or_else(|| if class.is_empty() { instance.to_string() } else { class.to_string() })
    }
}

/// 셸이 앱 아이콘을 찾을 때 쓰는 색인.
pub fn app_index(roots: Roots) -> Arc<AppIndex> {
    Arc::new(AppIndex::new(roots))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testfs::tree;

    const FILES: &str = "[Desktop Entry]\nType=Application\nName=Files\nName[ko]=파일\nName[en_GB]=Files\nIcon=org.gnome.Files\nExec=nautilus --new-window %U\nStartupWMClass=Nautilus\nDBusActivatable=true\n\n[Desktop Action new]\nName=New\nExec=bad\n";

    #[test]
    fn fr_lau_034_localized_names_and_exec() {
        let e = parse("org.gnome.Nautilus", Path::new("/x"), FILES, &[]).unwrap();
        assert_eq!(e.name, "Files");
        assert!(e.names.contains(&("ko".into(), "파일".into())));
        assert_eq!(e.argv, ["nautilus", "--new-window"]);
        assert!(e.shown && e.dbus);
        assert_eq!(split_exec(r#"sh -c "echo \"a b\"; 100%%" %f"#), ["sh", "-c", "echo \"a b\"; 100%"]);
        assert_eq!(unescape(r"a\sb\\c"), r"a b\c");
        assert!(parse("l", Path::new("/x"), "[Desktop Entry]\nType=Link\nName=L\n", &[]).is_none());
    }

    #[test]
    fn hidden_and_shadowed_entries_do_not_show() {
        let app = |extra: &str| format!("[Desktop Entry]\nType=Application\nName=A\nExec=a\n{extra}\n");
        let d = tree(&[
            ("data/applications/a.desktop", &app("Hidden=true")),
            ("share/applications/a.desktop", &app("")),
            ("share/applications/kde/b.desktop", &app("OnlyShowIn=NoSuchDesktop;")),
            ("share/applications/c.desktop", &app("TryExec=/no/such/program")),
            ("share/applications/d.desktop", &app("StartupWMClass=Dee")),
        ]);
        let ix = AppIndex::new(Roots::under(d.path()));
        assert_eq!(ix.shown().iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["d"]);
        assert!(ix.contains("kde-b"));
        assert_eq!(ix.by_class("dee", ""), "d");
        assert_eq!(ix.by_class("Unknown", "u"), "Unknown");
        crate::util::testfs::put(d.path(), "share/applications/e.desktop", &app(""));
        assert!(!ix.contains("e"));
        ix.invalidate();
        assert!(ix.visible("e"));
    }
}
