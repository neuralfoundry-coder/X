//! 시트와 설정 창의 줄을 짧게 만드는 도우미.

use x_viewmodel::*;

pub fn row(key: impl Into<String>, label: impl Into<String>, desc: impl Into<String>, c: ControlVm) -> SettingRowVm {
    SettingRowVm { key: key.into(), label: label.into(), description: desc.into(), control: c, ..Default::default() }
}

pub fn info(label: impl Into<String>, value: impl Into<String>) -> SettingRowVm {
    row("", label, "", ControlVm::Info { value: value.into() })
}

pub fn toggle(key: impl Into<String>, label: impl Into<String>, desc: impl Into<String>, on: bool) -> SettingRowVm {
    row(key, label, desc, ControlVm::Toggle { on })
}

/// 누르면 `key`를 `true`로 보내는 버튼.
pub fn press(key: impl Into<String>, label: impl Into<String>, desc: impl Into<String>, b: String) -> SettingRowVm {
    let c = ControlVm::Button { label: b, command: None, args_json: String::new(), destructive: false };
    row(key, label, desc, c)
}

/// 누르면 커맨드를 부르는 버튼.
pub fn run(
    id: &str,
    args: serde_json::Value,
    label: impl Into<String>,
    desc: impl Into<String>,
    b: String,
) -> SettingRowVm {
    let c = ControlVm::Button { label: b, command: Some(id.into()), args_json: args.to_string(), destructive: false };
    row("", label, desc, c)
}

pub fn section(title: impl Into<String>, rows: Vec<SettingRowVm>) -> SettingSectionVm {
    SettingSectionVm { title: title.into(), rows }
}

/// TOML 리터럴 한 개를 읽는다.
pub fn literal(s: &str) -> Option<toml::Value> {
    toml::from_str::<toml::Table>(&format!("v = {s}")).ok().and_then(|mut t| t.remove("v"))
}

/// `12.3 MB`.
pub fn bytes(n: u64) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let (mut v, mut i) = (n as f64, 0);
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", U[i]) }
}
