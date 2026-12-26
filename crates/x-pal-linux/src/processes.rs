//! 프로세스 (specs/05 §4.7). `/proc`만 읽는다.

use std::collections::{BTreeSet, HashMap};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use x_pal::*;

use crate::desktop::AppIndex;
use crate::util::{Roots, file_name, io_err, read};

/// 프로세스가 사는 동안 바뀌지 않는 것. 표본마다 다시 읽지 않는다.
#[derive(Clone)]
struct Fixed {
    name: String,
    app_id: Option<String>,
    owner: ProcessOwner,
}

pub struct LinuxProcesses {
    roots: Roots,
    apps: Arc<AppIndex>,
    windows: Arc<dyn Windows>,
    cache: Mutex<HashMap<(i32, u64), Fixed>>,
}

struct Stat {
    comm: String,
    ppid: i32,
    cpu_ticks: u64,
    start_ticks: u64,
    rss_pages: u64,
}

/// `/proc/<pid>/stat`. 이름에 공백과 괄호가 들어갈 수 있어 마지막 `)`를 기준으로 나눈다.
fn parse_stat(s: &str) -> Option<Stat> {
    let (open, close) = (s.find('(')?, s.rfind(')')?);
    let f: Vec<&str> = s.get(close + 2..)?.split_whitespace().collect();
    let n = |i: usize| f.get(i)?.parse::<u64>().ok();
    Some(Stat {
        comm: s[open + 1..close].to_string(),
        ppid: f.get(1)?.parse().ok()?,
        cpu_ticks: n(11)? + n(12)?,
        start_ticks: n(19)?,
        rss_pages: n(21)?,
    })
}

/// systemd가 앱에 붙이는 단위 이름에서 앱 식별자를 꺼낸다.
/// `app[-실행기]-<ID>-<난수>.scope`, `app[-실행기]-<ID>[@<난수>].service`
fn app_from_cgroup(cgroup: &str, known: impl Fn(&str) -> bool) -> Option<String> {
    let unit = cgroup.lines().last()?.rsplit('/').find(|u| u.starts_with("app-"))?;
    let body = unit.strip_prefix("app-")?;
    let body = match body.strip_suffix(".scope") {
        Some(b) => b.rsplit_once('-').map_or(b, |(a, _)| a),
        None => {
            let b = body.strip_suffix(".service")?;
            b.split_once('@').map_or(b, |(a, _)| a)
        }
    };
    // 실행기 이름이 있을 수도 없을 수도 있다. 설치된 앱과 맞는 쪽을 고른다.
    let whole = body.replace("\\x2d", "-");
    let short = body.split_once('-').map(|(_, b)| b.replace("\\x2d", "-"));
    [Some(whole), short].into_iter().flatten().find(|c| known(c))
}

impl LinuxProcesses {
    pub fn new(roots: Roots, apps: Arc<AppIndex>, windows: Arc<dyn Windows>) -> Self {
        Self { roots, apps, windows, cache: Mutex::default() }
    }

    fn pids(&self) -> Vec<i32> {
        std::fs::read_dir(&self.roots.proc)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .collect()
    }

    fn fixed(&self, dir: &Path, st: &Stat) -> Fixed {
        let cmd = std::fs::read(dir.join("cmdline")).unwrap_or_default();
        let argv0 = cmd.split(|b| *b == 0).next().map(|a| String::from_utf8_lossy(a).into_owned()).unwrap_or_default();
        let exe = file_name(Path::new(argv0.split(' ').next().unwrap_or("")));
        // 커널은 이름을 15자에서 자른다. 실행 파일 이름이 그 뒤를 이으면 온전한 쪽을 쓴다.
        let name = if exe.len() > st.comm.len() && exe.starts_with(&st.comm) { exe.clone() } else { st.comm.clone() };
        // SAFETY: 인자 없는 조회다.
        let me = unsafe { libc::geteuid() };
        let owner = if dir.metadata().is_ok_and(|m| m.uid() == me) { ProcessOwner::Me } else { ProcessOwner::Other };
        let app_id = read(dir.join("cgroup"))
            .and_then(|c| app_from_cgroup(&c, |id| self.apps.contains(id)))
            .or_else(|| self.apps.by_exe(&exe));
        Fixed { name, app_id, owner }
    }
}

fn ticks_per_second() -> u64 {
    // SAFETY: 인자가 상수인 조회다.
    (unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).max(1) as u64
}

fn page_size() -> u64 {
    // SAFETY: 인자가 상수인 조회다.
    (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).max(1) as u64
}

impl Processes for LinuxProcesses {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn list(&self) -> PalResult<Vec<ProcessSample>> {
        let boot: u64 = read(self.roots.proc.join("stat"))
            .and_then(|s| s.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok())
            .unwrap_or(0);
        let (hz, page) = (ticks_per_second(), page_size());
        let mut cache = self.cache.lock();
        let mut next = HashMap::with_capacity(cache.len());
        let mut out = Vec::new();
        for pid in self.pids() {
            let dir = self.roots.proc.join(pid.to_string());
            // 읽는 사이에 끝난 프로세스는 건너뛴다.
            let Some(st) = read(dir.join("stat")).as_deref().and_then(parse_stat) else { continue };
            let key = (pid, st.start_ticks);
            let f = cache.remove(&key).unwrap_or_else(|| self.fixed(&dir, &st));
            out.push(ProcessSample {
                pid,
                name: f.name.clone(),
                app_id: f.app_id.clone(),
                cpu_time_ns: Some(st.cpu_ticks * (1_000_000_000 / hz)),
                resident_bytes: Some(st.rss_pages * page),
                started_us: boot * 1_000_000 + st.start_ticks * (1_000_000 / hz),
                owner: f.owner,
                // 1번과 커널 스레드(2번과 그 자식).
                essential: pid <= 2 || st.ppid == 2,
            });
            next.insert(key, f);
        }
        *cache = next;
        Ok(out)
    }

    fn terminate(&self, pid: i32, force: bool) -> PalResult<()> {
        if pid <= 1 {
            return Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.processes.not_permitted") });
        }
        // SAFETY: 메모리를 넘기지 않는 호출이다. 0과 음수(프로세스 그룹)는 위에서 막았다.
        if unsafe { libc::kill(pid, if force { libc::SIGKILL } else { libc::SIGTERM }) } == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        Err(match e.raw_os_error() {
            Some(libc::ESRCH) => PalError::NotFound,
            Some(libc::EPERM) => {
                PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.processes.not_permitted") }
            }
            _ => io_err(e),
        })
    }

    fn running_apps(&self) -> PalResult<Vec<String>> {
        let set: BTreeSet<String> = self
            .list()?
            .into_iter()
            .filter(|p| p.owner == ProcessOwner::Me)
            .filter_map(|p| p.app_id)
            .filter(|id| self.apps.visible(id))
            .collect();
        Ok(set.into_iter().collect())
    }

    /// 프로세스 시작을 알리는 커널 통로는 관리자 전용이다. 창이 생기고 닫히는 것으로 대신한다.
    fn watch_apps(&self, listener: Listener<()>) {
        self.windows.watch(Box::new(move |e| {
            if matches!(e, WindowEvent::Created(_) | WindowEvent::Closed(_)) {
                listener(());
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testfs::tree;
    use x_pal::unsupported::Unsupported;

    fn live() -> LinuxProcesses {
        let roots = Roots::from_env();
        LinuxProcesses::new(roots.clone(), Arc::new(AppIndex::new(roots)), Arc::new(Unsupported))
    }

    #[test]
    fn names_with_spaces_and_parens_parse() {
        let s = "42 (a) b (c)) S 1 42 42 0 -1 4 0 0 0 0 7 3 0 0 20 0 1 0 5000 1000 25 18 0";
        let st = parse_stat(s).unwrap();
        assert_eq!(
            (st.comm.as_str(), st.ppid, st.cpu_ticks, st.start_ticks, st.rss_pages),
            ("a) b (c)", 1, 10, 5000, 25)
        );
        assert!(parse_stat("garbage").is_none());
    }

    #[test]
    fn cgroup_units_name_the_app() {
        let known = |id: &str| matches!(id, "org.gnome.Nautilus" | "org.kde.kate" | "my-app");
        let f = |s: &str| app_from_cgroup(s, known);
        assert_eq!(
            f("0::/user.slice/app.slice/app-gnome-org.gnome.Nautilus-1234.scope").as_deref(),
            Some("org.gnome.Nautilus")
        );
        assert_eq!(f("0::/a/app-org.kde.kate@9f.service").as_deref(), Some("org.kde.kate"));
        assert_eq!(f("0::/a/app-flatpak-my\\x2dapp-77.scope").as_deref(), Some("my-app"));
        assert_eq!(f("0::/user.slice/session-2.scope"), None);
    }

    #[test]
    fn fr_mon_070_071_073_list_and_terminate_a_real_child() {
        let p = live();
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id() as i32;
        let all = p.list().unwrap();
        let s = all.iter().find(|s| s.pid == pid).unwrap();
        assert_eq!((s.name.as_str(), s.owner, s.essential), ("sleep", ProcessOwner::Me, false));
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as u64;
        assert!(now.abs_diff(s.started_us) < 10_000_000, "시작 시각이 지금과 10초 넘게 다르다");
        assert!(all.iter().any(|s| s.pid == 1 && s.essential));
        p.terminate(pid, false).unwrap();
        child.wait().unwrap();
        assert_eq!(p.terminate(pid, true), Err(PalError::NotFound));
        assert!(matches!(p.terminate(1, true), Err(PalError::Rejected { .. })));
        assert!(matches!(p.terminate(-1, true), Err(PalError::Rejected { .. })));
    }

    #[test]
    fn running_apps_come_from_the_index() {
        let d = tree(&[
            (
                "share/applications/org.example.Editor.desktop",
                "[Desktop Entry]\nType=Application\nName=Editor\nExec=editor %F\n",
            ),
            (
                "share/applications/hidden.desktop",
                "[Desktop Entry]\nType=Application\nName=H\nExec=helper\nNoDisplay=true\n",
            ),
            ("proc/stat", "btime 100\n"),
            ("proc/10/stat", "10 (editor) S 1 1 1 0 -1 4 0 0 0 0 7 3 0 0 20 0 1 0 5000 1000 25 18 0"),
            ("proc/10/cmdline", "/usr/bin/editor\0file"),
            ("proc/11/stat", "11 (helper) S 1 1 1 0 -1 4 0 0 0 0 7 3 0 0 20 0 1 0 5000 1000 25 18 0"),
            ("proc/11/cmdline", "helper"),
        ]);
        let roots = Roots::under(d.path());
        let p = LinuxProcesses::new(roots.clone(), Arc::new(AppIndex::new(roots)), Arc::new(Unsupported));
        assert_eq!(p.running_apps().unwrap(), ["org.example.Editor"]);
    }
}
