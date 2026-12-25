//! 외부 제어 API 처리기 (07 §9.2, specs/10 §8.8).

use std::sync::{Arc, Weak};

use serde_json::{Value, json};
use tokio::sync::broadcast;
use x_control::{ControlHandler, ControlServer, RpcError};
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
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let a = self.0.upgrade().ok_or_else(|| RpcError::internal("shutting down"))?;
        match method {
            "command.run" => {
                let id = params["id"].as_str().ok_or_else(|| RpcError::invalid_params("id"))?;
                // `ui.*`는 화면용이고 메뉴바 항목 제목 같은 개인 정보가 들어 있다. 목록과 구독에서도 뺀다.
                if id.starts_with("ui.") {
                    return Ok(Value::Null);
                }
                let args = params.get("args").cloned().unwrap_or(json!({}));
                match a.invoke_async(id, args, Origin::Cli, false).await {
                    Ok(o) => Ok(json!({
                        "status": match o.status { OutcomeStatus::Done => "done", OutcomeStatus::Failed => "failed", OutcomeStatus::Cancelled => "cancelled" },
                        "result": o.result,
                        "message": o.message,
                        "undoable": o.undoable,
                    })),
                    Err(e) => Err(cmd_error(&e, &a)),
                }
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
            "config.path" => Ok(json!({ "config": a.dirs.config, "data": a.dirs.data })),
            "config.schema" => Ok(a.config.schema_json()),
            "signal.get" => {
                let id = params["id"].as_str().ok_or_else(|| RpcError::invalid_params("id"))?;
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
                Ok(Value::Object(all))
            }
            "rule.list" => Ok(crate::context::rule_list(&a)),
            "rule.log" => {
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

    fn subscribe(&self, topics: Vec<String>) -> Result<broadcast::Receiver<Value>, RpcError> {
        let a = self.0.upgrade().ok_or_else(|| RpcError::internal("shutting down"))?;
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

pub fn start(a: &Arc<Agent>) -> anyhow::Result<()> {
    let server = ControlServer::start(a.dirs.control_socket(), Arc::new(Handler(Arc::downgrade(a))), &a.handle)?;
    a.watchers.lock().push(Box::new(server));
    Ok(())
}
