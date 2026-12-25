//! 파일 이름 검색 (specs/01 FR-LAU-042). Linux에는 공통 색인이 없어 메모리에 자체 색인을 둔다.
//!
//! 색인은 검색할 때만 만들고 갱신한다. 첫 색인이 끝나기 전에는 지금까지 찾은 것만 돌려준다.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use x_pal::*;

use crate::bus::{Buses, Target, call};
use crate::util::{file_name, io_err};

/// 이보다 오래된 색인은 다음 검색 때 뒤에서 새로 만든다.
const STALE: Duration = Duration::from_secs(300);
const FIRST_WAIT: Duration = Duration::from_millis(1500);
const MAX_ENTRIES: usize = 400_000;
/// 사람이 찾지 않는 큰 폴더.
const SKIP: [&str; 6] = ["node_modules", "target", "__pycache__", "vendor", "venv", "lost+found"];

struct Item {
    /// 소문자 이름.
    key: String,
    path: String,
    is_dir: bool,
}

#[derive(Default)]
struct Index {
    items: Mutex<Vec<Item>>,
    /// (다 만든 시각, 만드는 중)
    state: Mutex<(Option<Instant>, bool)>,
    done: Condvar,
}

impl Index {
    fn build(self: &Arc<Self>, root: String) {
        {
            let mut s = self.state.lock();
            if s.1 {
                return;
            }
            s.1 = true;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new().name("x-file-index".into()).spawn(move || {
            // SAFETY: 이 스레드의 우선순위만 낮춘다. 실패해도 색인은 된다.
            unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
            me.walk(Path::new(&root));
            *me.state.lock() = (Some(Instant::now()), false);
            me.done.notify_all();
        });
        if spawned.is_err() {
            self.state.lock().1 = false;
        }
    }

    fn walk(&self, root: &Path) {
        let first = self.items.lock().is_empty();
        let mut all = Vec::new();
        let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
        // 얕은 폴더부터 본다. 한도에 걸리면 깊은 곳이 빠진다.
        while let Some(dir) = queue.pop_front() {
            if all.len() + if first { self.items.lock().len() } else { 0 } >= MAX_ENTRIES {
                break;
            }
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                // 심볼릭 링크는 따라가지 않는다.
                let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                if name.starts_with('.') || (is_dir && SKIP.contains(&name.as_str())) {
                    continue;
                }
                all.push(Item { key: name.to_lowercase(), path: e.path().to_string_lossy().into_owned(), is_dir });
                if is_dir {
                    queue.push_back(e.path());
                }
            }
            // 첫 색인은 찾는 대로 보인다.
            if first && all.len() > 500 {
                self.items.lock().append(&mut all);
            }
        }
        if first { self.items.lock().append(&mut all) } else { *self.items.lock() = all }
    }

    fn fresh(self: &Arc<Self>, root: &str) {
        let at = self.state.lock().0;
        if at.is_none_or(|t| t.elapsed() > STALE) {
            self.build(root.to_string());
        }
        if at.is_none() {
            let mut s = self.state.lock();
            if s.0.is_none() {
                self.done.wait_for(&mut s, FIRST_WAIT);
            }
        }
    }
}

pub struct LinuxFiles {
    buses: Buses,
    indexes: Mutex<HashMap<String, Arc<Index>>>,
}

/// 낮을수록 잘 맞는다. 모든 낱말이 이름에 있어야 한다.
fn score(key: &str, words: &[String]) -> Option<(u8, usize)> {
    let mut worst = 0;
    for w in words {
        let at = key.find(w.as_str())?;
        let s = if at == 0 {
            0
        } else if key[..at].chars().next_back().is_some_and(|c| !c.is_alphanumeric()) {
            1
        } else {
            2
        };
        worst = worst.max(s);
    }
    Some((worst, key.len()))
}

impl LinuxFiles {
    pub fn new(buses: Buses) -> Self {
        Self { buses, indexes: Mutex::default() }
    }
}

fn open_detached(arg: &str) -> PalResult<()> {
    if crate::util::which("xdg-open").is_none() {
        // 최소 설치에는 xdg-utils가 없을 수 있다.
        return Err(PalError::unsupported("pal.linux.no_xdg_open"));
    }
    let mut c = Command::new("xdg-open")
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(io_err)?;
    let _ = std::thread::Builder::new().name("x-open-wait".into()).spawn(move || c.wait());
    Ok(())
}

/// 파일 경로를 `file://` 주소로.
pub fn file_uri(path: &str) -> String {
    let mut s = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// `file://` 주소를 경로로. 다른 컴퓨터의 파일은 다루지 않는다.
pub fn uri_path(uri: &str) -> Option<String> {
    let rest = uri.trim().strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let (b, mut out, mut i) = (rest.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

const FILE_MANAGER: Target = Target {
    system: false,
    name: "org.freedesktop.FileManager1",
    path: "/org/freedesktop/FileManager1",
    iface: "org.freedesktop.FileManager1",
};

impl FileSearch for LinuxFiles {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn query(&self, text: &str, roots: &[String], limit: usize) -> PalResult<Vec<FileHit>> {
        let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let home = std::env::var("HOME").unwrap_or_default();
        let roots: Vec<String> = if roots.is_empty() { vec![home] } else { roots.to_vec() };
        let mut found: Vec<((u8, usize), FileHit)> = Vec::new();
        for r in roots.iter().filter(|r| r.starts_with('/')) {
            let ix = self.indexes.lock().entry(r.clone()).or_default().clone();
            ix.fresh(r);
            for i in ix.items.lock().iter() {
                if let Some(s) = score(&i.key, &words) {
                    found.push((
                        s,
                        FileHit { path: i.path.clone(), name: file_name(Path::new(&i.path)), is_dir: i.is_dir },
                    ));
                }
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.path.cmp(&b.1.path)));
        found.dedup_by(|a, b| a.1.path == b.1.path);
        // 색인 뒤에 지워진 파일은 뺀다.
        Ok(found.into_iter().map(|f| f.1).filter(|h| Path::new(&h.path).exists()).take(limit).collect())
    }

    fn open(&self, path: &str) -> PalResult<()> {
        if !path.contains("://") && !Path::new(path).exists() {
            return Err(PalError::NotFound);
        }
        open_detached(path)
    }

    fn reveal(&self, path: &str) -> PalResult<()> {
        if !Path::new(path).exists() {
            return Err(PalError::NotFound);
        }
        let shown =
            self.buses.proxy(FILE_MANAGER).and_then(|p| call::<_, ()>(&p, "ShowItems", &(vec![file_uri(path)], "")));
        shown.or_else(|_| {
            let dir = Path::new(path).parent().unwrap_or(Path::new("/"));
            open_detached(&dir.to_string_lossy())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testfs::tree;

    #[test]
    fn fr_lau_042_finds_by_name_and_skips_noise() {
        let d = tree(&[
            ("문서/2026 보고서.md", ""),
            ("문서/old-report.txt", ""),
            ("report.pdf", ""),
            (".secret/report.key", ""),
            ("node_modules/report/index.js", ""),
        ]);
        let no = Some("unix:path=/nonexistent".to_string());
        let f = LinuxFiles::new(Buses::with(no.clone(), no));
        let root = [d.path().to_string_lossy().into_owned()];
        let names = |q: &str| f.query(q, &root, 10).unwrap().into_iter().map(|h| h.name).collect::<Vec<_>>();
        assert_eq!(names("report"), ["report.pdf", "old-report.txt"]);
        assert_eq!(names("보고서 2026"), ["2026 보고서.md"]);
        assert!(names("").is_empty());
        std::fs::remove_file(d.path().join("report.pdf")).unwrap();
        assert_eq!(names("report"), ["old-report.txt"]);
        assert_eq!(f.open("/no/such/file"), Err(PalError::NotFound));
    }

    #[test]
    fn uris_round_trip() {
        for p in ["/a b/한글%.txt", "/plain"] {
            assert_eq!(uri_path(&file_uri(p)).as_deref(), Some(p));
        }
        assert_eq!(uri_path("file://localhost/x").as_deref(), Some("/x"));
        assert_eq!(uri_path("file://server/x"), None);
        assert_eq!(uri_path("https://x"), None);
        assert_eq!(uri_path("file:///bad%f"), None);
    }
}
