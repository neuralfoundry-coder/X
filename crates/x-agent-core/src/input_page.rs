//! 설정 창 입력 페이지의 장치 목록과 적용 중인 스킴 (FR-INP-009, 012, 065).
//!
//! 값은 입력 모듈의 `status()`에서만 읽고, 바꾸는 일은 커맨드로 한다.

use std::sync::Arc;

use serde_json::Value;
use x_core::{ArgValue, Invocation, Origin};
use x_i18n::LocalizedText;
use x_viewmodel::{ControlVm, SettingRowVm, SettingSectionVm};

use crate::Agent;

const DEVICE: &str = "input-device:";
const SCHEME: &str = "input-scheme:";

fn row(key: String, label: String, description: String, control: ControlVm) -> SettingRowVm {
    SettingRowVm {
        key,
        label,
        description,
        control,
        modified: false,
        source: String::new(),
        show_key: false,
        disabled_reason: None,
        pro: false,
    }
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

pub fn sections(a: &Arc<Agent>) -> Vec<SettingSectionVm> {
    let mut out = Vec::new();
    let t = |k: &str| a.localizer.text(&format!("input.page.{k}"));
    if let Some(status) = a.manager.loaded("input").map(|m| m.status()) {
        let devices: Vec<SettingRowVm> = status["devices"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|d| {
                let connected = d["connected"] == Value::Bool(true);
                let mut desc =
                    format!("{} · {}", t(if connected { "connected" } else { "disconnected" }), text(d, "key"));
                if d["ambiguous"] == Value::Bool(true) {
                    desc = format!("{desc} — {}", t("ambiguous"));
                }
                let key = format!("{DEVICE}{}", text(d, "key"));
                row(key, text(d, "name").into(), desc, ControlVm::Text { value: text(d, "alias").into() })
            })
            .collect();
        out.push(SettingSectionVm { title: t("devices"), rows: devices });

        let applied = &status["applied"];
        let mut rows: Vec<SettingRowVm> = Vec::new();
        for kind in ["mouse", "trackpad"] {
            let r = &applied["scroll"][kind];
            let names = |v: &Value| {
                v.as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" ← ")
            };
            // 기본 스킴에서 온 값은 적지 않는다.
            let origins: Vec<String> = r["origins"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k, v.as_str().filter(|s| *s != "default")?)))
                .map(|(k, s)| {
                    a.localizer.render(&LocalizedText::new("input.page.origin").arg("key", k).arg("scheme", s))
                })
                .collect();
            let label = a.localizer.text(&format!("input.class.{kind}"));
            let control = ControlVm::Info { value: names(&r["matched"]) };
            rows.push(row(format!("input-applied:{kind}"), label, origins.join(" · "), control));
        }
        for s in applied["schemes"].as_array().into_iter().flatten() {
            let from = text(s, "origin").strip_prefix("import:").map(|app| format!("{} · {app}", t("imported")));
            let on = s["enabled"] == Value::Bool(true);
            let name = text(s, "name");
            rows.push(row(format!("{SCHEME}{name}"), name.into(), from.unwrap_or_default(), ControlVm::Toggle { on }));
        }
        out.push(SettingSectionVm { title: t("applied"), rows });
    }
    // 비상 해제 조합은 모듈이 꺼져 있어도 아래쪽에 항상 보인다 (FR-INP-065).
    let combo = a.config.get("input.safety.bypass").and_then(|v| v.as_str().map(String::from));
    let combo = combo.filter(|c| c == "esc-x5").unwrap_or_else(|| "both-shift-esc".into());
    let control = ControlVm::Info { value: t(&combo) };
    let emergency = row("input-emergency".into(), t("emergency"), String::new(), control);
    out.push(SettingSectionVm { title: String::new(), rows: vec![emergency] });
    out
}

/// 이 페이지가 만든 행의 값이 바뀌었으면 커맨드로 바꾼다. 다른 행이면 `false`.
pub async fn set_value(a: &Arc<Agent>, key: &str, toml_value: &str) -> bool {
    let value = toml::from_str::<toml::Table>(&format!("v = {toml_value}")).ok().and_then(|mut t| t.remove("v"));
    let inv = |id: &str| Invocation::new(id, Origin::Settings);
    let inv = if let Some(device) = key.strip_prefix(DEVICE) {
        let alias = value.as_ref().and_then(|v| v.as_str()).unwrap_or_default();
        inv("input.device.alias")
            .with_arg("device", ArgValue::Str(device.into()))
            .with_arg("alias", ArgValue::Str(alias.into()))
    } else if let Some(name) = key.strip_prefix(SCHEME) {
        let on = value.as_ref().and_then(|v| v.as_bool()).unwrap_or(false);
        inv("input.scheme.toggle").with_arg("name", ArgValue::Str(name.into())).with_arg("on", ArgValue::Bool(on))
    } else {
        return false;
    };
    let _ = a.dispatcher.run(inv).await;
    true
}
