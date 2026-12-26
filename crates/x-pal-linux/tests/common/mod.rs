//! 시험용 화면 서버와 버스. 모두 임시로 띄우고 시험이 끝나면 없앤다. 실제 세션은 건드리지 않는다.
#![cfg(target_os = "linux")]
#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct Proc(pub Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn spawn(c: &mut Command) -> Proc {
    Proc(c.stdin(Stdio::null()).spawn().unwrap_or_else(|e| panic!("{c:?}: {e} (tools/linux 이미지에서 돌린다)")))
}

/// 조건이 될 때까지 기다린다.
#[track_caller]
pub fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "시간 초과: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 단축키 하나(`W-F1`)와 제목 표시줄 끌기만 남긴 openbox 설정. 다른 앱과의 충돌 시험에 쓴다.
const OPENBOX: &str = r#"<?xml version="1.0"?><openbox_config xmlns="http://openbox.org/3.4/rc">
<theme><name>Clearlooks</name></theme>
<keyboard><keybind key="W-F1"><action name="Restart"/></keybind></keyboard>
<mouse><dragThreshold>2</dragThreshold><screenEdgeWarpTime>0</screenEdgeWarpTime><context name="Titlebar">
<mousebind button="Left" action="Drag"><action name="Move"/></mousebind></context></mouse></openbox_config>"#;

/// Xvfb와 (원하면) openbox.
pub struct XServer {
    pub display: String,
    _wm: Option<Proc>,
    _server: Proc,
    _conf: tempfile::NamedTempFile,
}

impl XServer {
    pub fn start(wm: bool) -> Self {
        let mut server = spawn(
            Command::new("Xvfb")
                .args(["-displayfd", "1", "-screen", "0", "1600x900x24", "-nolisten", "tcp"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        );
        let mut line = String::new();
        BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let display = format!(":{}", line.trim());
        // 기본 단축키(C-A-Left, A-space …)가 시험의 조합과 겹치지 않게 비운 설정을 쓴다.
        let conf = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(conf.path(), OPENBOX).unwrap();
        let wm = wm.then(|| {
            spawn(
                Command::new("openbox")
                    .env("DISPLAY", &display)
                    .arg("--config-file")
                    .arg(conf.path())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null()),
            )
        });
        Self { display, _wm: wm, _server: server, _conf: conf }
    }
}

/// 시험용 메시지 버스.
pub struct Bus {
    pub address: String,
    _p: Proc,
    mocks: Vec<Proc>,
}

impl Bus {
    pub fn start() -> Self {
        let mut p = spawn(
            Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
                .stdout(Stdio::piped()),
        );
        let mut line = String::new();
        BufReader::new(p.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
        Self { address: line.trim().to_string(), _p: p, mocks: Vec::new() }
    }

    /// python-dbusmock 템플릿을 띄운다.
    pub fn mock(&mut self, template: &str, name: &str, params: &str) {
        let mut c = Command::new("python3");
        c.args(["-m", "dbusmock", "--template", template, "--parameters", params]);
        c.env("DBUS_SYSTEM_BUS_ADDRESS", &self.address).env("DBUS_SESSION_BUS_ADDRESS", &self.address);
        self.mocks.push(spawn(c.stdout(Stdio::null())));
        let conn = self.connect();
        let p = zbus::blocking::fdo::DBusProxy::new(&conn).unwrap();
        until(name, || p.name_has_owner(name.try_into().unwrap()).unwrap().then_some(()));
    }

    pub fn connect(&self) -> zbus::blocking::Connection {
        zbus::blocking::connection::Builder::address(self.address.as_str()).unwrap().build().unwrap()
    }
}

/// 빈 뿌리: 시험이 이 컴퓨터의 상태에 흔들리지 않는다.
pub fn dirs() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for p in ["proc", "sys", "dev", "data", "share/applications", "run"] {
        std::fs::create_dir_all(d.path().join(p)).unwrap();
    }
    d
}

pub fn put(d: &tempfile::TempDir, path: &str, text: &str) -> PathBuf {
    let p = d.path().join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, text).unwrap();
    p
}
