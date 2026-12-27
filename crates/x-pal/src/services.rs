//! PAL 서비스 트레이트 (08 §2.3). 모든 메서드는 동기이며 코어가 블로킹 풀에서 부른다.
//! 변화 통지 콜백은 임의 스레드에서 올 수 있다.

use serde::{Deserialize, Serialize};

use crate::capability::{Capability, PalError, PalResult, Permission};
use crate::geom::{Display, Point, Rect, WindowId, WindowInfo};

/// 변화 통지 콜백.
pub type Listener<E> = Box<dyn Fn(E) + Send + Sync>;

// ───────────────────────────── 디스플레이·창 ─────────────────────────────

pub trait Displays: Send + Sync {
    fn capabilities(&self) -> Capability;
    fn displays(&self) -> PalResult<Vec<Display>>;
    /// 구성 변경 알림 (FR-WIN-024). 폴링하지 않는다.
    fn watch(&self, listener: Listener<()>);
    /// 디스플레이마다의 식별 정보. 구성 지문을 만드는 데만 쓴다 (specs/09 §8.6).
    fn identities(&self) -> PalResult<Vec<DisplayIdentity>> {
        Ok(self
            .displays()?
            .into_iter()
            .map(|d| DisplayIdentity {
                vendor: 0,
                model: 0,
                serial: None,
                native: (d.frame.w, d.frame.h),
                frame: d.frame,
                primary: d.primary,
                builtin: d.builtin,
            })
            .collect())
    }
    fn mirrored(&self) -> PalResult<bool> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 가장 빠른 디스플레이의 주사율. 창 이동 요청을 프레임에 맞춰 합치는 데 쓴다 (FR-WIN-057).
    fn refresh_hz(&self) -> f32 {
        60.0
    }
}

/// 디스플레이 한 대의 식별 정보. 일련번호는 저장하거나 로그에 남기지 않는다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayIdentity {
    pub vendor: u32,
    pub model: u32,
    /// 기기가 일련번호를 주지 않으면 `None`.
    pub serial: Option<u32>,
    /// 기본 해상도 (픽셀).
    pub native: (i32, i32),
    pub frame: Rect,
    pub primary: bool,
    pub builtin: bool,
}

/// 위치와 크기를 쓰는 순서 (specs/02 §8.5 `position-last`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameOrder {
    /// 백엔드의 기본 순서. 위치를 바꾼 뒤 크기를 한 번 더 맞춘다.
    #[default]
    PositionFirst,
    /// 크기 → 위치.
    PositionLast,
}

/// OS 자체의 가장자리 드래그 타일링 (FR-WIN-038).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeTiling {
    /// `None`이면 읽을 수 없다.
    pub enabled: Option<bool>,
    /// 끄는 설정 화면의 URL.
    pub settings_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WindowEvent {
    Focused(WindowId),
    Moved(WindowId),
    Closed(WindowId),
    Created(WindowId),
    /// 활성 앱이 바뀜 (앱 식별자).
    AppActivated(String),
}

pub trait Windows: Send + Sync {
    /// 다른 앱 창을 옮길 수 있는가(접근성 권한, 컴포지터).
    fn capabilities(&self) -> Capability;
    fn focused(&self) -> PalResult<Option<WindowInfo>>;
    fn get(&self, id: WindowId) -> PalResult<WindowInfo>;
    fn list(&self) -> PalResult<Vec<WindowInfo>>;
    /// 위치와 크기를 요청한다. 실제 결과는 [`Windows::get`]으로 다시 읽어 검증한다.
    fn set_frame(&self, id: WindowId, frame: Rect) -> PalResult<()>;
    fn focus(&self, id: WindowId) -> PalResult<()>;
    /// 닫기 단추를 누른 것과 같다. 저장할지 묻는 것은 앱의 몫이다.
    fn close(&self, _id: WindowId) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn minimize(&self, _id: WindowId) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn watch(&self, listener: Listener<WindowEvent>);
    /// 활성 앱 식별자. 창을 다루는 권한이 없어도 알 수 있는 OS는 따로 구현한다.
    fn frontmost_app(&self) -> PalResult<Option<String>> {
        Ok(self.focused()?.map(|w| w.app_id))
    }
    fn set_frame_ordered(&self, id: WindowId, frame: Rect, _order: FrameOrder) -> PalResult<()> {
        self.set_frame(id, frame)
    }
    /// 이 점에 보이는 가장 위의 창.
    fn window_at(&self, p: Point) -> PalResult<Option<WindowInfo>> {
        Ok(self.list()?.into_iter().find(|w| w.frame.contains_point(p)))
    }
    /// 지금 화면에 보이는 창을 앞에서 뒤 순서로. 순서를 모르는 OS는 `None`이다.
    fn front_to_back(&self) -> PalResult<Option<Vec<WindowId>>> {
        Ok(None)
    }
    /// 지금 화면에 보이는 창인가 (최소화되지 않았고 현재 가상 데스크톱에 있다).
    fn is_visible(&self, _id: WindowId) -> PalResult<bool> {
        Ok(true)
    }
    /// 이 앱의 창이 다른 가상 데스크톱에 있는가.
    fn has_windows_elsewhere(&self, _app_id: &str) -> PalResult<bool> {
        Ok(false)
    }
    fn edge_tiling(&self) -> PalResult<EdgeTiling> {
        Ok(EdgeTiling::default())
    }
}

// ───────────────────────────── 전원 ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AssertionId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwakeKind {
    /// 시스템 잠자기 방지.
    pub system: bool,
    /// 디스플레이 잠자기 방지.
    pub display: bool,
    /// 화면 보호기 시작 방지 (FR-PWR-010).
    #[serde(default)]
    pub screensaver: bool,
}

pub trait PowerAssertions: Send + Sync {
    fn capabilities(&self) -> Capability;
    /// `reason`은 OS 진단 도구에 보이는 사람이 읽을 이유다 (FR-PWR-012).
    fn acquire(&self, kind: AwakeKind, reason: &str) -> PalResult<AssertionId>;
    fn release(&self, id: AssertionId) -> PalResult<()>;
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BatteryState {
    pub present: bool,
    pub percent: Option<f32>,
    pub charging: Option<bool>,
    pub on_ac: Option<bool>,
    pub time_to_empty_min: Option<u32>,
    pub time_to_full_min: Option<u32>,
    pub cycle_count: Option<u32>,
    /// 설계 용량 대비 현재 최대 용량.
    pub health_percent: Option<f32>,
    pub temperature_c: Option<f32>,
    /// 충·방전 전력의 크기.
    pub power_watts: Option<f32>,
    /// 어댑터 정격 (FR-PWR-032).
    #[serde(default)]
    pub adapter_watts: Option<f32>,
    /// OS가 보고하는 배터리 상태 (FR-PWR-031).
    #[serde(default)]
    pub condition: Option<BatteryCondition>,
    /// 하드웨어가 보고한 잔량. OS가 보여 주는 [`BatteryState::percent`]와 조금 다르다.
    #[serde(default)]
    pub raw_percent: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatteryCondition {
    Normal,
    ServiceRecommended,
}

pub trait Battery: Send + Sync {
    fn capabilities(&self) -> Capability;
    fn read(&self) -> PalResult<BatteryState>;
    /// 잔량이나 충전 상태가 바뀌면 알린다. 폴링하지 않는다.
    fn watch(&self, _listener: Listener<()>) {}
}

// ───────────────────────────── 센서·프로세스 ─────────────────────────────

/// 누적 CPU 틱. 값은 단조 증가하며 비율은 두 표본의 차이로 계산한다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuTicks {
    pub user: u64,
    pub system: u64,
    pub idle: u64,
    pub nice: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuSample {
    pub total: CpuTicks,
    pub per_core: Vec<CpuTicks>,
    /// `per_core`와 같은 순서의 코어 종류. 구분이 없는 하드웨어에서는 비어 있다 (FR-MON-003).
    pub core_kinds: Vec<CoreKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CoreKind {
    Performance,
    Efficiency,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryPressure {
    Normal,
    Warning,
    Critical,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MemorySample {
    pub total_bytes: u64,
    pub used_bytes: u64,
    /// OS 분류 (앱, 고정, 압축, 캐시 …). 이름은 OS마다 다르다.
    pub categories: Vec<(String, u64)>,
    pub swap_used_bytes: Option<u64>,
    pub pressure: Option<MemoryPressure>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VolumeSample {
    pub id: String,
    pub name: String,
    /// 마운트된 자리의 절대 경로.
    #[serde(default)]
    pub mount: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub removable: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskIoCounters {
    pub read_bytes: u64,
    pub write_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetCounters {
    pub interface: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    /// 로컬 주소 (FR-MON-010). 기록하지 않는다.
    #[serde(default)]
    pub addresses: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuSample {
    pub percent: Option<f32>,
    pub memory_used_bytes: Option<u64>,
}

/// 온도·팬·전력 센서 하나 (FR-MON-013–015).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SensorKind {
    /// °C
    Temperature,
    /// 분당 회전수
    Fan,
    /// W
    Power,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SensorReading {
    /// 원시 이름. 읽기 쉬운 이름은 모듈이 붙인다 (FR-MON-017).
    pub id: String,
    pub kind: SensorKind,
    pub value: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SensorGroup {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
    Temperature,
    Fan,
    Power,
}

pub trait Sensors: Send + Sync {
    fn capabilities(&self, group: SensorGroup) -> Capability;
    fn cpu(&self) -> PalResult<CpuSample>;
    fn memory(&self) -> PalResult<MemorySample>;
    fn volumes(&self) -> PalResult<Vec<VolumeSample>>;
    fn disk_io(&self) -> PalResult<DiskIoCounters>;
    fn network(&self) -> PalResult<Vec<NetCounters>>;
    /// GPU마다 하나.
    fn gpu(&self) -> PalResult<Vec<GpuSample>> {
        Err(PalError::unsupported("pal.sensors.unsupported"))
    }
    /// 온도·팬·전력을 한 번에 읽는다. 기기가 가진 것만 돌려준다.
    fn thermal(&self) -> PalResult<Vec<SensorReading>> {
        Err(PalError::unsupported("pal.sensors.unsupported"))
    }
}

/// 프로세스의 주인 (FR-MON-073).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessOwner {
    #[default]
    Me,
    Other,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProcessSample {
    pub pid: i32,
    pub name: String,
    /// 앱으로 묶을 때 쓰는 식별자.
    pub app_id: Option<String>,
    /// 누적 CPU 시간 (나노초). OS가 알려 주지 않으면(다른 사용자의 프로세스) 없다.
    pub cpu_time_ns: Option<u64>,
    pub resident_bytes: Option<u64>,
    /// 시작 시각 (유닉스 µs). PID 재사용을 가려낸다 (FR-MON-072).
    #[serde(default)]
    pub started_us: u64,
    #[serde(default)]
    pub owner: ProcessOwner,
    /// OS가 돌아가는 데 필요한 프로세스.
    #[serde(default)]
    pub essential: bool,
}

pub trait Processes: Send + Sync {
    fn capabilities(&self) -> Capability;
    fn list(&self) -> PalResult<Vec<ProcessSample>>;
    fn terminate(&self, pid: i32, force: bool) -> PalResult<()>;
    /// 실행 중인 앱의 식별자.
    fn running_apps(&self) -> PalResult<Vec<String>> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 앱이 시작하거나 끝날 때 알린다.
    fn watch_apps(&self, _listener: Listener<()>) {}
}

// ───────────────────────────── 입력 장치·포인터 ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DeviceClass {
    Mouse,
    Trackpad,
    Trackball,
    Keyboard,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InputDevice {
    pub id: String,
    pub class: DeviceClass,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
    pub name: String,
    pub builtin: bool,
    pub serial: Option<String>,
}

impl InputDevice {
    /// 스킴 조건과 별칭에 쓰는 식별자 `제조사:제품[:일련번호]` (FR-INP-003). 꽂는 자리가 바뀌어도 같다.
    pub fn key(&self) -> String {
        let base = format!("{:04x}:{:04x}", self.vendor_id.unwrap_or(0), self.product_id.unwrap_or(0));
        match self.serial.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => format!("{base}:{s}"),
            None => base,
        }
    }
}

pub trait Devices: Send + Sync {
    fn capabilities(&self) -> Capability;
    fn list(&self) -> PalResult<Vec<InputDevice>>;
    fn watch(&self, listener: Listener<()>);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PointerValues {
    /// 0.0–1.0으로 정규화한 속도.
    pub speed: Option<f64>,
    pub acceleration: Option<bool>,
}

pub trait PointerSettings: Send + Sync {
    fn capabilities(&self) -> Capability;
    fn get(&self) -> PalResult<PointerValues>;
    /// 바꾸기 전에 호출 쪽이 원래 값을 복구 장부에 적는다 (18 §4 규칙 5).
    fn set(&self, values: PointerValues) -> PalResult<()>;
    /// 처음 읽어 둔 값으로 되돌린다. `set`과 달리 `None`은 "값이 없던 상태"를 뜻한다.
    fn restore(&self, original: PointerValues) -> PalResult<()> {
        self.set(original)
    }
    /// OS의 "자연스러운 스크롤" 설정 (FR-INP-023). 그런 설정이 없는 OS는 `None`.
    fn natural_scroll(&self) -> PalResult<Option<bool>> {
        Ok(None)
    }
    /// 위 설정이 바뀌면 알린다. 놓칠 수 있으므로 받는 쪽은 값을 다시 읽는다.
    fn watch_natural_scroll(&self, _listener: Listener<()>) {}

    /// 장치 하나의 포인터 설정을 바꿀 수 있는가 (FR-INP-042). `id`는 [`InputDevice::id`]다.
    fn device_capabilities(&self) -> Capability {
        Capability::unsupported("pal.pointer.per_device")
    }
    fn get_device(&self, _id: &str) -> PalResult<PointerValues> {
        Err(PalError::unsupported("pal.pointer.per_device"))
    }
    fn set_device(&self, _id: &str, _values: PointerValues) -> PalResult<()> {
        Err(PalError::unsupported("pal.pointer.per_device"))
    }
    /// `None`인 항목은 "장치에 값이 없던 상태"다. 장치가 없으면 `NotFound`.
    fn restore_device(&self, id: &str, original: PointerValues) -> PalResult<()> {
        self.set_device(id, original)
    }

    /// 속도 → 배율의 사용자 곡선 (FR-INP-044).
    fn curve_capabilities(&self) -> Capability {
        Capability::unsupported("pal.pointer.curve")
    }
    /// `None`이면 곡선을 거두고 OS의 가속으로 돌아간다.
    fn set_curve(&self, _points: Option<&[(f64, f64)]>) -> PalResult<()> {
        Err(PalError::unsupported("pal.pointer.curve"))
    }
}

// ───────────────────────────── 런처 관련 ─────────────────────────────

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppEntry {
    /// 번들 ID, AppUserModelID, .desktop ID.
    pub id: String,
    pub name: String,
    /// (언어 코드, 표시 이름). 한국어·영어 이름 모두 검색한다 (FR-LAU-034).
    pub localized_names: Vec<(String, String)>,
    pub path: String,
    pub running: bool,
}

pub trait Apps: Send + Sync {
    fn capabilities(&self) -> Capability;
    fn list(&self) -> PalResult<Vec<AppEntry>>;
    /// 실행 중이면 앞으로 가져온다 (FR-LAU-041).
    fn launch(&self, id: &str) -> PalResult<()>;
    /// 파일 경로나 URL을 지정한 앱으로 연다 (FR-LAU-063, 106).
    fn open_with(&self, _id: &str, _target: &str) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 설치·삭제 감시.
    fn watch(&self, listener: Listener<()>);
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileHit {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
}

/// 파일 하나의 정보와 텍스트 앞부분 (FR-LAU-009, 042).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FileInfo {
    pub is_dir: bool,
    pub size: u64,
    /// 마지막 수정 시각 (유닉스 초).
    pub modified: Option<i64>,
    /// 앞부분이 UTF-8 텍스트일 때만. 다른 형식은 해석하지 않는다.
    pub head: Option<String>,
}

/// 파일 앞부분을 읽어 정보를 만든다. `head_bytes`가 0이면 내용을 읽지 않는다.
pub fn read_file_info(path: &str, head_bytes: usize) -> PalResult<FileInfo> {
    use std::io::Read;
    let os = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => PalError::NotFound,
        k => PalError::Os(k.to_string()),
    };
    let m = std::fs::metadata(path).map_err(os)?;
    let modified =
        m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
    let mut head = None;
    // 일반 파일만 읽는다. FIFO나 장치 파일은 여는 것만으로 막힐 수 있다.
    if head_bytes > 0 && m.is_file() {
        let mut buf = Vec::new();
        std::fs::File::open(path).map_err(os)?.take(head_bytes as u64).read_to_end(&mut buf).map_err(os)?;
        head = text_head(&buf);
    }
    Ok(FileInfo { is_dir: m.is_dir(), size: m.len(), modified, head })
}

/// UTF-8 텍스트면 그 앞부분. 끝에서 잘린 글자는 버린다.
fn text_head(buf: &[u8]) -> Option<String> {
    if buf.is_empty() || buf.contains(&0) {
        return None;
    }
    match std::str::from_utf8(buf) {
        Ok(s) => Some(s.to_string()),
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&buf[..e.valid_up_to()]).ok().map(str::to_string),
        Err(_) => None,
    }
}

pub trait FileSearch: Send + Sync {
    fn capabilities(&self) -> Capability;
    fn query(&self, text: &str, roots: &[String], limit: usize) -> PalResult<Vec<FileHit>>;
    /// 진행 중인 질의를 멈춘다 (FR-LAU-021). 답은 버려도 되는 것이다.
    fn cancel(&self) {}
    fn open(&self, path: &str) -> PalResult<()>;
    fn reveal(&self, path: &str) -> PalResult<()>;
    /// 기본 편집기에서 그 줄을 연다 (FR-SET-066). 방법을 모르는 편집기면 아무것도 열지 않고 `Unsupported`.
    fn edit_at(&self, _path: &str, _line: u32) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 파일 정보와 텍스트 앞부분 (최대 `head_bytes`).
    fn info(&self, path: &str, head_bytes: usize) -> PalResult<FileInfo> {
        read_file_info(path, head_bytes)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClipContent {
    pub text: Option<String>,
    pub image_png: Option<Vec<u8>>,
    pub files: Vec<String>,
    pub color: Option<String>,
    /// 서식 표현 (FR-LAU-070). `text`와 함께 보관한다.
    #[serde(default)]
    pub rtf: Option<Vec<u8>>,
    #[serde(default)]
    pub html: Option<String>,
    /// 암호 관리자 등이 표시한 숨김 항목 (FR-LAU-074).
    pub concealed: bool,
    /// 임시 항목.
    pub transient: bool,
    /// X 자신이 쓴 항목.
    pub from_self: bool,
    pub source_app: Option<String>,
}

/// 형식 목록만으로 알 수 있는 것 (FR-LAU-074). 내용은 읽지 않는다.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipFormats {
    pub concealed: bool,
    pub transient: bool,
    pub from_self: bool,
    pub source_app: Option<String>,
}

/// 클립보드 전체의 사본. 잠깐 바꿨다가 되돌릴 때만 쓰고 저장하지 않는다 (FR-LAU-066).
/// 항목마다 (형식, 바이트) 목록이다.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ClipSnapshot(pub Vec<Vec<(String, Vec<u8>)>>);

impl std::fmt::Debug for ClipSnapshot {
    /// 내용을 남기지 않는다.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ClipSnapshot({} items)", self.0.len())
    }
}

pub trait Clipboard: Send + Sync {
    fn capabilities(&self) -> Capability;
    /// 변경 횟수. 알림이 없는 OS에서는 스케줄러 주기로 이 값만 확인한다.
    fn change_count(&self) -> PalResult<u64>;
    fn read(&self) -> PalResult<ClipContent>;
    fn write(&self, content: &ClipContent) -> PalResult<()>;
    /// 형식 목록만 본다. 내용을 읽기 전에 기록할지 정하는 데 쓴다 (specs/01 §8.5).
    fn formats(&self) -> PalResult<ClipFormats> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 모든 형식을 그대로 떠 둔다. [`Clipboard::restore`]와 짝이다.
    fn take_snapshot(&self) -> PalResult<ClipSnapshot> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn restore(&self, _snapshot: &ClipSnapshot) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
}

/// 키 위치가 어떤 글자가 되는가. 스니펫은 US 배열과 두벌식만 다룬다 (specs/01 §8.6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputLayout {
    /// US 배열과 글자 위치가 같은 로마자 자판.
    Latin,
    /// 한글 두벌식.
    Dubeolsik,
    /// 그 밖의 자판과 입력기. 화면에 찍힌 글자 수를 알 수 없다.
    Other,
    #[default]
    Unknown,
}

/// 지금 키 입력이 어떻게 해석되는가 (specs/01 §8.6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputState {
    /// 보안 입력(비밀번호 입력란) 상태.
    pub secure: bool,
    pub layout: InputLayout,
}

pub trait TextInjection: Send + Sync {
    fn capabilities(&self) -> Capability;
    /// 활성 앱에 붙여넣기 단축키를 합성한다.
    fn paste(&self) -> PalResult<()>;
    /// 활성 앱에 복사 단축키를 합성한다 (FR-LAU-066).
    fn copy(&self) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 키를 `count`번 눌렀다 뗀다 (Backspace, 화살표).
    fn tap(&self, _key: crate::input::Key, _count: usize) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 글자를 자판 상태와 무관하게 그대로 넣는다.
    fn type_text(&self, _text: &str) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn input_state(&self) -> PalResult<InputState> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SystemAction {
    Lock,
    Sleep,
    Mute,
    Restart,
    Shutdown,
    Logout,
    EmptyTrash,
}

pub trait SystemActions: Send + Sync {
    fn capabilities(&self, action: SystemAction) -> Capability;
    fn perform(&self, action: SystemAction) -> PalResult<()>;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SystemEvent {
    PowerSourceChanged {
        on_ac: bool,
    },
    LidChanged {
        closed: bool,
    },
    WillSleep,
    DidWake,
    ScreenLocked(bool),
    DisplaysAsleep(bool),
    /// OS 저전력 모드.
    LowPowerMode(bool),
}

pub trait SystemState: Send + Sync {
    fn capabilities(&self) -> Capability;
    fn idle_seconds(&self) -> PalResult<f64>;
    fn lid_closed(&self) -> PalResult<Option<bool>>;
    fn on_ac_power(&self) -> PalResult<Option<bool>>;
    /// OS 저전력 모드가 켜져 있는가. 개념이 없는 OS는 `None`.
    fn low_power_mode(&self) -> PalResult<Option<bool>> {
        Ok(None)
    }
    /// 포인터를 1픽셀 움직였다가 되돌린다 (FR-PWR-019).
    fn nudge_pointer(&self) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// OS의 "동작 줄이기" (FR-MON-084).
    fn reduce_motion(&self) -> PalResult<Option<bool>> {
        Ok(None)
    }
    fn watch(&self, listener: Listener<SystemEvent>);
    fn screen_locked(&self) -> PalResult<Option<bool>> {
        Ok(None)
    }
    /// OS 집중 모드가 켜져 있는가 (어떤 모드인지는 알 수 없다).
    fn focus_active(&self) -> PalResult<bool> {
        Err(PalError::unsupported("pal.focus.unsupported"))
    }
    fn watch_focus(&self, _listener: Listener<()>) {}
    /// 다음 사용자 입력을 한 번만 알린다. 유휴가 끝나는 순간을 주기 확인 없이 알기 위한 것이다.
    fn on_next_activity(&self, _listener: Box<dyn FnOnce() + Send>) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 시스템 시각이나 시간대가 바뀌면 알린다.
    fn watch_clock(&self, _listener: Listener<()>) {}
}

pub trait Secrets: Send + Sync {
    fn get(&self, key: &str) -> PalResult<Option<Vec<u8>>>;
    fn set(&self, key: &str, value: &[u8]) -> PalResult<()>;
    fn delete(&self, key: &str) -> PalResult<()>;
}

// ───────────────────────────── 셸이 구현하는 서비스 ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionState {
    Granted,
    Denied,
    NotDetermined,
    Unknown,
}

/// 셸(Swift·C#)이 공식 조회 API로 구현해 코어에 주입한다.
pub trait Permissions: Send + Sync {
    fn status(&self, permission: Permission) -> PermissionState;
    fn request(&self, permission: Permission);
    fn open_settings(&self, permission: Permission);
}
