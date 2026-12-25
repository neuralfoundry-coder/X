//! 작업 프로세스 (ADR-003). 신뢰할 수 없는 압축 파일과 이미지는 여기서만 해석한다.
//!
//! 에이전트가 표준 입력에 물린 소켓으로 작업 하나를 받아, 스스로 샌드박스에 들어간 뒤에 일을 시작한다.
//! 명령줄 인자와 환경 변수는 쓰지 않는다. 터미널에서 직접 실행하면 아무 일도 하지 않고 끝난다.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use x_archive::worker::{Reach, run};
use x_ipc::media::Picture;
use x_pal_sandbox::{Access, Isolation, enter};

/// 개발 빌드에만: 어느 소스 폴더에서 만들었는지. 산출물 폴더를 여러 작업 사본이 함께 쓰므로 시험이
/// 자기 소스로 만든 실행 파일을 돌리는지 확인하는 데 쓴다.
#[cfg(debug_assertions)]
#[used]
static BUILT_FROM: &str = concat!("x-worker built from ", env!("CARGO_MANIFEST_DIR"), ";");

// 읽는 쪽이 받는 쪽의 상한을 넘으면 큰 이미지가 통째로 거절된다.
const _: () =
    assert!(x_pal_image::MAX_SIDE <= x_ipc::media::MAX_SIDE && x_pal_image::MAX_PIXELS <= x_ipc::media::MAX_PIXELS);

fn isolate(r: Reach) -> Result<Option<String>, String> {
    if r.images {
        x_pal_image::warm_up();
    }
    Ok(match enter(&Access { write: r.write, read: r.read, images: r.images, walks: r.walks })? {
        Isolation::Isolated(how) => Some(how.to_string()),
        Isolation::Unavailable => None,
    })
}

fn image(bytes: &[u8]) -> Option<Picture> {
    if cfg!(target_os = "macos") {
        let d = x_pal_image::decode(bytes)?;
        return Some(Picture { w: d.w, h: d.h, hidpi: d.hidpi, rgba: d.rgba });
    }
    x_archive::media::decode_portable(bytes)
}

fn main() -> ExitCode {
    // 패닉 문구에 항목 이름이 섞일 수 있다. 표준 오류로도 내보내지 않는다.
    std::panic::set_hook(Box::new(|_| {}));
    let done = x_ipc::stdin_channel().map_err(Into::into).and_then(|(tx, rx)| run(tx, rx, &isolate, &image));
    if done.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
