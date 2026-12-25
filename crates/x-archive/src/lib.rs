//! 압축 엔진 (specs/04 §8). `x-worker` 프로세스 안에서만 돈다.
//!
//! 층:
//! - [`names`]: 파일명 인코딩 추정과 디코딩
//! - [`policy`]: 모든 형식이 지나는 하나의 경로 정책 (탈출, 링크, 이름 규칙, 한도)
//! - `formats`: 형식 백엔드. 이름은 원본 바이트 그대로 돌려준다
//! - `extract`, `create`, `preview`: 스테이징 폴더 핸들 아래에서만 쓴다
//! - [`media`]: 캡처 모듈이 맡기는 이미지 해독과 GIF 만들기
//! - [`worker`]: IPC 작업 루프
//!
//! 에이전트는 이 크레이트를 참조하지 않는다(`xtask check-deps`가 검사한다).
#![forbid(unsafe_code)]

pub mod create;
pub mod entry;
pub mod extract;
pub mod feed;
pub mod formats;
pub mod input;
pub mod media;
pub mod names;
mod names_data;
pub mod output;
pub mod policy;
pub mod preview;
mod sys;
pub mod worker;
