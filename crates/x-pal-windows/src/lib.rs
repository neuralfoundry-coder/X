//! Windows PAL 구현 (08 §2, §5.2).
//!
//! OS 호출은 `os/`에만 있고 `target_os = "windows"`에서만 컴파일된다. 좌표 보정, 키 표, 훅 판정, 값·형식 변환은
//! OS를 부르지 않는 모듈이라 어느 OS에서나 시험한다. `unsafe`는 블록마다 `// SAFETY:` 주석을 단다.
//!
//! 이 크레이트의 OS 호출은 실제 Windows에서 실행해 확인하지 않았다(타입 검사만). `docs/traceability-windows.toml` 참고.
#![allow(unsafe_code)]
// 다른 OS에서는 시험만 순수 모듈을 쓴다.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

mod clip;
mod compose;
mod coords;
mod hook_logic;
mod keymap;
mod keys;
#[cfg(target_os = "windows")]
mod os;
mod proclist;
mod recognize;
mod text;
mod values;

#[cfg(target_os = "windows")]
pub use os::{pipe, platform, ui_language};

/// Windows가 아닌 곳에서는 모든 서비스가 `Unsupported`다.
#[cfg(not(target_os = "windows"))]
pub fn platform() -> x_pal::Platform {
    x_pal::unsupported::platform(x_pal::OsKind::Windows)
}

#[cfg(test)]
mod tests {
    /// 이 크레이트가 돌려주는 이유 문구가 내장 사전 양쪽에 있다.
    #[test]
    fn locale_keys_exist() {
        let c = x_i18n::Catalog::builtin();
        let sources = [
            include_str!("os/mod.rs"),
            include_str!("os/clipboard.rs"),
            include_str!("os/capture/mod.rs"),
            include_str!("os/capture/grab.rs"),
            include_str!("os/capture/audio.rs"),
            include_str!("os/capture/camera.rs"),
            include_str!("os/capture/image.rs"),
            include_str!("os/capture/record.rs"),
            include_str!("os/capture/video.rs"),
            include_str!("os/context.rs"),
            include_str!("os/file_ops.rs"),
            include_str!("os/host.rs"),
            include_str!("os/input.rs"),
            include_str!("os/power.rs"),
            include_str!("os/selection.rs"),
            include_str!("os/sensors.rs"),
            include_str!("os/tray.rs"),
            include_str!("os/windows.rs"),
        ];
        let mut found = 0;
        for key in sources.iter().flat_map(|s| s.split('"')).filter(|k| k.starts_with("pal.")) {
            found += 1;
            for lang in [x_i18n::Lang::Ko, x_i18n::Lang::En] {
                assert!(c.has(lang, key), "{lang:?} {key}");
            }
        }
        assert!(found > 10);
    }
}
