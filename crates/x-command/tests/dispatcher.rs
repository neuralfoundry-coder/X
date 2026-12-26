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
    /// 시작하면 값, 끝나면 음수로 남긴다.
    trail: Mutex<Vec<i64>>,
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
            "t.queue.add" | "t.latest.only" => {
                let v = inv.i64_arg("value").unwrap_or(0);
                self.trail.lock().push(v);
                tokio::time::sleep(Duration::from_millis(100)).await;
                self.trail.lock().push(-v);
                Ok(Done::ok())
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
        CommandSpec::new("t.file.write", "i").arg(ArgSpec::new("path", ArgKind::Path)),
        CommandSpec::new("t.queue.add", "i").arg(int()).concurrency(Concurrency::Queue),
        CommandSpec::new("t.latest.only", "i").arg(int()).concurrency(Concurrency::CancelPrevious),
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

/// 확장에 준 허용은 안전한 호출에만 통한다. 위험한 커맨드, 표시된 커맨드, 밖에서 준 경로와 주소는 매번 묻는다.
#[tokio::test]
async fn fr_cmd_044_extension_trust_never_covers_paths_urls_or_risk() {
    let r = rig();
    let text = |n: &str| ArgSpec::new(n, ArgKind::String);
    let mut man = ModuleManifest::new("t", "i");
    man.commands = vec![
        CommandSpec::new("t.risky.delete", "i").risk(Risk::Confirm),
        CommandSpec::new("t.other.send", "i").guarded(),
        CommandSpec::new("t.other.open", "i")
            .arg(ArgSpec::new("path", ArgKind::List { item: Box::new(ArgKind::Path) }))
            .arg(text("url"))
            .arg(text("query")),
    ];
    let d = Dispatcher::new(x_pal::OsKind::Macos, Registry::from_manifests(&[man]), r.d.manager().clone());
    d.register_core("t", r.m.clone());
    d.set_trust(Arc::new(|kind, _, _| kind == "ext"));
    d.set_ext_declared(Arc::new(|_, _| true));
    let call = |id: &str, args: &[(&str, &str)]| {
        let mut i = inv(id, Origin::Extension("dev.a".into()));
        i.args = args.iter().map(|(k, v)| (k.to_string(), ArgValue::Str(v.to_string()))).collect();
        i
    };
    let asks = |i: Invocation| {
        let d = d.clone();
        async move {
            let first = matches!(d.run(i.clone()).await, Err(CommandError::NeedsConfirmation));
            let mut yes = i;
            yes.context.confirmed = true;
            d.run(yes).await.unwrap();
            first
        }
    };
    assert!(asks(call("t.risky.delete", &[])).await);
    assert!(asks(call("t.other.send", &[])).await);
    for (k, v) in [
        ("path", "notes.txt"),
        ("url", "example.com"),
        ("query", "/etc/passwd"),
        ("query", "~/Documents"),
        ("query", "https://a.b/?q=1"),
        ("query", "mailto:a@b.c"),
        ("query", "C:\\Users"),
        ("query", "see https://a.b"),
    ] {
        assert!(asks(call("t.other.open", &[(k, v)])).await, "{k}={v}");
    }
    for q in ["사과 파이", "note: milk", "07:30"] {
        assert!(!asks(call("t.other.open", &[("query", q)])).await, "{q}");
    }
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

/// FR-CMD-035: 대기열은 앞의 것이 끝난 뒤 온 순서대로, "이전 것 취소"는 마지막 것만 끝까지 간다.
#[tokio::test(start_paused = true)]
async fn fr_cmd_035_queue_and_cancel_previous() {
    let r = rig();
    let run = |id: &'static str, v: i64| {
        let d = r.d.clone();
        tokio::spawn(async move { d.run(set(id, v, Origin::Hotkey)).await })
    };
    let mut jobs = Vec::new();
    for v in 1..=3 {
        jobs.push(run("t.queue.add", v));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for j in jobs {
        j.await.unwrap().unwrap();
    }
    assert_eq!(std::mem::take(&mut *r.m.trail.lock()), [1, -1, 2, -2, 3, -3]);
    let first = run("t.latest.only", 1);
    tokio::time::sleep(Duration::from_millis(10)).await;
    let second = run("t.latest.only", 2);
    assert!(matches!(first.await.unwrap(), Err(CommandError::Cancelled)));
    second.await.unwrap().unwrap();
    assert_eq!(*r.m.trail.lock(), [1, 2, -2]);
}

fn client(mut i: Invocation) -> Invocation {
    i.context.client = Some("/tmp/other".into());
    i
}

/// FR-CMD-045: 반복은 부른 쪽의 권한으로 한다. 사용자나 `xctl`이 앞서 실행했다는 이유로 확인을 건너뛰지 않는다.
#[tokio::test]
async fn fr_cmd_045_repeat_uses_the_callers_context() {
    let r = rig();
    let ask = |e| matches!(e, Err(CommandError::NeedsConfirmation));
    let repeat = |o| inv("command.history.repeat", o);
    r.d.run(inv("t.grant.read", Origin::Hotkey)).await.unwrap();
    assert!(ask(r.d.run(client(repeat(Origin::Cli))).await));
    r.trust.lock().insert(("cli".into(), String::new(), "t.risky.delete".into()));
    r.d.run(inv("t.risky.delete", Origin::Cli)).await.unwrap();
    assert!(ask(r.d.run(client(repeat(Origin::Cli))).await), "xctl에 준 허용은 다른 클라이언트의 것이 아니다");
    // OS 권한을 쓰지 않아도 사용자의 작업을 다시 하는 것이라 묻는다.
    r.d.run(set("t.level.set", 3, Origin::Palette)).await.unwrap();
    r.m.level.store(0, Ordering::SeqCst);
    assert!(ask(r.d.run(client(repeat(Origin::Cli))).await));
    assert!(ask(r.d.run(repeat(Origin::Url("web".into()))).await));
    assert_eq!(r.m.level.load(Ordering::SeqCst), 0);
    // 확인한 호출, 사용자 표면, xctl은 그대로 된다.
    for (n, mut i) in [client(repeat(Origin::Cli)), repeat(Origin::Hotkey), repeat(Origin::Cli)].into_iter().enumerate()
    {
        i.context.confirmed = n == 0;
        r.m.level.store(0, Ordering::SeqCst);
        r.d.run(i).await.unwrap();
        assert_eq!(r.m.level.load(Ordering::SeqCst), 3);
    }
}

/// FR-CMD-042, 045: 되돌리기도 출처를 확인한다.
#[tokio::test]
async fn fr_cmd_042_undo_asks_untrusted_callers() {
    let r = rig();
    let undo = |o| inv("command.history.undo", o);
    let ask = |e| matches!(e, Err(CommandError::NeedsConfirmation));
    r.d.run(set("t.level.set", 5, Origin::Hotkey)).await.unwrap();
    assert!(ask(r.d.run(undo(Origin::Url("web".into()))).await));
    assert!(ask(r.d.run(client(undo(Origin::Cli))).await));
    assert!(r.d.run(undo(Origin::Extension("e".into()))).await.is_err());
    assert_eq!((r.m.level.load(Ordering::SeqCst), r.d.undo_len()), (5, 1), "그대로다");
    r.trust.lock().insert(("url".into(), "web".into(), "command.history.undo".into()));
    r.d.run(undo(Origin::Url("web".into()))).await.expect("허용한 출처");
    assert_eq!(r.m.level.load(Ordering::SeqCst), 0);
    for o in [Origin::Hotkey, Origin::Palette, Origin::Cli] {
        r.d.run(set("t.level.set", 5, Origin::Hotkey)).await.unwrap();
        r.d.run(undo(o)).await.unwrap();
    }
}

/// FR-CMD-036: 규칙이 실행한 것은 "마지막 커맨드"가 아니다.
#[tokio::test]
async fn fr_cmd_036_rules_do_not_replace_the_last_command() {
    let r = rig();
    r.d.run(set("t.level.set", 8, Origin::Palette)).await.unwrap();
    r.d.run(set("t.scoped.set", 2, rule())).await.unwrap();
    r.d.run(inv("command.history.repeat", Origin::Hotkey)).await.unwrap();
    assert_eq!(r.m.level.load(Ordering::SeqCst), 8);
}

/// FR-CTX-067: 프리셋, 매크로, 반복으로 바꿔도 실제로 실행한 커맨드가 알려진다.
#[tokio::test]
async fn fr_ctx_067_wrapped_changes_name_the_real_command() {
    let r = rig();
    r.d.set_policy(Policy { pro: true });
    let f: toml::Table = r#"
preset = [{ name = "p", command = "t.level.set", args = { value = 5 } }]
macro = [{ name = "m", steps = [{ command = "user.preset.p" }, { command = "t.other.touch" }] }]
"#
    .parse()
    .unwrap();
    assert!(r.d.set_user_commands(&f).is_empty());
    let mut rx = r.d.manager().env().bus.subscribe();
    let mut changed = || {
        let mut v = Vec::new();
        while let Ok(e) = rx.try_recv() {
            if let x_core::bus::CoreEvent::UserChanged { command } = e {
                v.push(command);
            }
        }
        v
    };
    r.d.run(inv("user.preset.p", Origin::Hotkey)).await.unwrap();
    assert_eq!(changed(), ["t.level.set"]);
    r.d.run(inv("command.history.repeat", Origin::Hotkey)).await.unwrap();
    assert_eq!(changed(), ["t.level.set"]);
    r.d.run(inv("user.macro.m", Origin::Panel)).await.unwrap();
    assert_eq!(changed(), ["t.level.set", "t.other.touch"]);
    r.d.run(set("t.level.set", 1, rule())).await.unwrap();
    assert!(changed().is_empty(), "규칙의 실행은 사용자의 변경이 아니다");
}

/// FR-CMD-042, 045: "항상 허용"은 경로까지 허용하지 않는다. 밖에서 준 경로는 매번 묻는다.
#[tokio::test]
async fn fr_cmd_042_outside_paths_always_ask() {
    let r = rig();
    let write = |o| inv("t.file.write", o).with_arg("path", ArgValue::Str("/Users/a/.zshrc".into()));
    let url = || Origin::Url("web".into());
    for (k, s) in [("url", "web"), ("client", "/tmp/other")] {
        r.trust.lock().insert((k.into(), s.into(), "t.file.write".into()));
    }
    let ask = |e| matches!(e, Err(CommandError::NeedsConfirmation));
    r.d.run(inv("t.file.write", url())).await.expect("경로가 없으면 허용대로");
    assert!(ask(r.d.run(write(url())).await));
    assert!(ask(r.d.run(client(write(Origin::Cli))).await));
    let mut ok = write(url());
    ok.context.confirmed = true;
    r.d.run(ok).await.unwrap();
    r.d.run(write(Origin::Cli)).await.expect("xctl");
}

/// 등록부를 쥔 채 가용 상태를 물어도, 그 사이 등록부를 고치려는 쪽이 있어도 서로 멈추지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registry_can_be_read_again_while_a_writer_waits() {
    let r = rig();
    let (tx, rx) = std::sync::mpsc::channel();
    let d = r.d.clone();
    std::thread::spawn(move || {
        let reg = d.registry();
        let w = d.clone();
        std::thread::spawn(move || w.set_absent("t", vec![]));
        std::thread::sleep(Duration::from_millis(100));
        let ok = d.availability(&"t.level.set".into()).is_ok();
        drop(reg);
        let _ = tx.send(ok);
    });
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
}
