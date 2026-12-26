//! 핸들 한도가 낮은 프로세스에서 원본이 많은 압축 (FR-ARC-040). 한도는 프로세스 전체의 것이라 시험 하나만 둔다.
#![cfg(unix)]

#[path = "../../x-archive/tests/common/mod.rs"]
mod common;
mod rig;

use common::Tmp;
use rig::*;
use x_core::Origin;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_arc_040_thousands_of_sources_need_few_handles() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let src: Vec<_> = (0..5000).map(|i| t.write(&format!("in/{i:04}.txt"), b"x")).collect();
    let mut lim = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    lim.current = Some(256);
    rustix::process::setrlimit(rustix::process::Resource::Nofile, lim).unwrap();
    for format in ["zip", "7z", "tar"] {
        let call =
            inv("archive.create.quick", &src, Origin::Cli).with_arg("format", x_core::ArgValue::Str(format.into()));
        let v = r.handle(call).await.unwrap().result.unwrap();
        assert_eq!(v["entries"], 5000, "{format}");
        assert_eq!(v["rejected"].as_array().unwrap().len(), 0);
    }
}
