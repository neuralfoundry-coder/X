//! 업로드 흐름 (FR-CAP-080–083, 085): 대상 고르기, 승인, 진행률, 취소, 다시 시도.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::json;
use x_core::{CmdResult, CommandError, Done};
use x_i18n::LocalizedText;
use x_viewmodel::{ActionVm, HudKind, HudVm};

use crate::MODULE_ID;
use crate::config::Target;
use crate::image;
use crate::instance::{Inner, failed};
use crate::upload::{self, Item, Progress, UploadError};

const APPROVED: &str = "upload_approved";
const MAX_FILE: u64 = 2 << 30;

#[derive(Clone)]
pub(crate) struct UploadJob {
    target: Target,
    name: String,
    mime: &'static str,
    bytes: Arc<Vec<u8>>,
    /// 링크를 적을 기록.
    capture: Option<i64>,
    progress: Arc<Progress>,
    pub(crate) running: bool,
}

fn mime(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

impl Inner {
    fn target(&self, id: Option<&str>) -> Result<Target, CommandError> {
        let c = self.cfg.read();
        match id.filter(|i| !i.is_empty()) {
            Some(id) => c.targets.iter().find(|t| t.id == id),
            None => c.targets.first(),
        }
        .cloned()
        .ok_or_else(|| failed("capture.error.no_target"))
    }

    pub async fn upload_capture(self: &Arc<Self>, id: i64, target: Option<&str>) -> CmdResult {
        if !self.pro() {
            return Err(CommandError::ProRequired);
        }
        let t = self.target(target)?;
        // 승인을 기다리는 동안 가렸을 수 있으므로 이미지는 승인받은 뒤에 만든다.
        self.approve(&t).await?;
        let (img, shot, redacted) = self.flat(id).await?;
        // 녹화는 저장된 파일을 올린다.
        if shot.video {
            let f = self.file_of(id).await.ok_or_else(|| failed("capture.error.gone"))?;
            return self.upload_file(f, target, Some(id)).await;
        }
        let (format, quality, native) = {
            let c = self.cfg.read();
            (c.format, c.quality, c.native_scale)
        };
        let (_, stem) = self.file_name(&shot, img.w, img.h);
        let (format, bytes) = self
            .ctx
            .blocking(move |_| {
                let img = if native { img } else { Arc::new(image::to_logical(&img)) };
                let format = format.for_size(&img);
                image::encode(&img, format, quality).map(|b| (format, b))
            })
            .await
            .map_err(|_| failed("capture.error.save"))?;
        let r = self
            .run_upload(UploadJob {
                target: t,
                name: format!("{stem}.{}", format.ext()),
                mime: format.mime(),
                bytes: Arc::new(bytes),
                capture: Some(id),
                progress: Arc::default(),
                running: false,
            })
            .await;
        if r.is_ok() && redacted {
            self.discard_original(id).await;
        }
        r
    }

    pub async fn upload_file(self: &Arc<Self>, path: PathBuf, target: Option<&str>, capture: Option<i64>) -> CmdResult {
        if !self.pro() {
            return Err(CommandError::ProRequired);
        }
        let target = self.target(target)?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let bytes = self
            .ctx
            .blocking(move |_| {
                let m = std::fs::metadata(&path).ok().filter(|m| m.is_file() && m.len() <= MAX_FILE)?;
                let _ = m;
                std::fs::read(&path).ok()
            })
            .await
            .ok_or_else(|| failed("capture.error.read_file"))?;
        let mime = mime(&name);
        self.run_upload(UploadJob {
            target,
            name,
            mime,
            bytes: Arc::new(bytes),
            capture,
            progress: Arc::default(),
            running: false,
        })
        .await
    }

    /// 처음 쓰거나 정의가 바뀐 대상은 이 기기에서 승인받는다 (T-09).
    async fn approve(&self, t: &Target) -> Result<(), CommandError> {
        let state = &self.ctx.env.state;
        let mut ok: Vec<String> =
            state.get(MODULE_ID, APPROVED).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        let print = upload::fingerprint(t);
        if ok.contains(&print) {
            return Ok(());
        }
        let r = self
            .ask(
                LocalizedText::new("capture.upload.approve_title"),
                LocalizedText::new("capture.upload.approve_body").arg("host", upload::host(t)).arg("id", &t.id),
                &["approve", "cancel"],
            )
            .await;
        if r.as_deref() != Some("approve") {
            return Err(CommandError::Cancelled);
        }
        ok.push(print);
        state.set(MODULE_ID, APPROVED, json!(ok));
        Ok(())
    }

    async fn run_upload(self: &Arc<Self>, mut job: UploadJob) -> CmdResult {
        self.approve(&job.target).await?;
        job.running = true;
        job.progress = Arc::default();
        {
            let mut st = self.st.lock();
            if st.job.as_ref().is_some_and(|j| j.running) {
                return Err(failed("capture.error.upload_busy"));
            }
            st.job = Some(job.clone());
        }
        let (weak, tasks, progress) = (self.weak(), self.ctx.tasks.clone(), job.progress.clone());
        let ticker = self.ctx.env.scheduler.every(
            Duration::from_millis(500),
            Some(self.ctx.account.clone()),
            Arc::new(move || {
                let (weak, p) = (weak.clone(), progress.clone());
                tasks.spawn(async move {
                    if let Some(i) = weak.upgrade() {
                        i.upload_hud(p.fraction());
                    }
                });
            }),
        );
        self.upload_hud(0.0);
        let j = job.clone();
        let r = self
            .ctx
            .blocking(move |p| {
                let secret = if j.target.secret.is_empty() {
                    None
                } else {
                    p.secrets.get(&j.target.secret).ok().flatten().and_then(|b| String::from_utf8(b).ok())
                };
                let item = Item { name: &j.name, mime: j.mime, bytes: j.bytes.clone() };
                upload::upload(&j.target, &item, secret.as_deref(), &j.progress)
            })
            .await;
        self.ctx.env.scheduler.cancel(ticker);
        match r {
            Ok(link) => {
                self.st.lock().job = None;
                self.copy_text(link.clone()).await?;
                if let Some(id) = job.capture.filter(|i| *i > 0) {
                    let l = link.clone();
                    self.with_history(move |h| h.set_link(id, &l)).await;
                }
                self.hud(HudKind::Success, "icon.capture.upload", LocalizedText::new("capture.done.uploaded"), None);
                Ok(Done::ok().result(json!({ "link": link })))
            }
            Err(e) => {
                if let Some(j) = &mut self.st.lock().job {
                    j.running = false;
                }
                let text = match e {
                    UploadError::Cancelled => {
                        self.st.lock().job = None;
                        self.hud(
                            HudKind::Info,
                            "icon.capture.close",
                            LocalizedText::new("capture.upload.cancelled"),
                            None,
                        );
                        return Err(CommandError::Cancelled);
                    }
                    UploadError::BadTarget(f) => LocalizedText::new("capture.upload.bad_target").arg("field", f),
                    UploadError::NoSecret => LocalizedText::new("capture.upload.no_secret"),
                    UploadError::Network => LocalizedText::new("capture.upload.network"),
                    UploadError::Status(c, body) => {
                        LocalizedText::new("capture.upload.status").arg("code", c).arg("body", body)
                    }
                    UploadError::NoLink(body) => LocalizedText::new("capture.upload.no_link").arg("body", body),
                };
                // 응답 본문은 화면에만 보이고 커맨드 결과(활동 기록)에는 남기지 않는다.
                self.hud(
                    HudKind::Error,
                    "icon.capture.upload",
                    text,
                    Some(("capture.upload.retry", "capture.upload.retry")),
                );
                Err(failed("capture.error.upload"))
            }
        }
    }

    fn upload_hud(&self, fraction: f32) {
        if !self.st.lock().job.as_ref().is_some_and(|j| j.running) {
            return;
        }
        self.ctx.env.shell.hud(HudVm {
            kind: HudKind::Info,
            icon: "icon.capture.upload".into(),
            text: self.t("capture.upload.progress"),
            action: Some(ActionVm {
                label: self.t("capture.ask.cancel"),
                command: "capture.upload.cancel".into(),
                args_json: String::new(),
            }),
            secondary: None,
            duration_ms: 2000,
            progress: Some(fraction),
        });
    }

    pub fn cancel_upload(&self) -> CmdResult {
        match &self.st.lock().job {
            Some(j) if j.running => {
                j.progress.cancelled.store(true, Ordering::Relaxed);
                Ok(Done::ok())
            }
            _ => Err(failed("capture.error.no_upload")),
        }
    }

    pub async fn retry_upload(self: &Arc<Self>) -> CmdResult {
        let job = self.st.lock().job.clone().filter(|j| !j.running);
        match job {
            // 실패한 뒤에 가렸을 수 있으므로 옛 바이트를 다시 보내지 않고 지금 모습으로 만든다.
            Some(UploadJob { capture: Some(id), target, .. }) => self.upload_capture(id, Some(&target.id)).await,
            Some(mut j) => {
                // 그 사이 설정을 고쳤으면 고친 대상으로 보낸다.
                j.target = self.target(Some(&j.target.id))?;
                self.run_upload(j).await
            }
            None => Err(failed("capture.error.no_upload")),
        }
    }
}
