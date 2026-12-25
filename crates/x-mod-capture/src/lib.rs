//! 캡처 모듈 (specs/08).
//!
//! 흐름: 커맨드 → 선택(셸의 오버레이가 `x_viewmodel::capture_select`를 직접 쥔다) → 프레임 받기 →
//! 클립보드 → 저장·기록·썸네일. 셸은 뷰 모델을 그리고 의도만 돌려준다.
//!
//! 시스템 상태를 바꾸지 않으므로 복구 장부에 적을 것이 없다. 죽은 녹화는 다음 시작 때 살린다.
#![forbid(unsafe_code)]
#![allow(clippy::result_large_err)]

pub mod annot;
pub mod config;
pub mod draw;
pub mod editor;
pub mod history;
pub mod image;
mod instance;
pub mod name;
mod recorder;
pub mod redact;
pub mod stitch;
mod surfaces;
pub mod text;
pub mod upload;
mod uploader;

use std::sync::Arc;

use async_trait::async_trait;
use x_core::{
    ArgKind, ArgSpec, Availability, CommandSpec, Concurrency, Grade, ModuleContext, ModuleError, ModuleFactory,
    ModuleInstance, ModuleManifest, Risk, Tier, TileSpec,
};
use x_i18n::LocalizedText;
use x_ipc::launch::{ProcessLauncher, SharedLauncher};
use x_pal::Permission;

pub use instance::forget_external;

pub const MODULE_ID: &str = "capture";
/// 상태 저장소 키. 에이전트는 이 둘이 있으면 시작할 때 모듈을 로드한다 (고정 창 복원, 죽은 녹화 살리기).
pub const PINS_KEY: &str = "pins";
pub const RECORDING_KEY: &str = "recording";

#[derive(Clone)]
pub struct CaptureModule {
    /// 이미지 해독과 GIF 변환을 맡길 작업 프로세스 (ADR-003).
    pub worker: SharedLauncher,
}

impl Default for CaptureModule {
    fn default() -> Self {
        Self { worker: Arc::new(ProcessLauncher) }
    }
}

fn one_of(name: &str, values: &[&str]) -> ArgSpec {
    ArgSpec::new(name, ArgKind::Enum { values: values.iter().map(|s| s.to_string()).collect() })
}

/// 인자 이름이 다른 모듈과 겹쳐도 뜻에 맞는 이름표를 쓰게 한다.
fn labeled(label: &str, a: ArgSpec) -> ArgSpec {
    ArgSpec { label: LocalizedText::new(format!("arg.{label}")), ..a }
}

fn commands() -> Vec<CommandSpec> {
    let wayland = Availability { macos: Grade::A, windows: Grade::A, linux: Grade::B };
    let cmd = |id: &str, icon: &str, words: &[&str]| CommandSpec::new(id, icon).availability(wayland).keywords(words);
    let shot = |id: &str, icon: &str, words: &[&str]| {
        cmd(id, icon, words)
            // 선택 중에 다시 부르면 앞 호출을 대신해 선택을 취소하거나 모드를 바꾼다.
            .concurrency(Concurrency::CancelPrevious)
            .arg(labeled("capture-delay", ArgSpec::new("delay", ArgKind::Duration)))
            .arg(labeled("capture-after", ArgSpec::new("after", ArgKind::List { item: Box::new(ArgKind::String) })))
            .signals(&["capture.selection.active"])
            // `after`로 업로드까지 이어질 수 있다.
            .guarded()
    };
    let pick = |id: &str, icon: &str, words: &[&str]| {
        // 화면의 내용이 부른 쪽에 돌아갈 수 있다.
        cmd(id, icon, words).concurrency(Concurrency::CancelPrevious).signals(&["capture.selection.active"]).guarded()
    };
    let last = |id: &str, icon: &str, words: &[&str]| cmd(id, icon, words);
    vec![
        shot(
            "capture.screenshot.area",
            "icon.capture.area",
            &["캡처", "영역", "스크린샷", "screenshot", "area", "region"],
        ),
        shot("capture.screenshot.window", "icon.capture.window", &["캡처", "창", "스크린샷", "screenshot", "window"]),
        shot("capture.screenshot.screen", "icon.capture.screen", &["캡처", "전체 화면", "screenshot", "full screen"])
            // 고르는 과정이 없다. 잇달아 부르면 앞의 저장이 끊기지 않게 차례로 한다.
            .concurrency(Concurrency::Queue)
            .arg(labeled("capture-display", ArgSpec::new("display", ArgKind::String))),
        shot("capture.screenshot.repeat", "icon.capture.repeat", &["캡처", "다시", "마지막", "repeat", "last area"])
            .concurrency(Concurrency::Queue),
        pick("capture.screenshot.scroll", "icon.capture.scroll", &["스크롤 캡처", "긴 화면", "scrolling", "long"])
            .tier(Tier::Pro)
            .availability(Availability { macos: Grade::B, windows: Grade::B, linux: Grade::C })
            .arg(labeled("scroll-mode", one_of("mode", &["auto", "manual"]))),
        pick(
            "capture.record.toggle",
            "icon.capture.record",
            &["녹화", "화면 녹화", "record", "screen recording", "gif"],
        )
        .concurrency(Concurrency::Queue)
        .arg(labeled("record-target", one_of("target", &["area", "window", "screen"])))
        .arg(labeled("record-format", one_of("format", &["mp4", "gif"])))
        .signals(&["capture.record.active"]),
        cmd("capture.record.pause", "icon.capture.pause", &["녹화 일시 정지", "재개", "pause recording", "resume"]),
        cmd("capture.record.discard", "icon.system.trash", &["녹화 취소", "버리기", "discard recording"])
            .risk(Risk::Confirm)
            .signals(&["capture.record.active"]),
        pick("capture.text.recognize", "icon.capture.text", &["글자 인식", "텍스트", "OCR", "QR", "text", "recognize"])
            .arg(labeled("ocr-source", one_of("source", &["area", "last", "clipboard"]))),
        pick("capture.color.pick", "icon.capture.color", &["색상", "스포이드", "color", "picker", "eyedropper"])
            .arg(labeled("color-format", one_of("format", &["hex", "rgb", "hsl"]))),
        pick("capture.ruler.show", "icon.capture.ruler", &["자", "거리", "픽셀", "ruler", "measure"]),
        pick("capture.pin.area", "icon.capture.pin", &["고정", "화면에 고정", "pin", "float"])
            .signals(&["capture.pin.count"]),
        cmd("capture.pin.clipboard", "icon.capture.pin", &["클립보드 이미지 고정", "pin clipboard"])
            .signals(&["capture.pin.count"]),
        cmd("capture.pin.close-all", "icon.capture.pin-off", &["고정 창 닫기", "unpin all", "close pins"])
            .undoable()
            .signals(&["capture.pin.count"]),
        cmd("capture.pin.click-through", "icon.capture.click-through", &["클릭 통과", "click through", "ignore mouse"]),
        last("capture.last.copy", "icon.capture.copy", &["마지막 캡처 복사", "copy last"]),
        last("capture.last.annotate", "icon.capture.edit", &["마지막 캡처 주석", "편집", "annotate", "edit last"]),
        last("capture.last.pin", "icon.capture.pin", &["마지막 캡처 고정", "pin last"]),
        last("capture.last.save", "icon.capture.save", &["마지막 캡처 저장", "save last"]),
        last("capture.last.reveal", "icon.capture.reveal", &["파일 위치 열기", "reveal last", "finder"]),
        last("capture.last.upload", "icon.capture.upload", &["마지막 캡처 업로드", "upload last", "share link"])
            .guarded()
            .tier(Tier::Pro)
            .arg(labeled("upload-target", ArgSpec::new("target", ArgKind::String))),
        cmd("capture.editor.open", "icon.capture.edit", &["주석", "이미지 편집", "annotate", "markup"])
            .guarded()
            .arg(labeled("capture-path", ArgSpec::new("path", ArgKind::Path))),
        cmd("capture.history.show", "icon.capture.history", &["캡처 기록", "screenshot history"])
            .arg(labeled("history-query", ArgSpec::new("query", ArgKind::String))),
        cmd("capture.history.clear", "icon.system.trash", &["캡처 기록 지우기", "clear history"])
            .risk(Risk::Confirm)
            .arg(labeled("history-age", ArgSpec::new("older_than", ArgKind::Duration))),
        cmd("capture.upload.file", "icon.capture.upload", &["파일 업로드", "upload file"])
            .guarded()
            .tier(Tier::Pro)
            .arg(labeled("capture-path", ArgSpec::new("path", ArgKind::Path)).required())
            .arg(labeled("upload-target", ArgSpec::new("target", ArgKind::String))),
        cmd("capture.upload.cancel", "icon.capture.close", &["업로드 취소"]).hidden(),
        cmd("capture.upload.retry", "icon.capture.upload", &["업로드 다시 시도"]).hidden().tier(Tier::Pro),
    ]
}

#[async_trait]
impl ModuleFactory for CaptureModule {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(MODULE_ID, "icon.module.capture");
        m.commands = commands();
        m.permissions = vec![Permission::ScreenRecording];
        m.signals = vec!["capture.record.active", "capture.selection.active", "capture.pin.count"];
        m.unload_when_idle = true;
        // 녹화 중에만 상태가 온다.
        m.tiles = vec![
            TileSpec::new("capture.record.stop", "capture.record.stop", "icon.capture.stop", "capture.record.toggle"),
            TileSpec::new(
                "capture.record.pause",
                "capture.record.pause_short",
                "icon.capture.pause",
                "capture.record.pause",
            ),
        ];
        m
    }

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        Ok(instance::start(ctx, self.worker.clone()).await)
    }
}
