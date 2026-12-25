//! Linux 입력 변환 프로세스 (specs/07 §8.6). 인자와 설정 파일이 없다.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match x_inputd::linux::main() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("x-inputd: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("x-inputd는 Linux에서만 쓴다");
    std::process::exit(1);
}
