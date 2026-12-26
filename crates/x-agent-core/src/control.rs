//! 외부 제어 API 처리기 (07 §9.2, specs/10 §8.8).

use std::sync::{Arc, Weak};

use serde_json::{Value, json};
use tokio::sync::broadcast;
use x_control::{ControlHandler, ControlServer, PROGRESS_METHOD, Peer, RpcError};
use x_core::bus::CoreEvent;
use x_core::{CommandError, CommandId, Origin, OutcomeStatus};

use crate::Agent;

struct Handler(Weak<Agent>);

/// 살아 있는 동안 엔진이 모든 환경 신호를 본다.
struct EnvWatch(Arc<x_context::engine::Engine>);

impl EnvWatch {
    fn new(e: Arc<x_context::engine::Engine>) -> Self {
        e.observe_all(true);
        Self(e)
    }
}

impl Drop for EnvWatch {
    fn drop(&mut self) {
        self.0.observe_all(false);
    }
}

fn cmd_error(e: &CommandError, a: &Agent) -> RpcError {
    RpcError::new(RpcError::COMMAND_FAILED, a.localizer.render(&e.message()))
        .with_data(json!({ "exit_code": e.exit_code(), "error": serde_json::to_value(e).unwrap_or_else(|_| json!(format!("{e:?}"))) }))
}

/// `xctl`이 아닌 클라이언트의 실행 파일. 확인하지 못한 상대도 `xctl`로 보지 않는다 (FR-CMD-045).
fn client_of(a: &Agent, peer: &Peer) -> Option<String> {
    let host = &a.manager.env().platform.host;
    match peer.pid.map(|pid| host.identify(pid)) {
        Some(Ok(i)) if i.own_cli => None,
        Some(Ok(i)) => Some(i.path),
        _ => Some(crate::hud::UNKNOWN_SOURCE.into()),
    }
}

/// 이 프로그램이 앱·네트워크 이름과 규칙 기록을 읽어도 되는가. `xctl`은 언제나 된다 (specs/10 §8.8).
fn may_read(a: &Agent, client: &Option<String>) -> bool {
    let known = client.as_ref().filter(|c| *c != crate::hud::UNKNOWN_SOURCE);
    client.is_none() || known.is_some_and(|c| a.db.trusted("client", c, crate::hud::READ_PRIVATE))
}

/// 허용하지 않았으면 사용자에게 묻고 거절한다. 허용한 뒤 다시 부르면 된다.
async fn need_read(a: &Arc<Agent>, client: Option<String>) -> Result<(), RpcError> {
    if may_read(a, &client) {
        return Ok(());
    }
    let r = a.invoke_from(crate::hud::READ_PRIVATE, json!({}), Origin::Cli, false, client, None).await;
    r.map(|_| ()).map_err(|e| cmd_error(&e, a))
}

pub fn app_status(a: &Agent) -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "product": x_i18n::PRODUCT_NAME,
        "safe_mode": a.safe_mode.load(std::sync::atomic::Ordering::SeqCst),
        "input": {
            "hook_installed": a.input.installed(),
            "bypassed": a.input.bypassed(),
            "stats": a.input.stats(),
            "hotkeys_paused": a.input.hotkeys_paused(),
        },
        "modules": a.manager.statuses(),
        "resources": a.manager.env().accounting.snapshot(),
        "config_dir": a.dirs.config,
        "data_dir": a.dirs.data,
        "commands": a.dispatcher.registry().len(),
        "undo_depth": a.dispatcher.undo_len(),
    })
}

#[async_trait::async_trait]
impl ControlHandler for Handler {
    async fn call(&self, peer: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        let a = self.0.upgrade().ok_or_else(|| RpcError::internal("shutting down"))?;
        match method {
            "command.run" => {
                let id = params["id"].as_str().ok_or_else(|| RpcError::invalid_params("id"))?;
                // `ui.*`는 화면용이고 메뉴바 항목 제목 같은 개인 정보가 들어 있다. 목록과 구독에서도 뺀다.
                if id.starts_with("ui.") {
                    return Ok(Value::Null);
                }
                let args = params.get("args").cloned().unwrap_or(json!({}));
                let (p, loc) = (peer.clone(), a.localizer.clone());
                let watch: x_command::RunProgressFn = Arc::new(move |run, u| {
                    let text = u.text.as_ref().map(|t| loc.render(t));
                    p.notify(PROGRESS_METHOD, json!({ "run": run, "fraction": u.fraction, "text": text }));
                });
                match a.invoke_from(id, args, Origin::Cli, false, client_of(&a, peer), Some(watch)).await {
                    Ok(o) => Ok(json!({
                        "status": match o.status { OutcomeStatus::Done => "done", OutcomeStatus::Failed => "failed", OutcomeStatus::Cancelled => "cancelled" },
                        "result": o.result,
                        "message": o.message,
                        "undoable": o.undoable,
                    })),
                    Err(e) => Err(cmd_error(&e, &a)),
                }
            }
            "command.cancel" => {
                let run = params["run"].as_u64().ok_or_else(|| RpcError::invalid_params("run"))?;
                Ok(json!({ "cancelled": a.dispatcher.cancel(run) }))
            }
            "command.list" => {
                let module = params.get("module").and_then(Value::as_str);
                let query = params.get("query").and_then(Value::as_str).map(str::to_lowercase);
                let os = a.manager.env().platform.os;
                let km = a.keymap.read();
                let list: Vec<Value> = a
                    .dispatcher
                    .registry()
                    .visible(os)
                    .filter(|e| module.is_none_or(|m| e.module == m))
                    .filter(|e| {
                        query.as_ref().is_none_or(|q| {
                            e.spec.id.as_str().contains(q.as_str())
                                || a.localizer.render(&e.spec.title).to_lowercase().contains(q.as_str())
                        })
                    })
                    .map(|e| {
                        json!({
                            "id": e.spec.id,
                            "title": a.localizer.render(&e.spec.title),
                            "module": e.module,
                            "available": a.dispatcher.availability(&e.spec.id).is_ok(),
                            "shortcut": km.display_for(&e.spec.id, os),
                        })
                    })
                    .collect();
                Ok(Value::Array(list))
            }
            "command.describe" => {
                let id = CommandId::new(params["id"].as_str().ok_or_else(|| RpcError::invalid_params("id"))?);
                let reg = a.dispatcher.registry();
                let e = reg.get(&id).ok_or_else(|| cmd_error(&CommandError::UnknownCommand(id.to_string()), &a))?;
                let avail = a.dispatcher.availability(&id);
                Ok(json!({
                    "id": e.spec.id,
                    "title": a.localizer.render(&e.spec.title),
                    "description": a.localizer.render(&e.spec.description),
                    "args": e.spec.args,
                    "risk": e.spec.risk,
                    "risk_rules": e.spec.risk_rules,
                    "uses_os_grants": e.spec.uses_os_grants,
                    "tier": e.spec.tier,
                    "undo": e.spec.undo,
                    "available": avail.is_ok(),
                    "reason": avail.err().map(|e| a.localizer.render(&e.message())),
                }))
            }
            "config.get" => {
                let key = params["key"].as_str().ok_or_else(|| RpcError::invalid_params("key"))?;
                if params.get("explain").and_then(Value::as_bool).unwrap_or(false) {
                    Ok(serde_json::to_value(a.config.get_explain(key)).unwrap_or(Value::Null))
                } else {
                    Ok(a.config.get(key).map(|v| serde_json::to_value(v).unwrap_or(Value::Null)).unwrap_or(Value::Null))
                }
            }
            "config.set" => {
                let key = params["key"].as_str().ok_or_else(|| RpcError::invalid_params("key"))?;
                let value = match &params["value"] {
                    Value::String(s) => s.clone(),
                    v => v.to_string(),
                };
                // 다른 프로그램의 쓰기는 키와 값을 보여 주고 매번 확인받는다. 확인 버튼이 값을 쓴다.
                if let Some(c) = client_of(&a, peer) {
                    let args =
                        json!({ "key": key, "value": value, "target": params["target"].as_str().unwrap_or("config") });
                    let mut inv = x_core::Invocation::new("settings.config.set", Origin::Cli);
                    inv.args = a.args_from("settings.config.set", args);
                    inv.context.client = Some(c);
                    let e = CommandError::NeedsConfirmation;
                    x_command::FeedbackSink::failed(a.hud.as_ref(), &inv, &e);
                    return Err(cmd_error(&e, &a));
                }
                let target = if params.get("target").and_then(Value::as_str) == Some("local") {
                    x_config::Target::Local
                } else {
                    x_config::Target::Config
                };
                let change = a
                    .config
                    .set(key, &value, target)
                    .map_err(|e| RpcError::invalid_params(a.localizer.render(&e.message())))?;
                a.on_config_change(change).await;
                Ok(json!({ "ok": true }))
            }
            "config.check" => Ok(serde_json::to_value(a.config.check()).unwrap_or(Value::Null)),
            "config.export" => {
                // 커맨드와 같은 문을 지난다. 경로를 적지 않았어도 어디에 쓰는지 확인 문구에 나오게 한다.
                let path = params["path"].as_str().map(Into::into);
                let mut args = json!({ "path": path.unwrap_or_else(|| crate::data::export_path(&a)) });
                if let Some(files) = params.get("files").filter(|v| v.is_array()) {
                    args["files"] = files.clone();
                }
                let r =
                    a.invoke_from("settings.bundle.export", args, Origin::Cli, false, client_of(&a, peer), None).await;
                r.map(|o| o.result.unwrap_or_default()).map_err(|e| cmd_error(&e, &a))
            }
            // 무엇이 바뀌는지 돌려준다. 적용은 화면의 미리보기에서만 한다.
            "config.import" => {
                let path = params["path"].as_str().ok_or_else(|| RpcError::invalid_params("path"))?;
                if let c @ Some(_) = client_of(&a, peer) {
                    // 확인하면 미리보기가 열린다. 내용은 이 프로그램에 돌려주지 않는다.
                    let args = json!({ "path": path });
                    let r = a.invoke_from("settings.bundle.import", args, Origin::Cli, false, c, None).await;
                    return r.map(|_| json!({ "changes": [] })).map_err(|e| cmd_error(&e, &a));
                }
                let fail = |reason| rpc_failed(&a, &x_core::CommandError::Failed { reason });
                crate::import::begin_bundle(&a, std::path::Path::new(path)).await.map_err(fail)?;
                let list = crate::import::listing(&a);
                if params["dry_run"].as_bool() != Some(true) {
                    crate::import::show(&a);
                }
                Ok(json!({ "changes": list }))
            }
            "config.path" => Ok(json!({ "config": a.dirs.config, "data": a.dirs.data })),
            "config.schema" => Ok(a.config.schema_json()),
            "signal.get" => {
                let id = params["id"].as_str().ok_or_else(|| RpcError::invalid_params("id"))?;
                if x_context::catalog::is_private(id) {
                    need_read(&a, client_of(&a, peer)).await?;
                }
                Ok(crate::context::signal(&a, id).or_else(|| a.manager.env().bus.get(id)).unwrap_or(Value::Null))
            }
            "signal.list" => {
                let prefix = params.get("prefix").and_then(Value::as_str).unwrap_or("");
                let mut all: serde_json::Map<_, _> =
                    a.manager.env().bus.list(prefix).into_iter().filter(|(k, _)| !k.starts_with("ui.")).collect();
                for s in x_context::catalog::all().filter(|s| s.id.starts_with(prefix)) {
                    if let Some(v) = crate::context::signal(&a, s.id) {
                        all.insert(s.id.to_string(), v);
                    }
                }
                // 목록은 묻지 않고, 허용하지 않은 것만 뺀다.
                if !may_read(&a, &client_of(&a, peer)) {
                    all.retain(|k, _| !x_context::catalog::is_private(k));
                }
                Ok(Value::Object(all))
            }
            "rule.list" => Ok(crate::context::rule_list(&a)),
            "rule.log" => {
                need_read(&a, client_of(&a, peer)).await?;
                let text = |k: &str| params.get(k).and_then(Value::as_str);
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                Ok(crate::context::rule_log(&a, text("rule"), text("event"), limit))
            }
            "app.status" => Ok(app_status(&a)),
            "app.recover" => {
                let done = a.manager.recover_all(x_core::RecoveryReason::Manual).await;
                a.resume_input();
                Ok(json!({ "recovered": done }))
            }
            _ => Err(RpcError::method_not_found(method)),
        }
    }

    fn subscribe(&self, peer: &Peer, topics: Vec<String>) -> Result<broadcast::Receiver<Value>, RpcError> {
        let a = self.0.upgrade().ok_or_else(|| RpcError::internal("shutting down"))?;
        let client = client_of(&a, peer);
        let me = self.0.clone();
        let (tx, rx) = broadcast::channel(128);
        let mut src = a.manager.env().bus.subscribe();
        // 환경 신호는 누가 볼 때만 구독한다. 이 구독이 끝나면 놓는다.
        let env = topics.iter().any(|t| t.starts_with("env."));
        let watch = a.context.engine().filter(|_| env).map(|e| EnvWatch::new(e.clone()));
        a.handle.spawn(async move {
            let _watch = watch;
            loop {
                let ev = tokio::select! {
                    ev = src.recv() => ev,
                    _ = tx.closed() => break,
                };
                let ev = match ev {
                    Ok(e) => e,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                };
                let (topic, payload) = match ev {
                    CoreEvent::Signal { id, value } => (id.clone(), json!({ "signal": id, "value": value })),
                    CoreEvent::CommandRun { command, origin, ok } => {
                        ("command".to_string(), json!({ "command": command, "origin": origin, "ok": ok }))
                    }
                    CoreEvent::ModuleState { module, state } => {
                        ("module".to_string(), json!({ "module": module, "state": state }))
                    }
                    _ => continue,
                };
                if topic.starts_with("ui.") {
                    continue;
                }
                // 어떤 커맨드를 쓰는지도 `command.last.id`와 같은 정보다. 철회하면 바로 멈추게 그때그때 본다.
                let private = topic == "command" || topic != "module" && x_context::catalog::is_private(&topic);
                if private && client.is_some() && !me.upgrade().is_some_and(|a| may_read(&a, &client)) {
                    continue;
                }
                if (topics.is_empty() || topics.iter().any(|t| topic.starts_with(t.as_str())))
                    && tx.send(payload).is_err()
                {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

fn rpc_failed(a: &Agent, e: &x_core::CommandError) -> RpcError {
    RpcError::invalid_params(a.localizer.render(&e.message()))
}

pub fn start(a: &Arc<Agent>) -> anyhow::Result<()> {
    let server = ControlServer::start(a.dirs.control_socket(), Arc::new(Handler(Arc::downgrade(a))), &a.handle)?;
    a.watchers.lock().push(Box::new(server));
    Ok(())
}
