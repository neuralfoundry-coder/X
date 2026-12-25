//! 센서(CPU, 메모리, 볼륨, 디스크 I/O, 네트워크)와 프로세스.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_void};
use std::mem::{size_of, zeroed};

use core_foundation::base::TCFType;
use core_foundation::string::CFString;
use core_foundation_sys::base::kCFAllocatorDefault;
use x_pal::{
    Capability, CpuSample, CpuTicks, DiskIoCounters, MemoryPressure, MemorySample, NetCounters, PalError, PalResult,
    ProcessSample, Processes, SensorGroup, Sensors, VolumeSample,
};

use crate::cf;
use crate::ffi::*;
use crate::ws;

fn sysctl_raw<T: Copy>(name: &str) -> Option<T> {
    let cname = CString::new(name).ok()?;
    // SAFETY: T는 sysctl 값과 같은 배치의 POD. 길이를 정확히 넘긴다.
    unsafe {
        let mut v: T = zeroed();
        let mut len = size_of::<T>();
        let r = libc::sysctlbyname(cname.as_ptr(), &mut v as *mut T as *mut c_void, &mut len, std::ptr::null_mut(), 0);
        (r == 0 && len == size_of::<T>()).then_some(v)
    }
}

fn cpu_sample() -> PalResult<CpuSample> {
    let mut ncpu = 0u32;
    let mut info: *mut i32 = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: 출력 포인터 세 개. 성공하면 info는 커널이 할당한 배열이며 vm_deallocate로 돌려준다.
    let r = unsafe { host_processor_info(mach_host_self(), PROCESSOR_CPU_LOAD_INFO, &mut ncpu, &mut info, &mut count) };
    if r != 0 || info.is_null() {
        return Err(PalError::Os(format!("host_processor_info {r}")));
    }
    let mut s = CpuSample::default();
    // SAFETY: info는 count개의 i32. CPU마다 [user, system, idle, nice] 네 칸.
    unsafe {
        let slice = std::slice::from_raw_parts(info, count as usize);
        for c in slice.as_chunks::<4>().0.iter().take(ncpu as usize) {
            let t = CpuTicks {
                user: c[0] as u32 as u64,
                system: c[1] as u32 as u64,
                idle: c[2] as u32 as u64,
                nice: c[3] as u32 as u64,
            };
            s.total.user += t.user;
            s.total.system += t.system;
            s.total.idle += t.idle;
            s.total.nice += t.nice;
            s.per_core.push(t);
        }
        vm_deallocate(mach_task_self_, info as usize, count as usize * size_of::<i32>());
    }
    Ok(s)
}

fn memory_sample() -> PalResult<MemorySample> {
    let total: u64 = sysctl_raw("hw.memsize").unwrap_or(0);
    let mut vm = VmStatistics64::default();
    let mut count = (size_of::<VmStatistics64>() / size_of::<i32>()) as u32;
    // SAFETY: vm은 vm_statistics64와 같은 배치이며 count는 그 크기(정수 단위)다.
    let r = unsafe { host_statistics64(mach_host_self(), HOST_VM_INFO64, &mut vm as *mut _ as *mut i32, &mut count) };
    if r != 0 {
        return Err(PalError::Os(format!("host_statistics64 {r}")));
    }
    // SAFETY: 인자 없는 조회.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
    let app = (vm.internal_page_count as u64).saturating_sub(vm.purgeable_count as u64) * page;
    let wired = vm.wire_count as u64 * page;
    let compressed = vm.compressor_page_count as u64 * page;
    let cached = (vm.external_page_count as u64 + vm.purgeable_count as u64) * page;
    let swap: Option<libc::xsw_usage> = sysctl_raw("vm.swapusage");
    let pressure = sysctl_raw::<i32>("kern.memorystatus_vm_pressure_level").map(|l| match l {
        4 => MemoryPressure::Critical,
        2 => MemoryPressure::Warning,
        _ => MemoryPressure::Normal,
    });
    Ok(MemorySample {
        total_bytes: total,
        used_bytes: (app + wired + compressed).min(total.max(1)),
        categories: vec![
            ("app".into(), app),
            ("wired".into(), wired),
            ("compressed".into(), compressed),
            ("cached".into(), cached),
        ],
        swap_used_bytes: swap.map(|s| s.xsu_used),
        pressure,
    })
}

fn cstr_field(buf: &[libc::c_char]) -> String {
    // SAFETY: statfs 문자열 필드는 NUL로 끝난다(길이 안에서).
    let bytes: Vec<u8> = buf.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn volumes() -> PalResult<Vec<VolumeSample>> {
    let mut mounts: *mut libc::statfs = std::ptr::null_mut();
    // SAFETY: getmntinfo는 내부 정적 버퍼를 가리키게 한다(해제하지 않음).
    let n = unsafe { libc::getmntinfo(&mut mounts, libc::MNT_NOWAIT) };
    if n <= 0 || mounts.is_null() {
        return Err(PalError::Os("getmntinfo".into()));
    }
    // SAFETY: n개의 statfs가 이어져 있다.
    let list = unsafe { std::slice::from_raw_parts(mounts, n as usize) };
    let mut out = Vec::new();
    for m in list {
        if m.f_flags & libc::MNT_LOCAL as u32 == 0 {
            continue;
        }
        let path = cstr_field(&m.f_mntonname);
        if path != "/" && !path.starts_with("/Volumes/") {
            continue;
        }
        let bsize = m.f_bsize as u64;
        let name = if path == "/" { "/".to_string() } else { path.rsplit('/').next().unwrap_or(&path).to_string() };
        out.push(VolumeSample {
            id: cstr_field(&m.f_mntfromname),
            name,
            total_bytes: m.f_blocks * bsize,
            free_bytes: m.f_bavail * bsize,
            removable: path != "/",
        });
    }
    Ok(out)
}

fn disk_io() -> DiskIoCounters {
    let mut c = DiskIoCounters::default();
    let name = CString::new("IOBlockStorageDriver").unwrap_or_default();
    let mut iter = 0u32;
    // SAFETY: IOServiceMatching의 +1 사전은 IOServiceGetMatchingServices가 소비한다.
    let r = unsafe { IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching(name.as_ptr()), &mut iter) };
    if r != 0 {
        return c;
    }
    let key = CFString::new("Statistics");
    loop {
        // SAFETY: 유효한 반복자.
        let svc = unsafe { IOIteratorNext(iter) };
        if svc == 0 {
            break;
        }
        // SAFETY: 유효한 서비스와 키. 결과는 Create 규칙. 서비스는 해제한다.
        let stats = unsafe {
            let v = IORegistryEntryCreateCFProperty(svc, key.as_concrete_TypeRef(), kCFAllocatorDefault, 0);
            IOObjectRelease(svc);
            cf::owned(v)
        };
        if let Some(d) = stats.as_ref().and_then(cf::as_dict_ref) {
            c.read_bytes += cf::dict_i64(d, "Bytes (Read)").unwrap_or(0).max(0) as u64;
            c.write_bytes += cf::dict_i64(d, "Bytes (Write)").unwrap_or(0).max(0) as u64;
        }
    }
    // SAFETY: 반복자를 해제한다.
    unsafe { IOObjectRelease(iter) };
    c
}

/// NET_RT_IFLIST2로 64비트 카운터를 읽는다.
fn network() -> PalResult<Vec<NetCounters>> {
    let mut mib = [libc::CTL_NET, libc::PF_ROUTE, 0, 0, libc::NET_RT_IFLIST2, 0];
    let mut len = 0usize;
    // SAFETY: 크기 조회.
    let r = unsafe { libc::sysctl(mib.as_mut_ptr(), 6, std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0) };
    if r != 0 {
        return Err(PalError::Os("sysctl NET_RT_IFLIST2".into()));
    }
    let mut buf = vec![0u8; len + 512];
    len = buf.len();
    // SAFETY: 버퍼 크기를 정확히 넘긴다.
    let r = unsafe {
        libc::sysctl(mib.as_mut_ptr(), 6, buf.as_mut_ptr() as *mut c_void, &mut len, std::ptr::null_mut(), 0)
    };
    if r != 0 {
        return Err(PalError::Os("sysctl NET_RT_IFLIST2".into()));
    }
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + size_of::<libc::if_msghdr>() <= len {
        // SAFETY: 경계를 확인했다. 메시지 머리는 정렬되지 않았을 수 있어 read_unaligned를 쓴다.
        let hdr: libc::if_msghdr = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const libc::if_msghdr) };
        let mlen = hdr.ifm_msglen as usize;
        if mlen == 0 {
            break;
        }
        if hdr.ifm_type as i32 == libc::RTM_IFINFO2 && off + size_of::<libc::if_msghdr2>() <= len {
            // SAFETY: 경계를 확인했다.
            let m2: libc::if_msghdr2 =
                unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const libc::if_msghdr2) };
            let mut name = [0 as libc::c_char; libc::IF_NAMESIZE];
            // SAFETY: IF_NAMESIZE 버퍼.
            let p = unsafe { libc::if_indextoname(m2.ifm_index as u32, name.as_mut_ptr()) };
            if !p.is_null() {
                // SAFETY: if_indextoname은 NUL로 끝나는 이름을 쓴다.
                let iface = unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned();
                if !iface.starts_with("lo") {
                    out.push(NetCounters {
                        interface: iface,
                        rx_bytes: m2.ifm_data.ifi_ibytes,
                        tx_bytes: m2.ifm_data.ifi_obytes,
                    });
                }
            }
        }
        off += mlen;
    }
    Ok(out)
}

pub struct MacSensors;

impl Sensors for MacSensors {
    fn capabilities(&self, group: SensorGroup) -> Capability {
        match group {
            SensorGroup::Cpu | SensorGroup::Memory | SensorGroup::Disk | SensorGroup::Network => {
                Capability::available()
            }
            // SP-04 결과 대기.
            SensorGroup::Gpu | SensorGroup::Temperature | SensorGroup::Fan => {
                Capability::unsupported("pal.sensors.unsupported")
            }
        }
    }

    fn cpu(&self) -> PalResult<CpuSample> {
        cpu_sample()
    }

    fn memory(&self) -> PalResult<MemorySample> {
        memory_sample()
    }

    fn volumes(&self) -> PalResult<Vec<VolumeSample>> {
        volumes()
    }

    fn disk_io(&self) -> PalResult<DiskIoCounters> {
        Ok(disk_io())
    }

    fn network(&self) -> PalResult<Vec<NetCounters>> {
        network()
    }

    fn temperatures(&self) -> PalResult<Vec<(String, f32)>> {
        Err(PalError::unsupported("pal.sensors.unsupported"))
    }
}

// ───────────────────────────── 프로세스 ─────────────────────────────

pub struct MacProcesses;

fn timebase() -> (u64, u64) {
    let mut tb = MachTimebaseInfo::default();
    // SAFETY: 출력 포인터.
    unsafe { mach_timebase_info(&mut tb) };
    if tb.denom == 0 { (1, 1) } else { (tb.numer as u64, tb.denom as u64) }
}

impl Processes for MacProcesses {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn running_apps(&self) -> PalResult<Vec<String>> {
        Ok(crate::ws::running_apps().into_iter().filter(|a| a.regular).filter_map(|a| a.bundle_id).collect())
    }

    fn watch_apps(&self, listener: x_pal::Listener<()>) {
        let l = std::sync::Arc::new(listener);
        for name in ["NSWorkspaceDidLaunchApplicationNotification", "NSWorkspaceDidTerminateApplicationNotification"] {
            let l = l.clone();
            crate::ws::observe_workspace(name, move |_| l(()));
        }
    }

    fn list(&self) -> PalResult<Vec<ProcessSample>> {
        // SAFETY: 개수 조회.
        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if n <= 0 {
            return Err(PalError::Os("proc_listallpids".into()));
        }
        let mut pids = vec![0i32; n as usize + 64];
        // SAFETY: 버퍼 크기(바이트)를 정확히 넘긴다.
        let n =
            unsafe { libc::proc_listallpids(pids.as_mut_ptr() as *mut c_void, (pids.len() * size_of::<i32>()) as i32) };
        if n <= 0 {
            return Err(PalError::Os("proc_listallpids".into()));
        }
        pids.truncate(n as usize);
        let (numer, denom) = timebase();
        let apps: HashMap<i32, String> =
            ws::running_apps().into_iter().filter_map(|a| a.bundle_id.map(|b| (a.pid, b))).collect();
        let mut out = Vec::with_capacity(pids.len());
        for pid in pids.into_iter().filter(|p| *p > 0) {
            // SAFETY: proc_taskinfo는 POD이며 크기를 정확히 넘긴다. 권한이 없으면 0 이하를 돌려준다.
            let mut ti: libc::proc_taskinfo = unsafe { zeroed() };
            let sz = size_of::<libc::proc_taskinfo>() as i32;
            let r = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, &mut ti as *mut _ as *mut c_void, sz) };
            let mut name = [0u8; 256];
            // SAFETY: 버퍼 크기를 정확히 넘긴다.
            let nl = unsafe { libc::proc_name(pid, name.as_mut_ptr() as *mut c_void, name.len() as u32) };
            let name = if nl > 0 { String::from_utf8_lossy(&name[..nl as usize]).into_owned() } else { String::new() };
            let (cpu, rss) = if r == sz {
                let ticks = ti.pti_total_user + ti.pti_total_system;
                ((ticks as u128 * numer as u128 / denom as u128) as u64, ti.pti_resident_size)
            } else {
                (0, 0)
            };
            out.push(ProcessSample {
                pid,
                name,
                app_id: apps.get(&pid).cloned(),
                cpu_time_ns: cpu,
                resident_bytes: rss,
            });
        }
        Ok(out)
    }

    fn terminate(&self, pid: i32, force: bool) -> PalResult<()> {
        if pid <= 0 {
            return Err(PalError::NotFound);
        }
        let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
        // SAFETY: 양수 pid에 신호를 보낸다.
        let r = unsafe { libc::kill(pid, sig) };
        if r == 0 {
            return Ok(());
        }
        match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Err(PalError::NotFound),
            Some(e) => Err(PalError::Os(format!("kill errno {e}"))),
            None => Err(PalError::Os("kill".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_and_memory_non_empty() {
        let c = MacSensors.cpu().unwrap();
        assert!(!c.per_core.is_empty());
        assert!(c.total.user + c.total.system + c.total.idle > 0);
        let m = MacSensors.memory().unwrap();
        assert!(m.total_bytes > 0);
        assert!(m.used_bytes > 0 && m.used_bytes <= m.total_bytes);
        assert_eq!(m.categories.len(), 4);
    }

    #[test]
    fn volumes_network_disk() {
        let v = MacSensors.volumes().unwrap();
        assert!(v.iter().any(|v| v.name == "/" && v.total_bytes > 0));
        let _ = MacSensors.network().unwrap();
        let _ = MacSensors.disk_io().unwrap();
        assert!(MacSensors.temperatures().is_err());
    }

    #[test]
    fn processes_include_self() {
        let me = std::process::id() as i32;
        let ps = MacProcesses.list().unwrap();
        let mine = ps.iter().find(|p| p.pid == me).expect("자기 프로세스");
        assert!(mine.resident_bytes > 0);
        assert!(!mine.name.is_empty());
    }
}
