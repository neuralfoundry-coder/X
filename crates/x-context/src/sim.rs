//! 시뮬레이터 (FR-CTX-072, 073). 읽기만 한다. 커맨드를 실행하지 않는다.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::catalog;
use crate::engine::{Engine, Status};
use crate::eval::{Explain, Snapshot, TestState};
use crate::rules::{Cond, Rule, RuleKind};
use crate::store::SignalStore;
use crate::value::Value;

/// 저장소 위에 가상 값을 덮은 스냅숏.
struct Overlay<'a> {
    store: &'a SignalStore,
    over: &'a BTreeMap<String, Value>,
}

impl Snapshot for Overlay<'_> {
    fn value(&self, id: &str) -> Option<Value> {
        self.over.get(id).cloned().or_else(|| self.store.value(id))
    }
}

/// 규칙 하나의 결과.
#[derive(Clone, Debug, Serialize)]
pub struct SimRule {
    pub id: String,
    pub name: String,
    pub kind: RuleKind,
    pub status: Status,
    /// 켜고 끄는 조건의 지금 결과. 모르면 `None`.
    pub now: Option<bool>,
    /// 가상 값에서의 결과. 가상 값이 없으면 `now`와 같다.
    pub then: Option<bool>,
    /// 이 상황이 되면 실행되는가.
    pub runs: bool,
    /// 조건마다 (키, 부분별 결과).
    pub explain: Vec<(String, Explain)>,
    pub commands: Vec<String>,
}

fn eval(c: &Cond, r: &Rule, snap: &dyn Snapshot, st: &TestState) -> Option<bool> {
    c.expr.eval(snap, &|id| r.margin(id), &mut st.clone())
}

impl Engine {
    /// 가상 값을 넣고 규칙마다 조건을 계산한다. 저장소와 상태 기계는 건드리지 않는다.
    pub fn simulate(&self, over: &BTreeMap<String, Value>) -> Vec<SimRule> {
        let c = self.core.lock();
        let real = Overlay { store: &c.store, over: &BTreeMap::new() };
        let virt = Overlay { store: &c.store, over };
        c.rules
            .iter()
            .map(|r| {
                let status = c.status(&r.id);
                let st = c.trigger_state(&r.id);
                let (now, then) = match (r.trigger(), &r.on_change) {
                    (Some(t), _) => (eval(t, r, &real, &st), eval(t, r, &virt, &st)),
                    (None, Some(id)) => {
                        (Some(false), Some(over.get(id).is_some_and(|v| real.value(id).as_ref() != Some(v))))
                    }
                    _ => (None, None),
                };
                let guard = r.guard.as_ref().is_none_or(|g| eval(g, r, &virt, &TestState::default()) == Some(true));
                // 가상 값 때문에 쓸 수 없던 신호가 생겨도 다른 이유로 막힌 규칙은 실행되지 않는다.
                let free = status.fix.is_none() && status.reason.is_none() && c.is_on(r) && r.issues.is_empty();
                let edge = r.kind == RuleKind::State || now != Some(true);
                let conds = [("on", &r.on), ("while", &r.hold), ("if", &r.guard)];
                SimRule {
                    id: r.id.clone(),
                    name: r.name.clone(),
                    kind: r.kind,
                    now,
                    then,
                    runs: free && then == Some(true) && edge && guard,
                    explain: conds
                        .into_iter()
                        .filter_map(|(k, x)| {
                            let x = x.as_ref()?;
                            Some((k.to_string(), x.expr.explain(&virt, &|id| r.margin(id), &st)))
                        })
                        .collect(),
                    commands: r.actions.iter().map(|a| a.run.clone()).collect(),
                    status,
                }
            })
            .collect()
    }

    /// 시뮬레이터 입력란의 글자를 신호의 타입으로 읽는다.
    pub fn parse_virtual(id: &str, text: &str) -> Option<Value> {
        Value::from_text(catalog::find(id)?.ty, text)
    }
}
