use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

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

/// 길이 접두를 붙인 프레임 하나. 암호가 들어 있을 수 있어 버릴 때 지운다 (FR-ARC-058).
pub fn encode<T: Serialize>(msg: &T) -> Result<Zeroizing<Vec<u8>>, FrameError> {
    let len = postcard::experimental::serialized_size(msg).map_err(|_| FrameError::Malformed)?;
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }
    // 처음부터 다 들어갈 만큼 잡는다. 도중에 늘리면 지우지 않은 사본이 남는다.
    let mut buf = Zeroizing::new(vec![0u8; len + 4]);
    postcard::to_slice(msg, &mut buf[4..]).map_err(|_| FrameError::Malformed)?;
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
