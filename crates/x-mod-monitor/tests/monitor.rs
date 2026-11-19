mod common;

use std::sync::Arc;

use common::{Harness, advance_ms, settle};
use serde_json::{Value, json};
use x_core::bus::CoreEvent;
use x_core::{
    ArgValue, CommandError, Invocation, LoadPolicy, ModuleFactory, ModuleInstance, Origin,
};
use x_i18n::{Catalog, Lang};
use x_mod_monitor::{BUS_STATUS, BUS_TILES, MonitorModule};
use x_pal::{CpuTicks, NetCounters, ProcessSample, SystemEvent};
use x_pal_fake::Call;

const SEPARATE: &str = "[widgets]\nlayout = \"separate\"\n";

async fn start(h: &Harness, cfg: &str) -> Arc<dyn ModuleInstance> {
    MonitorModule
        .start(h.ctx("monitor", cfg))
        .await
        .expect("start")
}

fn ticks(user: u64, system: u64, idle: u64) -> CpuTicks {
    CpuTicks {
        user,
        system,
        idle,
        nice: 0,
    }
}

fn net(name: &str, rx: u64, tx: u64) -> NetCounters {
    NetCounters {
        interface: name.into(),
        rx_bytes: rx,
        tx_bytes: tx,
    }
}

fn sig(h: &Harness, id: &str) -> Option<Value> {
    h.env.bus.get(id)
}

fn wakeups(h: &Harness) -> u64 {
    h.accounting.get("monitor").wakeups
}

#[test]
fn manifest_strings_and_load_policy() {
    let m = MonitorModule.manifest();
    assert_eq!(m.commands.len(), 17);
    let c = Catalog::builtin();
    for lang in Lang::ALL {
        assert!(c.has(lang, &m.title.key));
        for cmd in &m.commands {
            assert!(c.has(lang, &cmd.title.key), "{}", cmd.title.key);
            assert!(c.has(lang, &cmd.description.key), "{}", cmd.description.key);
            for a in &cmd.args {
                assert!(c.has(lang, &a.label.key), "{}", a.label.key);
            }
        }
    }
    let quit = m
        .commands
        .iter()
        .find(|c| c.id.as_str() == "monitor.process.force-quit")
        .unwrap();
    assert_eq!(quit.risk, x_core::Risk::Confirm);
    let LoadPolicy::EagerIf(f) = m.load else {
        panic!("EagerIf")
    };
    assert!(f(&toml::Value::Table(Default::default())));
    let off: toml::Value = toml::from_str(NO_WIDGETS).unwrap();
    assert!(!f(&off));
}

/// FR-MON-001, 026: CPU 사용률은 두 표본의 틱 차이로 계산하고, 첫 표본은 값 없음이다.
#[tokio::test(start_paused = true)]
async fn cpu_percent_from_two_samples() {
    let h = Harness::new();
    h.fake.with(|w| w.cpu.total = ticks(100, 50, 850));
    let _m = start(&h, SEPARATE).await;
    assert_eq!(
        sig(&h, "monitor.cpu.percent"),
        Some(Value::Null),
        "첫 표본은 값 없음 (FR-MON-018)"
    );
    h.fake.with(|w| w.cpu.total = ticks(200, 100, 1700));
    advance_ms(2_100).await;
    assert_eq!(sig(&h, "monitor.cpu.percent"), Some(json!(15)));
    let items = sig(&h, BUS_STATUS).unwrap();
    let cpu = items
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "monitor.cpu")
        .unwrap();
    assert_eq!(cpu["text"], json!(" 15%"));
    assert_eq!(cpu["style"], json!("sparkline"));
    assert_eq!(cpu["series"], json!([0.15f32]));
}

/// FR-MON-026: 카운터가 줄어든 표본은 버리고 다음 표본부터 다시 계산한다.
#[tokio::test(start_paused = true)]
async fn counter_reset_is_dropped() {
    let h = Harness::new();
    h.fake.with(|w| w.network = vec![net("en0", 1_000, 0)]);
    let _m = start(&h, SEPARATE).await;
    assert_eq!(sig(&h, "monitor.network.down-rate"), Some(Value::Null));
    h.fake.with(|w| w.network = vec![net("en0", 3_000, 400)]);
    advance_ms(2_000).await;
    assert_eq!(sig(&h, "monitor.network.down-rate"), Some(json!(1000.0)));
    assert_eq!(sig(&h, "monitor.network.up-rate"), Some(json!(200.0)));
    // 재설정: 카운터가 줄었다 → 값 없음 (음수 속도나 봉우리를 만들지 않는다).
    h.fake.with(|w| w.network = vec![net("en0", 500, 0)]);
    advance_ms(2_000).await;
    assert_eq!(sig(&h, "monitor.network.down-rate"), Some(Value::Null));
    h.fake.with(|w| w.network = vec![net("en0", 2_500, 0)]);
    advance_ms(2_000).await;
    assert_eq!(sig(&h, "monitor.network.down-rate"), Some(json!(1000.0)));
}

/// 잠자기 복귀 직후 첫 표본은 속도 계산에서 뺀다 (FR-MON-026).
#[tokio::test(start_paused = true)]
async fn wake_drops_next_rate_sample() {
    let h = Harness::new();
    h.fake.with(|w| w.network = vec![net("en0", 0, 0)]);
    let _m = start(&h, SEPARATE).await;
    h.fake.with(|w| w.network = vec![net("en0", 2_000, 0)]);
    advance_ms(2_000).await;
    assert_eq!(sig(&h, "monitor.network.down-rate"), Some(json!(1000.0)));
    h.fake.emit_system(SystemEvent::DidWake);
    settle().await;
    h.fake.with(|w| w.network = vec![net("en0", 900_000, 0)]);
    advance_ms(1_990).await;
    assert_eq!(sig(&h, "monitor.network.down-rate"), Some(Value::Null));
}

const NO_WIDGETS: &str = "[widgets.cpu]\nenabled = false\n[widgets.memory]\nenabled = false\n[widgets.network]\nenabled = false\n";

/// FR-MON-021, §10: 위젯도 패널도 없으면 타이머가 없고 깨어남이 0이다.
#[tokio::test(start_paused = true)]
async fn no_wakeups_without_demand() {
    let h = Harness::new();
    let m = start(&h, NO_WIDGETS).await;
    advance_ms(600_000).await;
    assert_eq!(wakeups(&h), 0);
    assert_eq!(h.env.scheduler.active(), 0);
    assert_eq!(sig(&h, "monitor.cpu.percent"), None);

    // 위젯을 켜면 구독이 생기고, 끄면 다시 0.
    let done = m
        .handle(
            Invocation::new("monitor.widget.toggle", Origin::Palette)
                .with_arg("metric", ArgValue::Str("cpu".into())),
        )
        .await
        .unwrap();
    assert_eq!(h.env.scheduler.active(), 1);
    advance_ms(4_100).await;
    assert_eq!(wakeups(&h), 2);
    (done.undo.unwrap().run)().await.unwrap();
    assert_eq!(h.env.scheduler.active(), 0);
    advance_ms(60_000).await;
    assert_eq!(wakeups(&h), 2);
}

/// FR-MON-010: 제외 글롭(`utun*`, `lo*`)에 맞는 인터페이스는 합계에서 뺀다.
#[tokio::test(start_paused = true)]
async fn network_exclude_glob() {
    let h = Harness::new();
    let cfg = format!("{SEPARATE}[network]\nexclude_interfaces = [\"utun*\", \"lo*\"]\n");
    h.fake
        .with(|w| w.network = vec![net("en0", 0, 0), net("utun3", 0, 0), net("lo0", 0, 0)]);
    let m = start(&h, &cfg).await;
    h.fake.with(|w| {
        w.network = vec![
            net("en0", 2_000, 0),
            net("utun3", 50_000, 0),
            net("lo0", 70_000, 0),
        ]
    });
    advance_ms(2_000).await;
    assert_eq!(sig(&h, "monitor.network.down-rate"), Some(json!(1000.0)));
    let st = m.status();
    let ifaces = st["metrics"]["network"]["interfaces"].as_array().unwrap();
    assert_eq!(
        ifaces
            .iter()
            .filter(|i| i["excluded"] == json!(true))
            .count(),
        2
    );
}

/// FR-MON-032: 표시 값이 바뀔 때만 위젯을 다시 보낸다.
#[tokio::test(start_paused = true)]
async fn widget_publishes_only_on_change() {
    let h = Harness::new();
    let cfg = format!(
        "{SEPARATE}[widgets.memory]\nenabled = false\n[widgets.network]\nenabled = false\n[widgets.cpu]\nstyle = \"text\"\n"
    );
    let mut rx = h.env.bus.subscribe();
    let mut t = ticks(0, 0, 0);
    h.fake.with(|w| w.cpu.total = t);
    let _m = start(&h, &cfg).await;
    let count = |rx: &mut tokio::sync::broadcast::Receiver<CoreEvent>| {
        let mut n = 0;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, CoreEvent::Signal { ref id, .. } if id == BUS_STATUS) {
                n += 1;
            }
        }
        n
    };
    assert_eq!(count(&mut rx), 1, "처음 한 번 (값 없음)");
    for _ in 0..5 {
        t = ticks(t.user + 10, t.system + 5, t.idle + 85);
        h.fake.with(|w| w.cpu.total = t);
        advance_ms(2_000).await;
    }
    assert_eq!(count(&mut rx), 1, "15%로 바뀐 한 번만");
    // 값이 같으면 계속 보내지 않는다.
    for _ in 0..3 {
        t = ticks(t.user + 10, t.system + 5, t.idle + 85);
        h.fake.with(|w| w.cpu.total = t);
        advance_ms(2_000).await;
    }
    assert_eq!(count(&mut rx), 0);
    t = ticks(t.user + 20, t.system + 10, t.idle + 70);
    h.fake.with(|w| w.cpu.total = t);
    advance_ms(2_000).await;
    assert_eq!(count(&mut rx), 1);
}

/// FR-MON-023: 배터리 전원에서는 위젯 주기를 배수만큼 늘린다.
#[tokio::test(start_paused = true)]
async fn battery_factor_stretches_interval() {
    let h = Harness::new();
    h.fake.with(|w| w.on_ac = Some(false));
    let m = start(&h, SEPARATE).await;
    assert_eq!(m.status()["interval_ms"], json!(4000));
    advance_ms(8_100).await;
    assert_eq!(wakeups(&h), 2);
    h.fake
        .emit_system(SystemEvent::PowerSourceChanged { on_ac: true });
    settle().await;
    assert_eq!(m.status()["interval_ms"], json!(2000));
    // 화면이 잠기면 표시용 구독을 멈춘다 (FR-MON-024).
    h.fake.emit_system(SystemEvent::ScreenLocked(true));
    settle().await;
    assert_eq!(h.env.scheduler.active(), 0);
}

/// FR-MON-041, 044, 023: 패널은 모든 그룹을 1초로, 닫으면 위젯 주기로 돌아온다.
#[tokio::test(start_paused = true)]
async fn panel_toggle_publishes_tiles() {
    let h = Harness::new();
    h.fake.with(|w| {
        w.on_ac = Some(false);
        w.processes = vec![ProcessSample {
            pid: 100,
            name: "editor".into(),
            app_id: Some("com.example.editor".into()),
            cpu_time_ns: 0,
            resident_bytes: 10,
        }]
    });
    let m = start(&h, SEPARATE).await;
    let r = m
        .handle(Invocation::new("monitor.panel.toggle", Origin::Hotkey))
        .await
        .unwrap();
    assert_eq!(r.result.unwrap()["open"], json!(true));
    assert_eq!(
        m.status()["interval_ms"],
        json!(1000),
        "배터리여도 패널은 1초"
    );
    let tiles = sig(&h, BUS_TILES).unwrap();
    let tiles = tiles.as_array().unwrap();
    assert!(
        tiles
            .iter()
            .any(|t| t["id"] == "monitor.cpu" && t["state"] == "on")
    );
    assert!(tiles.iter().any(|t| t["id"] == "monitor.battery"));
    let temp = tiles
        .iter()
        .find(|t| t["id"] == "monitor.temperature")
        .unwrap();
    assert_eq!(temp["state"], json!("unavailable"));
    assert!(m.status()["processes"].is_array());
    m.handle(Invocation::new("monitor.panel.toggle", Origin::Hotkey))
        .await
        .unwrap();
    assert_eq!(m.status()["interval_ms"], json!(4000));
}

/// FR-MON-016, 071–073: 프로세스 목록과 종료. X 자신은 종료하지 않는다.
#[tokio::test(start_paused = true)]
async fn processes_show_and_quit() {
    let h = Harness::new();
    let me = std::process::id() as i32;
    h.fake.with(|w| {
        w.processes = vec![
            ProcessSample {
                pid: 100,
                name: "editor".into(),
                app_id: Some("a".into()),
                cpu_time_ns: 0,
                resident_bytes: 10,
            },
            ProcessSample {
                pid: 200,
                name: "big".into(),
                app_id: Some("b".into()),
                cpu_time_ns: 0,
                resident_bytes: 99,
            },
            ProcessSample {
                pid: me,
                name: "x-agent".into(),
                app_id: None,
                cpu_time_ns: 0,
                resident_bytes: 1,
            },
        ]
    });
    let m = start(&h, NO_WIDGETS).await;
    let r = m
        .handle(
            Invocation::new("monitor.process.show", Origin::Palette)
                .with_arg("sort", ArgValue::Str("memory".into())),
        )
        .await
        .unwrap()
        .result
        .unwrap();
    assert_eq!(r["processes"][0]["pid"], json!(200));
    assert_eq!(r["processes"][0]["cpu_percent"], json!(0.0));

    m.handle(
        Invocation::new("monitor.process.quit", Origin::Palette)
            .with_arg("process", ArgValue::Str("editor".into())),
    )
    .await
    .unwrap();
    m.handle(
        Invocation::new("monitor.process.force-quit", Origin::Palette)
            .with_arg("process", ArgValue::Str("200".into())),
    )
    .await
    .unwrap();
    assert!(h.fake.calls().contains(&Call::Terminate(100, false)));
    assert!(h.fake.calls().contains(&Call::Terminate(200, true)));
    let err = m
        .handle(
            Invocation::new("monitor.process.quit", Origin::Palette)
                .with_arg("process", ArgValue::Str(me.to_string())),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CommandError::Denied { .. }));
    let err = m
        .handle(
            Invocation::new("monitor.process.quit", Origin::Palette)
                .with_arg("process", ArgValue::Str("nope".into())),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CommandError::Failed { .. }));
}

/// 온도·팬·GPU는 능력 값의 이유로, 기록·알림 등은 이번 판에 없음으로 답한다.
#[tokio::test(start_paused = true)]
async fn unsupported_and_later_commands() {
    let h = Harness::new();
    let m = start(&h, NO_WIDGETS).await;
    let err = m
        .handle(
            Invocation::new("monitor.widget.toggle", Origin::Palette)
                .with_arg("metric", ArgValue::Str("temperature".into())),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        CommandError::Unavailable {
            capability: x_pal::Capability::Unsupported { .. },
            ..
        }
    ));
    for id in [
        "monitor.history.show",
        "monitor.alert.pause",
        "monitor.runner.toggle",
        "monitor.receipt.show",
    ] {
        let err = m
            .handle(Invocation::new(id, Origin::Palette))
            .await
            .unwrap_err();
        assert_eq!(err.message().key, "monitor.not_in_this_version", "{id}");
    }
}

/// `monitor.snapshot.get`: 구독 없이 한 번 읽는다. 값 없음은 null.
#[tokio::test(start_paused = true)]
async fn snapshot_one_shot() {
    let h = Harness::new();
    h.fake.with(|w| {
        w.memory = x_pal::MemorySample {
            total_bytes: 200,
            used_bytes: 50,
            ..Default::default()
        };
        w.volumes = vec![x_pal::VolumeSample {
            id: "root".into(),
            name: "Macintosh HD".into(),
            total_bytes: 100,
            free_bytes: 25,
            removable: false,
        }];
    });
    let m = start(&h, NO_WIDGETS).await;
    let r = m
        .handle(
            Invocation::new("monitor.snapshot.get", Origin::Cli).with_arg(
                "metrics",
                ArgValue::List(vec![
                    ArgValue::Str("cpu".into()),
                    ArgValue::Str("memory".into()),
                    ArgValue::Str("disk".into()),
                    ArgValue::Str("temperature".into()),
                ]),
            ),
        )
        .await
        .unwrap()
        .result
        .unwrap();
    assert_eq!(r["cpu"]["percent"], Value::Null, "틱이 그대로면 값 없음");
    assert_eq!(r["memory"]["used_percent"], json!(25.0));
    assert_eq!(r["disk"]["volumes"][0]["free_percent"], json!(25.0));
    assert_eq!(r["temperature"]["available"], json!(false));
    assert_eq!(h.env.scheduler.active(), 0, "구독을 만들지 않는다");
}

/// widget.set-style, sampling.set-interval, sampling.pause.
#[tokio::test(start_paused = true)]
async fn style_interval_and_pause() {
    let h = Harness::new();
    let m = start(&h, SEPARATE).await;
    let done = m
        .handle(
            Invocation::new("monitor.widget.set-style", Origin::Palette)
                .with_arg("metric", ArgValue::Str("cpu".into()))
                .with_arg("style", ArgValue::Str("bar".into())),
        )
        .await
        .unwrap();
    let style = |h: &Harness| {
        sig(h, BUS_STATUS)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == "monitor.cpu")
            .unwrap()["style"]
            .clone()
    };
    assert_eq!(style(&h), json!("bar"));
    (done.undo.unwrap().run)().await.unwrap();
    assert_eq!(style(&h), json!("sparkline"));

    m.handle(
        Invocation::new("monitor.sampling.set-interval", Origin::Rule("r".into()))
            .with_arg("interval", ArgValue::Int(10)),
    )
    .await
    .unwrap();
    assert_eq!(m.status()["interval_ms"], json!(10_000));

    m.handle(
        Invocation::new("monitor.sampling.pause", Origin::Palette)
            .with_arg("duration", ArgValue::Int(60)),
    )
    .await
    .unwrap();
    assert_eq!(m.status()["paused"], json!(true));
    let before = wakeups(&h);
    advance_ms(30_000).await;
    assert_eq!(wakeups(&h), before, "멈춘 동안 샘플링 없음");
    advance_ms(31_000).await;
    assert_eq!(m.status()["paused"], json!(false), "기간이 지나면 재개");
}
