//! 볼륨 안의 파일 찾기 (specs/05 §4.10): 한 번 훑어 메모리에 목록을 만들고, 조건은 그 목록에서 거른다.
//!
//! 목록은 화면이 열려 있는 동안만 있다. 디스크에 남기지 않고 이름을 로그에 적지 않는다.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::{Condvar, Mutex};
use unicode_normalization::UnicodeNormalization;
use x_core::accounting::ModuleAccount;
use x_pal::{DiskItem, DiskRules, FileOps, disk_key};

/// 훑는 스레드 수. 화면과 다른 일을 밀어내지 않을 만큼만 쓴다.
const WORKERS: usize = 4;
/// 목록에 담는 최대 항목 수. 넘으면 나머지는 크기만 더하고 일부만 보인다고 알린다.
const MAX_ITEMS: usize = 5_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder,
    App,
    Video,
    Image,
    Audio,
    Document,
    Archive,
    Other,
}

/// 안을 들여다보지 않고 한 덩어리로 다룰 폴더. 일부만 지우면 망가진다.
const PACKAGES: [&str; 28] = [
    "app",
    "appex",
    "backupbundle",
    "band",
    "bundle",
    "fcpbundle",
    "framework",
    "imovielibrary",
    "kext",
    "key",
    "logicx",
    "musiclibrary",
    "numbers",
    "pages",
    "parallels",
    "photoslibrary",
    "pkg",
    "plugin",
    "pvm",
    "rtfd",
    "sparsebundle",
    "theater",
    "tvlibrary",
    "utm",
    "vmwarevm",
    "xcarchive",
    "xcframework",
    "xpc",
];

fn kind_of(name: &str, dir: bool) -> Kind {
    let ext = name.rsplit_once('.').filter(|(b, _)| !b.is_empty()).map(|(_, e)| e.to_ascii_lowercase());
    let ext = ext.as_deref().unwrap_or("");
    if dir {
        return match ext {
            "app" => Kind::App,
            "photoslibrary" => Kind::Image,
            "musiclibrary" | "band" | "logicx" => Kind::Audio,
            "tvlibrary" | "imovielibrary" | "fcpbundle" | "theater" => Kind::Video,
            "pages" | "numbers" | "key" | "rtfd" => Kind::Document,
            "pkg" | "sparsebundle" | "backupbundle" => Kind::Archive,
            e if PACKAGES.contains(&e) => Kind::Other,
            _ => Kind::Folder,
        };
    }
    match ext {
        "mp4" | "mov" | "mkv" | "avi" | "wmv" | "webm" | "m4v" | "mpg" | "mpeg" | "flv" | "m2ts" | "mts" => Kind::Video,
        "jpg" | "jpeg" | "png" | "gif" | "heic" | "heif" | "webp" | "tif" | "tiff" | "bmp" | "raw" | "dng" | "cr2"
        | "cr3" | "nef" | "arw" | "psd" | "svg" | "avif" => Kind::Image,
        "mp3" | "m4a" | "wav" | "flac" | "aac" | "ogg" | "aiff" | "aif" | "wma" | "opus" => Kind::Audio,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "hwp" | "hwpx" | "txt" | "rtf" | "md" | "csv"
        | "pages" | "numbers" | "key" | "epub" | "odt" | "ods" | "odp" => Kind::Document,
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "alz" | "egg" | "dmg" | "iso" | "pkg"
        | "img" | "cab" | "jar" | "deb" | "rpm" | "msi" | "xip" => Kind::Archive,
        "exe" | "appimage" => Kind::App,
        _ => Kind::Other,
    }
}

const HIDDEN: u8 = 1;
const GONE: u8 = 2;
const DIR: u8 = 4;
/// 이름이 여럿인 파일.
const LINKED: u8 = 8;
/// 이미 센 파일의 다른 이름. 폴더와 합계의 크기에 다시 더하지 않는다.
const REPEAT: u8 = 16;

/// 목록의 한 줄. 부모는 늘 자식보다 앞에 있다.
#[derive(Clone, Copy)]
struct Entry {
    bytes: u64,
    modified: i64,
    parent: u32,
    name: u32,
    len: u16,
    kind: Kind,
    flags: u8,
}

#[derive(Default)]
pub struct Index {
    /// 이름을 이어 붙인 것. 항목마다 문자열을 두지 않아 큰 볼륨에서도 메모리가 적다.
    names: String,
    list: Vec<Entry>,
    /// 이미 크기를 센 하드 링크.
    links: HashSet<(u64, u64)>,
    /// 읽지 못한 폴더 수.
    pub unread: u64,
    pub truncated: bool,
}

/// 화면에 낼 한 줄.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub id: u32,
    pub name: String,
    pub path: String,
    pub kind: Kind,
    /// 폴더인가. 한 덩어리로 다루는 폴더(앱, 사진 보관함)도 폴더다.
    pub dir: bool,
    pub bytes: u64,
    pub modified: i64,
    /// 지워도 보이는 크기만큼 공간이 늘지 않을 때, 실제로 늘 크기.
    pub frees: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub hits: Vec<Hit>,
    pub count: u64,
    pub bytes: u64,
    /// 숨긴 항목이라 뺀 것.
    pub hidden: u64,
}

impl Index {
    fn new(root: &str) -> Self {
        let mut i = Self::default();
        i.push(0, root, Kind::Folder, 0, 0, 0);
        i
    }

    fn push(&mut self, parent: u32, name: &str, kind: Kind, bytes: u64, modified: i64, flags: u8) -> Option<u32> {
        // 이름 위치는 32비트, 길이는 16비트로 적는다.
        let (at, len) = (u32::try_from(self.names.len()).ok()?, u16::try_from(name.len()).ok()?);
        if self.list.len() >= MAX_ITEMS {
            return None;
        }
        self.names.push_str(name);
        self.list.push(Entry { bytes, modified, parent, name: at, len, kind, flags });
        let id = self.list.len() as u32 - 1;
        if id != 0 && flags & REPEAT == 0 {
            self.add(parent, bytes as i64);
        }
        Some(id)
    }

    /// 자신과 위의 모든 폴더에 크기를 더한다.
    fn add(&mut self, mut id: u32, bytes: i64) {
        if bytes == 0 {
            return;
        }
        loop {
            let e = &mut self.list[id as usize];
            e.bytes = e.bytes.saturating_add_signed(bytes);
            if id == 0 {
                break;
            }
            id = e.parent;
        }
    }

    fn name(&self, e: &Entry) -> &str {
        &self.names[e.name as usize..e.name as usize + e.len as usize]
    }

    pub fn seen(&self) -> usize {
        self.list.len().saturating_sub(1)
    }

    pub fn path(&self, id: u32) -> String {
        let mut parts = Vec::new();
        let mut at = id;
        while at != 0 {
            let e = &self.list[at as usize];
            parts.push(self.name(e));
            at = e.parent;
        }
        let root = self.name(&self.list[0]);
        let sep = if root.contains('\\') { '\\' } else { '/' };
        let mut out = root.trim_end_matches(['/', '\\']).to_string();
        for p in parts.iter().rev() {
            out.push(sep);
            out.push_str(p);
        }
        if out.is_empty() { root.to_string() } else { out }
    }

    pub fn hit(&self, id: u32) -> Option<Hit> {
        let e = self.list.get(id as usize).filter(|e| id != 0 && e.flags & GONE == 0)?;
        Some(Hit {
            id,
            name: self.name(e).nfc().collect(),
            path: self.path(id),
            kind: e.kind,
            dir: e.flags & DIR != 0,
            bytes: e.bytes,
            modified: e.modified,
            frees: (e.flags & LINKED != 0).then_some(0),
        })
    }

    /// 고른 것 중 다른 고른 폴더 안에 든 것을 뺀다. 폴더와 함께 옮겨진다.
    pub fn outermost(&self, picked: impl Iterator<Item = u32>) -> Vec<Hit> {
        let set: HashSet<u32> = picked.collect();
        let inside = |id: u32| {
            let mut at = id;
            while at != 0 {
                at = self.list[at as usize].parent;
                if set.contains(&at) {
                    return true;
                }
            }
            false
        };
        let mut v: Vec<Hit> = set.iter().filter_map(|id| self.hit(*id)).filter(|h| !inside(h.id)).collect();
        v.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.id.cmp(&b.id)));
        v
    }

    /// 지운 것과 그 안의 것을 목록에서 빼고 위 폴더들의 크기를 줄인다.
    pub fn remove(&mut self, ids: &[u32]) {
        for &id in ids {
            let e = self.list[id as usize];
            if id == 0 || e.flags & GONE != 0 {
                continue;
            }
            if e.flags & REPEAT == 0 {
                self.add(e.parent, -(e.bytes as i64));
            }
            self.list[id as usize].flags |= GONE;
        }
        for i in 1..self.list.len() {
            let up = self.list[i].parent as usize;
            self.list[i].flags |= self.list[up].flags & GONE;
        }
    }

    /// 조건에 맞는 것을 정렬해 앞의 `limit`개까지.
    pub fn find(&self, q: &Query, now: i64, limit: usize) -> Found {
        let words = Words::parse(&q.text);
        let (mut out, mut ids) = (Found::default(), Vec::new());
        let mut buf = String::new();
        for (i, e) in self.list.iter().enumerate().skip(1) {
            if e.flags & GONE != 0
                || e.bytes < q.min_bytes
                || !q.kind.accepts(e.kind)
                || !q.age.accepts(now - e.modified)
            {
                continue;
            }
            if !words.is_empty() {
                fold(self.name(e), &mut buf);
                if !words.matches(&buf) {
                    continue;
                }
            }
            if e.flags & HIDDEN != 0 && !q.hidden {
                out.hidden += 1;
                continue;
            }
            out.count += 1;
            // 폴더끼리는 서로 품을 수 있어 합계가 뜻이 없다.
            if e.kind != Kind::Folder && e.flags & REPEAT == 0 {
                out.bytes += e.bytes;
            }
            ids.push(i as u32);
        }
        let of = |id: &u32| &self.list[*id as usize];
        let by = |a: &u32, b: &u32| {
            let (x, y) = (of(a), of(b));
            match q.sort {
                Sort::Size => y.bytes.cmp(&x.bytes),
                Sort::Small => x.bytes.cmp(&y.bytes),
                Sort::Newest => y.modified.cmp(&x.modified),
                Sort::Oldest => x.modified.cmp(&y.modified),
                Sort::Name => {
                    let k = |e: &Entry| self.name(e).chars().flat_map(char::to_lowercase).collect::<String>();
                    k(x).cmp(&k(y))
                }
            }
            .then(a.cmp(b))
        };
        if ids.len() > limit && limit > 0 {
            ids.select_nth_unstable_by(limit - 1, by);
        }
        ids.truncate(limit);
        ids.sort_unstable_by(by);
        out.hits = ids.into_iter().filter_map(|id| self.hit(id)).collect();
        out
    }
}

/// 비교용 이름: NFC, 소문자. macOS의 풀어쓴 한글도 친 그대로 찾는다.
fn fold(s: &str, out: &mut String) {
    out.clear();
    if s.is_ascii() {
        out.push_str(s);
        out.make_ascii_lowercase();
    } else {
        out.extend(s.nfc().flat_map(char::to_lowercase));
    }
}

/// 빈칸으로 나눈 낱말을 모두 품은 이름을 찾는다. `*`과 `?`가 있으면 이름 전체와 맞추고, `-`로 시작하면 뺀다.
struct Words(Vec<(bool, String)>);

impl Words {
    fn parse(text: &str) -> Self {
        let mut b = String::new();
        fold(text, &mut b);
        let word = |w: &str| match w.strip_prefix('-') {
            Some("") => None,
            Some(r) => Some((false, r.to_string())),
            None => Some((true, w.to_string())),
        };
        Self(b.split_whitespace().filter_map(word).collect())
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn matches(&self, name: &str) -> bool {
        self.0.iter().all(|(want, w)| {
            let hit = if w.contains(['*', '?']) { glob(w, name) } else { name.contains(w.as_str()) };
            hit == *want
        })
    }
}

/// 되돌아갈 자리를 하나만 기억하므로 긴 무늬에도 느려지지 않는다.
fn glob(pat: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
    let (mut i, mut j, mut star) = (0, 0, None);
    while j < s.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && (p[i] == '?' || p[i] == s[j]) {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            star = Some((si, sj + 1));
            i = si + 1;
            j = sj + 1;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

// ───────────────────────────── 조건 ─────────────────────────────

/// 종류 조건. 기본은 폴더를 뺀 모든 파일이다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KindFilter {
    #[default]
    Files,
    Only(Kind),
}

impl KindFilter {
    pub const IDS: &'static [&'static str] =
        &["files", "folder", "app", "video", "image", "audio", "document", "archive"];

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "files" => Self::Files,
            "folder" => Self::Only(Kind::Folder),
            "app" => Self::Only(Kind::App),
            "video" => Self::Only(Kind::Video),
            "image" => Self::Only(Kind::Image),
            "audio" => Self::Only(Kind::Audio),
            "document" => Self::Only(Kind::Document),
            "archive" => Self::Only(Kind::Archive),
            _ => return None,
        })
    }

    pub fn id(self) -> &'static str {
        Self::IDS.iter().find(|i| Self::parse(i) == Some(self)).copied().unwrap_or("files")
    }

    fn accepts(self, k: Kind) -> bool {
        match self {
            Self::Files => k != Kind::Folder,
            Self::Only(o) => o == k,
        }
    }
}

/// 마지막 수정이 언제인가.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Age {
    #[default]
    Any,
    /// 이보다 최근.
    Within(u16),
    /// 이보다 오래됨.
    Over(u16),
}

impl Age {
    pub const IDS: &'static [&'static str] = &["any", "within-7", "within-30", "over-180", "over-365"];

    pub fn parse(s: &str) -> Option<Self> {
        if s == "any" {
            return Some(Self::Any);
        }
        let (k, d) = s.split_once('-')?;
        let d = d.parse().ok().filter(|_| Self::IDS.contains(&s))?;
        Some(if k == "over" { Self::Over(d) } else { Self::Within(d) })
    }

    pub fn id(self) -> String {
        match self {
            Self::Any => "any".into(),
            Self::Within(d) => format!("within-{d}"),
            Self::Over(d) => format!("over-{d}"),
        }
    }

    fn accepts(self, seconds: i64) -> bool {
        match self {
            Self::Any => true,
            Self::Within(d) => seconds <= i64::from(d) * 86_400,
            Self::Over(d) => seconds >= i64::from(d) * 86_400,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Size,
    Small,
    Newest,
    Oldest,
    Name,
}

impl Sort {
    pub const ALL: [(&'static str, Sort); 5] = [
        ("size", Sort::Size),
        ("smallest", Sort::Small),
        ("newest", Sort::Newest),
        ("oldest", Sort::Oldest),
        ("name", Sort::Name),
    ];

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|(i, _)| *i == s).map(|(_, v)| v)
    }
}

/// 최소 크기로 고를 수 있는 값 (MB).
pub const MIN_MB: [u64; 6] = [0, 1, 10, 100, 1024, 10_240];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    pub text: String,
    pub kind: KindFilter,
    pub min_bytes: u64,
    pub age: Age,
    pub sort: Sort,
    pub hidden: bool,
}

// ───────────────────────────── 훑기 ─────────────────────────────

struct Job {
    /// 크기를 받을 항목.
    owner: u32,
    path: String,
    /// 한 덩어리로 다루는 폴더의 안. 목록에 넣지 않고 크기만 더한다.
    inside: bool,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    busy: usize,
}

/// 볼륨 하나를 훑는 일과 그 결과.
pub struct Scan {
    pub index: Mutex<Index>,
    pub rules: DiskRules,
    root: String,
    stop: AtomicBool,
    done: AtomicBool,
}

impl Scan {
    pub fn new(root: &str, rules: DiskRules) -> Self {
        Self {
            index: Mutex::new(Index::new(root)),
            rules,
            root: root.into(),
            stop: AtomicBool::new(false),
            done: AtomicBool::new(false),
        }
    }

    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn finished(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// 끝까지 훑는다. 블로킹 스레드에서 부른다.
    pub fn run(&self, fs: &dyn FileOps, account: &ModuleAccount) {
        let skip: HashSet<String> = self.rules.skip.iter().map(|s| disk_key(s)).collect();
        let queue = Mutex::new(Queue { jobs: vec![Job { owner: 0, path: self.root.clone(), inside: false }], busy: 0 });
        let wake = Condvar::new();
        std::thread::scope(|s| {
            for _ in 0..WORKERS {
                s.spawn(|| account.measure(|| self.work(fs, &skip, &queue, &wake)));
            }
        });
        self.done.store(true, Ordering::Release);
    }

    fn work(&self, fs: &dyn FileOps, skip: &HashSet<String>, queue: &Mutex<Queue>, wake: &Condvar) {
        loop {
            let job = {
                let mut q = queue.lock();
                loop {
                    if self.stop.load(Ordering::Relaxed) {
                        wake.notify_all();
                        return;
                    }
                    if let Some(j) = q.jobs.pop() {
                        q.busy += 1;
                        break j;
                    }
                    if q.busy == 0 {
                        wake.notify_all();
                        return;
                    }
                    wake.wait(&mut q);
                }
            };
            let next = match fs.list_dir(&job.path) {
                Ok(items) => self.take(&job, items, skip),
                Err(_) => {
                    self.index.lock().unread += 1;
                    Vec::new()
                }
            };
            let mut q = queue.lock();
            q.busy -= 1;
            q.jobs.extend(next);
            wake.notify_all();
        }
    }

    /// 폴더 하나의 항목을 목록에 넣고 더 들어갈 폴더를 돌려준다.
    fn take(&self, job: &Job, items: Vec<DiskItem>, skip: &HashSet<String>) -> Vec<Job> {
        let mut next = Vec::new();
        let sep = if job.path.contains('\\') { '\\' } else { '/' };
        let join = |n: &str| format!("{}{sep}{n}", job.path.trim_end_matches(['/', '\\']));
        let enter = |i: &DiskItem, path: &str| {
            !i.remote
                && (self.rules.devices.is_empty() || self.rules.devices.contains(&i.device))
                && !skip.contains(&disk_key(path))
        };
        let mut index = self.index.lock();
        let above = index.list[job.owner as usize].flags & HIDDEN;
        for i in items {
            let repeat = i.linked.is_some_and(|n| !index.links.insert((i.device, n)));
            if job.inside {
                if repeat {
                    continue;
                }
                if !i.is_dir {
                    index.add(job.owner, i.bytes as i64);
                } else if let path = join(&i.name)
                    && enter(&i, &path)
                {
                    next.push(Job { owner: job.owner, path, inside: true });
                }
                continue;
            }
            let path = i.is_dir.then(|| join(&i.name));
            if path.as_ref().is_some_and(|p| !enter(&i, p)) {
                continue;
            }
            let kind = kind_of(&i.name, i.is_dir);
            let flags = above | if i.hidden { HIDDEN } else { 0 } | if i.is_dir { DIR } else { 0 };
            let flags = flags | if i.linked.is_some() { LINKED } else { 0 } | if repeat { REPEAT } else { 0 };
            let id = index.push(job.owner, &i.name, kind, i.bytes, i.modified, flags);
            let owner = id.unwrap_or_else(|| {
                index.truncated = true;
                // 목록에는 못 넣어도 위 폴더의 크기는 맞춘다.
                if !repeat {
                    index.add(job.owner, i.bytes as i64);
                }
                job.owner
            });
            if let Some(path) = path {
                next.push(Job { owner, path, inside: id.is_none() || kind != Kind::Folder });
            }
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Index {
        let mut i = Index::new("/v");
        let a = i.push(0, "Movies", Kind::Folder, 0, 0, 0).unwrap();
        i.push(a, "Trip 2024.MP4", Kind::Video, 500, 100, 0);
        // 풀어쓴 한글 (NFD)
        i.push(a, &"휴가 사진.zip".nfd().collect::<String>(), Kind::Archive, 300, 200, 0);
        let h = i.push(0, ".cache", Kind::Folder, 0, 0, HIDDEN).unwrap();
        i.push(h, "blob", Kind::Other, 900, 300, HIDDEN);
        i.push(0, "note.txt", Kind::Document, 5, 400, 0);
        i
    }

    fn names(i: &Index, q: Query) -> Vec<String> {
        i.find(&q, 400, 100).hits.into_iter().map(|h| h.name).collect()
    }

    #[test]
    fn fr_mon_101_keywords_and_wildcards() {
        let i = sample();
        let by = |t: &str| names(&i, Query { text: t.into(), ..Default::default() });
        assert_eq!(by("trip mp4"), ["Trip 2024.MP4"]);
        assert_eq!(by("사진"), ["휴가 사진.zip"]);
        assert_eq!(by("*.txt"), ["note.txt"]);
        assert_eq!(by("*.t?t"), ["note.txt"]);
        assert_eq!(by("-zip"), ["Trip 2024.MP4", "note.txt"]);
        assert!(by("trip zip").is_empty());
        assert!(glob("*a*b*c", "xxaxxbxxc") && !glob("a*b", "ac") && glob("**", ""));
    }

    #[test]
    fn fr_mon_102_conditions_and_order() {
        let i = sample();
        let all = Query::default();
        assert_eq!(names(&i, all.clone()), ["Trip 2024.MP4", "휴가 사진.zip", "note.txt"]);
        assert_eq!(i.find(&all, 400, 100).hidden, 1);
        assert_eq!(names(&i, Query { hidden: true, min_bytes: 400, ..all.clone() }), ["blob", "Trip 2024.MP4"]);
        assert_eq!(names(&i, Query { sort: Sort::Oldest, ..all.clone() })[0], "Trip 2024.MP4");
        assert_eq!(names(&i, Query { sort: Sort::Name, ..all.clone() })[0], "note.txt");
        let folders = i.find(&Query { kind: KindFilter::parse("folder").unwrap(), ..all.clone() }, 400, 100);
        assert_eq!((folders.hits[0].bytes, folders.hits[0].path.as_str()), (800, "/v/Movies"));
        let old = 180 * 86_400 + 150;
        let f = i.find(&Query { age: Age::parse("over-180").unwrap(), ..all.clone() }, old, 100);
        assert_eq!(f.count, 1);
        assert_eq!(i.find(&Query { age: Age::Within(180), ..all.clone() }, old, 100).count, 2);
        let top = i.find(&all, 400, 1);
        assert_eq!((top.hits.len(), top.count, top.bytes), (1, 3, 805));
    }

    #[test]
    fn fr_mon_103_removing_updates_folder_sizes_and_children() {
        let mut i = sample();
        assert_eq!(i.outermost([1, 2, 3].into_iter()).iter().map(|h| h.id).collect::<Vec<_>>(), [1]);
        i.remove(&[2]);
        assert_eq!((i.hit(1).unwrap().bytes, i.list[0].bytes), (300, 1205));
        i.remove(&[1]);
        assert_eq!(i.list[0].bytes, 905);
        assert!(i.hit(3).is_none(), "지운 폴더의 안도 사라진다");
        i.remove(&[1]);
        assert_eq!(i.list[0].bytes, 905);
    }

    #[test]
    fn fr_mon_102_hard_links_count_once() {
        let mut i = Index::new("/v");
        let d = i.push(0, "d", Kind::Folder, 0, 0, DIR).unwrap();
        i.push(d, "one", Kind::Other, 700, 0, LINKED);
        let two = i.push(d, "two", Kind::Other, 700, 0, LINKED | REPEAT).unwrap();
        assert_eq!(
            (i.hit(d).unwrap().bytes, i.hit(two).unwrap().bytes, i.hit(two).unwrap().frees),
            (700, 700, Some(0))
        );
        assert_eq!(i.find(&Query::default(), 0, 9).bytes, 700);
        i.remove(&[two]);
        assert_eq!(i.hit(d).unwrap().bytes, 700);
    }

    #[test]
    fn filter_ids_round_trip() {
        assert!(KindFilter::IDS.iter().all(|i| KindFilter::parse(i).unwrap().id() == *i));
        assert!(Age::IDS.iter().all(|i| Age::parse(i).unwrap().id() == *i));
        assert!(Age::parse("over-3").is_none());
        assert_eq!(kind_of("Photos Library.photoslibrary", true), Kind::Image);
        assert_eq!((kind_of(".zip", false), kind_of("a.ZIP", false)), (Kind::Other, Kind::Archive));
    }
}
