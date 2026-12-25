//! 앱 목록과 실행 (FR-LAU-030–041).

use std::collections::HashSet;
use std::path::PathBuf;

use notify::{RecursiveMode, Watcher};
use parking_lot::Mutex;
use windows::ApplicationModel::{PackageCatalog, PackageInstallingEventArgs, PackageUninstallingEventArgs};
use windows::Foundation::TypedEventHandler;
use windows::Win32::Storage::EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_Link_TargetParsingPath};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::IsIconic;
use windows::core::{Interface, PWSTR};
use x_pal::{AppEntry, Apps, Capability, Listener, PalError, PalResult, WindowId, Windows};

use super::{com, os_err, process, shell_open, windows as win};
use crate::text::is_app;
use crate::values::file_name;

/// OS가 잡은 문자열을 복사하고 푼다.
///
/// # Safety
/// `p`는 `CoTaskMemAlloc`으로 잡은 널 종료 문자열이어야 한다.
unsafe fn take(p: PWSTR) -> Option<String> {
    // SAFETY: 호출자가 보장한다.
    unsafe {
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

struct Found {
    aumid: String,
    name: String,
    target: Option<String>,
}

/// `shell:AppsFolder`: 시작 메뉴의 데스크톱 앱과 스토어 앱이 함께 있다.
fn enumerate() -> windows::core::Result<Vec<Found>> {
    com();
    let mut out = Vec::new();
    // SAFETY: 이 스레드에서 COM을 초기화했다. 받은 문자열은 take가 푼다.
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut one = [None];
            let mut n = 0;
            if items.Next(&mut one, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            let Some(item) = one[0].take() else { break };
            let Ok(item) = item.cast::<IShellItem2>() else { continue };
            let Some(aumid) = item.GetString(&PKEY_AppUserModel_ID).ok().and_then(|s| take(s)) else { continue };
            let Some(name) = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok().and_then(|s| take(s)) else { continue };
            let target = item.GetString(&PKEY_Link_TargetParsingPath).ok().and_then(|s| take(s));
            if is_app(&name, target.as_deref()) {
                out.push(Found { aumid, name, target });
            }
        }
    }
    Ok(out)
}

#[derive(Default)]
pub struct WinApps {
    watcher: Mutex<Vec<notify::RecommendedWatcher>>,
}

/// 시작 메뉴 폴더: 사용자와 모든 사용자.
fn start_menu() -> Vec<PathBuf> {
    [&FOLDERID_Programs, &FOLDERID_CommonPrograms]
        .into_iter()
        // SAFETY: 정적 GUID. 받은 문자열은 take가 푼다.
        .filter_map(|f| unsafe { take(SHGetKnownFolderPath(f, KF_FLAG_DEFAULT, None).ok()?) })
        .map(PathBuf::from)
        .collect()
}

/// 이 실행 파일의 창 중 가장 앞의 것. 최소화된 창은 다른 창이 없을 때만 고른다.
fn window_of(exe: &str) -> Option<WindowId> {
    let mine: Vec<_> = win::app_windows()
        .into_iter()
        .filter(|(_, pid)| process::exe_name(*pid).is_some_and(|n| n.eq_ignore_ascii_case(exe)))
        .collect();
    // SAFETY: 읽기 전용 조회.
    let open = mine.iter().find(|(h, _)| !unsafe { IsIconic(*h) }.as_bool());
    open.or(mine.first()).map(|(h, _)| win::to_id(*h, win::pid_of(*h)))
}

impl Apps for WinApps {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn list(&self) -> PalResult<Vec<AppEntry>> {
        let running: HashSet<String> = process::windowed().into_iter().map(|(_, n)| n.to_ascii_lowercase()).collect();
        let found = enumerate().map_err(os_err("AppsFolder"))?;
        Ok(found
            .into_iter()
            .map(|f| {
                let exe = f.target.as_deref().map(|t| file_name(t).to_ascii_lowercase());
                AppEntry {
                    running: exe.is_some_and(|e| running.contains(&e)),
                    path: f.target.unwrap_or_else(|| format!("shell:AppsFolder\\{}", f.aumid)),
                    id: f.aumid,
                    name: f.name,
                    // OS는 지금 표시 언어의 이름만 준다.
                    localized_names: Vec::new(),
                }
            })
            .collect())
    }

    /// `id`는 AppUserModelID이거나, 창 정보에서 온 실행 파일 이름이다.
    fn launch(&self, id: &str) -> PalResult<()> {
        let by_exe = !id.contains(['\\', '/', '!']) && id.to_ascii_lowercase().ends_with(".exe");
        if by_exe && let Some(w) = window_of(id) {
            return win::WinWindows.focus(w);
        }
        let found = enumerate().map_err(os_err("AppsFolder"))?;
        let exe_of = |f: &Found| f.target.as_deref().map(file_name).map(str::to_string);
        let hit = found
            .iter()
            .find(|f| f.aumid == id)
            .or_else(|| found.iter().find(|f| by_exe && exe_of(f).is_some_and(|e| e.eq_ignore_ascii_case(id))))
            .ok_or(PalError::NotFound)?;
        if let Some(w) = exe_of(hit).and_then(|e| window_of(&e)) {
            return win::WinWindows.focus(w);
        }
        // 스토어 앱은 이미 떠 있으면 OS가 그 창을 앞으로 가져온다.
        shell_open(&format!("shell:AppsFolder\\{}", hit.aumid))
    }

    fn watch(&self, listener: Listener<()>) {
        let f = std::sync::Arc::new(listener);
        let g = f.clone();
        let w = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
            if e.is_ok_and(|e| !e.kind.is_access()) {
                g(());
            }
        });
        match w {
            Ok(mut w) => {
                for d in start_menu() {
                    if let Err(e) = w.watch(&d, RecursiveMode::Recursive) {
                        tracing::warn!(kind = ?e.kind, "시작 메뉴를 감시하지 못함");
                    }
                }
                self.watcher.lock().push(w);
            }
            Err(e) => tracing::warn!(kind = ?e.kind, "시작 메뉴를 감시하지 못함"),
        }
        if let Err(e) = watch_packages(f) {
            tracing::warn!(code = e.code().0, "스토어 앱의 설치를 감시하지 못함");
        }
    }
}

fn watch_packages(f: std::sync::Arc<Listener<()>>) -> windows::core::Result<()> {
    com();
    let c = PackageCatalog::OpenForCurrentUser()?;
    let g = f.clone();
    c.PackageInstalling(&TypedEventHandler::<PackageCatalog, PackageInstallingEventArgs>::new(move |_, a| {
        if a.ok()?.IsComplete()? {
            g(());
        }
        Ok(())
    }))?;
    c.PackageUninstalling(&TypedEventHandler::<PackageCatalog, PackageUninstallingEventArgs>::new(move |_, a| {
        if a.ok()?.IsComplete()? {
            f(());
        }
        Ok(())
    }))?;
    // 구독은 프로세스 수명 동안 산다.
    std::mem::forget(c);
    Ok(())
}
