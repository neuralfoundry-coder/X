//! 이 프로세스를 가두는 방법. 시험(`tests/sandbox.rs`)도 이 파일을 그대로 쓴다.

use x_pal_sandbox::{Access, Isolation, enter};

/// 파일도 네트워크도 하나도 열어 두지 않는다. 값은 격리 수단의 이름.
pub fn isolate() -> Result<Option<String>, String> {
    Ok(match enter(&Access::default())? {
        Isolation::Isolated(how) => Some(how.to_string()),
        Isolation::Unavailable => None,
    })
}
