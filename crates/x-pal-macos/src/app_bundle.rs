//! 앱 번들 자신에 대한 일: 로그인 시 실행(`SMAppService`), 업데이트 교체와 되돌리기, 등록 해제.
//! 번들로 실행 중이 아니면(테스트, 개발 실행) 아무것도 바꾸지 않고 `Unsupported`를 준다.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{class, msg_send};
use objc2_foundation::{NSError, NSString};
use x_i18n::LocalizedText;
use x_pal::{HelperState, PalError, PalResult};

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

const LSREGISTER: &str =
    "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

fn bundle() -> PalResult<PathBuf> {
    let exe = std::env::current_exe().and_then(std::fs::canonicalize).ok();
    exe.and_then(|p| p.ancestors().find(|a| a.extension().is_some_and(|e| e == "app")).map(Path::to_path_buf))
        .ok_or_else(|| PalError::unsupported("pal.macos.not_bundled"))
}

fn login_item() -> PalResult<Retained<AnyObject>> {
    bundle()?;
    let cls: &AnyClass = class!(SMAppService);
    // SAFETY: 인자 없는 공개 클래스 메서드이고 retain되지 않은 객체를 돌려준다.
    let s: Option<Retained<AnyObject>> = unsafe { msg_send![cls, mainAppService] };
    s.ok_or_else(|| PalError::Os("SMAppService".into()))
}

pub fn autostart() -> PalResult<bool> {
    let s = login_item()?;
    // SAFETY: NSInteger를 돌려주는 공개 속성. 1 = SMAppServiceStatusEnabled.
    let st: isize = unsafe { msg_send![&*s, status] };
    Ok(st == 1)
}

pub fn set_autostart(on: bool) -> PalResult<()> {
    if autostart()? == on {
        return Ok(());
    }
    let s = login_item()?;
    // SAFETY: `NSError **`를 마지막 인자로 받는 공개 메서드. msg_send!의 `_`가 오류를 Result로 바꾼다.
    let r: Result<(), Retained<NSError>> = unsafe {
        if on { msg_send![&*s, registerAndReturnError: _] } else { msg_send![&*s, unregisterAndReturnError: _] }
    };
    r.map_err(|e| PalError::Os(format!("SMAppService {}", e.code())))
}

/// 특권 헬퍼 등록 (ADR-012 개정). 허용은 시스템 설정에서 사용자가 한다.
fn helper_service() -> PalResult<Retained<AnyObject>> {
    bundle()?;
    let cls: &AnyClass = class!(SMAppService);
    let plist = NSString::from_str(&format!("{}.plist", x_pal_helper::SERVICE));
    // SAFETY: 문자열 하나를 받는 공개 클래스 메서드다.
    let s: Option<Retained<AnyObject>> = unsafe { msg_send![cls, daemonServiceWithPlistName: &*plist] };
    s.ok_or_else(|| PalError::Os("SMAppService".into()))
}

pub fn helper_state() -> HelperState {
    let Ok(s) = helper_service() else { return HelperState::None };
    // SAFETY: NSInteger를 돌려주는 공개 속성.
    match unsafe { msg_send![&*s, status] } {
        1isize => HelperState::Ready,
        2 => HelperState::NeedsApproval,
        _ => HelperState::Missing,
    }
}

pub fn install_helper() -> PalResult<HelperState> {
    let s = helper_service()?;
    let mut st = helper_state();
    if st == HelperState::Missing {
        // SAFETY: `NSError **`를 받는 공개 메서드.
        let r: Result<(), Retained<NSError>> = unsafe { msg_send![&*s, registerAndReturnError: _] };
        st = helper_state();
        // 승인을 기다리는 동안에도 오류를 준다. 그것은 실패가 아니다.
        if let (Err(e), HelperState::Missing) = (r, st) {
            return Err(PalError::Os(format!("SMAppService {}", e.code())));
        }
    }
    if st == HelperState::NeedsApproval {
        // SAFETY: 인자 없는 공개 클래스 메서드. 시스템 설정의 로그인 항목을 연다.
        unsafe {
            let _: () = msg_send![class!(SMAppService), openSystemSettingsLoginItems];
        }
    }
    Ok(st)
}

/// 되돌린 뒤에 부른다. 헬퍼에게 남은 임대가 있으면 먼저 풀게 한다 (FR-PWR-053).
fn remove_helper() -> PalResult<()> {
    let s = helper_service()?;
    match helper_state() {
        HelperState::Ready => {
            let r = x_pal_helper::mac::call(x_pal_helper::Request::RestoreDefault, std::time::Duration::from_secs(30));
            if let Err(e) = r {
                return Err(PalError::Os(format!("x-helper {e:?}")));
            }
        }
        HelperState::NeedsApproval => {}
        _ => return Ok(()),
    }
    // SAFETY: `NSError **`를 받는 공개 메서드.
    let r: Result<(), Retained<NSError>> = unsafe { msg_send![&*s, unregisterAndReturnError: _] };
    r.map_err(|e| PalError::Os(format!("SMAppService {}", e.code())))
}

fn run(program: &str, args: &[&std::ffi::OsStr]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// 서명이 온전하고 같은 팀이 같은 식별자로 서명했는가. 임시 서명끼리는 서명자를 알 수 없으므로 거절한다.
fn same_signer(new: &Path, current: &Path) -> bool {
    let req = Command::new("/usr/bin/codesign").args(["-d", "-r-"]).arg(current).output();
    let Ok(req) = req else { return false };
    let text = String::from_utf8_lossy(&req.stdout).into_owned();
    let Some(r) = text.lines().find_map(|l| l.trim_start_matches("# ").strip_prefix("designated => ")) else {
        return false;
    };
    // 임시 서명의 요구 조건은 해시뿐이라 다른 앱이 통과할 수 없지만, 뜻을 분명히 하려고 인증서를 요구한다.
    if !r.contains("certificate leaf") {
        return false;
    }
    let r = format!("-R={r}");
    run("/usr/bin/codesign", &["--verify".as_ref(), "--deep".as_ref(), "--strict".as_ref(), r.as_ref(), new.as_ref()])
}

fn rejected(key: &str) -> PalError {
    PalError::Rejected { reason: LocalizedText::new(key) }
}

fn io(_: std::io::Error) -> PalError {
    rejected("pal.macos.update_replace")
}

/// `current`를 `new`로 바꾸고 전의 것을 `keep`에 둔다. 중간에 실패하면 원래대로 돌린다.
fn swap(current: &Path, new: &Path, keep: &Path) -> std::io::Result<()> {
    // 이름 바꾸기는 같은 볼륨에서만 한 번에 된다. 옆자리를 거쳐 앱이 없는 순간을 줄인다.
    let aside = current.with_extension("app.old");
    if aside.exists() {
        std::fs::remove_dir_all(&aside)?;
    }
    std::fs::rename(current, &aside)?;
    if let Err(e) = std::fs::rename(new, current) {
        std::fs::rename(&aside, current)?;
        return Err(e);
    }
    if keep.exists() {
        std::fs::remove_dir_all(keep)?;
    }
    if let Some(p) = keep.parent() {
        std::fs::create_dir_all(p)?;
    }
    if std::fs::rename(&aside, keep).is_err() {
        // 다른 볼륨이면 복사한다.
        if !run("/usr/bin/ditto", &[aside.as_ref(), keep.as_ref()]) {
            return Err(std::io::Error::other("ditto"));
        }
        std::fs::remove_dir_all(&aside)?;
    }
    Ok(())
}

pub fn install_update(package: &Path, keep: &Path) -> PalResult<()> {
    install(&bundle()?, package, keep)
}

fn install(current: &Path, package: &Path, keep: &Path) -> PalResult<()> {
    let name = current.file_name().ok_or(PalError::NotFound)?;
    let staging = current.with_extension("app.new");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(io)?;
    let result = (|| {
        if !run("/usr/bin/ditto", &["-x".as_ref(), "-k".as_ref(), package.as_ref(), staging.as_ref()]) {
            return Err(rejected("pal.macos.update_unpack"));
        }
        let new = staging.join(name);
        if !new.is_dir() || !same_signer(&new, current) {
            return Err(rejected("pal.macos.update_signature"));
        }
        swap(current, &new, keep).map_err(io)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

pub fn restore_previous(keep: &Path) -> PalResult<()> {
    let current = bundle()?;
    if !keep.is_dir() {
        return Err(PalError::NotFound);
    }
    if !same_signer(keep, &current) {
        return Err(rejected("pal.macos.update_signature"));
    }
    let copy = current.with_extension("app.prev");
    let _ = std::fs::remove_dir_all(&copy);
    if !run("/usr/bin/ditto", &[keep.as_ref(), copy.as_ref()]) {
        return Err(rejected("pal.macos.update_replace"));
    }
    swap(&current, &copy, &keep.with_extension("replaced")).map_err(io)
}

pub fn unregister() -> Vec<(LocalizedText, PalResult<()>)> {
    let url = bundle().and_then(|b| {
        if run(LSREGISTER, &["-u".as_ref(), b.as_ref()]) { Ok(()) } else { Err(PalError::Os("lsregister".into())) }
    });
    vec![
        ("settings.uninstall.part.autostart".into(), set_autostart(false)),
        ("settings.uninstall.part.helper".into(), remove_helper()),
        // URL 스킴과 Finder 확장은 앱 등록에 딸려 있다.
        ("settings.uninstall.part.url".into(), url),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_set_007_outside_a_bundle_nothing_changes() {
        assert!(matches!(autostart(), Err(PalError::Unsupported { .. })));
        assert!(matches!(set_autostart(true), Err(PalError::Unsupported { .. })));
        assert!(matches!(install_update(Path::new("/x.zip"), Path::new("/k")), Err(PalError::Unsupported { .. })));
        assert!(unregister().iter().all(|(_, r)| r.is_err()));
    }

    fn app(dir: &Path, body: &str) {
        std::fs::create_dir_all(dir.join("Contents")).unwrap();
        std::fs::write(dir.join("Contents/a"), body).unwrap();
    }
    fn read(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("Contents/a")).unwrap()
    }

    /// 서명자를 확인할 수 없는 패키지는 거절하고 지금 앱을 그대로 둔다.
    #[test]
    fn fr_set_091_unsigned_update_is_rejected() {
        let d = std::env::temp_dir().join(format!("x-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (cur, src, zip, keep) = (d.join("X.app"), d.join("src/X.app"), d.join("n.zip"), d.join("keep/X.app"));
        app(&cur, "old");
        app(&src, "new");
        assert!(run(
            "/usr/bin/ditto",
            &["-c".as_ref(), "-k".as_ref(), "--keepParent".as_ref(), src.as_ref(), zip.as_ref()]
        ));
        assert_eq!(install(&cur, &zip, &keep), Err(rejected("pal.macos.update_signature")));
        assert_eq!(install(&cur, &d.join("none.zip"), &keep), Err(rejected("pal.macos.update_unpack")));
        assert_eq!(read(&cur), "old");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 3, "임시 폴더를 남기지 않는다");
        swap(&cur, &src, &keep).unwrap();
        assert_eq!((read(&cur), read(&keep)), ("new".into(), "old".into()));
        assert!(swap(&cur, &d.join("missing.app"), &keep).is_err());
        assert_eq!(read(&cur), "new", "실패하면 원래 앱이 남는다");
        std::fs::remove_dir_all(d).unwrap();
    }
}
