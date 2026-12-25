//! 압축 모듈 (specs/04).
//!
//! 압축 파일의 바이트는 여기서 해석하지 않는다 (FR-ARC-070). 이 크레이트는 작업 프로세스(`x-worker`)를
//! 띄워 대화하고, 스테이징 폴더에 나온 결과를 최종 위치로 옮기고, 사용자에게 묻는 일만 한다.
//!
//! - [`session`]: 작업 프로세스 하나와의 대화
//! - [`ops`]: 해제·검사·압축의 흐름, [`publish`]: 스테이징에서 최종 위치로
//! - [`jobs`]: 대기열과 진행률, [`ask`]: 묻는 창, [`browse`]·[`tree`]: 탐색 창
//! - [`memory`]: 인코딩·암호·최근 대상·작업 저널
#![forbid(unsafe_code)]
// `CommandError`(x-core)가 커서 생기는 경고다. 다른 모듈과 같은 이유로 허용한다.
#![allow(clippy::result_large_err)]

pub mod ask;
pub mod browse;
mod commands;
pub mod config;
pub mod jobs;
pub mod keys;
pub mod memory;
pub mod moves;
pub mod ops;
pub mod parts;
pub mod publish;
pub mod session;
pub mod tree;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use serde::Deserialize;
use x_core::{
    CmdResult, Invocation, LoadPolicy, ModuleContext, ModuleError, ModuleFactory, ModuleInstance, ModuleManifest,
    PowerHint, RecoveryContext, RecoveryReason, TileSpec,
};

use crate::ask::{Asks, Reply};
use crate::config::Config;
use crate::jobs::Jobs;
use crate::memory::{ArchiveMemory, Volatile};
use crate::ops::Core;
use crate::session::{ProcessLauncher, SharedLauncher};

pub const MODULE_ID: &str = "archive";

/// 압축 모듈 팩토리. 저장소와 워커를 띄우는 방법은 조립하는 쪽이 넣는다.
#[derive(Clone)]
pub struct ArchiveModule {
    pub memory: Arc<dyn ArchiveMemory>,
    pub launcher: SharedLauncher,
    /// 이만큼 걸린 작업은 시스템 알림으로도 알린다 (FR-ARC-066).
    pub long_after: Duration,
    /// 시스템의 언어 코드. 비어 있으면 앱의 표시 언어를 쓴다 (FR-ARC-021).
    pub locale: String,
}

impl Default for ArchiveModule {
    fn default() -> Self {
        Self {
            memory: Arc::new(Volatile::default()),
            launcher: Arc::new(ProcessLauncher),
            long_after: Duration::from_secs(10),
            locale: String::new(),
        }
    }
}

impl std::fmt::Debug for ArchiveModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveModule").finish_non_exhaustive()
    }
}

#[async_trait]
impl ModuleFactory for ArchiveModule {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(MODULE_ID, "icon.module.archive");
        m.commands = commands::specs();
        m.signals = vec!["archive.job.active", "archive.job.count"];
        m.tiles = vec![TileSpec::new("archive", "module.archive.title", "icon.archive", "archive.job.show")];
        // 패널 타일이 파일을 받아야 하고 시작할 때 고아 스테이징을 지워야 해서 바로 로드한다.
        // 작업이 없으면 태스크도 타이머도 워커도 없다.
        m.load = LoadPolicy::Eager;
        m
    }

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        let cfg = Config::parse(&ctx.config);
        let jobs = Jobs::new(ctx.clone(), cfg.parallel());
        let core = Arc::new(Core {
            asks: Asks::new(ctx.clone()),
            cfg: RwLock::new(cfg),
            launcher: self.launcher.clone(),
            memory: self.memory.clone(),
            jobs,
            low_power: AtomicBool::new(false),
            browsers: Mutex::default(),
            last: Mutex::new(None),
            results: Mutex::default(),
            long_after: self.long_after,
            locale: match self.locale.as_str() {
                "" => ctx.env.localizer.lang().code().into(),
                l => l.into(),
            },
            ctx,
        });
        // 지난 실행이 남긴 것 (FR-ARC-065).
        let (memory, nested) = (self.memory.clone(), core.ctx.env.cache_dir.join("archive-nested"));
        let interrupted = core
            .ctx
            .blocking(move |p| {
                let _ = std::fs::remove_dir_all(nested);
                ops::sweep(p.file_ops.as_ref(), memory.as_ref())
            })
            .await;
        if interrupted {
            core.show_notice("archive.interrupted");
        }
        Ok(Arc::new(ArchiveInstance(core)))
    }

    /// 시스템 상태는 바꾸지 않으므로 되돌릴 것은 스테이징 폴더와 끊긴 게시뿐이다.
    async fn recover(&self, ctx: RecoveryContext, reason: RecoveryReason) -> Result<(), ModuleError> {
        // 크래시 재시작이면 `start`가 지우면서 사용자에게 알린다.
        if reason != RecoveryReason::CrashRestart {
            let memory = self.memory.clone();
            let files = ctx.platform.file_ops.clone();
            tokio::task::spawn_blocking(move || ops::sweep(files.as_ref(), memory.as_ref()))
                .await
                .map_err(|e| ModuleError::Other(e.to_string()))?;
        }
        Ok(())
    }
}

struct ArchiveInstance(Arc<Core>);

#[derive(Deserialize)]
struct BrowserIntent {
    id: u64,
    #[serde(flatten)]
    intent: browse::Intent,
}

#[async_trait]
impl ModuleInstance for ArchiveInstance {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        commands::handle(&self.0, inv).await
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        let cfg = Config::parse(config);
        self.0.jobs.set_max(cfg.parallel());
        *self.0.cfg.write() = cfg;
        Ok(())
    }

    async fn on_power_hint(&self, hint: PowerHint) {
        self.0.low_power.store(hint == PowerHint::LowPower, Ordering::SeqCst);
    }

    async fn on_intent(&self, surface: &str, v: serde_json::Value) {
        let core = &self.0;
        let bad = |e: serde_json::Error| tracing::warn!(surface, line = e.line(), "읽을 수 없는 화면 의도");
        match surface {
            "dialog" | "pick" => match serde_json::from_value::<Reply>(v) {
                Ok(r) => core.asks.reply(r),
                Err(e) => bad(e),
            },
            "browser" => match serde_json::from_value::<BrowserIntent>(v) {
                Ok(b) => browse::intent(core, b.id, b.intent),
                Err(e) => bad(e),
            },
            "jobs" => core.jobs.closed(),
            "files" => match serde_json::from_value::<commands::Files>(v) {
                Ok(f) => commands::files(core, f).await,
                Err(e) => bad(e),
            },
            _ => tracing::warn!(surface, "모르는 화면"),
        }
    }

    async fn stop(&self) {
        let core = &self.0;
        core.jobs.cancel_all();
        core.browsers.lock().clear();
        // 취소한 작업이 스테이징을 지울 시간을 준다. 남으면 다음 시작 때 지운다.
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while !core.jobs.is_idle() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        core.jobs.retire();
    }

    fn status(&self) -> serde_json::Value {
        serde_json::json!({ "jobs": self.0.jobs.count(), "windows": self.0.browsers.lock().len() })
    }
}
