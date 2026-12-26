//! 앱 목록과 실행 (specs/01 §4.4).

use std::collections::HashSet;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use x_pal::*;

use crate::bus::{Buses, Options, call, proxy};
use crate::desktop::{AppIndex, Entry};
use crate::util::{io_err, watch_dirs, which};

pub struct LinuxApps {
    index: Arc<AppIndex>,
    processes: Arc<dyn Processes>,
    windows: Arc<dyn Windows>,
    buses: Buses,
}

impl LinuxApps {
    pub fn new(index: Arc<AppIndex>, processes: Arc<dyn Processes>, windows: Arc<dyn Windows>, buses: Buses) -> Self {
        Self { index, processes, windows, buses }
    }

    /// D-Bus로 활성화하는 앱. 이미 떠 있으면 앱이 스스로 앞으로 나온다.
    fn activate(&self, id: &str) -> PalResult<()> {
        let c = self.buses.session()?;
        let path = format!("/{}", id.replace('.', "/").replace('-', "_"));
        call(&proxy(&c, id, &path, "org.freedesktop.Application")?, "Activate", &(Options::new(),))
    }

    fn spawn(&self, e: &Entry) -> PalResult<()> {
        let mut argv = e.argv.clone();
        if argv.is_empty() {
            return Err(PalError::NotFound);
        }
        if e.terminal {
            let t = ["xdg-terminal-exec", "x-terminal-emulator"].iter().find(|t| which(t).is_some());
            let Some(t) = t else { return Err(PalError::unsupported("pal.linux.no_terminal")) };
            if *t == "x-terminal-emulator" {
                argv.insert(0, "-e".into());
            }
            argv.insert(0, t.to_string());
        }
        // X의 자원 묶음에 넣지 않는다. X를 다시 시작할 때 systemd가 앱까지 끝내기 때문이다.
        if which("systemd-run").is_some() && self.buses.has(false, "org.freedesktop.systemd1") {
            let unit = format!("app-x-{}-{}.scope", e.id.replace('-', "\\x2d"), std::process::id() ^ now_ms());
            let pre = ["systemd-run", "--user", "--scope", "--quiet", "--collect", "--slice=app.slice"];
            let mut full: Vec<String> = pre.iter().map(|s| s.to_string()).collect();
            full.extend([format!("--unit={unit}"), "--".into()]);
            full.append(&mut argv);
            argv = full;
        }
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
        if !e.cwd.is_empty() {
            c.current_dir(&e.cwd);
        }
        let mut child = c.spawn().map_err(io_err)?;
        // 끝난 자식을 거둔다. 앱이 도는 동안 스레드 하나가 잠들어 있다.
        let _ = std::thread::Builder::new().name("x-app-wait".into()).stack_size(64 << 10).spawn(move || child.wait());
        Ok(())
    }
}

fn now_ms() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u32)
}

/// `ko_KR`, `en_GB@x` → 앞의 언어 코드. 같은 언어는 처음 것만 남긴다.
fn languages(names: &[(String, String)]) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut v: Vec<_> = names.iter().collect();
    // 지역이 없는 이름이 먼저다.
    v.sort_by_key(|(l, _)| l.len());
    v.into_iter()
        .filter_map(|(l, n)| {
            let lang = l.split(['_', '@', '.']).next()?.to_string();
            seen.insert(lang.clone()).then(|| (lang, n.clone()))
        })
        .collect()
}

impl Apps for LinuxApps {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn list(&self) -> PalResult<Vec<AppEntry>> {
        let running: HashSet<String> = self.processes.running_apps().unwrap_or_default().into_iter().collect();
        Ok(self
            .index
            .shown()
            .into_iter()
            .map(|e| {
                let mut localized_names = languages(&e.names);
                if !localized_names.iter().any(|(l, _)| l == "en") {
                    localized_names.push(("en".into(), e.name.clone()));
                }
                AppEntry {
                    running: running.contains(&e.id),
                    path: e.path.to_string_lossy().into_owned(),
                    id: e.id,
                    name: e.name,
                    localized_names,
                }
            })
            .collect())
    }

    fn launch(&self, id: &str) -> PalResult<()> {
        let e = self.index.get(id).ok_or(PalError::NotFound)?;
        // 창이 있으면 앞으로 가져온다 (FR-LAU-041).
        if let Ok(list) = self.windows.list()
            && let Some(w) = list.iter().find(|w| w.app_id == id)
            && self.windows.focus(w.id).is_ok()
        {
            return Ok(());
        }
        if e.dbus && self.activate(id).is_ok() {
            return Ok(());
        }
        self.spawn(&e)
    }

    /// 실행 줄에 파일이나 주소 자리가 없는 앱은 끝에 붙인다. 파일만 받는 앱에는 `file://`를 경로로 바꿔 준다.
    fn open_with(&self, id: &str, target: &str) -> PalResult<()> {
        let mut e = self.index.get(id).ok_or(PalError::NotFound)?;
        let path = crate::files::uri_path(target).unwrap_or_else(|| target.to_string());
        if path.starts_with('/') && !std::path::Path::new(&path).exists() {
            return Err(PalError::NotFound);
        }
        if e.argv.is_empty() {
            return Err(PalError::unsupported("pal.linux.no_open_with"));
        }
        // `-`로 시작하는 이름이 선택지로 읽히지 않게 절대 경로나 주소만 넘긴다.
        if !path.starts_with('/') && !path.contains("://") && !path.starts_with("mailto:") {
            return Err(PalError::NotFound);
        }
        e.argv.push(path);
        self.spawn(&e)
    }

    fn watch(&self, listener: Listener<()>) {
        let index = self.index.clone();
        watch_dirs(self.index.dirs(), true, Duration::from_millis(500), move || {
            index.invalidate();
            listener(());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::Roots;
    use crate::util::testfs::{put, tree};
    use x_pal::unsupported::Unsupported;

    fn apps(d: &tempfile::TempDir) -> LinuxApps {
        let roots = Roots::under(d.path());
        let ix = Arc::new(AppIndex::new(roots));
        let no = Some("unix:path=/nonexistent".to_string());
        LinuxApps::new(ix, Arc::new(Unsupported), Arc::new(Unsupported), Buses::with(no.clone(), no))
    }

    #[test]
    fn fr_lau_041_launch_runs_the_entry_and_missing_apps_fail() {
        let d = tree(&[]);
        let out = d.path().join("ran here");
        put(
            d.path(),
            "share/applications/t.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nName=T\nName[ko_KR]=티\nExec=touch \"{}\" %F\n",
                out.display()
            ),
        );
        let a = apps(&d);
        let l = a.list().unwrap();
        assert_eq!(l[0].localized_names, [("ko".to_string(), "티".to_string()), ("en".into(), "T".into())]);
        a.launch("t").unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while !out.exists() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(out.exists());
        assert_eq!(a.launch("nope"), Err(PalError::NotFound));
    }

    #[test]
    fn fr_lau_041_installing_an_app_is_noticed() {
        let d = tree(&[("share/applications/keep", "")]);
        let a = apps(&d);
        assert!(a.list().unwrap().is_empty());
        let (tx, rx) = std::sync::mpsc::channel();
        a.watch(Box::new(move |()| {
            let _ = tx.send(());
        }));
        std::thread::sleep(Duration::from_millis(200));
        put(d.path(), "share/applications/n.desktop", "[Desktop Entry]\nType=Application\nName=N\nExec=true\n");
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(a.list().unwrap()[0].id, "n");
    }
}
