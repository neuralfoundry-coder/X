//! 확장 호스트 프로세스 (ADR-005). 서드파티 코드는 여기서만 실행한다.
//!
//! 에이전트가 표준 입력에 물린 소켓으로만 말한다. 파일도 네트워크도 열 수 없게 자신을 가둔 뒤에 확장을 받는다.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use x_pal_sandbox::{Access, Isolation, enter};

/// 개발 빌드에만: 어느 소스 폴더에서 만들었는지. 산출물 폴더를 여러 작업 사본이 함께 쓰므로 시험이 확인한다.
#[cfg(debug_assertions)]
#[used]
static BUILT_FROM: &str = concat!("x-exthost built from ", env!("CARGO_MANIFEST_DIR"), ";");

fn isolate() -> Result<Option<String>, String> {
    Ok(match enter(&Access::default())? {
        Isolation::Isolated(how) => Some(how.to_string()),
        Isolation::Unavailable => None,
    })
}

fn main() -> ExitCode {
    // 패닉 문구에 확장이 다루던 내용이 섞일 수 있다.
    std::panic::set_hook(Box::new(|_| {}));
    let done = x_ipc::stdin_channel().map_err(Into::into).and_then(|(tx, rx)| x_exthost::serve(tx, rx, &isolate));
    if done.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
