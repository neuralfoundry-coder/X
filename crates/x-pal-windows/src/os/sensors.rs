//! CPU·메모리·디스크·네트워크·GPU 표본 (specs/05). 관리자 권한과 커널 드라이버가 필요 없는 범위만 읽는다.

use std::sync::OnceLock;

use parking_lot::Mutex;
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessorPerformanceInformation};
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Ioctl::{DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE};
use windows::Win32::System::Performance::*;
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};
use windows::core::{HSTRING, PCWSTR};
use x_pal::*;

use super::{from_wide, os_err, power};
use crate::values::{cpu_ticks, gpu_samples};

/// `SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION` (100 ns 단위).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CoreTimes {
    idle: i64,
    kernel: i64,
    user: i64,
    reserved: [i64; 2],
    reserved2: u32,
}

fn core_times() -> PalResult<Vec<CoreTimes>> {
    let mut v = vec![CoreTimes::default(); 1024];
    let mut n = 0;
    // SAFETY: 배열과 그 바이트 크기. OS는 적은 바이트 수를 n에 쓴다.
    let r = unsafe {
        NtQuerySystemInformation(
            SystemProcessorPerformanceInformation,
            v.as_mut_ptr() as *mut _,
            (v.len() * size_of::<CoreTimes>()) as u32,
            &mut n,
        )
    };
    r.ok().map_err(os_err("NtQuerySystemInformation"))?;
    v.truncate(n as usize / size_of::<CoreTimes>());
    Ok(v)
}

/// 논리 프로세서마다의 효율 등급. 등급이 하나뿐이면 구분이 없는 하드웨어다.
fn core_kinds() -> &'static Vec<CoreKind> {
    static KINDS: OnceLock<Vec<CoreKind>> = OnceLock::new();
    KINDS.get_or_init(|| {
        let mut n = 0;
        // SAFETY: 크기를 물은 뒤 8바이트로 정렬된 그 크기의 버퍼를 넘긴다. 항목은 Size만큼씩 이어지고
        // 항목마다 버퍼 안에 있는지 확인한 뒤 읽는다.
        let mut classes: Vec<(u32, u8)> = unsafe {
            let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut n);
            let mut b = vec![0u64; (n as usize).div_ceil(8)];
            let p = b.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;
            if b.is_empty() || GetLogicalProcessorInformationEx(RelationProcessorCore, Some(p), &mut n).is_err() {
                return Vec::new();
            }
            let (mut at, mut out) = (0usize, Vec::new());
            while at + 48 <= n as usize {
                let e = (p as *const u8).add(at) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;
                let core = &(*e).Anonymous.Processor;
                let g = core.GroupMask[0];
                for bit in (0..64u32).filter(|b| g.Mask & (1usize << b) != 0) {
                    out.push((g.Group as u32 * 64 + bit, core.EfficiencyClass));
                }
                at += ((*e).Size as usize).max(48);
            }
            out
        };
        classes.sort_unstable();
        let top = classes.iter().map(|c| c.1).max().unwrap_or(0);
        if classes.iter().all(|c| c.1 == top) {
            return Vec::new();
        }
        classes.into_iter().map(|c| if c.1 == top { CoreKind::Performance } else { CoreKind::Efficiency }).collect()
    })
}

/// PDH 질의 하나. 두 번째 수집부터 비율을 낸다.
struct GpuQuery {
    query: PDH_HQUERY,
    engine: PDH_HCOUNTER,
    memory: Option<PDH_HCOUNTER>,
    warm: bool,
}

// SAFETY: PDH 핸들은 스레드에 묶이지 않으며 Mutex 안에서 한 번에 하나만 쓴다.
unsafe impl Send for GpuQuery {}

impl Drop for GpuQuery {
    fn drop(&mut self) {
        // SAFETY: 우리가 연 질의.
        unsafe { PdhCloseQuery(self.query) };
    }
}

impl GpuQuery {
    fn open() -> Option<Self> {
        let mut query = PDH_HQUERY::default();
        // SAFETY: 출력 포인터들과 정적 문자열.
        unsafe {
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let add = |path: PCWSTR| {
                let mut c = PDH_HCOUNTER::default();
                (PdhAddEnglishCounterW(query, path, 0, &mut c) == 0).then_some(c)
            };
            let engine = add(windows::core::w!("\\GPU Engine(*)\\Utilization Percentage"));
            let memory = add(windows::core::w!("\\GPU Adapter Memory(*)\\Dedicated Usage"));
            match engine {
                Some(engine) => Some(Self { query, engine, memory, warm: false }),
                None => {
                    PdhCloseQuery(query);
                    None
                }
            }
        }
    }

    fn values(c: PDH_HCOUNTER) -> Vec<(String, f64)> {
        let (mut size, mut count) = (0, 0);
        // SAFETY: 크기를 물은 뒤 8바이트로 정렬된 그 크기의 버퍼를 넘긴다. 이름 포인터는 버퍼 안을 가리킨다.
        unsafe {
            if PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, None) != PDH_MORE_DATA {
                return Vec::new();
            }
            let mut b = vec![0u64; (size as usize).div_ceil(8)];
            let p = b.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, Some(p)) != 0 {
                return Vec::new();
            }
            std::slice::from_raw_parts(p, count as usize)
                .iter()
                .filter(|i| i.FmtValue.CStatus == PDH_CSTATUS_VALID_DATA || i.FmtValue.CStatus == PDH_CSTATUS_NEW_DATA)
                .filter_map(|i| Some((i.szName.to_string().ok()?, i.FmtValue.Anonymous.doubleValue)))
                .collect()
        }
    }

    fn sample(&mut self) -> Vec<GpuSample> {
        // SAFETY: 살아 있는 질의.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return Vec::new();
        }
        // 첫 수집에는 사용률이 없다. 메모리는 바로 읽힌다.
        let engines = if std::mem::replace(&mut self.warm, true) { Self::values(self.engine) } else { Vec::new() };
        gpu_samples(&engines, &self.memory.map(Self::values).unwrap_or_default())
    }
}

#[derive(Default)]
pub struct WinSensors {
    gpu: Mutex<Option<GpuQuery>>,
}

fn volume(letter: u8) -> Option<VolumeSample> {
    let root = HSTRING::from(format!("{}:\\", letter as char));
    let mut name = [0u16; 261];
    let (mut total, mut free) = (0u64, 0u64);
    // SAFETY: 살아 있는 문자열과 출력 값들. 네트워크 드라이브는 기다릴 수 있어 종류를 먼저 거른다.
    unsafe {
        let kind = GetDriveTypeW(&root);
        if kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE {
            return None;
        }
        // 매체가 없는 카드 리더는 여기서 실패한다.
        GetDiskFreeSpaceExW(&root, Some(&mut free), Some(&mut total), None).ok()?;
        let _ = GetVolumeInformationW(&root, Some(&mut name), None, None, None, None);
        let label = from_wide(&name);
        let id = format!("{}:", letter as char);
        Some(VolumeSample {
            name: if label.is_empty() { id.clone() } else { label },
            mount: format!("{id}\\"),
            id,
            total_bytes: total,
            free_bytes: free,
            removable: kind == DRIVE_REMOVABLE,
        })
    }
}

/// 인터페이스 번호 → 주소.
fn addresses() -> Vec<(u32, String)> {
    let mut t: *mut MIB_UNICASTIPADDRESS_TABLE = std::ptr::null_mut();
    // SAFETY: 성공하면 NumEntries개의 항목이 든 표를 받는다. 복사한 뒤 푼다.
    unsafe {
        if GetUnicastIpAddressTable(AF_UNSPEC, &mut t).0 != 0 {
            return Vec::new();
        }
        let rows = std::slice::from_raw_parts((*t).Table.as_ptr(), (*t).NumEntries as usize);
        let out = rows
            .iter()
            .filter_map(|r| {
                let ip: std::net::IpAddr = match r.Address.si_family {
                    AF_INET => u32::from_be(r.Address.Ipv4.sin_addr.S_un.S_addr).to_be_bytes().into(),
                    AF_INET6 => r.Address.Ipv6.sin6_addr.u.Byte.into(),
                    _ => return None,
                };
                Some((r.InterfaceIndex, ip.to_string()))
            })
            .collect();
        FreeMibTable(t as *const _);
        out
    }
}

impl Sensors for WinSensors {
    fn capabilities(&self, group: SensorGroup) -> Capability {
        match group {
            SensorGroup::Cpu | SensorGroup::Memory | SensorGroup::Disk | SensorGroup::Network => {
                Capability::available()
            }
            SensorGroup::Gpu => {
                let mut g = self.gpu.lock();
                if g.is_none() {
                    *g = GpuQuery::open();
                }
                if g.is_some() { Capability::available() } else { Capability::unsupported("pal.sensors.no_hardware") }
            }
            // 커널 드라이버 없이 읽는 공개 방법이 없다.
            SensorGroup::Temperature | SensorGroup::Fan => Capability::unsupported("pal.win.thermal_driver"),
            SensorGroup::Power => match power::status() {
                Ok(s) if s.flag == 255 || s.flag & 128 == 0 => Capability::available(),
                _ => Capability::unsupported("pal.sensors.no_hardware"),
            },
        }
    }

    fn cpu(&self) -> PalResult<CpuSample> {
        let per_core: Vec<CpuTicks> =
            core_times()?.iter().map(|t| cpu_ticks(t.idle as u64, t.kernel as u64, t.user as u64)).collect();
        let total = per_core.iter().fold(CpuTicks::default(), |a, c| CpuTicks {
            user: a.user + c.user,
            system: a.system + c.system,
            idle: a.idle + c.idle,
            nice: 0,
        });
        // 프로세서 그룹이 여럿이면 앞의 표가 한 그룹만 담아 수가 맞지 않는다. 그때는 종류를 말하지 않는다.
        let core_kinds = core_kinds().clone();
        let core_kinds = if core_kinds.len() == per_core.len() { core_kinds } else { Vec::new() };
        Ok(CpuSample { total, per_core, core_kinds })
    }

    fn memory(&self) -> PalResult<MemorySample> {
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        let mut p = PERFORMANCE_INFORMATION::default();
        // SAFETY: 크기를 적은 출력 구조체들.
        unsafe {
            GlobalMemoryStatusEx(&mut m).map_err(os_err("GlobalMemoryStatusEx"))?;
            GetPerformanceInfo(&mut p, size_of::<PERFORMANCE_INFORMATION>() as u32)
                .map_err(os_err("GetPerformanceInfo"))?;
        }
        let page = p.PageSize as u64;
        let used = m.ullTotalPhys - m.ullAvailPhys;
        let kernel = p.KernelNonpaged as u64 * page;
        Ok(MemorySample {
            total_bytes: m.ullTotalPhys,
            used_bytes: used,
            categories: vec![
                ("app".into(), used.saturating_sub(kernel)),
                ("wired".into(), kernel),
                ("cached".into(), p.SystemCache as u64 * page),
                ("free".into(), m.ullAvailPhys),
            ],
            // 페이지 파일 사용량을 따로 주는 공개 API가 없다. 커밋에서 짐작한 값은 내지 않는다.
            swap_used_bytes: None,
            pressure: Some(match m.dwMemoryLoad {
                95.. => MemoryPressure::Critical,
                85.. => MemoryPressure::Warning,
                _ => MemoryPressure::Normal,
            }),
        })
    }

    fn volumes(&self) -> PalResult<Vec<VolumeSample>> {
        // SAFETY: 인자 없는 조회.
        let mask = unsafe { GetLogicalDrives() };
        Ok((0..26u8).filter(|i| mask & (1 << i) != 0).filter_map(|i| volume(b'A' + i)).collect())
    }

    /// 물리 디스크의 누적 값을 더한다. 접근 권한 0으로 열어 관리자 권한이 필요 없다.
    fn disk_io(&self) -> PalResult<DiskIoCounters> {
        let mut c = DiskIoCounters::default();
        let mut found = false;
        for i in 0..32 {
            let Ok(h) = power::open_device(&format!(r"\\.\PhysicalDrive{i}"), 0) else { continue };
            if let Some(p) = power::ioctl::<(), DISK_PERFORMANCE>(&h, IOCTL_DISK_PERFORMANCE, None) {
                found = true;
                c.read_bytes += p.BytesRead as u64;
                c.write_bytes += p.BytesWritten as u64;
            }
        }
        if found { Ok(c) } else { Err(PalError::Os("IOCTL_DISK_PERFORMANCE".into())) }
    }

    fn network(&self) -> PalResult<Vec<NetCounters>> {
        let addrs = addresses();
        let mut t: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        // SAFETY: 성공하면 NumEntries개의 항목이 든 표를 받는다. 복사한 뒤 푼다.
        unsafe {
            super::win32("GetIfTable2", GetIfTable2(&mut t).0)?;
            let rows = std::slice::from_raw_parts((*t).Table.as_ptr(), (*t).NumEntries as usize);
            let out = rows
                .iter()
                // 가상 어댑터와 필터 층은 같은 바이트를 여러 번 센다. 첫 비트가 실제 하드웨어 표시다.
                .filter(|r| r.InterfaceAndOperStatusFlags._bitfield & 1 != 0 && r.OperStatus == IfOperStatusUp)
                .map(|r| NetCounters {
                    interface: from_wide(&r.Alias),
                    rx_bytes: r.InOctets,
                    tx_bytes: r.OutOctets,
                    addresses: addrs.iter().filter(|(i, _)| *i == r.InterfaceIndex).map(|(_, a)| a.clone()).collect(),
                })
                .collect();
            FreeMibTable(t as *const _);
            Ok(out)
        }
    }

    fn gpu(&self) -> PalResult<Vec<GpuSample>> {
        self.capabilities(SensorGroup::Gpu).require()?;
        Ok(self.gpu.lock().as_mut().map(GpuQuery::sample).unwrap_or_default())
    }

    /// 배터리의 충·방전 전력만 있다.
    fn thermal(&self) -> PalResult<Vec<SensorReading>> {
        let watts = power::WinBattery.read()?.power_watts;
        Ok(watts
            .map(|value| SensorReading { id: "battery".into(), kind: SensorKind::Power, value })
            .into_iter()
            .collect())
    }
}
