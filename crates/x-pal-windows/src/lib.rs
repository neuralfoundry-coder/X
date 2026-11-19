//! windows PAL. 현재는 모든 서비스가 정직하게 `Unsupported`를 돌려준다 (08 §2.1).
//! macOS 1.0 이후 로드맵(16 §3 M4/M5)에 따라 서비스별로 실제 구현으로 바꾼다.
#![forbid(unsafe_code)]

pub fn platform() -> x_pal::Platform {
    x_pal::unsupported::platform(x_pal::OsKind::Windows)
}
