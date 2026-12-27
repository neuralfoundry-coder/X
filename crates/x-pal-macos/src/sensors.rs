//! 센서(CPU, 메모리, 볼륨, 디스크 I/O, 네트워크)와 프로세스.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_void};
use std::mem::{size_of, zeroed};

use core_foundation::base::TCFType;
use core_foundation::string::CFString;
use core_foundation_sys::base::kCFAllocatorDefault;
use x_pal::{
    Capability, CpuSample, CpuTicks, DiskIoCounters, MemoryPressure, MemorySample, NetCounters, PalError, PalResult,
    ProcessOwner, ProcessSample, Processes, SensorGroup, Sensors, VolumeSample,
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
    let kinds = crate::thermal::core_kinds();
    if kinds.len() == s.per_core.len() {
        s.core_kinds = kinds.to_vec();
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

/// 마운트 목록. `getmntinfo`는 프로세스가 나눠 쓰는 버퍼를 다시 잡으므로 여러 스레드에서 부를 수 없다.
fn mounts() -> PalResult<Vec<libc::statfs>> {
    let failed = || PalError::Os("getfsstat".into());
    // SAFETY: 버퍼 없이 부르면 개수만 돌려준다.
    let mut n = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    loop {
        // 세는 사이에 늘 수 있어 여유를 둔다. 버퍼가 가득 차면 잘렸을 수 있으므로 늘려 다시 읽는다.
        let room = usize::try_from(n).map_err(|_| failed())? + 8;
        let mut v: Vec<libc::statfs> = Vec::with_capacity(room);
        let bytes = i32::try_from(room * size_of::<libc::statfs>()).map_err(|_| failed())?;
        // SAFETY: 크기를 정확히 넘긴 우리 버퍼에 쓴다. 채워진 개수를 돌려준다.
        n = unsafe { libc::getfsstat(v.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
        let got = usize::try_from(n).map_err(|_| failed())?;
        if got < room {
            // SAFETY: 커널이 앞의 got개를 채웠고 got < room이다.
            unsafe { v.set_len(got) };
            return Ok(v);
        }
    }
}

fn volumes() -> PalResult<Vec<VolumeSample>> {
    let mut out = Vec::new();
    for m in &mounts()? {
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
            mount: path.clone(),
            total_bytes: m.f_blocks * bsize,
            free_bytes: m.f_bavail * bsize,
            removable: path != "/",
        });
    }
    Ok(out)
}

fn disk_io() -> PalResult<DiskIoCounters> {
    let mut c = DiskIoCounters::default();
    let mut found = false;
    let name = CString::new("IOBlockStorageDriver").unwrap_or_default();
    let mut iter = 0u32;
    // SAFETY: IOServiceMatching의 +1 사전은 IOServiceGetMatchingServices가 소비한다.
    let r = unsafe { IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching(name.as_ptr()), &mut iter) };
    if r != 0 {
        return Err(PalError::Os(format!("IOBlockStorageDriver {r:#x}")));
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
            let (r, w) = (cf::dict_i64(d, "Bytes (Read)"), cf::dict_i64(d, "Bytes (Write)"));
            found |= r.is_some() && w.is_some();
            c.read_bytes += r.unwrap_or(0).max(0) as u64;
            c.write_bytes += w.unwrap_or(0).max(0) as u64;
        }
    }
    // SAFETY: 반복자를 해제한다.
    unsafe { IOObjectRelease(iter) };
    // 읽은 드라이버가 하나도 없으면 0이 아니라 모르는 것이다 (FR-MON-018).
    if found { Ok(c) } else { Err(PalError::Os("IOBlockStorageDriver".into())) }
}

/// 인터페이스별 로컬 주소 (FR-MON-010).
fn addresses() -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs가 만든 연결 목록을 훑고 freeifaddrs로 돌려준다. 주소는 가족을 확인한 뒤에만 해석한다.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return out;
        }
        let mut p = list;
        while !p.is_null() {
            let a = &*p;
            p = a.ifa_next;
            if a.ifa_addr.is_null() {
                continue;
            }
            let ip: std::net::IpAddr = match (*a.ifa_addr).sa_family as i32 {
                libc::AF_INET => {
                    let s = std::ptr::read_unaligned(a.ifa_addr as *const libc::sockaddr_in);
                    std::net::Ipv4Addr::from(u32::from_be(s.sin_addr.s_addr)).into()
                }
                libc::AF_INET6 => {
                    let s = std::ptr::read_unaligned(a.ifa_addr as *const libc::sockaddr_in6);
                    let ip = std::net::Ipv6Addr::from(s.sin6_addr.s6_addr);
                    // 링크 로컬 주소는 사용자에게 쓸모가 없다.
                    if ip.is_unicast_link_local() {
                        continue;
                    }
                    ip.into()
                }
                _ => continue,
            };
            out.entry(CStr::from_ptr(a.ifa_name).to_string_lossy().into_owned()).or_default().push(ip.to_string());
        }
        libc::freeifaddrs(list);
    }
    out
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
    let mut addrs = addresses();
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
                        addresses: addrs.remove(&iface).unwrap_or_default(),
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
            g => crate::thermal::capability(g),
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
        disk_io()
    }

    fn network(&self) -> PalResult<Vec<NetCounters>> {
        network()
    }

    fn gpu(&self) -> PalResult<Vec<x_pal::GpuSample>> {
        crate::thermal::gpu()
    }

    fn thermal(&self) -> PalResult<Vec<x_pal::SensorReading>> {
        crate::thermal::thermal()
    }
}

// ───────────────────────────── 프로세스 ─────────────────────────────

pub struct MacProcesses;

/// `proc_bsdshortinfo` (sys/proc_info.h). 다른 사용자의 프로세스도 읽힌다.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BsdShortInfo {
    pid: u32,
    ppid: u32,
    pgid: u32,
    status: u32,
    comm: [u8; 16],
    flags: u32,
    uid: u32,
    gid: u32,
    ruid: u32,
    rgid: u32,
    svuid: u32,
    svgid: u32,
    rfu: u32,
}
const PROC_PIDT_SHORTBSDINFO: i32 = 13;

/// 끝내면 로그인 세션이나 시스템이 멈추는 프로세스 (FR-MON-073).
const ESSENTIAL: &[&str] = &[
    "kernel_task",
    "launchd",
    "WindowServer",
    "loginwindow",
    "opendirectoryd",
    "securityd",
    "secd",
    "tccd",
    "cfprefsd",
    "distnoted",
    "lsd",
    "launchservicesd",
    "runningboardd",
    "WindowManager",
    "ControlCenter",
    "SystemUIServer",
    "coreaudiod",
    "powerd",
];

/// 소유자와 시작 시각. 시작 시각은 자기 프로세스에만 있다.
fn proc_identity(pid: i32) -> (ProcessOwner, u64) {
    let mut si = BsdShortInfo::default();
    let sz = size_of::<BsdShortInfo>() as i32;
    // SAFETY: 구조체 크기를 정확히 넘긴다. 실패하면 sz가 아닌 값을 돌려준다.
    let r = unsafe { libc::proc_pidinfo(pid, PROC_PIDT_SHORTBSDINFO, 0, &mut si as *mut _ as *mut c_void, sz) };
    // SAFETY: 인자 없는 조회.
    if r != sz || si.uid != unsafe { libc::getuid() } {
        return (ProcessOwner::Other, 0);
    }
    // SAFETY: proc_bsdinfo는 POD이며 크기를 정확히 넘긴다.
    let (r, bi, sz) = unsafe {
        let mut bi: libc::proc_bsdinfo = zeroed();
        let sz = size_of::<libc::proc_bsdinfo>() as i32;
        (libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, &mut bi as *mut _ as *mut c_void, sz), bi, sz)
    };
    let started = if r == sz { bi.pbi_start_tvsec * 1_000_000 + bi.pbi_start_tvusec } else { 0 };
    (ProcessOwner::Me, started)
}

/// 실행 파일을 담은 가장 바깥 `.app` 경로. 보조 프로세스를 앱에 묶는 데 쓴다 (FR-MON-070).
fn outer_app(path: &str) -> Option<&str> {
    path.find(".app/").map(|i| &path[..i + 4])
}

fn proc_path(pid: i32) -> Option<String> {
    let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: 버퍼 크기를 정확히 넘긴다.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr() as *mut c_void, buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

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
        let bundles: HashMap<String, String> =
            apps.iter().filter_map(|(pid, id)| Some((outer_app(&proc_path(*pid)?)?.to_string(), id.clone()))).collect();
        let mut out = Vec::with_capacity(pids.len());
        for pid in pids.into_iter().filter(|p| *p > 0) {
            // 다른 사용자의 프로세스는 권한 없이 CPU와 메모리를 읽을 공개 방법이 없다. 0이 아니라 모름이다.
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
                (Some((ticks as u128 * numer as u128 / denom as u128) as u64), Some(ti.pti_resident_size))
            } else {
                (None, None)
            };
            let (owner, started_us) = proc_identity(pid);
            // 앱 묶음에 속하면 주 앱의 ID를 쓴다(보조 프로세스는 자기 번들 ID를 따로 가진다).
            let app_id = (owner == ProcessOwner::Me)
                .then(|| proc_path(pid).and_then(|p| bundles.get(outer_app(&p)?).cloned()))
                .flatten()
                .or_else(|| apps.get(&pid).cloned());
            out.push(ProcessSample {
                pid,
                app_id,
                owner,
                started_us,
                essential: pid <= 1 || ESSENTIAL.contains(&name.as_str()),
                name,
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
            Some(libc::EPERM) => {
                Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.processes.not_permitted") })
            }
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
    }

    /// 여러 스레드가 함께 불러도 목록이 깨지지 않는다 (getmntinfo는 버퍼를 나눠 써서 깨질 수 있었다).
    #[test]
    fn mounts_are_safe_across_threads() {
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..200 {
                        assert!(mounts().unwrap().iter().any(|m| cstr_field(&m.f_mntonname) == "/"));
                    }
                });
            }
        });
    }

    /// 권한 없이 읽을 수 없는 프로세스(launchd)는 0이 아니라 모름이다.
    #[test]
    fn fr_mon_018_other_users_processes_are_unknown_not_zero() {
        // SAFETY: 인자 없는 조회.
        if unsafe { libc::getuid() } == 0 {
            return;
        }
        let ps = MacProcesses.list().unwrap();
        let launchd = ps.iter().find(|p| p.pid == 1).unwrap();
        assert_eq!((launchd.cpu_time_ns, launchd.resident_bytes), (None, None));
    }

    #[test]
    fn processes_include_self() {
        let me = std::process::id() as i32;
        let ps = MacProcesses.list().unwrap();
        let mine = ps.iter().find(|p| p.pid == me).expect("자기 프로세스");
        assert!(mine.resident_bytes.is_some_and(|b| b > 0) && mine.cpu_time_ns.is_some());
        assert!(!mine.name.is_empty());
        assert_eq!(mine.owner, ProcessOwner::Me);
        assert!(mine.started_us > 0);
        let root = ps.iter().find(|p| p.pid == 1).expect("launchd");
        assert_eq!(root.owner, ProcessOwner::Other);
        assert!(root.essential);
    }

    #[test]
    fn helpers_belong_to_the_outer_app() {
        assert_eq!(
            outer_app("/Applications/A.app/Contents/Frameworks/B.app/Contents/MacOS/B"),
            Some("/Applications/A.app")
        );
        assert_eq!(outer_app("/usr/libexec/thing"), None);
    }

    /// FR-MON-071: 이 테스트가 직접 띄운 자식만 끝낸다.
    #[test]
    fn fr_mon_071_terminates_own_child_only() {
        use std::os::unix::process::ExitStatusExt;
        for (force, sig) in [(false, libc::SIGTERM), (true, libc::SIGKILL)] {
            let mut child = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
            MacProcesses.terminate(child.id() as i32, force).unwrap();
            assert_eq!(child.wait().unwrap().signal(), Some(sig));
        }
        // 다른 사용자(root)의 프로세스에 보내는 시험은 하지 않는다. 없는 PID만 확인한다.
        assert_eq!(MacProcesses.terminate(-5, true), Err(PalError::NotFound));
    }
}
