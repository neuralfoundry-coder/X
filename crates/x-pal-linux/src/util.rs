//! 파일 뿌리, 짧은 읽기, 외부 명령.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use notify::{RecursiveMode, Watcher};
use x_pal::{PalError, PalResult};

/// 커널과 사용자 데이터의 뿌리. 시험은 임시 폴더를 넣는다.
#[derive(Clone, Debug)]
pub struct Roots {
    pub proc: PathBuf,
    pub sys: PathBuf,
    pub dev: PathBuf,
    /// `$XDG_DATA_HOME`
    pub data_home: PathBuf,
    /// `$XDG_DATA_HOME` 다음에 보는 폴더들.
    pub data_dirs: Vec<PathBuf>,
    /// `$XDG_CONFIG_HOME`
    pub config_home: PathBuf,
    pub etc: PathBuf,
    /// `$XDG_RUNTIME_DIR`
    pub runtime: Option<PathBuf>,
}

impl Roots {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/".into());
        let abs = |k: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute());
        let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
        let dirs = if dirs.is_empty() { "/usr/local/share:/usr/share".to_string() } else { dirs };
        Self {
            proc: "/proc".into(),
            sys: "/sys".into(),
            dev: "/dev".into(),
            data_home: abs("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")),
            config_home: abs("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")),
            etc: "/etc".into(),
            data_dirs: dirs.split(':').filter(|d| d.starts_with('/')).map(PathBuf::from).collect(),
            runtime: abs("XDG_RUNTIME_DIR"),
        }
    }

    /// 모든 뿌리를 한 임시 폴더 아래로 (시험용).
    pub fn under(dir: &Path) -> Self {
        Self {
            proc: dir.join("proc"),
            sys: dir.join("sys"),
            dev: dir.join("dev"),
            data_home: dir.join("data"),
            config_home: dir.join("config"),
            etc: dir.join("etc"),
            data_dirs: vec![dir.join("share")],
            runtime: Some(dir.join("run")),
        }
    }
}

/// 앞뒤 공백을 뺀 파일 내용.
pub fn read(p: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

pub fn read_num<T: std::str::FromStr>(p: impl AsRef<Path>) -> Option<T> {
    read(p)?.parse().ok()
}

/// 폴더의 항목. 없으면 비어 있다. 순서는 이름순이라 결과가 흔들리지 않는다.
pub fn entries(p: impl AsRef<Path>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> =
        std::fs::read_dir(p).into_iter().flatten().filter_map(|e| e.ok()).map(|e| e.path()).collect();
    v.sort();
    v
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 오류 종류만 남긴다. 경로 같은 개인정보를 넣지 않는다.
pub fn io_err(e: std::io::Error) -> PalError {
    PalError::Os(e.kind().to_string())
}

/// `PATH`에서 실행 파일을 찾는다.
pub fn which(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let ok = |p: &Path| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if name.contains('/') {
        return Some(PathBuf::from(name)).filter(|p| ok(p));
    }
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| ok(p))
}

const TIMEOUT: Duration = Duration::from_secs(5);

/// 옆에 임시 파일을 쓰고 이름을 바꾼다. 중간에 끊겨도 원래 파일이 남는다.
pub fn write_atomic(p: &Path, text: &str) -> PalResult<()> {
    let dir = p.parent().ok_or(PalError::NotFound)?;
    std::fs::create_dir_all(dir).map_err(io_err)?;
    // 설정 파일이 링크면(dotfiles) 가리키는 파일을 고친다.
    let real = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let tmp = real.with_file_name(format!(".{}.x-{}", file_name(&real), std::process::id()));
    let r = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &real));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r.map_err(io_err)
}

/// 정해진 도구를 시간 제한을 두고 실행하고 표준 출력을 돌려준다.
pub fn run(program: &str, args: &[&str]) -> PalResult<String> {
    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(io_err)?;
    let mut out = child.stdout.take().expect("파이프로 열었다");
    let reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = std::io::Read::read_to_end(&mut out, &mut s);
        String::from_utf8_lossy(&s).into_owned()
    });
    let end = Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait().map_err(io_err)? {
            Some(s) => break s,
            None if Instant::now() >= end => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PalError::Timeout);
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let text = reader.join().unwrap_or_default();
    if status.success() { Ok(text) } else { Err(PalError::Os(format!("exit {}", status.code().unwrap_or(-1)))) }
}

/// 폴더들을 감시하고, 변화가 `quiet` 동안 멎으면 한 번 알린다. 프로세스가 끝날 때까지 돈다.
pub fn watch_dirs(dirs: Vec<PathBuf>, recursive: bool, quiet: Duration, f: impl Fn() + Send + 'static) {
    let _ = std::thread::Builder::new().name("x-dir-watch".into()).spawn(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        let Ok(mut w) = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
            if e.is_ok_and(|e| e.kind.is_create() || e.kind.is_remove() || e.kind.is_modify()) {
                let _ = tx.send(());
            }
        }) else {
            return;
        };
        let mode = if recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
        let mut any = false;
        for d in &dirs {
            any |= w.watch(d, mode).is_ok();
        }
        if !any {
            return;
        }
        while rx.recv().is_ok() {
            while rx.recv_timeout(quiet).is_ok() {}
            f();
        }
    });
}

/// 시험용 가짜 procfs·sysfs.
#[cfg(test)]
pub mod testfs {
    use std::path::Path;

    pub fn put(root: &Path, path: &str, text: &str) {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    pub fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (p, t) in files {
            put(d.path(), p, t);
        }
        d
    }
}
