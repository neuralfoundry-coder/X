//! 디스패처: 되돌리기 소유자, 진행률·취소, 표면별 위험도 규칙.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use x_command::*;
use x_core::accounting::Accounting;
use x_core::bus::SignalBus;
use x_core::manager::{InputService, ModuleManager};
use x_core::scheduler::Scheduler;
use x_core::store::MemoryStore;
use x_core::*;
use x_i18n::{Catalog, Lang, LocalizedText};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::NullSink;

struct NoCatalog;
impl CommandCatalog for NoCatalog {
    fn entries(&self) -> Vec<CommandEntry> {
        Vec::new()
    }
}

/// `t.level.set`은 값을 바꾸고 이전 값으로 되돌린다.
#[derive(Default)]
struct Module {
    level: Arc<AtomicI64>,
    started: AtomicUsize,
}

#[async_trait]
impl CoreHandler for Module {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        match inv.command.as_str() {
            "t.level.set" | "t.level.nudge" | "t.scoped.set" | "t.risky.run" => {
                let v = inv.i64_arg("value").unwrap_or(1);
                let prev = self.level.swap(v, Ordering::SeqCst);
                let level = self.level.clone();
                Ok(Done::ok().undo(Undo::new("u", move || async move {
                    level.store(prev, Ordering::SeqCst);
                    Ok(())
                })))
            }
            "t.job.polite" => {
                self.started.fetch_add(1, Ordering::SeqCst);
                for i in 0..100 {
                    inv.context.progress.report(Some(i as f32 / 100.0), Some(LocalizedText::new("step")));
                    if inv.context.progress.is_cancelled() {
                        return Err(CommandError::Cancelled);
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                inv.context.progress.report(Some(1.0), None);
                Ok(Done::ok())
            }
            "t.job.deaf" => {
                self.started.fetch_add(1, Ordering::SeqCst);
                std::future::pending().await
            }
            _ => Ok(Done::ok()),
        }
    }
}

struct Rig {
    d: Arc<Dispatcher>,
    m: Arc<Module>,
    trust: Arc<Mutex<HashSet<(String, String, String)>>>,
}

fn rig() -> Rig {
    let rt = tokio::runtime::Handle::current();
    let store = Arc::new(MemoryStore::default());
    let late = Arc::new(LateInvoker::default());
    let platform = Fake::new(Profile::Macos).platform();
    let env = ModuleEnv {
        input: InputService::new(platform.input.clone()),
        platform,
        bus: SignalBus::new(),
        scheduler: Scheduler::start(&rt),
        ledger: store.clone(),
        state: store,
        shell: Arc::new(NullSink),
        localizer: Arc::new(Localizer::new(Catalog::builtin(), Lang::Ko)),
        data_dir: PathBuf::from("/nonexistent/data"),
        cache_dir: PathBuf::from("/nonexistent/cache"),
        accounting: Accounting::new(),
        invoker: late.clone(),
        commands: Arc::new(NoCatalog),
        runtime: rt,
    };
    let int = || ArgSpec::new("value", ArgKind::Int { min: None, max: None });
    let mut man = ModuleManifest::new("t", "i");
    man.commands = vec![
        CommandSpec::new("t.level.set", "i").arg(int()).undoable().signals(&["t.level"]),
        CommandSpec::new("t.level.nudge", "i").arg(int()).undoable(),
        CommandSpec::new("t.other.touch", "i"),
        CommandSpec::new("t.elsewhere.write", "i").signals(&["t.level"]),
        CommandSpec { undo: UndoSupport::OwnerScoped, ..CommandSpec::new("t.scoped.set", "i").arg(int()) },
        CommandSpec::new("t.job.polite", "i").concurrency(Concurrency::Ignore),
        CommandSpec::new("t.job.deaf", "i").concurrency(Concurrency::Ignore),
        CommandSpec::new("t.risky.run", "i").arg(int()).risk_when(
            "value",
            RiskWhen::Outside(0.0, 10.0),
            Risk::Privileged,
        ),
        CommandSpec::new("t.risky.delete", "i").risk(Risk::Confirm),
        CommandSpec { uses_os_grants: true, ..CommandSpec::new("t.grant.read", "i") },
    ];
    let mgr = ModuleManager::new(env, Arc::new(|_| toml::Value::Table(Default::default())), Vec::new());
    let d = Dispatcher::new(x_pal::OsKind::Macos, Registry::from_manifests(&[man]), mgr);
    let m = Arc::new(Module::default());
    d.register_core("t", m.clone());
    late.bind(&d);
    let trust: Arc<Mutex<HashSet<_>>> = Arc::default();
    let t = trust.clone();
    d.set_trust(Arc::new(move |k, s, c| t.lock().contains(&(k.into(), s.into(), c.to_string()))));
    Rig { d, m, trust }
}

fn inv(id: &str, o: Origin) -> Invocation {
    Invocation::new(id, o)
}
fn set(id: &str, v: i64, o: Origin) -> Invocation {
    inv(id, o).with_arg("value", ArgValue::Int(v))
}
fn rule() -> Origin {
    Origin::Rule("desk".into())
}

#[tokio::test]
async fn fr_cmd_038_rule_undo_belongs_to_the_rule() {
    let r = rig();
    let o = r.d.run(set("t.level.set", 5, rule())).await.unwrap();
    assert_eq!(r.d.undo_len(), 0, "사용자 스택에는 들어가지 않는다");
    let token = o.undo_token.expect("규칙이 쓸 표");
    assert!(matches!(r.d.run(inv("command.history.undo", Origin::Palette)).await, Err(CommandError::NothingToUndo)));
    assert_eq!(r.m.level.load(Ordering::SeqCst), 5);
    assert!(r.d.undo_rule(token).await.unwrap());
    assert_eq!(r.m.level.load(Ordering::SeqCst), 0);
    assert!(matches!(r.d.undo_rule(token).await, Err(CommandError::NothingToUndo)), "표는 한 번만 쓴다");
    // 사용자의 실행에는 표가 없고 스택에 들어간다.
    let o = r.d.run(set("t.level.set", 7, Origin::Palette)).await.unwrap();
    assert_eq!((o.undo_token, r.d.undo_len()), (None, 1));
}

#[tokio::test]
async fn fr_cmd_039_user_change_beats_rule_undo() {
    // 같은 묶음, 같은 신호를 바꾸는 다른 커맨드: 둘 다 사용자의 값으로 본다.
    for by in ["t.level.nudge", "t.elsewhere.write"] {
        let r = rig();
        let token = r.d.run(set("t.level.set", 5, rule())).await.unwrap().undo_token.unwrap();
        r.d.run(inv(by, Origin::Panel)).await.unwrap();
        let now = r.m.level.load(Ordering::SeqCst);
        assert!(!r.d.undo_rule(token).await.unwrap(), "{by}");
        assert_eq!(r.m.level.load(Ordering::SeqCst), now, "{by}: 사용자의 값이 남는다");
    }
    // 관계없는 커맨드와 다른 규칙의 실행은 되돌리기를 막지 않는다.
    let r = rig();
    let token = r.d.run(set("t.level.set", 5, rule())).await.unwrap().undo_token.unwrap();
    r.d.run(inv("t.other.touch", Origin::Panel)).await.unwrap();
    r.d.run(inv("t.elsewhere.write", Origin::Rule("other".into()))).await.unwrap();
    assert!(r.d.undo_rule(token).await.unwrap());
    // 자기 요청만 없애는 커맨드는 사용자가 무엇을 했든 되돌린다.
    let token = r.d.run(set("t.scoped.set", 5, rule())).await.unwrap().undo_token.unwrap();
    r.d.run(set("t.scoped.set", 6, Origin::Panel)).await.unwrap();
    assert!(r.d.undo_rule(token).await.unwrap());
}

#[tokio::test]
async fn fr_cmd_039_macro_undo_tracks_its_steps() {
    let r = rig();
    r.d.set_policy(Policy { pro: true });
    let f: toml::Table =
        "[[macro]]\nname = \"m\"\nsteps = [{ command = \"t.level.set\", args = { value = 9 } }]".parse().unwrap();
    assert!(r.d.set_user_commands(&f).is_empty());
    let token = r.d.run(inv("user.macro.m", rule())).await.unwrap().undo_token.unwrap();
    r.d.run(set("t.level.set", 3, Origin::Palette)).await.unwrap();
    assert!(!r.d.undo_rule(token).await.unwrap());
    assert_eq!(r.m.level.load(Ordering::SeqCst), 3);
}

#[tokio::test(start_paused = true)]
async fn fr_cmd_034_progress_and_cancel() {
    let r = rig();
    let seen: Arc<Mutex<Vec<(u64, ProgressUpdate)>>> = Arc::default();
    let s = seen.clone();
    let d = r.d.clone();
    let job = tokio::spawn(async move {
        d.run_with(inv("t.job.polite", Origin::Cli), Some(Arc::new(move |run, u| s.lock().push((run, u.clone())))))
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let runs = r.d.active_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(seen.lock()[0].0, runs[0].run, "첫 보고에 실행 ID가 있다");
    assert!(r.d.cancel(runs[0].run));
    assert!(matches!(job.await.unwrap(), Err(CommandError::Cancelled)));
    assert!(r.d.active_runs().is_empty());
    assert!(!r.d.cancel(runs[0].run), "끝난 실행은 취소할 수 없다");
}

#[tokio::test(start_paused = true)]
async fn fr_cmd_034_unresponsive_handler_is_dropped() {
    let r = rig();
    for n in 1..=2 {
        let d = r.d.clone();
        let job = tokio::spawn(async move { d.run(inv("t.job.deaf", Origin::Cli)).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(r.m.started.load(Ordering::SeqCst), n, "앞의 취소가 '실행 중' 표시를 남기지 않는다");
        let run = r.d.active_runs()[0].run;
        r.d.cancel(run);
        assert!(matches!(job.await.unwrap(), Err(CommandError::Cancelled)));
    }
}

#[tokio::test]
async fn fr_cmd_040_argument_risk_is_enforced() {
    let r = rig();
    r.d.run(set("t.risky.run", 5, Origin::Cli)).await.unwrap();
    assert!(matches!(r.d.run(set("t.risky.run", 50, Origin::Cli)).await, Err(CommandError::Denied { .. })));
    assert!(matches!(r.d.run(set("t.risky.run", 50, rule())).await, Err(CommandError::Denied { .. })));
    // 프리셋·매크로로 감싸도 인자를 본다.
    r.d.set_policy(Policy { pro: true });
    let f: toml::Table = r#"
preset = [{ name = "p", command = "t.risky.run", args = { value = 50 } }]
macro = [{ name = "m", steps = [{ command = "t.level.set", args = { value = 4 } }, { command = "user.preset.p" }] }]
"#
    .parse()
    .unwrap();
    assert!(r.d.set_user_commands(&f).is_empty());
    r.m.level.store(0, Ordering::SeqCst);
    for id in ["user.preset.p", "user.macro.m"] {
        assert!(matches!(r.d.run(inv(id, Origin::Cli)).await, Err(CommandError::Denied { .. })), "{id}");
    }
    assert_eq!(r.m.level.load(Ordering::SeqCst), 0, "매크로는 첫 단계도 실행하지 않는다");
}

#[tokio::test]
async fn fr_cmd_045_other_clients_need_approval() {
    let r = rig();
    let from = |id: &str, client: Option<&str>| {
        let mut i = inv(id, Origin::Cli);
        i.context.client = client.map(String::from);
        i
    };
    let path = "/Applications/Other.app/other";
    let app = Some(path);
    r.d.run(from("t.grant.read", None)).await.expect("xctl은 바로 실행");
    r.d.run(from("t.other.touch", app)).await.expect("OS 권한을 쓰지 않으면 바로 실행");
    assert!(matches!(r.d.run(from("t.grant.read", app)).await, Err(CommandError::NeedsConfirmation)));
    r.trust.lock().insert(("client".into(), path.into(), "t.grant.read".into()));
    r.d.run(from("t.grant.read", app)).await.unwrap();
    assert!(
        matches!(r.d.run(from("t.grant.read", Some("/tmp/evil"))).await, Err(CommandError::NeedsConfirmation)),
        "허용은 클라이언트별이다"
    );
    // xctl에 준 허용도, 클라이언트 허용도 위험한 커맨드를 풀지 않는다.
    r.trust.lock().insert(("cli".into(), String::new(), "t.risky.delete".into()));
    r.trust.lock().insert(("client".into(), path.into(), "t.risky.delete".into()));
    assert!(matches!(r.d.run(from("t.risky.delete", app)).await, Err(CommandError::NeedsConfirmation)));
    r.d.run(from("t.risky.delete", None)).await.unwrap();
}

#[tokio::test]
async fn fr_cmd_044_extensions_declare_then_ask() {
    let r = rig();
    let ext = || Origin::Extension("com.example.ext".into());
    let denied = |e| matches!(e, Err(CommandError::Denied { .. }));
    assert!(denied(r.d.run(inv("t.other.touch", ext())).await), "선언이 없으면 거부");
    r.d.set_ext_declared(Arc::new(|_, c| c.as_str() != "t.level.set"));
    assert!(denied(r.d.run(inv("t.level.set", ext())).await));
    assert!(matches!(r.d.run(inv("t.other.touch", ext())).await, Err(CommandError::NeedsConfirmation)));
    r.trust.lock().insert(("ext".into(), "com.example.ext".into(), "t.other.touch".into()));
    r.d.run(inv("t.other.touch", ext())).await.unwrap();
    assert!(denied(r.d.run(set("t.risky.run", 50, ext())).await), "헬퍼 작업은 허용해도 부를 수 없다");
}

#[tokio::test]
async fn fr_cmd_046_tier_depends_on_surface() {
    let r = rig();
    let mut man = ModuleManifest::new("t", "i");
    man.commands = vec![CommandSpec { rule_tier: Some(Tier::Pro), ..CommandSpec::new("t.level.set", "i") }];
    let d = Dispatcher::new(x_pal::OsKind::Macos, Registry::from_manifests(&[man]), r.d.manager().clone());
    d.register_core("t", r.m.clone());
    d.run(inv("t.level.set", Origin::Palette)).await.expect("직접 실행은 Free");
    assert!(matches!(d.run(inv("t.level.set", rule())).await, Err(CommandError::ProRequired)));
    d.set_policy(Policy { pro: true });
    d.run(inv("t.level.set", rule())).await.unwrap();
}

/// FR-CMD-033: 50개를 넘으면 오래된 것부터 버린다.
#[tokio::test]
async fn fr_cmd_033_stack_keeps_fifty() {
    let r = rig();
    for i in 1..=60 {
        r.d.run(set("t.level.set", i, Origin::Hotkey)).await.unwrap();
    }
    assert_eq!(r.d.undo_len(), 50);
    for _ in 0..50 {
        r.d.run(inv("command.history.undo", Origin::Hotkey)).await.unwrap();
    }
    assert_eq!(r.m.level.load(Ordering::SeqCst), 10);
    assert!(matches!(r.d.run(inv("command.history.undo", Origin::Hotkey)).await, Err(CommandError::NothingToUndo)));
}

/// FR-CMD-036: 마지막 커맨드를 같은 인자로 다시 실행한다.
#[tokio::test]
async fn fr_cmd_036_repeat_last() {
    let r = rig();
    assert!(r.d.run(inv("command.history.repeat", Origin::Hotkey)).await.is_err(), "아직 없으면 실패");
    r.d.run(set("t.level.set", 8, Origin::Palette)).await.unwrap();
    r.m.level.store(0, Ordering::SeqCst);
    r.d.run(inv("command.history.repeat", Origin::Hotkey)).await.unwrap();
    assert_eq!(r.m.level.load(Ordering::SeqCst), 8);
}

/// FR-CMD-030: 어떤 인자가 왜 틀렸는지 돌려준다.
#[tokio::test]
async fn fr_cmd_030_reports_which_argument() {
    let r = rig();
    let bad = inv("t.level.set", Origin::Cli).with_arg("value", ArgValue::Str("x".into()));
    match r.d.run(bad).await {
        Err(CommandError::InvalidArg { name, reason }) => {
            assert_eq!((name.as_str(), reason.key.as_str()), ("value", "error.arg.type"));
        }
        o => panic!("{o:?}"),
    }
    let unknown = inv("t.level.set", Origin::Cli).with_arg("nope", ArgValue::Int(1));
    assert!(matches!(r.d.run(unknown).await, Err(CommandError::InvalidArg { name, .. }) if name == "nope"));
}

/// FR-CMD-035: "무시" 정책은 실행 중이면 두 번째 호출을 버린다.
#[tokio::test(start_paused = true)]
async fn fr_cmd_035_ignore_policy() {
    let r = rig();
    let d = r.d.clone();
    let job = tokio::spawn(async move { d.run(inv("t.job.polite", Origin::Cli)).await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(matches!(r.d.run(inv("t.job.polite", Origin::Cli)).await, Err(CommandError::Ignored)));
    job.await.unwrap().unwrap();
    r.d.run(inv("t.job.polite", Origin::Cli)).await.expect("끝나면 다시 실행된다");
}

/// 목록을 훑으며(읽기 잠금) 커맨드마다 쓸 수 있는지 묻는 동안 다른 스레드가 목록을 고치려 해도 멈추지 않는다.
#[tokio::test]
async fn registry_reads_do_not_deadlock_with_a_waiting_writer() {
    let r = rig();
    let (tx, rx) = std::sync::mpsc::channel();
    let d = r.d.clone();
    std::thread::spawn(move || {
        let reg = d.registry();
        let writer = {
            let d = d.clone();
            std::thread::spawn(move || d.set_absent("t", Vec::new()))
        };
        // 쓰기가 줄을 설 때까지 기다린다. 줄을 서면 보통 읽기는 더 들어오지 못한다.
        std::thread::sleep(Duration::from_millis(200));
        assert!(!writer.is_finished());
        let ok = d.availability(&CommandId::new("t.level.set")).is_ok();
        drop(reg);
        writer.join().unwrap();
        tx.send(ok).unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_secs(5)).expect("교착"));
}
