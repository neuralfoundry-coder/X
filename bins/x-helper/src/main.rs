//! 특권 헬퍼 (11 §4). launchd만 띄운다. 인자와 설정 파일이 없고 네트워크를 쓰지 않는다.

#[cfg(target_os = "macos")]
fn main() {
    x_pal_helper::mac::serve()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("x-helper는 아직 macOS에서만 쓴다");
    std::process::exit(1);
}
