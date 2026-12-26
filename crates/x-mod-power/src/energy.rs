//! OS의 배터리 메뉴가 하던 일 (specs/06 §4.7): 에너지 모드, 전력을 많이 쓰는 앱, 늘 보이는 배터리 아이콘.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use x_core::{CmdResult, CommandError, Done, Feedback, Invocation, Undo};
use x_i18n::LocalizedText;
use x_pal::{EnergyMode, HelperState};
use x_viewmodel::{Level, StatusItemVm, WidgetStyle};

use crate::view::{BATTERY_SHEET, INTENT};
use crate::{Inner, View};

/// CPU 코어 하나의 이만큼(%)을 넘게 쓰면 목록에 넣는다.
const HUNGRY_PERCENT: f64 = 20.0;
const HUNGRY_MAX: usize = 4;
/// 화면을 연 뒤 사용량을 재는 시간.
const MEASURE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(crate) struct Energy {
    pub modes: Vec<EnergyMode>,
    pub mode: Option<EnergyMode>,
    /// 많이 쓰는 앱. 아직 재지 못했으면 `None`.
    pub hungry: Option<Vec<Hungry>>,
    last: Option<(Instant, HashMap<i32, u64>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Hungry {
    pub name: String,
    pub path: String,
    pub percent: f64,
}

/// 앱마다 더한 CPU 사용률. 앱에 속하지 않는 프로세스는 사용자가 어쩔 수 없으므로 뺀다.
fn rank(now: &[(i32, String, u64)], before: &HashMap<i32, u64>, seconds: f64) -> Vec<(String, f64)> {
    let mut by: HashMap<&str, f64> = HashMap::new();
    for (pid, app, ns) in now {
        let used = before.get(pid).map_or(0, |b| ns.saturating_sub(*b));
        *by.entry(app).or_default() += used as f64 / 1e9 / seconds * 100.0;
    }
    let mut v: Vec<_> = by.into_iter().filter(|x| x.1 >= HUNGRY_PERCENT).map(|(a, p)| (a.to_string(), p)).collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(HUNGRY_MAX);
    v
}

impl Inner {
    /// 에너지 모드를 읽는다.
    pub(crate) async fn read_energy(&self) {
        let on_battery = !self.view.lock().on_ac();
        let (modes, mode) = self
            .ctx
            .blocking(move |p| (p.charge.energy_modes(), p.charge.energy_mode(on_battery).ok().flatten()))
            .await;
        let mut v = self.view.lock();
        (v.energy.modes, v.energy.mode) = (modes, mode);
    }

    /// 많이 쓰는 앱을 잰다. 앞에 잰 것이 없으면 잠깐 뒤에 한 번 더 부른다. 배터리 화면이 열려 있을 때만 돈다.
    pub(crate) async fn measure_apps(self: &Arc<Self>) {
        if self.sample_apps().await {
            let me = self.clone();
            self.ctx.tasks.spawn(async move {
                tokio::time::sleep(MEASURE).await;
                if me.view.lock().sheet_battery() {
                    me.sample_apps().await;
                    me.redraw();
                }
            });
        }
    }

    /// 처음 잰 것이면 `true`.
    async fn sample_apps(&self) -> bool {
        let (list, apps) = self.ctx.blocking(|p| (p.processes.list(), p.apps.list())).await;
        let now: Vec<_> =
            list.unwrap_or_default().into_iter().filter_map(|p| Some((p.pid, p.app_id?, p.cpu_time_ns?))).collect();
        let at = Instant::now();
        let marks = now.iter().map(|p| (p.0, p.2)).collect();
        let mut v = self.view.lock();
        let Some((then, before)) = v.energy.last.replace((at, marks)) else { return true };
        let seconds = at.duration_since(then).as_secs_f64();
        if seconds < 0.5 {
            return false;
        }
        let apps = apps.unwrap_or_default();
        let named = rank(&now, &before, seconds).into_iter().filter_map(|(id, percent)| {
            let a = apps.iter().find(|a| a.id == id)?;
            Some(Hungry { name: a.name.clone(), path: a.path.clone(), percent })
        });
        v.energy.hungry = Some(named.collect());
        false
    }

    pub(crate) async fn energy_cmd(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let want = inv.str_arg("mode").unwrap_or_default();
        let mode = EnergyMode::ALL.into_iter().find(|m| m.id() == want);
        let mode = mode.ok_or_else(|| CommandError::invalid("mode", "error.arg.type"))?;
        self.read_energy().await;
        let (modes, was) = {
            let v = self.view.lock();
            (v.energy.modes.clone(), v.energy.mode)
        };
        if !modes.contains(&mode) {
            return Err(CommandError::failed("power.energy.unavailable"));
        }
        // 헬퍼가 아직 없으면 등록하고 허용할 자리를 연다.
        let state = self.ctx.blocking(|p| p.charge.helper()).await;
        if matches!(state, HelperState::Missing | HelperState::NeedsApproval)
            && self.ctx.blocking(|p| p.charge.install_helper()).await? != HelperState::Ready
        {
            return Ok(
                Done::ok().feedback(Feedback::info("icon.lock", LocalizedText::new("power.energy.helper_approve")))
            );
        }
        self.write_energy(mode).await?;
        let text = LocalizedText::new("power.energy.set")
            .arg("mode", self.render(&LocalizedText::new(format!("power.energy.{}", mode.id()))));
        let done =
            Done::ok().result(json!({ "mode": mode.id() })).feedback(Feedback::success("icon.power.energy", text));
        let Some(was) = was.filter(|w| *w != mode) else { return Ok(done) };
        let me = self.clone();
        Ok(done.undo(Undo::new(
            LocalizedText::new("power.undo.energy"),
            move || async move { me.write_energy(was).await },
        )))
    }

    async fn write_energy(self: &Arc<Self>, mode: EnergyMode) -> Result<(), CommandError> {
        let on_battery = !self.view.lock().on_ac();
        self.ctx.blocking(move |p| p.charge.set_energy_mode(on_battery, mode)).await?;
        self.read_energy().await;
        self.redraw();
        Ok(())
    }

    /// 메뉴바에 늘 보이는 배터리 (FR-PWR-082). 누르면 배터리 화면이 그 아래에 열린다.
    pub(crate) fn battery_item(&self) -> Option<StatusItemVm> {
        if !self.cfg.read().menubar_item {
            return None;
        }
        let v = self.view.lock();
        let b = v.battery.as_ref().filter(|b| b.present)?;
        let p = b.percent?.clamp(0.0, 100.0);
        Some(StatusItemVm {
            id: BATTERY_SHEET.into(),
            style: WidgetStyle::Label,
            icon: icon(&v, p).into(),
            text: format!("{}%", p.round() as i64),
            text2: String::new(),
            fraction: Some(p / 100.0),
            series: Vec::new(),
            level: match p {
                _ if v.on_ac() => Level::Normal,
                p if p <= 10.0 => Level::Critical,
                p if p <= 20.0 => Level::Warning,
                _ => Level::Normal,
            },
            tooltip: self.render(&crate::view::summary(&v)),
            command: INTENT.into(),
            args_json: json!({ "id": "open", "sheet": BATTERY_SHEET, "value": "menubar" }).to_string(),
        })
    }
}

fn icon(v: &View, p: f32) -> &'static str {
    if v.battery.as_ref().is_some_and(|b| b.charging == Some(true)) {
        return "icon.power.battery.charging";
    }
    match p {
        p if p >= 88.0 => "icon.power.battery.100",
        p if p >= 63.0 => "icon.power.battery.75",
        p if p >= 38.0 => "icon.power.battery.50",
        p if p >= 13.0 => "icon.power.battery.25",
        _ => "icon.power.battery.0",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_pwr_081_apps_are_summed_and_ranked() {
        let p = |pid, app: &str, ns: u64| (pid, app.to_string(), ns * 1_000_000);
        let before = HashMap::from([(1, 0), (2, 0), (3, 5_000_000_000), (4, 0)]);
        let now = [p(1, "a", 300), p(2, "a", 300), p(3, "b", 4_000), p(4, "c", 2_000), p(5, "d", 9_000)];
        let r = rank(&now, &before, 2.0);
        // a = 0.6초/2초 = 30%, c = 100%. b는 뒤로 갔고(PID 재사용), d는 처음 봐서 얼마나 썼는지 모른다.
        assert_eq!(r.iter().map(|x| (x.0.as_str(), x.1.round() as i64)).collect::<Vec<_>>(), [("c", 100), ("a", 30)]);
    }
}
