//! 프레임과 핸들 전달. 깨진 프레임은 필수 시험이다 (FR-ARC-070, 071).
#![cfg(unix)]

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;

use proptest::prelude::*;
use x_ipc::archive::{FromWorker, Secret, ToWorker};
use x_ipc::{FrameError, MAX_FRAME, channel, decode, encode};

#[test]
fn fr_arc_070_messages_round_trip() {
    let (a, b) = UnixStream::pair().unwrap();
    let (tx, _r) = channel(a).unwrap();
    let (_t, mut rx) = channel(b).unwrap();
    tx.send(&ToWorker::Reencode("cp949".into())).unwrap();
    tx.send(&ToWorker::Pause(true)).unwrap();
    assert!(matches!(rx.recv().unwrap(), ToWorker::Reencode(e) if e == "cp949"));
    assert!(matches!(rx.recv().unwrap(), ToWorker::Pause(true)));
    tx.shutdown();
    assert!(matches!(rx.recv::<ToWorker>(), Err(FrameError::Closed)));
}

#[test]
fn fr_arc_071_handles_are_passed_open() {
    let (a, b) = UnixStream::pair().unwrap();
    let (tx, _r) = channel(a).unwrap();
    let (_t, mut rx) = channel(b).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<_> = (0..200)
        .map(|i| {
            let p = dir.path().join(i.to_string());
            std::fs::write(&p, i.to_string()).unwrap();
            std::fs::File::open(p).unwrap()
        })
        .collect();
    let fds: Vec<_> = files.iter().map(|f| f.as_fd()).collect();
    tx.send_with(&ToWorker::Reencode("x".repeat(16)), &fds).unwrap();
    drop(files);
    let _: ToWorker = rx.recv().unwrap();
    for (i, fd) in rx.take_fds(200).unwrap().into_iter().enumerate() {
        let mut s = String::new();
        std::fs::File::from(fd).read_to_string(&mut s).unwrap();
        assert_eq!(s, i.to_string());
    }
    assert!(matches!(rx.take_fds(1), Err(FrameError::MissingHandles)));
}

#[test]
fn fr_arc_070_malformed_frames_are_errors() {
    let recv = |bytes: &[u8]| {
        let (mut a, b) = UnixStream::pair().unwrap();
        let (_t, mut rx) = channel(b).unwrap();
        a.write_all(bytes).unwrap();
        drop(a);
        rx.recv::<FromWorker>().map(|_| ())
    };
    // 너무 긴 길이: 본문을 기다리거나 메모리를 잡지 않는다.
    assert!(matches!(recv(&u32::MAX.to_le_bytes()), Err(FrameError::TooLarge(_))));
    // 길이만 있고 본문이 잘렸다.
    assert!(matches!(recv(&[10, 0, 0, 0, 1, 2]), Err(FrameError::Malformed)));
    // 머리가 잘렸다.
    assert!(matches!(recv(&[1, 0]), Err(FrameError::Malformed)));
    // 없는 변형 번호.
    assert!(matches!(recv(&[1, 0, 0, 0, 200]), Err(FrameError::Malformed)));
    // 남는 바이트.
    let mut f = encode(&FromWorker::Ready { sandbox: None }).unwrap();
    f.push(0);
    f[0] += 1;
    assert!(matches!(recv(&f), Err(FrameError::Malformed)));
    assert!(matches!(encode(&vec![1u8; MAX_FRAME + 1]), Err(FrameError::TooLarge(_))));
}

proptest! {
    #[test]
    fn fr_arc_070_random_bytes_never_panic(body in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _ = decode::<FromWorker>(&body);
        let _ = decode::<ToWorker>(&body);
    }
}

#[test]
fn fr_arc_058_secret_is_not_printed() {
    let s = Secret::new("비밀번호123");
    let shown = format!("{:?}", ToWorker::Answer(x_ipc::archive::Answer::Password(s)));
    assert!(!shown.contains("비밀번호123"));
}
