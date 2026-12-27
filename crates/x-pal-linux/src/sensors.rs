//! CPU·메모리·디스크·네트워크·GPU·온도 (specs/05). 모두 procfs와 sysfs의 누적 값이다.

use std::collections::{BTreeMap, HashSet};
use std::ffi::CString;
use std::path::Path;

use x_pal::*;

use crate::util::{Roots, entries, file_name, read, read_num};

#[derive(Debug)]
pub struct LinuxSensors {
    roots: Roots,
}

impl LinuxSensors {
    pub fn new(roots: Roots) -> Self {
        Self { roots }
    }

    fn sys(&self, p: &str) -> std::path::PathBuf {
        self.roots.sys.join(p)
    }
}

fn os_err(what: &str) -> PalError {
    PalError::Os(what.into())
}

/// `cpu  user nice system idle iowait irq softirq steal …`. guest는 user에 이미 들어 있다.
fn ticks(line: &str) -> Option<CpuTicks> {
    let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    let g = |i: usize| v.get(i).copied().unwrap_or(0);
    (v.len() >= 4).then(|| CpuTicks { user: g(0), nice: g(1), system: g(2) + g(5) + g(6) + g(7), idle: g(3) + g(4) })
}

/// 커널의 CPU 목록 표기 (`0-3,8`).
fn cpu_list(s: &str) -> Vec<usize> {
    s.split(',')
        .filter_map(|r| {
            let (a, b) = r.split_once('-').unwrap_or((r, r));
            Some(a.trim().parse().ok()?..=b.trim().parse().ok()?)
        })
        .flatten()
        .collect()
}

pub fn parse_kb(text: &str) -> BTreeMap<&str, u64> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k, v.split_whitespace().next()?.parse::<u64>().ok()? * 1024))
        })
        .collect()
}

/// `/proc/pressure/memory`의 10초 평균.
fn psi(text: &str) -> Option<MemoryPressure> {
    let avg = |kind: &str| -> Option<f32> {
        let l = text.lines().find(|l| l.starts_with(kind))?;
        l.split_whitespace().find_map(|w| w.strip_prefix("avg10="))?.parse().ok()
    };
    Some(match (avg("some")?, avg("full").unwrap_or(0.0)) {
        (_, full) if full >= 10.0 => MemoryPressure::Critical,
        (some, _) if some >= 10.0 => MemoryPressure::Warning,
        _ => MemoryPressure::Normal,
    })
}

/// `/proc/mounts`의 8진 이스케이프(`\040`).
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        if b[i] == b'\\'
            && let Some(o) = b.get(i + 1..i + 4)
            && let Ok(n) = u8::from_str_radix(&String::from_utf8_lossy(o), 8)
        {
            out.push(n);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn space(path: &str) -> Option<(u64, u64)> {
    let c = CString::new(path).ok()?;
    // SAFETY: 0으로 채운 statvfs는 올바른 값이고, 경로는 NUL로 끝난다.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: 위의 유효한 포인터 두 개만 넘긴다.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let unit = s.f_frsize as u64;
    #[allow(clippy::unnecessary_cast)]
    Some((s.f_blocks as u64 * unit, s.f_bavail as u64 * unit))
}

/// 물리 디스크만. 파티션과 겹쳐 세는 가상 장치(LVM, RAID, 루프)는 뺀다.
fn whole_disk(name: &str) -> bool {
    !["loop", "ram", "zram", "dm-", "md", "sr", "fd"].iter().any(|p| name.starts_with(p))
}

fn addresses() -> BTreeMap<String, Vec<String>> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: 성공하면 연결 목록을 주고, 아래에서 한 번 해제한다.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return out;
    }
    let mut p = list;
    while !p.is_null() {
        // SAFETY: p는 getifaddrs가 준 유효한 노드다. 이름은 NUL로 끝나고 주소는 널일 수 있어 확인한다.
        unsafe {
            let a = &*p;
            if !a.ifa_addr.is_null() {
                let name = std::ffi::CStr::from_ptr(a.ifa_name).to_string_lossy().into_owned();
                let ip = match (*a.ifa_addr).sa_family as i32 {
                    libc::AF_INET => {
                        let s = std::ptr::read_unaligned(a.ifa_addr as *const libc::sockaddr_in);
                        Some(Ipv4Addr::from(u32::from_be(s.sin_addr.s_addr)).to_string())
                    }
                    libc::AF_INET6 => {
                        let s = std::ptr::read_unaligned(a.ifa_addr as *const libc::sockaddr_in6);
                        let ip = Ipv6Addr::from(s.sin6_addr.s6_addr);
                        (!ip.is_unicast_link_local()).then(|| ip.to_string())
                    }
                    _ => None,
                };
                if let Some(ip) = ip {
                    out.entry(name).or_default().push(ip);
                }
            }
            p = a.ifa_next;
        }
    }
    // SAFETY: getifaddrs가 준 목록을 정확히 한 번 해제한다.
    unsafe { libc::freeifaddrs(list) };
    out
}

/// `nvidia-smi --format=csv,noheader,nounits` 출력: `사용률, 메모리(MiB)`.
fn parse_nvidia(text: &str) -> Vec<GpuSample> {
    text.lines()
        .filter_map(|l| {
            let (p, m) = l.split_once(',')?;
            Some(GpuSample {
                percent: p.trim().parse().ok(),
                memory_used_bytes: m.trim().parse::<u64>().ok().map(|m| m << 20),
            })
        })
        .collect()
}

impl LinuxSensors {
    fn core_kinds(&self, n: usize) -> Vec<CoreKind> {
        // 인텔 혼합형: 종류별 PMU 장치가 CPU 목록을 준다.
        if let (Some(p), Some(e)) = (read(self.sys("devices/cpu_core/cpus")), read(self.sys("devices/cpu_atom/cpus"))) {
            let (p, e): (HashSet<_>, HashSet<_>) =
                (cpu_list(&p).into_iter().collect(), cpu_list(&e).into_iter().collect());
            if (0..n).all(|i| p.contains(&i) || e.contains(&i)) {
                return (0..n)
                    .map(|i| if p.contains(&i) { CoreKind::Performance } else { CoreKind::Efficiency })
                    .collect();
            }
        }
        // ARM: 가장 큰 용량과 다르면 효율 코어로 본다.
        let cap: Option<Vec<u32>> =
            (0..n).map(|i| read_num(self.sys(&format!("devices/system/cpu/cpu{i}/cpu_capacity")))).collect();
        match cap {
            Some(c) if c.iter().min() != c.iter().max() => {
                let max = c.iter().max().copied().unwrap_or(0);
                c.iter().map(|v| if *v == max { CoreKind::Performance } else { CoreKind::Efficiency }).collect()
            }
            _ => Vec::new(),
        }
    }

    fn removable(&self, source: &str, mount: &str) -> bool {
        if mount.starts_with("/media/") || mount.starts_with("/run/media/") {
            return true;
        }
        let Some(dev) = source.strip_prefix("/dev/") else { return false };
        // 파티션이면 부모 디스크의 속성을 본다.
        let link = self.sys("class/block").join(dev);
        let real = std::fs::canonicalize(&link).unwrap_or(link);
        [Some(real.as_path()), real.parent()]
            .into_iter()
            .flatten()
            .any(|d| read(d.join("removable")).as_deref() == Some("1"))
    }

    fn drm_gpus(&self) -> Vec<GpuSample> {
        entries(self.sys("class/drm"))
            .into_iter()
            .filter(|p| file_name(p).strip_prefix("card").is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())))
            .filter_map(|p| {
                let percent = read_num(p.join("device/gpu_busy_percent"))?;
                Some(GpuSample {
                    percent: Some(percent),
                    memory_used_bytes: read_num(p.join("device/mem_info_vram_used")),
                })
            })
            .collect()
    }

    fn has_nvidia(&self) -> bool {
        self.roots.proc.join("driver/nvidia/version").exists() && crate::util::which("nvidia-smi").is_some()
    }

    fn hwmon(&self) -> Vec<SensorReading> {
        let mut out = Vec::new();
        for dev in entries(self.sys("class/hwmon")) {
            let chip = read(dev.join("name")).unwrap_or_else(|| file_name(&dev));
            for f in entries(&dev) {
                let name = file_name(&f);
                let (kind, div, base) = if let Some(b) = name.strip_suffix("_input").filter(|b| b.starts_with("temp")) {
                    (SensorKind::Temperature, 1000.0, b)
                } else if let Some(b) = name.strip_suffix("_input").filter(|b| b.starts_with("fan")) {
                    (SensorKind::Fan, 1.0, b)
                } else if let Some(b) =
                    name.strip_suffix("_average").or(name.strip_suffix("_input")).filter(|b| b.starts_with("power"))
                {
                    (SensorKind::Power, 1e6, b)
                } else {
                    continue;
                };
                // 연결되지 않은 단자는 읽기 오류를 낸다. 건너뛴다.
                let Some(raw) = read_num::<f32>(&f) else { continue };
                let label = read(dev.join(format!("{base}_label"))).unwrap_or_else(|| base.to_string());
                out.push(SensorReading { id: format!("{chip}/{label}"), kind, value: raw / div });
            }
        }
        // 같은 칩이 여럿이면(디스크마다 하나) 번호를 붙여 구분한다.
        let mut seen: BTreeMap<(String, SensorKind), u32> = BTreeMap::new();
        for r in &mut out {
            let n = seen.entry((r.id.clone(), r.kind)).or_default();
            *n += 1;
            if *n > 1 {
                r.id = format!("{} {n}", r.id);
            }
        }
        out
    }
}

impl Sensors for LinuxSensors {
    fn capabilities(&self, group: SensorGroup) -> Capability {
        let has = |k: SensorKind| self.hwmon().iter().any(|r| r.kind == k);
        let ok = match group {
            SensorGroup::Cpu => self.roots.proc.join("stat").exists(),
            SensorGroup::Memory => self.roots.proc.join("meminfo").exists(),
            SensorGroup::Disk => self.roots.proc.join("diskstats").exists(),
            SensorGroup::Network => self.sys("class/net").exists(),
            SensorGroup::Gpu => !self.drm_gpus().is_empty() || self.has_nvidia(),
            SensorGroup::Temperature => has(SensorKind::Temperature),
            SensorGroup::Fan => has(SensorKind::Fan),
            SensorGroup::Power => has(SensorKind::Power),
        };
        if ok { Capability::available() } else { Capability::unsupported("pal.sensors.no_hardware") }
    }

    fn cpu(&self) -> PalResult<CpuSample> {
        let text = read(self.roots.proc.join("stat")).ok_or_else(|| os_err("stat"))?;
        let mut lines = text.lines().take_while(|l| l.starts_with("cpu"));
        let total = lines.next().and_then(ticks).ok_or_else(|| os_err("stat"))?;
        let per_core: Vec<_> = lines.filter_map(ticks).collect();
        let core_kinds = self.core_kinds(per_core.len());
        Ok(CpuSample { total, per_core, core_kinds })
    }

    fn memory(&self) -> PalResult<MemorySample> {
        let text = read(self.roots.proc.join("meminfo")).ok_or_else(|| os_err("meminfo"))?;
        let m = parse_kb(&text);
        let g = |k: &str| m.get(k).copied().unwrap_or(0);
        let total = g("MemTotal");
        let cached = (g("Cached") + g("Buffers") + g("SReclaimable")).saturating_sub(g("Shmem"));
        Ok(MemorySample {
            total_bytes: total,
            used_bytes: total.saturating_sub(m.get("MemAvailable").copied().unwrap_or(g("MemFree") + cached)),
            categories: vec![
                ("app".into(), g("AnonPages")),
                ("shared".into(), g("Shmem")),
                ("kernel".into(), g("SUnreclaim") + g("KernelStack") + g("PageTables")),
                ("cached".into(), cached),
            ],
            swap_used_bytes: m.get("SwapTotal").map(|t| t.saturating_sub(g("SwapFree"))),
            pressure: read(self.roots.proc.join("pressure/memory")).as_deref().and_then(psi),
        })
    }

    fn volumes(&self) -> PalResult<Vec<VolumeSample>> {
        let text = read(self.roots.proc.join("mounts")).ok_or_else(|| os_err("mounts"))?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for l in text.lines() {
            let mut w = l.split_whitespace();
            let (Some(source), Some(mount), Some(fs)) = (w.next(), w.next(), w.next()) else { continue };
            let real = (source.starts_with("/dev/") && !source.starts_with("/dev/loop"))
                || matches!(fs, "zfs" | "nfs" | "nfs4" | "cifs" | "fuse.sshfs" | "bcachefs");
            // 같은 장치를 여러 번 마운트하면(btrfs 하위 볼륨, 바인드) 처음 것만 센다.
            if !real || matches!(fs, "squashfs" | "iso9660") || !seen.insert(source.to_string()) {
                continue;
            }
            let mount = unescape(mount);
            if mount.starts_with("/boot") {
                continue;
            }
            let Some((total, free)) = space(&mount).filter(|(t, _)| *t > 0) else { continue };
            out.push(VolumeSample {
                name: if mount == "/" { mount.clone() } else { file_name(Path::new(&mount)) },
                removable: self.removable(source, &mount),
                mount: mount.clone(),
                id: mount,
                total_bytes: total,
                free_bytes: free,
            });
        }
        Ok(out)
    }

    fn disk_io(&self) -> PalResult<DiskIoCounters> {
        let text = read(self.roots.proc.join("diskstats")).ok_or_else(|| os_err("diskstats"))?;
        let mut c = DiskIoCounters::default();
        for l in text.lines() {
            let w: Vec<&str> = l.split_whitespace().collect();
            let Some(name) = w.get(2) else { continue };
            if !whole_disk(name) || !self.sys("block").join(name).exists() {
                continue;
            }
            let sectors = |i: usize| w.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            c.read_bytes += sectors(5) * 512;
            c.write_bytes += sectors(9) * 512;
        }
        Ok(c)
    }

    fn network(&self) -> PalResult<Vec<NetCounters>> {
        let all: Vec<_> = entries(self.sys("class/net")).into_iter().filter(|p| file_name(p) != "lo").collect();
        // 다리와 터널은 물리 장치의 통신량을 다시 센다. 물리 장치가 있으면 그것만 본다.
        let physical: Vec<_> = all.iter().filter(|p| p.join("device").exists()).cloned().collect();
        let mut addrs = addresses();
        Ok((if physical.is_empty() { all } else { physical })
            .into_iter()
            .filter_map(|p| {
                let name = file_name(&p);
                Some(NetCounters {
                    rx_bytes: read_num(p.join("statistics/rx_bytes"))?,
                    tx_bytes: read_num(p.join("statistics/tx_bytes"))?,
                    addresses: addrs.remove(&name).unwrap_or_default(),
                    interface: name,
                })
            })
            .collect())
    }

    fn gpu(&self) -> PalResult<Vec<GpuSample>> {
        let mut v = self.drm_gpus();
        if self.has_nvidia() {
            let args = ["--query-gpu=utilization.gpu,memory.used", "--format=csv,noheader,nounits"];
            v.extend(parse_nvidia(&crate::util::run("nvidia-smi", &args)?));
        }
        if v.is_empty() { Err(PalError::unsupported("pal.sensors.no_hardware")) } else { Ok(v) }
    }

    fn thermal(&self) -> PalResult<Vec<SensorReading>> {
        Ok(self.hwmon())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testfs::{put, tree};

    fn sensors(d: &tempfile::TempDir) -> LinuxSensors {
        LinuxSensors::new(Roots::under(d.path()))
    }

    #[test]
    fn fr_mon_001_002_003_cpu_ticks_and_core_kinds() {
        let d = tree(&[
            (
                "proc/stat",
                "cpu  10 1 20 300 5 1 2 3 0 0\ncpu0 5 1 10 150 5 0 1 0 0 0\ncpu1 5 0 10 150 0 1 1 3 0 0\nintr 5\n",
            ),
            ("sys/devices/system/cpu/cpu0/cpu_capacity", "1024"),
            ("sys/devices/system/cpu/cpu1/cpu_capacity", "446"),
        ]);
        let c = sensors(&d).cpu().unwrap();
        assert_eq!(c.total, CpuTicks { user: 10, nice: 1, system: 26, idle: 305 });
        assert_eq!(c.per_core.len(), 2);
        assert_eq!(c.core_kinds, [CoreKind::Performance, CoreKind::Efficiency]);
        put(d.path(), "sys/devices/cpu_core/cpus", "1");
        put(d.path(), "sys/devices/cpu_atom/cpus", "0");
        assert_eq!(sensors(&d).cpu().unwrap().core_kinds, [CoreKind::Efficiency, CoreKind::Performance]);
        assert_eq!(cpu_list("0-2,8"), [0, 1, 2, 8]);
    }

    #[test]
    fn fr_mon_004_005_memory_uses_available_and_pressure() {
        let d = tree(&[
            (
                "proc/meminfo",
                "MemTotal: 1000 kB\nMemFree: 100 kB\nMemAvailable: 600 kB\nBuffers: 10 kB\nCached: 500 kB\nShmem: 50 kB\nAnonPages: 200 kB\nSwapTotal: 100 kB\nSwapFree: 40 kB\nSReclaimable: 20 kB\n",
            ),
            (
                "proc/pressure/memory",
                "some avg10=12.50 avg60=1.0 avg300=0 total=1\nfull avg10=2.00 avg60=0 avg300=0 total=1",
            ),
        ]);
        let m = sensors(&d).memory().unwrap();
        assert_eq!((m.total_bytes, m.used_bytes), (1000 * 1024, 400 * 1024));
        assert_eq!(m.swap_used_bytes, Some(60 * 1024));
        assert_eq!(m.pressure, Some(MemoryPressure::Warning));
        assert_eq!(m.categories[3], ("cached".into(), 480 * 1024));
        assert_eq!(psi("some avg10=0.00\nfull avg10=30.0"), Some(MemoryPressure::Critical));
    }

    #[test]
    fn fr_mon_007_volumes_skip_virtual_and_duplicate_mounts() {
        let d = tree(&[("sys/class/block/sdb1/x", ""), ("media/My Disk/f", "")]);
        put(d.path(), "sys/class/block/sdb1/removable", "1");
        let m = d.path().join("media/My Disk");
        let esc = m.to_string_lossy().replace(' ', "\\040");
        put(
            d.path(),
            "proc/mounts",
            &format!(
                "/dev/sda1 / ext4 rw 0 0\n/dev/sda1 /home ext4 rw 0 0\nproc /proc proc rw 0 0\n/dev/loop3 /snap/x squashfs ro 0 0\n/dev/sdb1 {esc} vfat rw 0 0\n"
            ),
        );
        let v = sensors(&d).volumes().unwrap();
        assert_eq!(
            v.iter().map(|v| (v.name.as_str(), v.removable)).collect::<Vec<_>>(),
            [("/", false), ("My Disk", true)]
        );
        assert!(v[0].total_bytes >= v[0].free_bytes && v[0].total_bytes > 0);
    }

    #[test]
    fn fr_mon_008_009_010_disk_and_network_count_physical_devices_once() {
        let d = tree(&[
            (
                "proc/diskstats",
                "8 0 sda 1 0 100 0 1 0 50 0 0 0 0\n8 1 sda1 1 0 100 0 1 0 50 0 0 0 0\n253 0 dm-0 1 0 100 0 1 0 50 0 0 0 0\n",
            ),
            ("sys/block/sda/size", "1"),
            ("sys/block/dm-0/size", "1"),
            ("sys/class/net/eth0/device/vendor", "x"),
            ("sys/class/net/eth0/statistics/rx_bytes", "11"),
            ("sys/class/net/eth0/statistics/tx_bytes", "22"),
            ("sys/class/net/docker0/statistics/rx_bytes", "11"),
            ("sys/class/net/docker0/statistics/tx_bytes", "22"),
            ("sys/class/net/lo/statistics/rx_bytes", "9"),
        ]);
        let s = sensors(&d);
        assert_eq!(s.disk_io().unwrap(), DiskIoCounters { read_bytes: 51200, write_bytes: 25600 });
        let n = s.network().unwrap();
        assert_eq!(n.len(), 1);
        assert_eq!((n[0].interface.as_str(), n[0].rx_bytes, n[0].tx_bytes), ("eth0", 11, 22));
    }

    #[test]
    fn fr_mon_011_013_014_015_gpu_and_hwmon() {
        let d = tree(&[
            ("sys/class/drm/card0/device/gpu_busy_percent", "37"),
            ("sys/class/drm/card0/device/mem_info_vram_used", "1048576"),
            ("sys/class/drm/card0-DP-1/status", "connected"),
            ("sys/class/hwmon/hwmon0/name", "coretemp"),
            ("sys/class/hwmon/hwmon0/temp1_input", "45500"),
            ("sys/class/hwmon/hwmon0/temp1_label", "Package id 0"),
            ("sys/class/hwmon/hwmon0/temp2_input", "not a number"),
            ("sys/class/hwmon/hwmon1/name", "nvme"),
            ("sys/class/hwmon/hwmon1/temp1_input", "30000"),
            ("sys/class/hwmon/hwmon2/name", "nvme"),
            ("sys/class/hwmon/hwmon2/temp1_input", "31000"),
            ("sys/class/hwmon/hwmon3/name", "thinkpad"),
            ("sys/class/hwmon/hwmon3/fan1_input", "2400"),
            ("sys/class/hwmon/hwmon4/name", "amdgpu"),
            ("sys/class/hwmon/hwmon4/power1_average", "12500000"),
        ]);
        let s = sensors(&d);
        assert_eq!(s.gpu().unwrap(), [GpuSample { percent: Some(37.0), memory_used_bytes: Some(1 << 20) }]);
        let t = s.thermal().unwrap();
        let get = |id: &str| t.iter().find(|r| r.id == id).map(|r| r.value);
        assert_eq!(get("coretemp/Package id 0"), Some(45.5));
        assert_eq!((get("nvme/temp1"), get("nvme/temp1 2")), (Some(30.0), Some(31.0)));
        assert_eq!(get("thinkpad/fan1"), Some(2400.0));
        assert_eq!(get("amdgpu/power1"), Some(12.5));
        for g in [SensorGroup::Gpu, SensorGroup::Temperature, SensorGroup::Fan, SensorGroup::Power] {
            assert!(s.capabilities(g).is_available());
        }
        let none = tree(&[]);
        assert!(!sensors(&none).capabilities(SensorGroup::Temperature).is_available());
        assert!(sensors(&none).gpu().is_err());
        assert_eq!(parse_nvidia("12, 345\n").first().and_then(|g| g.memory_used_bytes), Some(345 << 20));
    }

    /// 실제 커널의 형식을 읽는다.
    #[test]
    fn live_kernel_files_parse() {
        let s = LinuxSensors::new(Roots::from_env());
        assert!(!s.cpu().unwrap().per_core.is_empty());
        let m = s.memory().unwrap();
        assert!(m.used_bytes > 0 && m.used_bytes < m.total_bytes);
        s.volumes().unwrap();
        s.disk_io().unwrap();
        assert!(s.network().unwrap().iter().all(|n| n.interface != "lo"));
    }
}
