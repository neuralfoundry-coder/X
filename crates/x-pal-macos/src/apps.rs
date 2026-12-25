//! 앱 목록·실행과 파일 검색.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use core_foundation::base::CFType;
use notify::{RecursiveMode, Watcher};
use parking_lot::Mutex;
use x_pal::{AppEntry, Apps, Capability, FileHit, FileSearch, Listener, PalError, PalResult};

use crate::cf;
use crate::ws;

fn app_dirs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> =
        ["/Applications", "/System/Applications", "/System/Applications/Utilities"].iter().map(PathBuf::from).collect();
    if let Some(home) = std::env::var_os("HOME") {
        v.push(Path::new(&home).join("Applications"));
    }
    v
}

fn dict_str(d: &CFType, key: &str) -> Option<String> {
    cf::as_dict_ref(d).and_then(|r| cf::dict_string(r, key)).filter(|s| !s.trim().is_empty())
}

fn display_name(d: &CFType) -> Option<String> {
    dict_str(d, "CFBundleDisplayName").or_else(|| dict_str(d, "CFBundleName"))
}

/// 언어별 표시 이름: InfoPlist.loctable(새 시스템 앱) 또는 <lang>.lproj/InfoPlist.strings.
fn localized_name(resources: &Path, langs: &[&str]) -> Option<String> {
    if let Some(table) = cf::read_plist(&resources.join("InfoPlist.loctable")) {
        for l in langs {
            if let Some(entry) = cf::as_dict_ref(&table).and_then(|r| cf::dict_get(r, l))
                && let Some(n) = display_name(&entry)
            {
                return Some(n);
            }
        }
    }
    for l in langs {
        if let Some(d) = cf::read_plist(&resources.join(format!("{l}.lproj")).join("InfoPlist.strings"))
            && let Some(n) = display_name(&d)
        {
            return Some(n);
        }
    }
    None
}

fn read_app(path: &Path, running: &HashSet<String>) -> Option<AppEntry> {
    let contents = path.join("Contents");
    let info = cf::read_plist(&contents.join("Info.plist"))?;
    let id = dict_str(&info, "CFBundleIdentifier")?;
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let base = display_name(&info).unwrap_or_else(|| stem.clone());
    let res = contents.join("Resources");
    let mut localized = Vec::new();
    if let Some(ko) = localized_name(&res, &["ko", "Korean", "ko-KR"]) {
        localized.push(("ko".to_string(), ko));
    }
    let en = localized_name(&res, &["en", "English", "Base", "en-US"]).unwrap_or_else(|| base.clone());
    localized.push(("en".to_string(), en));
    // 파일 이름(Finder에 보이는 이름)도 검색되게 한다.
    if !localized.iter().any(|(_, n)| *n == stem) && stem != base {
        localized.push(("file".to_string(), stem));
    }
    Some(AppEntry {
        running: running.contains(&id),
        id,
        name: base,
        localized_names: localized,
        path: path.to_string_lossy().into_owned(),
    })
}

pub fn list_apps() -> Vec<AppEntry> {
    let running: HashSet<String> = ws::running_apps().into_iter().filter_map(|a| a.bundle_id).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    // Finder는 CoreServices에 있다.
    if let Some(a) = read_app(Path::new("/System/Library/CoreServices/Finder.app"), &running) {
        seen.insert(a.id.clone());
        out.push(a);
    }
    for dir in app_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "app") {
                continue;
            }
            if let Some(a) = read_app(&p, &running)
                && seen.insert(a.id.clone())
            {
                out.push(a);
            }
        }
    }
    out
}

pub struct MacApps {
    watchers: Mutex<Vec<notify::RecommendedWatcher>>,
}

impl MacApps {
    pub fn new() -> Self {
        Self { watchers: Mutex::new(Vec::new()) }
    }
}

impl Default for MacApps {
    fn default() -> Self {
        Self::new()
    }
}

fn run_checked(cmd: &mut Command) -> PalResult<()> {
    let st = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    match st {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => Err(PalError::NotFound),
        Err(e) => Err(PalError::Os(e.kind().to_string())),
    }
}

impl Apps for MacApps {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn list(&self) -> PalResult<Vec<AppEntry>> {
        Ok(list_apps())
    }

    /// `open -b`는 실행 중이면 앞으로 가져온다.
    fn launch(&self, id: &str) -> PalResult<()> {
        if id.is_empty() || id.starts_with('-') {
            return Err(PalError::NotFound);
        }
        run_checked(Command::new("/usr/bin/open").arg("-b").arg(id))
    }

    fn open_with(&self, id: &str, target: &str) -> PalResult<()> {
        // `--` 뒤는 옵션으로 해석되지 않는다.
        if id.is_empty() || id.starts_with('-') || target.is_empty() {
            return Err(PalError::NotFound);
        }
        run_checked(Command::new("/usr/bin/open").arg("-b").arg(id).arg("--").arg(target))
    }

    fn watch(&self, listener: Listener<()>) {
        let listener = Arc::new(listener);
        let l = listener.clone();
        let w = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if res.is_ok() {
                l(());
            }
        });
        let Ok(mut w) = w else { return };
        for d in app_dirs() {
            let _ = w.watch(&d, RecursiveMode::NonRecursive);
        }
        self.watchers.lock().push(w);
    }
}

// ───────────────────────────── 파일 검색 ─────────────────────────────

const MDFIND_TIMEOUT: Duration = Duration::from_secs(3);

pub struct MacFiles;

fn open_with(args: &[&str], path: &str) -> PalResult<()> {
    if !Path::new(path).exists() {
        return Err(PalError::NotFound);
    }
    let mut c = Command::new("/usr/bin/open");
    c.args(args).arg("--").arg(path);
    run_checked(&mut c)
}

impl FileSearch for MacFiles {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn query(&self, text: &str, roots: &[String], limit: usize) -> PalResult<Vec<FileHit>> {
        let text = text.trim();
        if text.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut cmd = Command::new("/usr/bin/mdfind");
        if roots.is_empty() {
            if let Some(home) = std::env::var_os("HOME") {
                cmd.arg("-onlyin").arg(home);
            }
        } else {
            for r in roots {
                cmd.arg("-onlyin").arg(r);
            }
        }
        cmd.arg("-name").arg(text);
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| PalError::Os(e.kind().to_string()))?;
        let pid = child.id() as i32;
        let mut stdout = child.stdout.take().ok_or_else(|| PalError::Os("stdout".into()))?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stdout.read_to_string(&mut s);
            let _ = child.wait();
            let _ = tx.send(s);
        });
        let (out, timed_out) = match rx.recv_timeout(MDFIND_TIMEOUT) {
            Ok(s) => (s, false),
            Err(_) => {
                // SAFETY: 우리가 띄운 자식 프로세스에 신호를 보낸다. 읽기 스레드가 wait로 거둔다.
                unsafe { libc::kill(pid, libc::SIGKILL) };
                (rx.recv().unwrap_or_default(), true)
            }
        };
        let hits: Vec<FileHit> = out
            .lines()
            .filter(|l| !l.is_empty())
            .take(limit)
            .map(|l| {
                let p = Path::new(l);
                FileHit {
                    path: l.to_string(),
                    name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    is_dir: p.is_dir(),
                }
            })
            .collect();
        if hits.is_empty() && timed_out {
            return Err(PalError::Timeout);
        }
        Ok(hits)
    }

    fn open(&self, path: &str) -> PalResult<()> {
        open_with(&[], path)
    }

    fn reveal(&self, path: &str) -> PalResult<()> {
        open_with(&["-R"], path)
    }

    fn edit_at(&self, path: &str, line: u32) -> PalResult<()> {
        use objc2_foundation::{NSBundle, NSString, NSURL};
        use x_pal::editor::{OpenAt, open_at};
        let unknown = || PalError::unsupported("pal.common.unsupported");
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        let app = objc2_app_kit::NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&url).ok_or_else(unknown)?;
        let id = NSBundle::bundleWithURL(&app).and_then(|b| b.bundleIdentifier()).ok_or_else(unknown)?.to_string();
        match open_at(&id, path, line).ok_or_else(unknown)? {
            OpenAt::Url(u) => run_checked(Command::new("/usr/bin/open").arg("-b").arg(id).arg("--").arg(u)),
            OpenAt::Tool { path: tool, args } => {
                let bundle = app.path().ok_or_else(unknown)?.to_string();
                run_checked(Command::new(Path::new(&bundle).join(tool)).args(args))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_list_non_empty() {
        let apps = list_apps();
        assert!(!apps.is_empty());
        let finder_like = apps.iter().find(|a| a.id == "com.apple.Safari" || a.id == "com.apple.calculator");
        if let Some(a) = finder_like {
            assert!(a.localized_names.iter().any(|(l, _)| l == "en"));
        }
        assert!(apps.iter().all(|a| !a.id.is_empty() && !a.name.is_empty()));
    }

    #[test]
    fn empty_query_is_empty() {
        assert!(MacFiles.query("  ", &[], 10).unwrap().is_empty());
    }
}
