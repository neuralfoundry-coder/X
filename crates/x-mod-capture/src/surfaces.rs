//! 떠 있는 화면: 썸네일, 고정 창, 편집기, 기록, 코드 결과.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use x_core::{CmdResult, CommandError, Done, Feedback, Undo};
use x_i18n::LocalizedText;
use x_pal::PixelImage;
use x_store::captures::CaptureFilter;
use x_viewmodel::capture::*;
use x_viewmodel::frames;
use x_viewmodel::{HudKind, ShellRequest};

use crate::editor::{Editor, Effect, ToolMemory};
use crate::image;
use crate::instance::{COLORS, DragFile, HistoryView, Inner, Pin, Shot, TOOLS_KEY, Thumb, failed};
use crate::redact::Detector;
use crate::{MODULE_ID, PINS_KEY};

const MAX_THUMBS: usize = 5;
const MAX_PINS: usize = 20;
const PAGE: usize = 60;
const MIN_PIN: f64 = 24.0;
/// 끌어낸 파일을 받은 앱이 다 읽을 때까지 두는 시간. 다 읽었는지 알 방법이 없다.
const DRAG_GRACE: Duration = Duration::from_secs(60);

/// 저장하는 고정 창 (FR-CAP-042).
#[derive(Clone, Debug, Serialize, Deserialize)]
struct SavedPin {
    file: String,
    capture: Option<i64>,
    frame: RectVm,
    opacity: f64,
    click_through: bool,
}

fn num(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn word<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

impl Inner {
    fn action_button(&self, id: &str) -> ButtonVm {
        let icon = match id {
            "annotate" => "icon.capture.edit",
            "ocr" => "icon.capture.text",
            "delete" => "icon.system.trash",
            "keep" => "icon.capture.keep",
            other => {
                return ButtonVm::new(id, &format!("icon.capture.{other}"), self.t(&format!("capture.action.{id}")));
            }
        };
        ButtonVm::new(id, icon, self.t(&format!("capture.action.{id}")))
    }

    fn buttons(&self, ids: &[&str]) -> Vec<ButtonVm> {
        let pro = self.pro();
        ids.iter()
            .map(|id| {
                let mut b = self.action_button(id);
                if *id == "upload" && !pro {
                    b.disabled = Some(self.t("error.command.pro_required"));
                }
                b
            })
            .collect()
    }

    pub async fn file_of(&self, id: i64) -> Option<PathBuf> {
        if let Some(f) = self.st.lock().files.get(&id) {
            return Some(f.clone());
        }
        self.with_history(move |h| h.get(id).and_then(|e| e.file)).await.flatten()
    }

    /// 캡처 한 건에 하는 일. 썸네일·편집기·기록·`capture.last.*`가 함께 쓴다.
    pub async fn act(self: &Arc<Self>, id: i64, action: &str) -> CmdResult {
        let done = |key: &str, icon: &str| Done::ok().feedback(Feedback::success(icon, LocalizedText::new(key)));
        match action {
            "copy" => {
                let (img, shot, redacted) = self.flat(id).await?;
                let file = if shot.video { self.file_of(id).await } else { None };
                self.copy(img, file.as_deref()).await?;
                if redacted {
                    self.discard_original(id).await;
                }
                Ok(done("capture.done.copied", "icon.capture.copy"))
            }
            "save" => {
                let (img, shot, redacted) = self.flat(id).await?;
                if shot.video {
                    // 녹화는 이미 파일이다.
                    return self.reveal(id).await;
                }
                let p = self.save(img, &shot).await?;
                self.st.lock().files.insert(id, p.clone());
                if id > 0 {
                    let q = p.clone();
                    self.with_history(move |h| h.set_file(id, &q)).await;
                }
                if redacted {
                    self.discard_original(id).await;
                }
                Ok(done("capture.done.saved", "icon.capture.save").result(json!({ "id": id, "path": p })))
            }
            "annotate" => {
                if self.load(id).await?.2.video {
                    return Err(failed("capture.error.not_image"));
                }
                self.open_editor(id, false).await?;
                Ok(Done::ok())
            }
            "pin" => {
                let (img, shot, redacted) = self.flat(id).await?;
                self.pin(img, Some(id), shot.area).await?;
                if redacted {
                    self.discard_original(id).await;
                }
                Ok(Done::ok())
            }
            "ocr" => {
                let img = self.readable(id).await?;
                Ok(Done::ok().result(self.recognize((*img).clone()).await?))
            }
            "upload" => self.upload_capture(id, None).await,
            "reveal" => self.reveal(id).await,
            "keep" => {
                self.with_history(move |h| {
                    let kept = h.get(id).is_some_and(|e| e.kept);
                    h.set_kept(id, !kept)
                })
                .await;
                self.refresh_history().await;
                Ok(Done::ok())
            }
            "delete" => {
                self.close_thumb(id);
                {
                    let mut st = self.st.lock();
                    if st.last == Some(id) {
                        st.last = None;
                    }
                    if st.editor.as_ref().is_some_and(|e| e.capture == id) {
                        st.editor = None;
                        drop(st);
                        self.view("capture.editor", EditorVm::default());
                    }
                }
                self.with_history(move |h| h.delete(&[id])).await;
                self.st.lock().unsaved.remove(&id);
                self.purge_drags(|c| c == id).await;
                self.drop_unused();
                self.refresh_history().await;
                Ok(Done::ok())
            }
            _ => Err(CommandError::Ignored),
        }
    }

    async fn reveal(&self, id: i64) -> CmdResult {
        let f = self.file_of(id).await.filter(|f| f.exists()).ok_or_else(|| failed("capture.error.no_file"))?;
        self.ctx.blocking(move |p| p.files.reveal(&f.to_string_lossy())).await?;
        Ok(Done::ok())
    }

    /// 화면에서 온 동작. 실패를 HUD로 알린다.
    async fn act_ui(self: &Arc<Self>, id: i64, action: &str) {
        self.act_then(id, action, false).await;
    }

    /// `close`면 끝난 뒤에 썸네일을 닫는다. 먼저 닫으면 기록을 끈 캡처가 읽기 전에 버려진다.
    async fn act_then(self: &Arc<Self>, id: i64, action: &str, close: bool) {
        let me = self.clone();
        let action = action.to_string();
        // 업로드·글자 인식은 오래 걸리므로 다음 의도를 막지 않는다.
        self.ctx.tasks.spawn(async move {
            match me.act(id, &action).await {
                Ok(d) => {
                    if let Some(f) = d.feedback {
                        me.hud(HudKind::Success, &f.icon, f.text, None);
                    }
                }
                // 업로드 실패는 이유와 다시 시도 버튼을 이미 보였다.
                Err(CommandError::Failed { reason }) if reason.key == "capture.error.upload" => {}
                Err(e) => me.report(&e),
            }
            if close {
                me.close_thumb(id);
            }
        });
    }

    /// 가림을 적용해 내보냈으면 기록의 원본을 가린 이미지로 바꾼다 (FR-CAP-085, Pro).
    pub async fn discard_original(&self, id: i64) {
        if !self.cfg.read().discard_original || !self.pro() {
            return;
        }
        let Ok((flat, _, true)) = self.flat(id).await else { return };
        if id > 0 {
            let f = flat.clone();
            if !matches!(self.with_history(move |h| h.replace_original(id, &f)).await, Some(Ok(()))) {
                return self.warn("capture.error.history");
            }
        }
        // 먼저 고정해 둔 창에도 원본이 있다.
        let stale: Vec<i64> =
            self.st.lock().pins.iter().filter(|p| p.capture == Some(id)).map(|p| p.id).collect();
        if !stale.is_empty() {
            let (f, n) = (flat.clone(), stale.len());
            let files = self
                .with_history(move |h| (0..n).map(|_| h.save_pin(&f).ok()).collect::<Vec<_>>())
                .await
                .unwrap_or_else(|| vec![None; n]);
            {
                let mut st = self.st.lock();
                for (pin, file) in stale.iter().zip(files) {
                    let Some(p) = st.pins.iter_mut().find(|p| p.id == *pin) else { continue };
                    p.frame_handle = frames::publish(flat.w, flat.h, flat.rgba.clone());
                    p.frame.h = p.frame.w * f64::from(flat.h) / f64::from(flat.w.max(1));
                    p.image = flat.clone();
                    p.file = file;
                }
            }
            self.publish_pins(true);
            self.sweep_pins().await;
        }
        let vm = {
            let mut st = self.st.lock();
            st.unsaved.remove(&id);
            st.history.images.remove(&id);
            if let Some(m) = st.mem.get_mut(&id) {
                m.image = flat.clone();
                m.doc = Default::default();
            }
            match &mut st.editor {
                Some(e) if e.capture == id => {
                    let (memory, recent) = (e.memory.clone(), e.recent.clone());
                    *e = Editor::new(id, flat, Default::default(), memory, self.renderer(), e.fonts().to_vec());
                    e.recent = recent;
                    Some(e.vm(&|k| self.t(k)))
                }
                _ => None,
            }
        };
        if let Some(vm) = vm {
            self.view("capture.editor", vm);
        }
        self.refresh_history().await;
    }

    // ───────────────────────────── 썸네일 (FR-CAP-021, 022) ─────────────────────────────

    pub async fn add_thumb(self: &Arc<Self>, id: i64, img: &Arc<PixelImage>, file: Option<PathBuf>, video: bool) {
        let small = image::fit(img, 480);
        let t = Thumb {
            id,
            image: frames::publish(small.w, small.h, small.rgba),
            label: self.render(&LocalizedText::new("capture.thumb.label").arg("w", img.w).arg("h", img.h)),
            file,
            rev: 0,
            dragging: false,
            video,
            timer: None,
        };
        let old = {
            let mut st = self.st.lock();
            st.thumbs.push_front(t);
            if st.thumbs.len() > MAX_THUMBS { st.thumbs.back().map(|t| t.id) } else { None }
        };
        if let Some(o) = old {
            self.close_thumb(o);
        }
        self.arm_thumb(id);
        self.publish_thumbs();
    }

    fn arm_thumb(self: &Arc<Self>, id: i64) {
        let secs = self.cfg.read().thumb_timeout_s;
        self.disarm_thumb(id);
        if secs == 0 || self.st.lock().thumbs.iter().any(|t| t.id == id && t.dragging) {
            return;
        }
        let timer = self.timer(Duration::from_secs(secs), false, move |i| Box::pin(async move { i.close_thumb(id) }));
        if let Some(t) = self.st.lock().thumbs.iter_mut().find(|t| t.id == id) {
            t.timer = Some(timer);
        }
    }

    fn disarm_thumb(&self, id: i64) {
        let t = self.st.lock().thumbs.iter_mut().find(|t| t.id == id).and_then(|t| t.timer.take());
        if let Some(t) = t {
            self.ctx.env.scheduler.cancel(t);
        }
    }

    pub fn close_thumb(self: &Arc<Self>, id: i64) {
        self.disarm_thumb(id);
        self.st.lock().thumbs.retain(|t| t.id != id);
        self.retire_drags(id);
        self.publish_thumbs();
        self.drop_unused();
    }

    pub fn publish_thumbs(&self) {
        let corner = self.cfg.read().thumb_corner.clone();
        let items = {
            let st = self.st.lock();
            st.thumbs
                .iter()
                .map(|t| ThumbVm {
                    id: t.id,
                    image: t.image.get(),
                    label: t.label.clone(),
                    buttons: self.buttons(if t.video {
                        &["copy", "reveal", "upload", "close"]
                    } else {
                        &["annotate", "pin", "copy", "save", "ocr", "upload", "close"]
                    }),
                    file: t.file.as_ref().map(|f| f.to_string_lossy().into_owned()),
                })
                .collect()
        };
        self.view("capture.thumbs", ThumbsVm { corner, items });
    }

    fn drag_dir(&self) -> PathBuf {
        self.ctx.env.cache_dir.join("capture").join("drag")
    }

    /// 앞 실행이 지우지 못한 끌어내기용 파일을 지운다.
    pub async fn clean_drag_dir(&self) {
        let d = self.drag_dir();
        self.ctx.blocking(move |_| std::fs::remove_dir_all(d).ok()).await;
    }

    /// 끌어낼 파일을 준비한다: 포인터가 올라왔을 때 만들어 두면 끌기 시작에 늦지 않는다.
    async fn prepare_drag(self: &Arc<Self>, id: i64) {
        // 주석을 읽기 전에 번호를 본다. 만드는 사이에 고치면 번호가 달라진다.
        let rev = match self.st.lock().thumbs.iter().find(|t| t.id == id) {
            Some(t) if t.file.is_none() => t.rev,
            _ => return,
        };
        let Ok((img, shot, _)) = self.flat(id).await else { return };
        let (_, stem) = self.file_name(&shot, img.w, img.h);
        let dir = self.drag_dir().join(format!("{:08x}", rand::random::<u32>()));
        let (format, quality) = {
            let c = self.cfg.read();
            (c.format.for_size(&img), c.quality)
        };
        let f = self
            .ctx
            .blocking(move |_| {
                std::fs::create_dir_all(&dir).ok()?;
                let b = image::encode(&img, format, quality).ok()?;
                crate::instance::write_new(&dir, &stem, format.ext(), &b).ok()
            })
            .await;
        let Some(path) = f else { return };
        let stale = {
            let mut st = self.st.lock();
            match st.thumbs.iter_mut().find(|t| t.id == id && t.rev == rev && t.file.is_none()) {
                Some(t) => {
                    t.file = Some(path.clone());
                    st.drags.push(DragFile { capture: id, path, dragging: false, timer: None });
                    None
                }
                None => Some(path),
            }
        };
        match stale {
            Some(p) => self.ctx.blocking(move |_| remove_drag(&p)).await,
            None => self.publish_thumbs(),
        }
    }

    /// 이 캡처의 끌어내기용 사본을 유예 뒤에 지운다.
    fn retire_drags(self: &Arc<Self>, id: i64) {
        let paths: Vec<PathBuf> = {
            let st = self.st.lock();
            st.drags
                .iter()
                .filter(|d| d.capture == id && !d.dragging && d.timer.is_none())
                .map(|d| d.path.clone())
                .collect()
        };
        for p in paths {
            let q = p.clone();
            let timer = self.timer(DRAG_GRACE, false, move |i| {
                let q = q.clone();
                Box::pin(async move {
                    i.st.lock().drags.retain(|d| d.path != q);
                    i.ctx.blocking(move |_| remove_drag(&q)).await;
                })
            });
            match self.st.lock().drags.iter_mut().find(|d| d.path == p) {
                Some(d) => d.timer = Some(timer),
                None => self.ctx.env.scheduler.cancel(timer),
            }
        }
    }

    /// 끌고 있지 않은 사본을 바로 지운다.
    pub async fn purge_drags(&self, which: impl Fn(i64) -> bool) {
        let gone: Vec<DragFile> = {
            let mut st = self.st.lock();
            let (gone, keep) =
                std::mem::take(&mut st.drags).into_iter().partition(|d| which(d.capture) && !d.dragging);
            st.drags = keep;
            gone
        };
        if gone.is_empty() {
            return;
        }
        gone.iter().filter_map(|d| d.timer).for_each(|t| self.ctx.env.scheduler.cancel(t));
        self.ctx.blocking(move |_| gone.iter().for_each(|d| remove_drag(&d.path))).await;
    }

    /// 내용이 바뀌었다. 바뀌기 전 내용으로 만든 파일은 끌어낼 수 없다 (FR-CAP-036).
    async fn invalidate_drag(&self, id: i64) {
        let had = {
            let mut st = self.st.lock();
            st.thumbs.iter_mut().find(|t| t.id == id).is_some_and(|t| t.file.take().is_some())
        };
        if had {
            self.publish_thumbs();
        }
        self.purge_drags(|c| c == id).await;
    }

    /// 썸네일 그림을 지금 내용으로 바꾼다.
    async fn refresh_thumb(&self, id: i64) {
        if !self.st.lock().thumbs.iter().any(|t| t.id == id && t.rev > 0) {
            return;
        }
        let Ok((img, ..)) = self.flat(id).await else { return };
        let small = self.ctx.blocking(move |_| image::fit(&img, 480)).await;
        if let Some(t) = self.st.lock().thumbs.iter_mut().find(|t| t.id == id) {
            t.image = frames::publish(small.w, small.h, small.rgba);
        }
        self.publish_thumbs();
    }

    /// 기록에서 사라진 캡처의 썸네일과 끌어내기용 사본을 치운다.
    pub async fn forget_missing(self: &Arc<Self>) {
        let ids: Vec<i64> = {
            let st = self.st.lock();
            st.thumbs.iter().map(|t| t.id).chain(st.drags.iter().map(|d| d.capture)).filter(|i| *i > 0).collect()
        };
        if ids.is_empty() {
            return;
        }
        let gone = self
            .with_history(move |h| ids.into_iter().filter(|i| h.get(*i).is_none()).collect::<Vec<_>>())
            .await
            .unwrap_or_default();
        for id in &gone {
            self.st.lock().unsaved.remove(id);
            self.close_thumb(*id);
        }
        self.purge_drags(|c| gone.contains(&c)).await;
    }

    /// 끌기가 시작되거나 끝났다.
    fn set_dragging(&self, id: i64, on: bool) {
        let mut st = self.st.lock();
        let file = st.thumbs.iter_mut().find(|t| t.id == id).and_then(|t| {
            t.dragging = on;
            t.file.clone()
        });
        for d in st.drags.iter_mut().filter(|d| d.capture == id) {
            d.dragging = on && file.as_ref() == Some(&d.path);
        }
    }

    pub async fn on_thumb(self: &Arc<Self>, v: Value) {
        let Some(id) = v.get("id").and_then(Value::as_i64) else { return };
        match word(&v, "action") {
            // 포인터가 하나 위에 있어도 쌓인 것 모두를 붙잡아 둔다: 움직이는 동안 사라지면 안 된다.
            "enter" => {
                let ids: Vec<i64> = self.st.lock().thumbs.iter().map(|t| t.id).collect();
                ids.iter().for_each(|i| self.disarm_thumb(*i));
                self.prepare_drag(id).await;
            }
            "leave" => {
                let ids: Vec<i64> = self.st.lock().thumbs.iter().map(|t| t.id).collect();
                ids.iter().for_each(|i| self.arm_thumb(*i));
            }
            "dragging" => {
                self.disarm_thumb(id);
                self.set_dragging(id, true);
            }
            // 놓지 않고 그만두었다.
            "drag-end" => {
                self.set_dragging(id, false);
                let current = {
                    let st = self.st.lock();
                    st.thumbs.iter().find(|t| t.id == id).and_then(|t| t.file.clone())
                };
                if current.is_none() {
                    self.purge_drags(|c| c == id).await;
                }
                self.arm_thumb(id);
            }
            "dragged" => {
                self.set_dragging(id, false);
                self.close_thumb(id);
                // 끌어낸 것도 내보낸 것이다. 가림이 없으면 아무 일도 하지 않는다.
                self.discard_original(id).await;
            }
            "close" => self.close_thumb(id),
            "open" => {
                let video = self.st.lock().thumbs.iter().any(|t| t.id == id && t.video);
                self.act_then(id, if video { "reveal" } else { "annotate" }, true).await;
            }
            a => self.act_then(id, a, matches!(a, "annotate" | "pin")).await,
        }
    }

    // ───────────────────────────── 고정 창 (FR-CAP-040–043) ─────────────────────────────

    /// 찍은 자리가 있으면 그 자리에 찍은 크기로, 없으면 포인터가 있는 화면 가운데에 띄운다.
    pub async fn pin(
        self: &Arc<Self>,
        img: Arc<PixelImage>,
        capture: Option<i64>,
        area: Option<RectVm>,
    ) -> Result<(), CommandError> {
        if self.st.lock().pins.len() >= MAX_PINS {
            return Err(failed("capture.error.too_many_pins"));
        }
        let s = f64::from(img.scale.max(1.0));
        let (w, h) = (f64::from(img.w) / s, f64::from(img.h) / s);
        let frame = match area {
            // 자르거나 그림자가 붙어 크기가 달라졌으면 가운데를 맞춘다.
            Some(a) => RectVm::new(a.x + (a.w - w) / 2.0, a.y + (a.h - h) / 2.0, w, h),
            None => {
                let ds = self.displays().await?;
                let d =
                    ds.iter().find(|d| d.primary).or(ds.first()).ok_or_else(|| failed("capture.error.no_display"))?;
                let f = d.work_area;
                let k = (f64::from(f.w) * 0.8 / w).min(f64::from(f.h) * 0.8 / h).min(1.0);
                let (w, h) = (w * k, h * k);
                RectVm::new(
                    f64::from(f.x) + (f64::from(f.w) - w) / 2.0,
                    f64::from(f.y) + (f64::from(f.h) - h) / 2.0,
                    w,
                    h,
                )
            }
        };
        let i = img.clone();
        let file = self.with_history(move |h| h.save_pin(&i).ok()).await.flatten();
        let mut st = self.st.lock();
        let id = st.pins.iter().map(|p| p.id).max().unwrap_or(0) + 1;
        st.pins.push(Pin {
            id,
            capture,
            frame_handle: frames::publish(img.w, img.h, img.rgba.clone()),
            image: img,
            frame,
            opacity: 1.0,
            click_through: false,
            file,
            window: None,
        });
        drop(st);
        self.publish_pins(true);
        Ok(())
    }

    fn publish_pins(&self, save: bool) {
        let (vm, saved) = {
            let st = self.st.lock();
            let menu = |p: &Pin| {
                let mut b = self.buttons(&["copy", "save", "annotate", "original-size", "click-through", "close"]);
                for x in &mut b {
                    x.on = x.id == "click-through" && p.click_through;
                }
                b
            };
            (
                PinsVm {
                    items: st
                        .pins
                        .iter()
                        .map(|p| PinVm {
                            id: p.id,
                            image: p.frame_handle.get(),
                            frame: p.frame,
                            opacity: p.opacity,
                            click_through: p.click_through,
                            label: self.t("capture.pin.label"),
                            menu: menu(p),
                        })
                        .collect(),
                },
                st.pins
                    .iter()
                    .filter_map(|p| {
                        Some(SavedPin {
                            file: p.file.clone()?,
                            capture: p.capture,
                            frame: p.frame,
                            opacity: p.opacity,
                            click_through: p.click_through,
                        })
                    })
                    .collect::<Vec<_>>(),
            )
        };
        self.ctx.env.bus.set("capture.pin.count", json!(vm.items.len()));
        self.view("capture.pins", vm);
        if save {
            let state = &self.ctx.env.state;
            if saved.is_empty() {
                state.remove(MODULE_ID, PINS_KEY);
            } else {
                state.set(MODULE_ID, PINS_KEY, json!(saved));
            }
        }
    }

    pub async fn restore_pins(self: &Arc<Self>) {
        let saved: Vec<SavedPin> = self
            .ctx
            .env
            .state
            .get(MODULE_ID, PINS_KEY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        // 저장소를 열 수 없으면(비밀 저장소 잠김) 목록을 지우지 않고 다음 시작을 기다린다.
        if self.history().await.is_none() {
            return;
        }
        let loaded = self
            .with_history(move |h| {
                h.keep_pins(&saved.iter().map(|s| s.file.clone()).collect::<Vec<_>>());
                saved
                    .into_iter()
                    .take(MAX_PINS)
                    .filter_map(|s| h.load_pin(&s.file).ok().map(|i| (s, i)))
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
        {
            let mut st = self.st.lock();
            for (n, (s, img)) in loaded.into_iter().enumerate() {
                st.pins.push(Pin {
                    id: n as i64 + 1,
                    capture: s.capture,
                    frame_handle: frames::publish(img.w, img.h, img.rgba.clone()),
                    image: Arc::new(img),
                    frame: s.frame,
                    opacity: s.opacity.clamp(0.1, 1.0),
                    click_through: s.click_through,
                    file: Some(s.file),
                    window: None,
                });
            }
        }
        self.publish_pins(true);
    }

    async fn sweep_pins(&self) {
        let keep: Vec<String> = self.st.lock().pins.iter().filter_map(|p| p.file.clone()).collect();
        self.with_history(move |h| h.keep_pins(&keep)).await;
    }

    pub async fn close_all_pins(self: &Arc<Self>) -> CmdResult {
        let closed = std::mem::take(&mut self.st.lock().pins);
        if closed.is_empty() {
            return Err(failed("capture.error.no_pins"));
        }
        self.publish_pins(true);
        self.sweep_pins().await;
        let n = closed.len();
        let list: Vec<_> =
            closed.into_iter().map(|p| (p.image, p.capture, p.frame, p.opacity, p.click_through)).collect();
        let weak = self.weak();
        let undo = Undo::new("capture.undo.pins", move || async move {
            let Some(i) = weak.upgrade() else { return Ok(()) };
            for (img, capture, frame, opacity, through) in list {
                i.pin(img, capture, None).await?;
                if let Some(p) = i.st.lock().pins.last_mut() {
                    (p.frame, p.opacity, p.click_through) = (frame, opacity, through);
                }
            }
            i.publish_pins(true);
            Ok(())
        });
        Ok(Done::ok()
            .feedback(Feedback::info("icon.capture.pin-off", LocalizedText::new("capture.done.unpinned").arg("n", n)))
            .undo(undo))
    }

    /// 하나라도 통과 중이면 모두 끄고, 아니면 모두 켠다. 통과 중인 창은 메뉴를 열 수 없어 이 커맨드로 되돌린다.
    pub async fn toggle_click_through(&self) -> CmdResult {
        let on = {
            let mut st = self.st.lock();
            if st.pins.is_empty() {
                return Err(failed("capture.error.no_pins"));
            }
            let on = !st.pins.iter().any(|p| p.click_through);
            st.pins.iter_mut().for_each(|p| p.click_through = on);
            on
        };
        self.publish_pins(true);
        let key = if on { "capture.done.click_through_on" } else { "capture.done.click_through_off" };
        Ok(Done::ok().feedback(Feedback::success("icon.capture.click-through", key)))
    }

    pub async fn on_pin(self: &Arc<Self>, v: Value) {
        let Some(id) = v.get("id").and_then(Value::as_i64) else { return };
        let action = word(&v, "action").to_string();
        let mut through = false;
        let other = {
            let mut st = self.st.lock();
            let Some(p) = st.pins.iter_mut().find(|p| p.id == id) else { return };
            let mut other = None;
            let ratio = f64::from(p.image.h) / f64::from(p.image.w.max(1));
            match action.as_str() {
                // 셸이 이미 옮긴 결과라 다시 그리게 하지 않는다.
                "moved" => {
                    if let (Some(x), Some(y), Some(w)) = (num(&v, "x"), num(&v, "y"), num(&v, "w")) {
                        let w = w.max(MIN_PIN);
                        p.frame = RectVm::new(x, y, w, w * ratio);
                    }
                }
                // 스크롤: 가운데를 두고 비율대로.
                "zoom" => {
                    let k = num(&v, "factor").unwrap_or(1.0).clamp(0.5, 2.0);
                    let w = (p.frame.w * k).clamp(MIN_PIN, 10_000.0);
                    let h = w * ratio;
                    let (cx, cy) = (p.frame.x + p.frame.w / 2.0, p.frame.y + p.frame.h / 2.0);
                    p.frame = RectVm::new(cx - w / 2.0, cy - h / 2.0, w, h);
                }
                "opacity" => p.opacity = num(&v, "value").unwrap_or(1.0).clamp(0.1, 1.0),
                "original-size" => {
                    let s = f64::from(p.image.scale.max(1.0));
                    p.frame = RectVm::new(p.frame.x, p.frame.y, f64::from(p.image.w) / s, f64::from(p.image.h) / s);
                }
                "click-through" => {
                    p.click_through = !p.click_through;
                    through = p.click_through;
                }
                "window" => {
                    p.window = v.get("number").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
                    return;
                }
                "close" => st.pins.retain(|p| p.id != id),
                _ => other = Some((p.image.clone(), p.capture)),
            }
            other
        };
        if let Some((img, capture)) = other {
            if let Err(e) = self.pin_action(&action, img, capture).await {
                self.report(&e);
            }
            return;
        }
        self.publish_pins(true);
        if through {
            self.hud(
                HudKind::Info,
                "icon.capture.click-through",
                LocalizedText::new("capture.done.click_through_on"),
                Some(("capture.pin.turn_off", "capture.pin.click-through")),
            );
        }
        if action == "close" {
            self.sweep_pins().await;
            self.drop_unused();
        }
    }

    async fn pin_action(
        self: &Arc<Self>,
        action: &str,
        img: Arc<PixelImage>,
        capture: Option<i64>,
    ) -> Result<(), CommandError> {
        match action {
            "copy" => {
                self.copy(img, None).await?;
                self.hud(HudKind::Success, "icon.capture.copy", LocalizedText::new("capture.done.copied"), None);
            }
            "save" => {
                self.save(img, &Shot::of("import", None, None)).await?;
                self.hud(HudKind::Success, "icon.capture.save", LocalizedText::new("capture.done.saved"), None);
            }
            "annotate" => {
                let id = match capture {
                    Some(id) if self.load(id).await.is_ok() => id,
                    // 기록에서 지워졌으면 고정한 이미지로 새로 연다.
                    _ => self.remember(img, Shot::of("import", None, None), None).await,
                };
                self.open_editor(id, false).await?;
            }
            _ => {}
        }
        Ok(())
    }

    // ───────────────────────────── 편집기 ─────────────────────────────

    pub async fn open_editor(self: &Arc<Self>, id: i64, crop: bool) -> Result<(), CommandError> {
        self.close_editor().await;
        let (img, doc, _) = self.load(id).await?;
        let state = &self.ctx.env.state;
        let memory: ToolMemory = state
            .get(MODULE_ID, TOOLS_KEY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_else(|| ToolMemory { redact: self.cfg.read().redact_style, ..Default::default() });
        let fonts = self.ctx.blocking(|p| p.capture.fonts()).await.unwrap_or_default();
        let mut e = Editor::new(id, img.clone(), doc, memory, self.renderer(), fonts);
        e.suggest_style = self.cfg.read().redact_style;
        e.recent = state
            .get(MODULE_ID, COLORS)
            .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
            .unwrap_or_default()
            .iter()
            .filter_map(|c| parse_hex(c))
            .collect();
        if crop {
            e.handle(EditorIntent::Tool { id: "crop".into() });
        }
        let vm = e.vm(&|k| self.t(k));
        self.st.lock().editor = Some(e);
        self.view("capture.editor", vm);
        if self.pro() && self.cfg.read().suggest {
            let me = self.clone();
            self.ctx.tasks.spawn(async move { me.suggest(id, img).await });
        }
        Ok(())
    }

    /// 민감 정보를 찾아 제안만 한다 (FR-CAP-084). 검사는 기기 안에서 끝난다.
    async fn suggest(self: Arc<Self>, id: i64, img: Arc<PixelImage>) {
        let (langs, patterns, custom) = {
            let c = self.cfg.read();
            (c.ocr_languages.clone(), c.patterns.clone(), c.custom_patterns.clone())
        };
        let (hits, bad) = self
            .ctx
            .blocking(move |p| {
                let (d, bad) = Detector::new(&patterns, &custom);
                let lines = p.capture.ocr(&img, &langs).unwrap_or_default();
                (d.suggest(&lines), bad)
            })
            .await;
        if !bad.is_empty() {
            let t = LocalizedText::new("capture.warn.bad_pattern").arg("pattern", bad.join(", "));
            self.hud(HudKind::Warning, "icon.warning", t, None);
        }
        if hits.is_empty() {
            return;
        }
        let vm = {
            let mut st = self.st.lock();
            let Some(e) = st.editor.as_mut().filter(|e| e.capture == id) else { return };
            e.set_suggestions(hits);
            e.vm(&|k| self.t(k))
        };
        self.view("capture.editor", vm);
    }

    /// 주석을 기록에 적는다 (FR-CAP-033).
    async fn persist_doc(&self) {
        let (id, doc) = {
            let mut st = self.st.lock();
            let Some(e) = st.editor.as_mut().filter(|e| e.dirty) else { return };
            e.dirty = false;
            let r = (e.capture, e.doc.clone());
            if let Some(m) = st.mem.get_mut(&r.0) {
                m.doc = r.1.clone();
            }
            r
        };
        if id > 0 {
            let d = doc.clone();
            if matches!(self.with_history(move |h| h.set_doc(id, &d)).await, Some(Ok(()))) {
                self.st.lock().unsaved.remove(&id);
            } else {
                self.st.lock().unsaved.insert(id, doc);
                self.warn("capture.error.history");
            }
        }
    }

    pub async fn close_editor(&self) {
        let Some(id) = self.st.lock().editor.as_ref().map(|e| e.capture) else { return };
        self.persist_doc().await;
        self.st.lock().editor = None;
        self.view("capture.editor", EditorVm::default());
        self.refresh_thumb(id).await;
        self.drop_unused();
    }

    pub async fn on_editor(self: &Arc<Self>, v: Value) {
        let Ok(intent) = serde_json::from_value::<EditorIntent>(v) else { return };
        let (effect, id, edited) = {
            let mut st = self.st.lock();
            let Some(e) = &mut st.editor else { return };
            let before = e.doc.clone();
            let effect = e.handle(intent);
            let (id, edited) = (e.capture, e.doc != before);
            if edited && let Some(t) = st.thumbs.iter_mut().find(|t| t.id == id) {
                t.rev += 1;
            }
            (effect, id, edited)
        };
        if edited {
            self.invalidate_drag(id).await;
        }
        match effect {
            Effect::None => return,
            Effect::Close => return self.close_editor().await,
            Effect::Redraw => {}
            Effect::Memory => {
                let m = self.st.lock().editor.as_ref().map(|e| json!(e.memory));
                if let Some(m) = m {
                    self.ctx.env.state.set(MODULE_ID, TOOLS_KEY, m);
                }
            }
            Effect::Action(a) => {
                self.persist_doc().await;
                self.act_ui(id, &a).await;
                return;
            }
        }
        let vm = self.st.lock().editor.as_mut().map(|e| e.vm(&|k| self.t(k)));
        if let Some(vm) = vm {
            self.view("capture.editor", vm);
        }
    }

    // ───────────────────────────── 기록 화면 (FR-CAP-076, 077) ─────────────────────────────

    pub async fn show_history(self: &Arc<Self>, query: &str) -> CmdResult {
        {
            let mut st = self.st.lock();
            st.history = HistoryView { open: true, query: query.into(), shown: PAGE, ..Default::default() };
        }
        self.refresh_history().await;
        Ok(Done::ok())
    }

    pub async fn refresh_history(&self) {
        let (query, app, mode, date, shown, have) = {
            let st = self.st.lock();
            let h = &st.history;
            if !h.open {
                return;
            }
            let have: Vec<i64> = h.images.keys().copied().collect();
            (h.query.clone(), h.app.clone(), h.mode.clone(), h.date.clone(), h.shown, have)
        };
        let since = match date.as_str() {
            "today" => Some(0),
            "week" => Some(6),
            "month" => Some(29),
            _ => None,
        }
        .map(day_start);
        let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
        let f = CaptureFilter { app_id: some(&app), mode: some(&mode), since, until: None };
        let q = query.clone();
        let found = self
            .with_history(move |h| {
                let (items, more) = h.list(&f, &q, 0, shown);
                let thumbs: Vec<_> = items
                    .iter()
                    .filter(|e| !have.contains(&e.id))
                    .filter_map(|e| Some((e.id, h.thumb(e.id).ok()?)))
                    .collect();
                (items, more, thumbs, h.apps())
            })
            .await;
        let Some((items, more, thumbs, apps)) = found else {
            self.view(
                "capture.history",
                HistoryVm {
                    visible: true,
                    title: self.t("capture.history.title"),
                    message: Some(self.t("capture.error.history")),
                    ..Default::default()
                },
            );
            return;
        };
        let images = {
            let mut st = self.st.lock();
            let h = &mut st.history;
            for (id, t) in thumbs {
                h.images.insert(id, frames::publish(t.w, t.h, t.rgba));
            }
            h.images.retain(|id, _| items.iter().any(|e| e.id == *id));
            h.images.iter().map(|(k, v)| (*k, v.get())).collect::<std::collections::HashMap<_, _>>()
        };
        let all = |label: &str| vec![(String::new(), self.t(label))];
        let choice = |id: &str, prefix: &str| (id.to_string(), self.t(&format!("{prefix}.{id}")));
        let mut app_list = all("capture.history.all_apps");
        app_list.extend(apps);
        let mut modes = all("capture.history.all_modes");
        modes.extend(["area", "window", "screen", "scroll", "record", "import"].map(|m| choice(m, "capture.mode")));
        let mut dates = all("capture.history.all_dates");
        dates.extend(["today", "week", "month"].map(|d| choice(d, "capture.history")));
        let vm_items: Vec<HistoryItemVm> = items
            .into_iter()
            .map(|e| {
                let when = chrono::DateTime::from_timestamp(e.created_at, 0)
                    .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
                    .unwrap_or_default();
                let mut menu = if e.video {
                    self.buttons(&["copy", "reveal", "keep", "delete"])
                } else {
                    self.buttons(&["copy", "annotate", "pin", "save", "ocr", "reveal", "upload", "keep", "delete"])
                };
                for b in &mut menu {
                    if b.id == "keep" {
                        b.on = e.kept;
                    }
                    if b.id == "reveal" && e.file.is_none() {
                        b.disabled = Some(self.t("capture.error.no_file"));
                    }
                }
                HistoryItemVm {
                    id: e.id,
                    image: images.get(&e.id).copied(),
                    title: if e.app_name.is_empty() {
                        self.t(&format!("capture.mode.{}", e.mode))
                    } else {
                        e.app_name.clone()
                    },
                    subtitle: format!("{when} · {} × {}", e.w, e.h),
                    kept: e.kept,
                    menu,
                }
            })
            .collect();
        let message = vm_items.is_empty().then(|| {
            self.t(if !self.cfg.read().history {
                "capture.history.off"
            } else if query.is_empty() && app.is_empty() && mode.is_empty() && date.is_empty() {
                "capture.history.empty"
            } else {
                "capture.history.no_match"
            })
        });
        self.view(
            "capture.history",
            HistoryVm {
                visible: true,
                title: self.t("capture.history.title"),
                query,
                placeholder: self.t("capture.history.search"),
                items: vm_items,
                apps: app_list,
                modes,
                dates,
                app,
                mode,
                date,
                message,
                more,
            },
        );
    }

    pub async fn on_history(self: &Arc<Self>, v: Value) {
        let action = word(&v, "action").to_string();
        if let Some(id) = v.get("id").and_then(Value::as_i64) {
            return self.act_ui(id, &action).await;
        }
        {
            let mut st = self.st.lock();
            let h = &mut st.history;
            let value = word(&v, "value").to_string();
            if action != "more" {
                h.shown = PAGE;
            }
            match action.as_str() {
                "close" => {
                    *h = HistoryView::default();
                    drop(st);
                    self.view("capture.history", HistoryVm::default());
                    return;
                }
                "query" => h.query = value,
                "app" => h.app = value,
                "mode" => h.mode = value,
                "date" => h.date = value,
                "more" => h.shown += PAGE,
                _ => return,
            }
        }
        self.refresh_history().await;
    }

    pub async fn on_code(&self, id: &str) {
        let Some(text) = self.st.lock().code.take() else { return };
        self.view("capture.code", CodeVm::default());
        match id {
            "copy" => match self.copy_text(text).await {
                Ok(()) => {
                    self.hud(HudKind::Success, "icon.capture.copy", LocalizedText::new("capture.done.copied"), None);
                }
                Err(e) => self.report(&e),
            },
            "open" if text.starts_with("https://") || text.starts_with("http://") => {
                self.ctx.env.shell.request(ShellRequest::OpenUrl { url: text });
            }
            _ => {}
        }
    }

    pub fn hide_all(&self) {
        {
            let mut st = self.st.lock();
            st.history = HistoryView::default();
            st.code = None;
        }
        self.view("capture.history", HistoryVm::default());
        self.view("capture.code", CodeVm::default());
        self.view("capture.permission", PermissionVm::default());
    }
}

/// 파일과 그 파일만 담으려고 만든 폴더를 지운다.
fn remove_drag(p: &std::path::Path) {
    let _ = std::fs::remove_file(p);
    if let Some(d) = p.parent() {
        let _ = std::fs::remove_dir(d);
    }
}

/// `days`일 전 자정 (현지 시각, 유닉스 초).
fn day_start(days: i64) -> i64 {
    let d = chrono::Local::now().date_naive() - chrono::Days::new(days as u64);
    d.and_hms_opt(0, 0, 0).and_then(|t| t.and_local_timezone(chrono::Local).earliest()).map_or(0, |t| t.timestamp())
}

fn parse_hex(s: &str) -> Option<[u8; 4]> {
    let h = s.strip_prefix('#').filter(|h| h.len() == 6 && h.is_ascii())?;
    let b = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some([b(0)?, b(2)?, b(4)?, 255])
}
