//! 사용자 정의 방사형 메뉴 (FR-CMD-016). `[[command.radial]]`을 읽는다.

use x_core::{ArgValues, CommandId};
use x_i18n::LocalizedText;

use crate::registry::Registry;

/// 방향 이름. 순서가 각도다: 위에서 시작해 시계 방향으로 45°씩.
pub const DIRECTIONS: [&str; 8] = ["up", "up_right", "right", "down_right", "down", "down_left", "left", "up_left"];

#[derive(Clone, Debug, PartialEq)]
pub struct RadialItem {
    /// [`DIRECTIONS`]의 번호.
    pub direction: usize,
    pub command: CommandId,
    pub args: ArgValues,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RadialMenu {
    pub name: String,
    pub items: Vec<RadialItem>,
}

/// 설정 값 `command.radial`을 해석한다. 틀린 항목은 빼고 이유를 모은다.
pub fn parse_radial(v: Option<&toml::Value>, reg: &Registry) -> (Vec<RadialMenu>, Vec<LocalizedText>) {
    let (mut menus, mut issues): (Vec<RadialMenu>, _) = (Vec::new(), Vec::new());
    for m in v.and_then(|v| v.as_array()).into_iter().flatten() {
        let name = m.get("name").and_then(|n| n.as_str()).unwrap_or_default().to_string();
        if name.is_empty() || menus.iter().any(|x| x.name == name) {
            issues.push(LocalizedText::new("command.radial.bad_name").arg("name", name));
            continue;
        }
        let mut items = Vec::new();
        for (dir, target) in m.get("items").and_then(|i| i.as_table()).into_iter().flatten() {
            let bad = |k: &str| LocalizedText::new(k).arg("menu", &name).arg("item", dir);
            let Some(direction) = DIRECTIONS.iter().position(|d| d == dir) else {
                issues.push(bad("command.radial.bad_direction"));
                continue;
            };
            let id = target.as_str().or_else(|| target.get("command").and_then(|c| c.as_str())).unwrap_or_default();
            let command = CommandId::new(id);
            let Some(e) = reg.get(&command) else {
                issues.push(bad("command.radial.unknown_command"));
                continue;
            };
            let mut args = ArgValues::new();
            let mut ok = true;
            for (k, raw) in target.get("args").and_then(|a| a.as_table()).into_iter().flatten() {
                let parsed = e
                    .spec
                    .args
                    .iter()
                    .find(|a| &a.name == k)
                    .and_then(|a| x_core::args::from_json(&a.kind, &serde_json::to_value(raw).unwrap_or_default()));
                match parsed {
                    Some(v) => {
                        args.insert(k.clone(), v);
                    }
                    None => ok = false,
                }
            }
            if ok {
                items.push(RadialItem { direction, command, args });
            } else {
                issues.push(bad("command.radial.bad_args"));
            }
        }
        items.sort_by_key(|i| i.direction);
        menus.push(RadialMenu { name, items });
    }
    (menus, issues)
}

/// 중심에서 (dx, dy)만큼 움직였을 때 가리키는 방향. y는 아래가 양수다. 중앙 원 안이면 `None`.
pub fn direction_at(dx: f64, dy: f64, dead_zone: f64) -> Option<usize> {
    if !dx.is_finite() || !dy.is_finite() || dx.hypot(dy) < dead_zone {
        return None;
    }
    let clockwise_from_up = dx.atan2(-dy).to_degrees().rem_euclid(360.0);
    Some(((clockwise_from_up + 22.5) / 45.0) as usize % 8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use x_core::{ArgKind, ArgSpec, ArgValue, CommandSpec, ModuleManifest};

    #[test]
    fn fr_cmd_016_parses_menus() {
        let mut m = ModuleManifest::new("power", "i");
        m.commands = vec![
            CommandSpec::new("power.awake.toggle", "i"),
            CommandSpec::new("power.awake.start", "i").arg(ArgSpec::new("duration", ArgKind::Duration)),
        ];
        let reg = Registry::from_manifests(&[m]);
        let t: toml::Table = r#"
[[radial]]
name = "tools"
items = { down = "power.awake.toggle", up = { command = "power.awake.start", args = { duration = "2h" } }, sideways = "power.awake.toggle", left = "no.such.cmd", right = { command = "power.awake.start", args = { duration = "x" } } }
[[radial]]
name = "tools"
"#
        .parse()
        .unwrap();
        let (menus, issues) = parse_radial(t.get("radial"), &reg);
        assert_eq!(menus.len(), 1);
        let i = &menus[0].items;
        assert_eq!((i.len(), i[0].direction, i[1].direction), (2, 0, 4));
        assert_eq!(i[0].args["duration"], ArgValue::Int(7200));
        assert_eq!(issues.len(), 4, "{issues:?}");
    }

    #[test]
    fn fr_cmd_016_directions() {
        for (i, (dx, dy)) in
            [(0., -9.), (9., -9.), (9., 0.), (9., 9.), (0., 9.), (-9., 9.), (-9., 0.), (-9., -9.)].iter().enumerate()
        {
            assert_eq!(direction_at(*dx, *dy, 5.0), Some(i), "{}", DIRECTIONS[i]);
        }
        assert_eq!(direction_at(1.0, 1.0, 5.0), None);
        assert_eq!(direction_at(f64::NAN, 1.0, 0.0), None);
    }

    proptest! {
        #[test]
        fn direction_scales(dx in -500.0f64..500.0, dy in -500.0f64..500.0) {
            prop_assume!(dx.hypot(dy) > 1.0);
            let d = direction_at(dx, dy, 0.5);
            prop_assert!(d.is_some_and(|d| d < 8));
            // 반대쪽은 네 칸 떨어져 있다. 경계 위의 값은 어느 쪽이든 된다.
            let edge = (dx.atan2(-dy).to_degrees().rem_euclid(45.0) - 22.5).abs() < 1e-6;
            prop_assert!(edge || direction_at(-dx, -dy, 0.5) == d.map(|d| (d + 4) % 8));
        }
    }
}
