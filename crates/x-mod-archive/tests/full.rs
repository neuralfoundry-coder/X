//! 디스크가 가득 찼을 때 (FR-ARC-062, 063, 075; specs/04 §13). 작은 디스크 이미지를 만들어 붙이므로 따로 돌린다:
//! `cargo test -p x-mod-archive --test full -- --ignored`. 이미지는 빌드 폴더의 임시 폴더에 두고 끝나면 떼고 지운다.
#![cfg(target_os = "macos")]

#[path = "../../x-archive/tests/common/mod.rs"]
mod common;
mod rig;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::{RawZip, Tmp, tree};
use rig::*;
use x_core::{ArgValue, Origin};
use x_mod_archive::memory::ArchiveMemory;

struct Disk {
    at: PathBuf,
    _dir: tempfile::TempDir,
}

fn hdiutil(args: &[&str]) {
    let o = Command::new("/usr/bin/hdiutil").args(args).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

impl Disk {
    fn new(size: &str) -> Self {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let (image, at) = (dir.path().join("small.dmg"), dir.path().join("mnt"));
        std::fs::create_dir(&at).unwrap();
        let s = |p: &Path| p.to_str().unwrap().to_string();
        hdiutil(&["create", "-quiet", "-size", size, "-fs", "HFS+", "-volname", "x-full-test", &s(&image)]);
        hdiutil(&["attach", "-quiet", "-nobrowse", "-noautoopen", "-mountpoint", &s(&at), &s(&image)]);
        Self { at, _dir: dir }
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = Command::new("/usr/bin/hdiutil").args(["detach", "-quiet", "-force"]).arg(&self.at).status();
    }
}

fn noise(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    let next = |_| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    };
    (0..n).map(next).collect()
}

/// 우리가 만든 이미지 안의 것만. macOS가 볼륨에 스스로 만드는 폴더는 뺀다.
fn visible(d: &Path) -> Vec<(String, char, Vec<u8>)> {
    tree(d).into_iter().filter(|e| !e.0.starts_with(".fseventsd") && !e.0.starts_with(".Trashes")).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "디스크 이미지를 만들어 붙인다"]
async fn fr_arc_062_063_075_a_full_disk_leaves_nothing_behind() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let disk = Disk::new("12m");
    let dest = ArgValue::Str(disk.at.to_str().unwrap().into());
    std::fs::write(disk.at.join("0.bin"), b"old").unwrap();
    let before = visible(&disk.at);

    // 가짜 볼륨은 자리가 넉넉하다고 답한다. 시작 전 검사를 지나 쓰는 도중에 가득 찬다.
    let mut z = RawZip::new();
    for i in 0..8 {
        z = z.file(format!("{i}.bin").as_bytes(), &noise(3 << 20, i + 1));
    }
    let z = t.write("big.zip", &z.build());
    for policy in ["rename", "overwrite"] {
        {
            let id = "archive.extract.to";
            let call = inv(id, &[&z], Origin::Cli)
                .with_arg("dest", dest.clone())
                .with_arg("conflict", ArgValue::Str(policy.into()));
            let e = r.handle(call).await.unwrap_err();
            assert_eq!(e.message().key, "archive.error.no_space", "{policy}");
            assert_eq!(visible(&disk.at), before, "{policy}");
        }
    }

    // 만들 때도 같다.
    let src: Vec<_> = (0..8).map(|i| t.write(&format!("s/{i}.bin"), &noise(3 << 20, i + 1))).collect();
    for format in ["zip", "7z", "tar", "tar.zst"] {
        let call = inv("archive.create.quick", &src, Origin::Cli)
            .with_arg("dest", dest.clone())
            .with_arg("format", ArgValue::Str(format.into()));
        let e = r.handle(call).await.unwrap_err();
        assert_eq!(e.message().key, "archive.error.no_space", "{format}");
        assert_eq!(visible(&disk.at), before, "{format}");
    }
    assert!(r.memory.journal().is_empty());
}
