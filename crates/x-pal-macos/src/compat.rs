//! 호환 표가 통제하는 읽기 백엔드의 문. 코어가 정해 주기 전에는 내장 표를 따른다 (08 §6).

use std::collections::HashMap;
use std::sync::OnceLock;

use parking_lot::RwLock;
use x_pal::compat::{CompatTable, GatedBackend};

pub const THERMAL: &str = "macos-thermal";
pub const BATTLIMIT: &str = "macos-battlimit";
pub const POWERUI: &str = "macos-powerui";

fn decided() -> &'static RwLock<HashMap<String, bool>> {
    static D: OnceLock<RwLock<HashMap<String, bool>>> = OnceLock::new();
    D.get_or_init(Default::default)
}

pub fn allow(id: &str, on: bool) {
    decided().write().insert(id.to_string(), on);
}

pub fn allowed(id: &'static str) -> bool {
    if let Some(v) = decided().read().get(id) {
        return *v;
    }
    static T: OnceLock<CompatTable> = OnceLock::new();
    let (os, build) = crate::menubar::os_version();
    T.get_or_init(CompatTable::builtin).verified(id, os, &build)
}

pub fn backends() -> Vec<GatedBackend> {
    let (os_version, os_build) = crate::menubar::os_version();
    [(THERMAL, "monitor"), (BATTLIMIT, "power"), (POWERUI, "power")]
        .map(|(id, module)| GatedBackend { id, module, os_version, os_build: os_build.clone() })
        .into()
}
