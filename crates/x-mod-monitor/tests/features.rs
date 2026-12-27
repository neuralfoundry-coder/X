//! 상세 패널, 기록, 알림, 프로세스 종료, 애니메이션, 영수증.
mod common;

use std::sync::Arc;

use common::{Harness, advance_ms, settle};
use serde_json::{Value, json};
use x_core::store::StateStore;
use x_core::{ArgValue, CmdResult, CommandError, Invocation, ModuleFactory, ModuleInstance, Origin};
use x_mod_monitor::MonitorModule;
use x_pal::{
    CoreKind, CpuSample, CpuTicks, GpuSample, MemorySample, NetCounters, ProcessOwner, ProcessSample, SensorKind,
    SensorReading, SystemEvent,
};
use x_pal_fake::Call;

const QUIET: &str =
    "[widgets.cpu]\nenabled = false\n[widgets.memory]\nenabled = false\n[widgets.network]\nenabled = false\n";

type Module = Arc<dyn ModuleInstance>;

async fn start(h: &Harness, cfg: &str) -> Module {
    let m = MonitorModule.start(h.ctx("monitor", &common::with_widgets(cfg))).await.expect("start");
    *h.core.instance.lock() = Some(m.clone());
    m
}

async fn run(m: &Module, id: &str, args: &[(&str, &str)], origin: Origin) -> CmdResult {
    let inv = args.iter().fold(Invocation::new(id, origin), |i, (k, v)| i.with_arg(k, ArgValue::Str(v.to_string())));
    m.handle(inv).await
}

async fn intent(m: &Module, id: &str, value: &str) -> CmdResult {
    let r = run(m, "monitor.view.intent", &[("id", id), ("value", value)], Origin::Panel).await;
    settle().await;
    r
}

fn proc_(pid: i32, name: &str, started_us: u64) -> ProcessSample {
    ProcessSample {
        pid,
        name: name.into(),
        started_us,
        cpu_time_ns: Some(0),
        resident_bytes: Some(1 << 20),
        ..Default::default()
    }
}

/// 매초 `busy`% 바쁜 CPU.
fn burn(h: &Harness, busy: u64) {
    h.fake.with(|w| {
        w.cpu.total.user += busy;
        w.cpu.total.idle += 100 - busy;
    });
}

fn section<'a>(vm: &'a Value, id: &str) -> Option<&'a Value> {
    vm["sections"].as_array()?.iter().flat_map(|s| s["rows"].as_array().unwrap()).find(|r| r["id"] == id)
}

// ───────────────────────── 상세 패널 ─────────────────────────

/// FR-MON-040, 002, 003: 현재 값, 그래프, 세부 분류, 상위 프로세스.
#[tokio::test(start_paused = true)]
async fn fr_mon_040_detail_sheet_has_value_chart_breakdown_and_top() {
    let h = Harness::new();
    h.fake.with(|w| {
        w.cpu = CpuSample {
            total: CpuTicks::default(),
            per_core: vec![CpuTicks::default(); 2],
            core_kinds: vec![CoreKind::Efficiency, CoreKind::Performance],
        };
        w.processes = (0..8).map(|i| proc_(100 + i, &format!("p{i}"), 1)).collect();
    });
    let m = start(&h, QUIET).await;
    run(&m, "monitor.detail.show", &[("metric", "cpu")], Origin::Palette).await.unwrap();
    for _ in 0..5 {
        h.fake.with(|w| {
            w.cpu.per_core[0] =
                CpuTicks { user: w.cpu.per_core[0].user + 90, idle: w.cpu.per_core[0].idle + 10, ..Default::default() };
            w.cpu.per_core[1] =
                CpuTicks { user: w.cpu.per_core[1].user + 30, idle: w.cpu.per_core[1].idle + 70, ..Default::default() };
            *w.processes[3].cpu_time_ns.as_mut().unwrap() += 500_000_000;
        });
        burn(&h, 60);
        advance_ms(1_000).await;
    }
    let vm = h.view("sheet").unwrap();
    assert_eq!(vm["value"], json!("60%"));
    assert!(vm["chart"]["series"][0]["segments"][0].as_array().unwrap().len() >= 3);
    assert_eq!(section(&vm, "efficiency").unwrap()["value"], json!("90.0%"));
    assert_eq!(section(&vm, "performance").unwrap()["value"], json!("30.0%"));
    assert_eq!(section(&vm, "core.1").unwrap()["value"], json!("30.0%"));
    let top = vm["sections"].as_array().unwrap().last().unwrap()["rows"].as_array().unwrap();
    assert_eq!((top.len(), &top[0]["id"]), (5, &json!("proc:103")));

    // 닫으면 구독이 없어진다.
    intent(&m, "close", "").await.unwrap();
    assert_eq!(h.view("sheet").unwrap()["visible"], json!(false));
    assert_eq!(h.env.scheduler.active(), 0);
}

/// FR-MON-034: 시트는 누른 위젯 아래에, 패널이 열려 있으면 패널 안에 뜬다.
#[tokio::test(start_paused = true)]
async fn fr_mon_034_sheet_anchor() {
    let h = Harness::new();
    let m = start(&h, "[widgets]\nlayout = \"separate\"\n").await;
    run(&m, "monitor.detail.show", &[("metric", "cpu")], Origin::Panel).await.unwrap();
    assert_eq!(h.view("sheet").unwrap()["anchor"], json!("monitor.cpu"));
    run(&m, "monitor.detail.show", &[("metric", "disk")], Origin::Panel).await.unwrap();
    assert_eq!(h.view("sheet").unwrap()["anchor"], json!(""));
    h.env.bus.set("ui.panel.visible", json!(true));
    settle().await;
    run(&m, "monitor.detail.show", &[("metric", "cpu")], Origin::Panel).await.unwrap();
    assert_eq!(h.view("sheet").unwrap()["anchor"], json!("panel"));
    // FR-MON-044: 패널이 닫히면 시트와 구독도 끝난다.
    h.env.bus.set("ui.panel.visible", json!(false));
    settle().await;
    assert_eq!(h.view("sheet").unwrap()["visible"], json!(false));
    assert_eq!(m.status()["interval_ms"], json!(2000));
    // 명령줄 호출은 창을 띄우지 않는다.
    let n = h.sink.views.lock().len();
    run(&m, "monitor.detail.show", &[("metric", "cpu")], Origin::Cli).await.unwrap();
    assert_eq!(h.sink.views.lock().len(), n);
}

/// FR-MON-034: 보조 클릭 메뉴는 모양·숨기기·설정이고, 구성이 바뀔 때만 다시 보낸다.
#[tokio::test(start_paused = true)]
async fn fr_mon_034_widget_menu() {
    let h = Harness::new();
    let m = start(&h, "[widgets]\nlayout = \"separate\"\n").await;
    let menus = |h: &Harness| -> Vec<Value> {
        h.sink.views.lock().iter().filter(|(k, _)| k == "actions").map(|(_, v)| v.clone()).collect()
    };
    let first = menus(&h);
    let cpu = first.iter().find(|v| v["target"] == "monitor.cpu").unwrap();
    assert_eq!(cpu["on_tile"], json!(false));
    let items = cpu["items"].as_array().unwrap();
    assert_eq!(items.iter().filter(|i| i["selected"] == json!(true)).count(), 1);
    let hide = items.iter().find(|i| i["command"] == "monitor.widget.toggle").unwrap();
    assert_eq!(items.last().unwrap()["command"], json!("settings.window.open"));
    advance_ms(6_000).await;
    assert_eq!(menus(&h).len(), first.len(), "값이 바뀌는 것만으로는 보내지 않는다");
    // 메뉴가 보내는 그대로 부르면 위젯이 사라진다.
    let args: Value = serde_json::from_str(hide["args_json"].as_str().unwrap()).unwrap();
    run(&m, "monitor.widget.toggle", &[("metric", args["metric"].as_str().unwrap())], Origin::Panel).await.unwrap();
    let items = h.env.bus.get(x_mod_monitor::BUS_STATUS).unwrap();
    assert!(!items.as_array().unwrap().iter().any(|i| i["id"] == "monitor.cpu"));

    let h = Harness::new();
    let _m = start(&h, "").await;
    let all = menus(&h);
    assert_eq!((all.len(), &all[0]["target"]), (1, &json!("monitor.combined")));
}

/// FR-MON-030, 031, 033: 결합 위젯은 항목 하나에 두 줄이고, 값의 자릿수가 바뀌어도 글자 수는 같다.
#[tokio::test(start_paused = true)]
async fn fr_mon_031_033_combined_widget_keeps_its_width() {
    let h = Harness::new();
    let _m = start(&h, "").await;
    let item = |h: &Harness| h.env.bus.get(x_mod_monitor::BUS_STATUS).unwrap()[0].clone();
    let mut widths = std::collections::BTreeSet::new();
    for busy in [5, 42, 100] {
        burn(&h, busy);
        advance_ms(2_000).await;
        let v = item(&h);
        assert_eq!(v["id"], json!("monitor.combined"));
        assert!(!v["text2"].as_str().unwrap().is_empty());
        widths.insert(v["text"].as_str().unwrap().chars().count());
    }
    assert_eq!(widths.len(), 1, "{widths:?}");
}

/// FR-MON-004, 005, 007–009: 메모리 분류·스왑·압박, 볼륨, 디스크와 네트워크 속도.
#[tokio::test(start_paused = true)]
async fn fr_mon_004_009_memory_volumes_and_rates() {
    let h = Harness::new();
    h.fake.with(|w| {
        w.memory = MemorySample {
            total_bytes: 1000,
            used_bytes: 600,
            categories: vec![("app".into(), 400), ("compressed".into(), 200)],
            swap_used_bytes: Some(4096),
            pressure: Some(x_pal::MemoryPressure::Warning),
        };
        w.volumes = vec![x_pal::VolumeSample {
            id: "root".into(),
            name: "Disk".into(),
            mount: "/".into(),
            total_bytes: 100,
            free_bytes: 25,
            removable: false,
        }];
        w.network = vec![NetCounters { interface: "en0".into(), ..Default::default() }];
    });
    let m = start(&h, QUIET).await;
    h.env.bus.set("ui.panel.visible", json!(true));
    settle().await;
    for _ in 0..2 {
        h.fake.with(|w| {
            w.disk_io.read_bytes += 3_000;
            w.disk_io.write_bytes += 1_000;
            w.network[0].rx_bytes += 2_000;
            w.network[0].tx_bytes += 500;
        });
        advance_ms(1_000).await;
    }
    let v = m.status()["metrics"].clone();
    assert_eq!(v["disk"]["read"].as_f64().unwrap().round(), 3_000.0, "{v}");
    assert_eq!(v["disk"]["volumes"][0]["free_percent"], json!(25.0));
    assert_eq!(v["network"]["down"].as_f64().unwrap().round(), 2_000.0);
    assert_eq!(v["network"]["up"].as_f64().unwrap().round(), 500.0);
    run(&m, "monitor.detail.show", &[("metric", "memory")], Origin::Panel).await.unwrap();
    let vm = h.view("sheet").unwrap();
    assert!(section(&vm, "pressure").is_some() && section(&vm, "swap").is_some(), "{vm}");
    assert!(section(&vm, "app").unwrap()["value"].as_str().unwrap().starts_with("400"), "{vm}");
}

/// FR-MON-012: 배터리 상세는 잔량·사이클·건강을 보이고, 배터리가 없으면 지표가 없다.
#[tokio::test(start_paused = true)]
async fn fr_mon_012_battery_detail() {
    let h = Harness::new();
    h.fake.with(|w| {
        w.battery.percent = Some(80.0);
        w.battery.present = true;
        w.battery.cycle_count = Some(120);
    });
    let m = start(&h, QUIET).await;
    run(&m, "monitor.detail.show", &[("metric", "battery")], Origin::Palette).await.unwrap();
    advance_ms(1_000).await;
    let vm = h.view("sheet").unwrap();
    assert!(vm["value"].as_str().unwrap().contains("80"), "{vm}");
    assert!(vm["sections"].to_string().contains("120"), "{vm}");
}

/// FR-MON-043: 1시간까지는 Free, 24시간·30일은 Pro.
#[tokio::test(start_paused = true)]
async fn fr_mon_043_long_ranges_are_pro() {
    let h = Harness::new();
    let m = start(&h, QUIET).await;
    run(&m, "monitor.history.show", &[("range", "1h")], Origin::Palette).await.unwrap();
    let locked = |vm: &Value| vm["tabs"].as_array().unwrap().iter().filter(|t| t["locked"] == true).count();
    assert_eq!(locked(&h.view("sheet").unwrap()), 2);
    assert_eq!(
        run(&m, "monitor.history.show", &[("range", "24h")], Origin::Palette).await.unwrap_err(),
        CommandError::ProRequired
    );
    assert_eq!(intent(&m, "range:30d", "").await.unwrap_err(), CommandError::ProRequired);
    h.pro();
    settle().await;
    intent(&m, "range:30d", "").await.unwrap();
    let vm = h.view("sheet").unwrap();
    assert_eq!(locked(&vm), 0);
    assert!(vm["tabs"].as_array().unwrap().iter().any(|t| t["id"] == "range:30d" && t["selected"] == true));
}

// ───────────────────────── 센서 ─────────────────────────

fn sensors(h: &Harness) {
    let r = |id: &str, kind, value| SensorReading { id: id.into(), kind, value };
    h.fake.with(|w| {
        w.sensors.gpu = Some(vec![GpuSample { percent: Some(42.0), memory_used_bytes: Some(1 << 30) }]);
        w.sensors.thermal = Some(vec![
            r("PMU tdie1", SensorKind::Temperature, 61.0),
            r("PMU tdie2", SensorKind::Temperature, 67.4),
            r("PMU tcal", SensorKind::Temperature, 51.0),
            r("NAND CH0 temp", SensorKind::Temperature, 900.0),
            r("fan.1", SensorKind::Fan, 1444.0),
            r("fan.2", SensorKind::Fan, 1512.0),
            r("system", SensorKind::Power, 17.3),
        ]);
    });
}

/// FR-MON-011, 013–015, 017, 063: 센서 지표와 신호.
#[tokio::test(start_paused = true)]
async fn fr_mon_013_sensors_and_signals() {
    let h = Harness::new();
    sensors(&h);
    // 규칙이 구독한 신호만으로 5초마다 읽는다 (FR-MON-021, 022).
    h.env.bus.set("context.signals.wanted", json!(["monitor.temp.cpu", "monitor.gpu.percent", "env.battery.percent"]));
    let m = start(&h, QUIET).await;
    let sig = |id: &str| h.env.bus.get(id);
    assert_eq!(m.status()["interval_ms"], json!(5000));
    assert_eq!(m.status()["groups"], json!(["gpu", "thermal"]));
    assert_eq!(sig("monitor.temp.cpu"), Some(json!(67)));
    assert_eq!(sig("monitor.gpu.percent"), Some(json!(42)));
    assert_eq!(sig("monitor.fan.rpm"), Some(json!(1500)));
    assert_eq!(sig("monitor.power.watts"), Some(json!(17)));
    assert_eq!(sig("monitor.cpu.percent"), None, "원하지 않은 신호는 읽지 않는다");

    run(&m, "monitor.detail.show", &[("metric", "temperature")], Origin::Palette).await.unwrap();
    let vm = h.view("sheet").unwrap();
    assert_eq!(section(&vm, "PMU tdie2").unwrap()["title"], json!("CPU(칩) 2"));
    assert_eq!(section(&vm, "PMU tcal").unwrap()["title"], json!("PMU tcal"), "모르는 센서는 원시 이름");
    assert!(section(&vm, "NAND CH0 temp").is_none(), "범위를 벗어난 값은 버린다");
    run(&m, "monitor.detail.show", &[("metric", "power")], Origin::Palette).await.unwrap();
    assert_eq!(section(&h.view("sheet").unwrap(), "system").unwrap()["title"], json!("시스템 전체"));
    run(&m, "monitor.detail.show", &[("metric", "fan")], Origin::Palette).await.unwrap();
    assert_eq!(section(&h.view("sheet").unwrap(), "fan.2").unwrap()["value"], json!("1510"));

    // 모듈이 내려가면 신호는 값이 없다.
    m.stop().await;
    assert_eq!(sig("monitor.temp.cpu"), Some(Value::Null));
}

/// FR-MON-010: 인터페이스별 주소와 누적 전송량.
#[tokio::test(start_paused = true)]
async fn fr_mon_010_interface_rows() {
    let h = Harness::new();
    h.fake.with(|w| {
        w.network = vec![NetCounters {
            interface: "en0".into(),
            rx_bytes: 5 << 20,
            tx_bytes: 1 << 20,
            addresses: vec!["192.0.2.7".into()],
        }]
    });
    let m = start(&h, QUIET).await;
    run(&m, "monitor.detail.show", &[("metric", "network")], Origin::Palette).await.unwrap();
    let vm = h.view("sheet").unwrap();
    let sub = section(&vm, "en0").unwrap()["subtitle"].as_str().unwrap().to_string();
    assert!(sub.contains("192.0.2.7") && sub.contains("5.0M"), "{sub}");
}

// ───────────────────────── 수요 ─────────────────────────

/// FR-MON-037: 접힌 위젯은 구독하지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_mon_037_collapsed_widgets_do_not_sample() {
    let h = Harness::new();
    let m = start(&h, "").await;
    assert_eq!(h.env.scheduler.active(), 1);
    h.env.bus.set("menubar.own.collapsed", json!(true));
    settle().await;
    assert_eq!(m.status()["interval_ms"], Value::Null);
    assert_eq!(h.env.scheduler.active(), 0);
    h.env.bus.set("menubar.own.collapsed", json!(false));
    settle().await;
    assert_eq!(m.status()["interval_ms"], json!(2000));
}

/// FR-MON-053, 024, 023: "항상 기록"은 10초, 화면이 꺼지면 30초, 저전력은 5초 이상.
#[tokio::test(start_paused = true)]
async fn fr_mon_053_always_record_intervals() {
    let h = Harness::new();
    let m = start(&h, &format!("{QUIET}[history]\nalways_record = [\"cpu\"]\n")).await;
    assert_eq!(m.status()["interval_ms"], Value::Null, "Free에서는 쓰지 않는다");
    h.pro();
    settle().await;
    assert_eq!(m.status()["interval_ms"], json!(10_000));
    h.fake.emit_system(SystemEvent::DisplaysAsleep(true));
    settle().await;
    assert_eq!(m.status()["interval_ms"], json!(30_000));

    let h = Harness::new();
    let m = start(&h, "").await;
    h.fake.emit_system(SystemEvent::LowPowerMode(true));
    settle().await;
    assert_eq!(m.status()["interval_ms"], json!(5_000));
}

// ───────────────────────── 기록 ─────────────────────────

/// FR-MON-050, 054–058: 60초 묶음 쓰기, 내보내기, 지우기. 프로세스 값은 남기지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_mon_056_history_is_written_exported_and_cleared() {
    let (h, db) = Harness::new().with_db();
    h.pro();
    h.fake.with(|w| w.processes = vec![proc_(100, "secret-process", 1)]);
    let m = start(&h, "").await;
    h.env.bus.set("ui.panel.visible", json!(true));
    let store = db.metrics().unwrap();
    for i in 0..70 {
        burn(&h, 25);
        advance_ms(1_000).await;
        if i == 40 {
            assert!(store.series().unwrap().is_empty(), "60초 전에는 디스크에 쓰지 않는다");
        }
    }
    let series = store.series().unwrap();
    assert!(series.contains(&"cpu.total".to_string()));
    assert!(series.iter().all(|s| !s.contains("process") && !s.contains("secret")), "{series:?}");

    let args = [("format", "csv"), ("range", "1h"), ("metrics", "cpu")];
    let r = run(&m, "monitor.history.export", &args, Origin::Cli).await.unwrap().result.unwrap();
    let csv = r["csv"].as_str().unwrap();
    assert!(csv.lines().filter(|l| l.contains(",cpu.total,25")).count() > 50, "{csv}");
    assert!(!csv.contains("memory."));
    let bad = [("format", "csv"), ("range", "1h"), ("path", "relative.csv")];
    assert!(run(&m, "monitor.history.export", &bad, Origin::Cli).await.is_err());

    run(&m, "monitor.history.clear", &[], Origin::Palette).await.unwrap();
    assert!(store.series().unwrap().is_empty());
}

/// FR-MON-057: 기록을 끄면 디스크에 쓰지 않는다. FR-MON-056: 내려갈 때 남은 표본을 쓴다.
#[tokio::test(start_paused = true)]
async fn fr_mon_057_history_off_and_flush_on_stop() {
    for on in [true, false] {
        let (h, db) = Harness::new().with_db();
        let m = start(&h, &format!("[history]\nenabled = {on}\n")).await;
        for _ in 0..5 {
            burn(&h, 10);
            advance_ms(2_000).await;
        }
        m.stop().await;
        assert_eq!(!db.metrics().unwrap().series().unwrap().is_empty(), on);
    }
}

// ───────────────────────── 알림 ─────────────────────────

const HOT: &str = "[[alerts]]\nname = \"busy\"\nmetric = \"cpu\"\nthreshold = 90\nfor = \"30s\"\n";

/// FR-MON-060–064: 지속해야 발동하고, 상위 프로세스를 싣고, 신호를 내고, 풀리면 내린다.
#[tokio::test(start_paused = true)]
async fn fr_mon_062_alert_posts_with_top_processes() {
    let (h, db) = Harness::new().with_db();
    h.pro();
    h.fake.with(|w| w.processes = (0..5).map(|i| proc_(100 + i, &format!("p{i}"), 1)).collect());
    let m = start(&h, &format!("{QUIET}{HOT}")).await;
    assert_eq!(m.status()["interval_ms"], json!(5000));
    for _ in 0..6 {
        burn(&h, 95);
        advance_ms(5_000).await;
    }
    assert!(h.fake.notifications().is_empty(), "아직 30초가 안 됐다");
    for _ in 0..2 {
        burn(&h, 95);
        advance_ms(5_000).await;
    }
    let n = h.fake.notifications();
    assert_eq!(n.len(), 1);
    assert!(n[0].body.contains("95%") && n[0].body.lines().nth(1).unwrap().split(", ").count() == 3, "{:?}", n[0]);
    assert_eq!((n[0].command.as_str(), n[0].args_json.as_str()), ("monitor.detail.show", r#"{"metric":"cpu"}"#));
    assert_eq!(h.env.bus.get("monitor.alert.active"), Some(json!(["busy"])));

    // 임계값과 해제 임계값 사이에서는 그대로, 아래로 내려가면 풀린다.
    burn(&h, 87);
    advance_ms(5_000).await;
    assert_eq!(h.env.bus.get("monitor.alert.active"), Some(json!(["busy"])));
    burn(&h, 20);
    advance_ms(5_000).await;
    assert_eq!(h.env.bus.get("monitor.alert.active"), Some(json!([])));
    // 발동과 해제는 활동 기록에 남는다 (FR-MON-065).
    use x_store::ActivityLog;
    let log: Vec<String> = db.recent(10).into_iter().map(|r| r.status).collect();
    assert_eq!(log, ["cleared", "fired"]);
}

/// FR-MON-064: 판정을 그만둔 알림은 신호와 OS 알림에서 바로 빠진다.
#[tokio::test(start_paused = true)]
async fn fr_mon_064_dropped_alerts_leave_the_signal() {
    for way in ["disable", "remove", "rename", "config", "pro", "pause", "sampling"] {
        let h = Harness::new();
        h.pro();
        let cfg = format!("{QUIET}{HOT}").replace("for = \"30s\"\n", "");
        let m = start(&h, &cfg).await;
        run(&m, "monitor.alert.edit", &[], Origin::Palette).await.unwrap();
        for _ in 0..3 {
            burn(&h, 95);
            advance_ms(5_000).await;
        }
        assert_eq!(h.env.bus.get("monitor.alert.active"), Some(json!(["busy"])), "{way}");
        match way {
            "disable" => drop(intent(&m, "alert:busy", "false").await.unwrap()),
            "remove" => drop(intent(&m, "alert-remove:busy", "").await.unwrap()),
            "rename" => drop(intent(&m, "alert-set:busy:name", "busier").await.unwrap()),
            "config" => m.on_config_changed(&toml::from_str(QUIET).unwrap()).await.unwrap(),
            "pro" => h.env.bus.set(x_core::module::SIGNAL_PRO, json!(false)),
            "pause" => drop(run(&m, "monitor.alert.pause", &[], Origin::Palette).await.unwrap()),
            _ => drop(run(&m, "monitor.sampling.pause", &[], Origin::Palette).await.unwrap()),
        }
        settle().await;
        assert_eq!(h.env.bus.get("monitor.alert.active"), Some(json!([])), "{way}");
    }
}

/// 알림을 보낼 수 없으면 HUD로 알린다. Free에서는 판정하지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_mon_060_blocked_notifications_fall_back_to_hud() {
    let cfg = format!("{QUIET}{HOT}").replace("for = \"30s\"\n", "");
    for pro in [true, false] {
        let h = Harness::new();
        h.fake.with(|w| w.fail_next.insert("notifications", x_pal::PalError::Os("no".into())));
        if pro {
            h.pro();
        }
        let _m = start(&h, &cfg).await;
        for _ in 0..3 {
            burn(&h, 95);
            advance_ms(5_000).await;
        }
        assert_eq!(h.sink.huds.lock().len(), usize::from(pro));
        assert_eq!(h.env.scheduler.active(), usize::from(pro));
    }
}

/// FR-MON-065: 정한 시간 동안 멈췄다가 스스로 다시 켜진다.
#[tokio::test(start_paused = true)]
async fn fr_mon_065_pause_for_a_while() {
    let h = Harness::new();
    h.pro();
    let m = start(&h, &format!("{QUIET}{HOT}")).await;
    let inv = Invocation::new("monitor.alert.pause", Origin::Palette).with_arg("duration", ArgValue::Int(600));
    assert_eq!(m.handle(inv).await.unwrap().result, Some(json!({ "paused": true })));
    assert_eq!(m.status()["interval_ms"], Value::Null, "멈춘 동안은 알림용 샘플링도 없다");
    advance_ms(601_000).await;
    assert_eq!(m.status()["interval_ms"], json!(5000));
}

/// FR-MON-066, 061: 화면에서 템플릿을 켜고 고치고 지운다. 다시 시작해도 남는다.
#[tokio::test(start_paused = true)]
async fn fr_mon_066_edit_alerts_in_the_sheet() {
    let h = Harness::new();
    let m = start(&h, QUIET).await;
    run(&m, "monitor.alert.edit", &[], Origin::Palette).await.unwrap();
    assert_eq!(h.view("sheet").unwrap()["sections"][0]["rows"].as_array().unwrap().len(), 4);
    assert_eq!(intent(&m, "alert:cpu-high", "true").await.unwrap_err(), CommandError::ProRequired);
    h.pro();
    settle().await;
    intent(&m, "alert:cpu-high", "true").await.unwrap();
    assert_eq!(m.status()["groups"], json!(["cpu"]));
    intent(&m, "alert-edit:cpu-high", "").await.unwrap();
    intent(&m, "alert-set:cpu-high:threshold", "75").await.unwrap();
    let vm = h.view("sheet").unwrap();
    assert!(section(&vm, "alert:cpu-high").unwrap()["subtitle"].as_str().unwrap().contains("75%"));
    assert!(intent(&m, "alert-set:cpu-high:threshold", "abc").await.is_err());
    intent(&m, "alert-remove:disk-low", "").await.unwrap();
    m.stop().await;

    let h2 = Harness::with(h.fake.clone(), h.store.clone());
    h2.pro();
    let m = start(&h2, QUIET).await;
    run(&m, "monitor.alert.edit", &[], Origin::Palette).await.unwrap();
    let vm = h2.view("sheet").unwrap();
    assert_eq!(section(&vm, "alert:cpu-high").unwrap()["control"]["on"], json!(true));
    assert!(section(&vm, "alert:disk-low").is_none());
}

// ───────────────────────── 프로세스 ─────────────────────────

/// FR-MON-070, 074: 이름 검색과 여럿일 때 목록에서 고르기.
#[tokio::test(start_paused = true)]
async fn fr_mon_070_search_and_choose() {
    let h = Harness::new();
    h.fake.with(|w| w.processes = vec![proc_(100, "node", 1), proc_(101, "node", 2), proc_(102, "editor", 3)]);
    let m = start(&h, QUIET).await;
    run(&m, "monitor.process.show", &[], Origin::Palette).await.unwrap();
    intent(&m, "search", "EDI").await.unwrap();
    let vm = h.view("sheet").unwrap();
    assert!(section(&vm, "proc:102").is_some() && section(&vm, "proc:100").is_none());

    run(&m, "monitor.process.quit", &[("process", "node")], Origin::Palette).await.unwrap();
    let vm = h.view("sheet").unwrap();
    assert_eq!(vm["search"]["value"], json!("node"));
    assert!(section(&vm, "proc:100").is_some() && section(&vm, "proc:101").is_some());
    let e = run(&m, "monitor.process.quit", &[("process", "node")], Origin::Cli).await.unwrap_err();
    assert!(matches!(e, CommandError::InvalidArg { .. }));
    assert!(!h.fake.calls().iter().any(|c| matches!(c, Call::Terminate(..))));
}

/// FR-MON-074: 팔레트가 프로세스를 묻는 동안에만 후보를 내고, 고른 값은 시작 시각까지 맞아야 끝낸다.
#[tokio::test(start_paused = true)]
async fn fr_mon_074_palette_candidates_only_while_asking() {
    const LIST: &str = x_mod_monitor::ARGS_PROCESS;
    let h = Harness::new();
    h.fake.with(|w| w.processes = vec![proc_(100, "node", 1), proc_(101, "node", 2), proc_(1, "launchd", 1)]);
    let m = start(&h, QUIET).await;
    advance_ms(10_000).await;
    assert!(h.env.bus.get(LIST).is_none(), "묻지 않으면 프로세스를 읽지 않는다");
    h.env.bus.set("ui.args.wanted", json!("power.duration"));
    advance_ms(3_000).await;
    assert!(h.env.bus.get(LIST).is_none(), "다른 모듈의 인자다");

    h.env.bus.set("ui.args.wanted", json!("monitor.process"));
    advance_ms(50).await;
    let values = |h: &Harness| -> Vec<String> {
        let v = h.env.bus.get(LIST).unwrap();
        v.as_array().unwrap().iter().map(|c| c["value"].as_str().unwrap().to_string()).collect()
    };
    let first = values(&h);
    assert!(first.contains(&"100@1".to_string()) && first.contains(&"101@2".to_string()), "{first:?}");
    assert!(!first.iter().any(|v| v.starts_with("1@")), "끝낼 수 없는 프로세스는 후보가 아니다");
    h.fake.with(|w| w.processes.push(proc_(200, "late", 9)));
    advance_ms(5_000).await;
    assert!(values(&h).contains(&"200@9".to_string()), "묻는 동안 새로 뜬 것도 보인다");

    // 고르는 사이 PID 101이 다른 프로세스가 됐다.
    h.fake.with(|w| w.processes[1].started_us = 77);
    let e = run(&m, "monitor.process.quit", &[("process", "101@2")], Origin::Palette).await;
    assert!(e.is_err());
    assert!(!h.fake.calls().iter().any(|c| matches!(c, Call::Terminate(..))));
    run(&m, "monitor.process.quit", &[("process", "100@1")], Origin::Palette).await.unwrap();
    assert!(h.fake.calls().iter().any(|c| matches!(c, Call::Terminate(100, false))));

    h.env.bus.set("ui.args.wanted", Value::Null);
    advance_ms(50).await;
    assert_eq!(h.env.bus.get(LIST), Some(json!([])));
    h.fake.with(|w| w.processes.push(proc_(300, "later", 9)));
    advance_ms(10_000).await;
    assert_eq!(h.env.bus.get(LIST), Some(json!([])), "닫으면 갱신을 멈춘다");
}

/// FR-MON-072: 확인을 거치고, 그 사이 PID가 재사용되면 그만둔다.
#[tokio::test(start_paused = true)]
async fn fr_mon_072_confirm_and_pid_reuse() {
    let h = Harness::new();
    h.fake.with(|w| {
        w.processes = vec![ProcessSample { app_id: Some("com.example.ed".into()), ..proc_(100, "editor", 7) }]
    });
    let m = start(&h, QUIET).await;
    run(&m, "monitor.process.show", &[], Origin::Palette).await.unwrap();
    intent(&m, "quit:100:7", "").await.unwrap();
    let row = section(&h.view("sheet").unwrap(), "confirm").unwrap().clone();
    assert!(row["title"].as_str().unwrap().contains("editor"));
    let sub = row["subtitle"].as_str().unwrap();
    assert!(sub.contains("com.example.ed") && sub.contains("저장하지 않은"), "{sub}");
    h.fake.with(|w| w.processes = vec![proc_(100, "innocent", 8)]);
    assert!(intent(&m, "confirm.ok", "").await.is_err());
    assert!(!h.fake.calls().iter().any(|c| matches!(c, Call::Terminate(..))));

    intent(&m, "force:100:8", "").await.unwrap();
    intent(&m, "confirm.cancel", "").await.unwrap();
    intent(&m, "confirm.ok", "").await.unwrap();
    assert!(
        !h.fake.calls().iter().any(|c| matches!(c, Call::Terminate(..))),
        "취소한 뒤의 확인은 아무 일도 하지 않는다"
    );
    intent(&m, "force:100:8", "").await.unwrap();
    intent(&m, "confirm.ok", "").await.unwrap();
    assert!(h.fake.calls().contains(&Call::Terminate(100, true)));
}

/// FR-MON-072: 확인을 묻기 전에 대상을 시작 시각으로 고정한다. 그 사이 PID가 재사용되면 종료하지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_mon_072_confirmed_target_is_pinned() {
    let h = Harness::new();
    h.fake.with(|w| w.processes = vec![proc_(100, "target", 5), proc_(101, "other", 6)]);
    let m = start(&h, QUIET).await;
    let ask = |pid: &str| {
        Invocation::new("monitor.process.force-quit", Origin::Palette).with_arg("process", ArgValue::Str(pid.into()))
    };
    let killed = |h: &Harness| h.fake.calls().iter().filter(|c| matches!(c, Call::Terminate(..))).count();
    let (mut reused, mut same, mut absent) = (ask("100"), ask("101"), ask("102"));
    for i in [&mut reused, &mut same, &mut absent] {
        m.pin(i).await;
    }
    assert_eq!(reused.str_arg("process"), Some("target"), "확인 문구에 이름이 보인다");
    // 확인 창이 떠 있는 동안 100번이 다른 프로세스로 넘어가고 102번이 생겼다. 이름이 같아도 다른 것이다.
    h.fake.with(|w| {
        w.processes[0] = proc_(100, "target", 9);
        w.processes.push(proc_(102, "newcomer", 9));
    });
    assert!(m.handle(reused).await.is_err());
    assert!(m.handle(absent).await.is_err());
    assert_eq!(killed(&h), 0);
    m.handle(same).await.unwrap();
    assert!(h.fake.calls().contains(&Call::Terminate(101, true)));
}

/// 확인을 띄우려고 연 프로세스 목록도 갱신된다.
#[tokio::test(start_paused = true)]
async fn confirm_sheet_keeps_the_list_live() {
    let h = Harness::new();
    h.fake.with(|w| w.processes = vec![proc_(100, "a", 5)]);
    let m = start(&h, QUIET).await;
    intent(&m, "quit:100:5", "").await.unwrap();
    assert_eq!(m.status()["groups"], json!(["processes"]));
}

/// FR-MON-018: 읽지 못한 프로세스 값은 0이 아니라 값 없음으로 보인다.
#[tokio::test(start_paused = true)]
async fn fr_mon_018_unreadable_process_is_not_zero() {
    let h = Harness::new();
    let hidden = ProcessSample {
        cpu_time_ns: None,
        resident_bytes: None,
        owner: ProcessOwner::Other,
        ..proc_(100, "root-daemon", 1)
    };
    h.fake.with(|w| w.processes = vec![hidden, proc_(101, "mine", 1)]);
    let m = start(&h, QUIET).await;
    run(&m, "monitor.process.show", &[], Origin::Palette).await.unwrap();
    advance_ms(3_000).await;
    let vm = h.view("sheet").unwrap();
    let texts = |id: &str| {
        let r = section(&vm, id).unwrap();
        format!("{} {}", r["value"].as_str().unwrap(), r["subtitle"].as_str().unwrap())
    };
    assert!(texts("proc:101").contains("0.0%"));
    assert!(!texts("proc:100").contains('0'), "{}", texts("proc:100"));
}

/// FR-MON-073: 필수 프로세스와 다른 사용자의 프로세스에는 종료를 주지 않고, 권한 오류는 이유를 보인다.
#[tokio::test(start_paused = true)]
async fn fr_mon_073_protected_processes() {
    let h = Harness::new();
    h.fake.with(|w| {
        w.processes = vec![
            ProcessSample { essential: true, ..proc_(100, "windowserver", 1) },
            ProcessSample { owner: ProcessOwner::Other, ..proc_(101, "theirs", 1) },
            proc_(102, "mine", 1),
        ]
    });
    let m = start(&h, QUIET).await;
    for name in ["windowserver", "theirs"] {
        let e = run(&m, "monitor.process.force-quit", &[("process", name)], Origin::Palette).await.unwrap_err();
        assert!(matches!(e, CommandError::Denied { .. }), "{name}");
    }
    run(&m, "monitor.process.show", &[], Origin::Palette).await.unwrap();
    let vm = h.view("sheet").unwrap();
    assert_eq!(section(&vm, "proc:100").unwrap()["actions"], json!([]));
    assert_eq!(section(&vm, "proc:102").unwrap()["actions"].as_array().unwrap().len(), 2);
    let reason = x_i18n::LocalizedText::new("pal.processes.not_permitted");
    h.fake.with(|w| w.fail_next.insert("terminate", x_pal::PalError::Rejected { reason: reason.clone() }));
    let e = run(&m, "monitor.process.quit", &[("process", "mine")], Origin::Palette).await.unwrap_err();
    assert_eq!(e.message(), reason);
}

/// 종료 요청을 무시하면 5초 뒤 강제 종료를 제안한다.
#[tokio::test(start_paused = true)]
async fn fr_mon_071_offers_force_quit_when_ignored() {
    let h = Harness::new();
    h.fake.with(|w| w.processes = vec![proc_(100, "stuck", 7)]);
    let m = start(&h, QUIET).await;
    run(&m, "monitor.process.quit", &[("process", "stuck")], Origin::Palette).await.unwrap();
    assert!(h.sink.huds.lock().is_empty());
    h.fake.with(|w| w.processes = vec![proc_(100, "stuck", 7)]);
    advance_ms(5_100).await;
    let hud = h.sink.huds.lock().last().cloned().unwrap();
    assert!(hud.text.contains("stuck"));
    assert!(hud.action.unwrap().args_json.contains("force:100:7"));
}

// ───────────────────────── 애니메이션 아이콘 ─────────────────────────

/// FR-MON-080, 081, 084, 085.
#[tokio::test(start_paused = true)]
async fn fr_mon_080_runner_follows_load() {
    let h = Harness::new();
    let m = start(&h, QUIET).await;
    assert!(h.view("runner").is_none(), "기본은 꺼짐");
    run(&m, "monitor.runner.toggle", &[], Origin::Palette).await.unwrap();
    assert_eq!(m.status()["interval_ms"], json!(2000));
    for _ in 0..4 {
        burn(&h, 95);
        advance_ms(2_000).await;
    }
    let vm = h.view("runner").unwrap();
    assert_eq!((&vm["active"], &vm["fps"], &vm["character"]), (&json!(true), &json!(20.0), &json!("tumble")));
    h.fake.emit_system(SystemEvent::PowerSourceChanged { on_ac: false });
    settle().await;
    assert_eq!(h.view("runner").unwrap()["fps"], json!(10.0));
    // 아이콘을 감췄거나 다른 표시가 그 자리에 있으면 멈추고 읽지도 않는다 (FR-MNB-004).
    h.env.bus.set("ui.icon.idle", json!(false));
    settle().await;
    assert_eq!((&h.view("runner").unwrap()["fps"], h.env.scheduler.active()), (&json!(0.0), 0));
    h.env.bus.set("ui.icon.idle", json!(true));
    settle().await;
    assert_eq!(h.view("runner").unwrap()["fps"], json!(10.0));
    h.fake.emit_system(SystemEvent::ScreenLocked(true));
    settle().await;
    assert_eq!(h.view("runner").unwrap()["fps"], json!(0.0));
    assert_eq!(h.env.scheduler.active(), 0);
    h.fake.emit_system(SystemEvent::ScreenLocked(false));
    h.fake.with(|w| w.reduce_motion = true);
    burn(&h, 95);
    advance_ms(4_000).await;
    assert_eq!(h.view("runner").unwrap()["still"], json!(true));
    run(&m, "monitor.runner.toggle", &[], Origin::Palette).await.unwrap();
    assert_eq!(h.view("runner").unwrap()["active"], json!(false));
}

#[tokio::test(start_paused = true)]
async fn fr_mon_085_runner_source_memory() {
    let h = Harness::new();
    h.fake.with(|w| w.memory = MemorySample { total_bytes: 100, used_bytes: 60, ..Default::default() });
    let m = start(&h, &format!("{QUIET}[runner]\nenabled = true\nsource = \"memory\"\nmax_fps = 10\n")).await;
    assert_eq!(m.status()["groups"], json!(["memory"]));
    advance_ms(4_100).await;
    assert_eq!(h.view("runner").unwrap()["fps"], json!(10.0), "최대 속도를 넘지 않는다");
}

// ───────────────────────── 영수증 ─────────────────────────

/// FR-MON-090–093: 모듈 표에 모니터 자신이 있고, 5초마다 갱신하며, 끄기는 확인을 거친다.
#[tokio::test(start_paused = true)]
async fn fr_mon_090_receipt_lists_modules_and_processes() {
    let h = Harness::new();
    let me = std::process::id() as i32;
    h.fake.with(|w| w.processes = vec![ProcessSample { cpu_time_ns: Some(3_000_000_000), ..proc_(me, "x-agent", 1) }]);
    let m = start(&h, QUIET).await;
    h.accounting.account("settings").wakeup();
    run(&m, "monitor.receipt.show", &[], Origin::Palette).await.unwrap();
    assert_eq!(m.status()["interval_ms"], json!(5000));
    let vm = h.view("sheet").unwrap();
    assert!(vm["subtitle"].as_str().unwrap().contains("전력"));
    let row = section(&vm, "module:monitor").unwrap();
    assert_eq!(row["actions"][0]["id"], json!("disable:monitor"));
    assert_eq!(section(&vm, "module:settings").unwrap()["actions"], json!([]), "시스템 모듈은 끌 수 없다");
    let os = section(&vm, &format!("process:{me}")).unwrap();
    assert!(os["value"].as_str().unwrap().starts_with("3.00s"));
    intent(&m, "scope:hour", "").await.unwrap();
    let vm = h.view("sheet").unwrap();
    assert!(vm["tabs"].as_array().unwrap().iter().any(|t| t["id"] == "scope:hour" && t["selected"] == true));
    intent(&m, "disable:monitor", "").await.unwrap();
    assert!(section(&h.view("sheet").unwrap(), "confirm").is_some());
}
