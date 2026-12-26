//! X 에이전트 (Linux): GTK 셸과 코어가 한 프로세스에서 돈다.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    x_shell_linux::run()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("이 셸은 Linux용이다. macOS 앱은 apps/macos에 있다");
    std::process::exit(1);
}
