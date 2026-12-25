//! sway(와 i3) IPC: 창 이동, 작업 영역, 포인터 설정. 공개된 프로토콜이다.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use x_pal::*;

use crate::desktop::AppIndex;

pub const RUN: u32 = 0;
pub const GET_WORKSPACES: u32 = 1;
pub const SUBSCRIBE: u32 = 2;
pub const GET_TREE: u32 = 4;
pub const GET_INPUTS: u32 = 100;
const MAGIC: &[u8; 6] = b"i3-ipc";
const MAX: usize = 32 << 20;

#[derive(Clone, Debug)]
pub struct Ipc {
    path: PathBuf,
}

fn gone(_: std::io::Error) -> PalError {
    PalError::Os("sway ipc".into())
}

fn write(s: &mut UnixStream, kind: u32, body: &str) -> std::io::Result<()> {
    let mut m = MAGIC.to_vec();
    m.extend((body.len() as u32).to_ne_bytes());
    m.extend(kind.to_ne_bytes());
    m.extend(body.as_bytes());
    s.write_all(&m)
}

fn read(s: &mut UnixStream) -> std::io::Result<Value> {
    let mut h = [0u8; 14];
    s.read_exact(&mut h)?;
    let len = u32::from_ne_bytes([h[6], h[7], h[8], h[9]]) as usize;
    if &h[..6] != MAGIC || len > MAX {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut b = vec![0; len];
    s.read_exact(&mut b)?;
    serde_json::from_slice(&b).map_err(std::io::Error::other)
}

impl Ipc {
    /// 소켓에 연결되는지 확인한다.
    pub fn open(path: PathBuf) -> Option<Self> {
        UnixStream::connect(&path).ok()?;
        Some(Self { path })
    }

    pub fn ask(&self, kind: u32, body: &str) -> PalResult<Value> {
        let mut s = UnixStream::connect(&self.path).map_err(gone)?;
        s.set_read_timeout(Some(Duration::from_secs(2))).map_err(gone)?;
        write(&mut s, kind, body).map_err(gone)?;
        read(&mut s).map_err(gone)
    }

    /// 명령을 실행한다. 하나라도 실패하면 오류다.
    pub fn command(&self, c: &str) -> PalResult<()> {
        let r = self.ask(RUN, c)?;
        let all = r.as_array().cloned().unwrap_or_default();
        if all.iter().all(|x| x["success"] == true) {
            Ok(())
        } else if all.iter().any(|x| x["error"].as_str().is_some_and(|e| e.contains("No matching node"))) {
            Err(PalError::NotFound)
        } else {
            Err(PalError::Os("sway command".into()))
        }
    }

    /// 이벤트를 받는 스레드. sway가 끝나면 멈춘다.
    pub fn subscribe(&self, events: &str, f: impl Fn(&Value) + Send + 'static) -> PalResult<()> {
        let mut s = UnixStream::connect(&self.path).map_err(gone)?;
        write(&mut s, SUBSCRIBE, events).map_err(gone)?;
        read(&mut s).map_err(gone)?;
        std::thread::Builder::new()
            .name("x-sway".into())
            .spawn(move || {
                while let Ok(v) = read(&mut s) {
                    f(&v);
                }
            })
            .map_err(crate::util::io_err)?;
        Ok(())
    }

    /// 보이는 작업 공간의 (출력, 영역). 막대가 차지한 자리는 빠져 있다.
    pub fn work_areas(&self) -> Vec<(String, Rect)> {
        let v = self.ask(GET_WORKSPACES, "").unwrap_or_default();
        let all = v.as_array().cloned().unwrap_or_default();
        all.iter()
            .filter(|w| w["visible"] == true)
            .filter_map(|w| Some((w["output"].as_str()?.to_string(), rect(&w["rect"]))))
            .collect()
    }
}

pub fn rect(v: &Value) -> Rect {
    let n = |k: &str| v[k].as_i64().unwrap_or(0) as i32;
    Rect::new(n("x"), n("y"), n("width"), n("height"))
}

pub struct SwayWindows {
    ipc: Ipc,
    apps: Arc<AppIndex>,
}

/// 앱의 식별자: Wayland는 `app_id`, XWayland는 창 클래스.
fn app_of(apps: &AppIndex, n: &Value) -> String {
    let p = &n["window_properties"];
    let class = n["app_id"].as_str().or(p["class"].as_str()).unwrap_or("");
    apps.by_class(class, p["instance"].as_str().unwrap_or(""))
}

fn info(apps: &AppIndex, n: &Value) -> WindowInfo {
    let mut frame = rect(&n["rect"]);
    // 제목 줄은 따로 온다. 화면에 보이는 창은 둘을 합친 것이다.
    let title = n["deco_rect"]["height"].as_i64().unwrap_or(0) as i32;
    frame.y -= title;
    frame.h += title;
    let fullscreen = n["fullscreen_mode"].as_i64().unwrap_or(0) != 0;
    WindowInfo {
        id: WindowId(n["id"].as_u64().unwrap_or(0)),
        app_id: app_of(apps, n),
        pid: n["pid"].as_i64().unwrap_or(0) as i32,
        frame,
        fullscreen,
        movable: !fullscreen,
        resizable: !fullscreen,
        is_dialog: matches!(n["window_properties"]["window_type"].as_str(), Some("dialog")),
        title: n["name"].as_str().map(String::from),
    }
}

/// 최근에 쓴 창부터. `focus`가 자식의 최근 순서를 준다.
fn views<'a>(n: &'a Value, out: &mut Vec<&'a Value>) {
    let kids: Vec<&Value> = ["floating_nodes", "nodes"].iter().filter_map(|k| n[*k].as_array()).flatten().collect();
    if kids.is_empty() && n["pid"].is_number() {
        out.push(n);
        return;
    }
    let order: Vec<u64> = n["focus"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
    let rank = |k: &Value| order.iter().position(|i| k["id"].as_u64() == Some(*i)).unwrap_or(usize::MAX);
    let mut kids = kids;
    kids.sort_by_key(|k| rank(k));
    kids.into_iter().for_each(|k| views(k, out));
}

impl SwayWindows {
    pub fn new(ipc: Ipc, apps: Arc<AppIndex>) -> Self {
        Self { ipc, apps }
    }

    fn with<T>(&self, f: impl FnOnce(&[&Value]) -> T) -> PalResult<T> {
        let tree = self.ipc.ask(GET_TREE, "")?;
        let mut v = Vec::new();
        views(&tree, &mut v);
        Ok(f(&v))
    }
}

impl Windows for SwayWindows {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn focused(&self) -> PalResult<Option<WindowInfo>> {
        self.with(|v| v.iter().find(|n| n["focused"] == true).map(|n| info(&self.apps, n)))
    }

    fn get(&self, id: WindowId) -> PalResult<WindowInfo> {
        self.with(|v| v.iter().find(|n| n["id"].as_u64() == Some(id.0)).map(|n| info(&self.apps, n)))?
            .ok_or(PalError::NotFound)
    }

    fn list(&self) -> PalResult<Vec<WindowInfo>> {
        self.with(|v| v.iter().filter(|n| n["visible"] == true).map(|n| info(&self.apps, n)).collect())
    }

    fn set_frame(&self, id: WindowId, f: Rect) -> PalResult<()> {
        if f.w <= 0 || f.h <= 0 {
            return Err(PalError::Os("empty frame".into()));
        }
        if self.get(id)?.fullscreen {
            return Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.linux.window_fullscreen") });
        }
        // 타일 창의 자리는 컴포지터가 정한다. 사용자의 배치를 깨지 않도록 떼어 내지 않고 이유를 말한다 (FR-WIN-085).
        let find =
            |v: &[&Value]| v.iter().find(|n| n["id"].as_u64() == Some(id.0)).map(|n| n["type"] == "floating_con");
        if !self.with(|v| find(v))?.ok_or(PalError::NotFound)? {
            return Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.linux.window_tiled") });
        }
        self.ipc.command(&format!(
            "[con_id={}] resize set {} px {} px, move absolute position {} px {} px",
            id.0, f.w, f.h, f.x, f.y
        ))
    }

    fn focus(&self, id: WindowId) -> PalResult<()> {
        self.ipc.command(&format!("[con_id={}] focus", id.0))
    }

    fn watch(&self, listener: Listener<WindowEvent>) {
        let apps = self.apps.clone();
        let last = parking_lot::Mutex::new(None::<String>);
        let _ = self.ipc.subscribe(r#"["window"]"#, move |e| {
            let n = &e["container"];
            let Some(id) = n["id"].as_u64().map(WindowId) else { return };
            match e["change"].as_str().unwrap_or("") {
                "new" => listener(WindowEvent::Created(id)),
                "close" => listener(WindowEvent::Closed(id)),
                "move" | "floating" | "fullscreen_mode" => listener(WindowEvent::Moved(id)),
                "focus" => {
                    listener(WindowEvent::Focused(id));
                    let app = app_of(&apps, n);
                    let changed = last.lock().replace(app.clone()).as_ref() != Some(&app);
                    if changed {
                        listener(WindowEvent::AppActivated(app));
                    }
                }
                _ => {}
            }
        });
    }

    fn is_visible(&self, id: WindowId) -> PalResult<bool> {
        self.with(|v| v.iter().find(|n| n["id"].as_u64() == Some(id.0)).map(|n| n["visible"] == true))?
            .ok_or(PalError::NotFound)
    }

    fn has_windows_elsewhere(&self, app: &str) -> PalResult<bool> {
        self.with(|v| v.iter().any(|n| n["visible"] != true && app_of(&self.apps, n) == app))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_lists_recent_windows_first() {
        let t = serde_json::json!({"id":1,"focus":[2],"nodes":[{"id":2,"focus":[4,3],"nodes":[
            {"id":3,"pid":10,"nodes":[],"focus":[],"rect":{"x":0,"y":20,"width":100,"height":80},"deco_rect":{"height":20}}],
            "floating_nodes":[{"id":4,"pid":11,"nodes":[],"focus":[]}]}]});
        let mut v = Vec::new();
        views(&t, &mut v);
        assert_eq!(v.iter().map(|n| n["id"].as_u64().unwrap()).collect::<Vec<_>>(), [4, 3]);
        let apps = AppIndex::new(crate::util::Roots::under(std::path::Path::new("/nonexistent")));
        assert_eq!(info(&apps, v[1]).frame, Rect::new(0, 0, 100, 100));
    }
}
