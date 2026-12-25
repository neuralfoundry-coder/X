use serde::Serialize;
use serde::de::DeserializeOwned;

/// 프레임 본문의 최대 크기. 미리보기 픽셀 한 장(1600×1600×4)이 들어갈 만큼이다.
pub const MAX_FRAME: usize = 16 << 20;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("connection closed")]
    Closed,
    #[error("frame too large: {0} bytes")]
    TooLarge(usize),
    #[error("malformed frame")]
    Malformed,
    #[error("expected file handles are missing")]
    MissingHandles,
    #[error("protocol version mismatch: {0}")]
    Version(u32),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// 길이 접두를 붙인 프레임 하나.
pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, FrameError> {
    let buf = postcard::to_extend(msg, vec![0u8; 4]).map_err(|_| FrameError::Malformed)?;
    let len = buf.len() - 4;
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }
    let mut buf = buf;
    buf[..4].copy_from_slice(&(len as u32).to_le_bytes());
    Ok(buf)
}

/// 본문을 해석한다. 남는 바이트가 있어도 깨진 것으로 본다.
pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, FrameError> {
    match postcard::take_from_bytes(body) {
        Ok((v, [])) => Ok(v),
        _ => Err(FrameError::Malformed),
    }
}
