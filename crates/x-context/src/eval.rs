//! 식의 평가와 설명 (specs/09 §8.3, FR-CTX-061, 072).
//!
//! 값이 없는 신호가 끼면 결과는 "모름"이다. `not`을 붙여도 모름이므로, 값이 없는 신호 때문에
//! 규칙이 켜지는 일은 없다. 맨 위에서 모름은 거짓으로 본다.

use serde::Serialize;

use crate::expr::{CmpOp, Expr, Op, Operand, Test};
use crate::value::Value;

/// 신호 값을 주는 쪽 (저장소, 시뮬레이터).
pub trait Snapshot {
    fn value(&self, id: &str) -> Option<Value>;
}

impl<F: Fn(&str) -> Option<Value>> Snapshot for F {
    fn value(&self, id: &str) -> Option<Value> {
        self(id)
    }
}

/// 수치 비교마다의 직전 결과. 히스테리시스에 쓴다.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TestState(Vec<bool>);

impl TestState {
    fn was(&self, i: usize) -> bool {
        self.0.get(i).copied().unwrap_or(false)
    }
    fn set(&mut self, i: usize, v: bool) {
        if self.0.len() <= i {
            self.0.resize(i + 1, false);
        }
        self.0[i] = v;
    }
}

/// 식의 한 부분과 그 결과 (시뮬레이터가 색으로 보인다).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Explain {
    /// `and` `or` `not` `test`
    pub node: &'static str,
    pub text: String,
    /// `None`은 신호 값이 없어 모름.
    pub result: Option<bool>,
    /// 비교에 쓴 신호의 지금 값.
    pub current: Vec<(String, Option<String>)>,
    pub children: Vec<Explain>,
}

fn resolve(o: &Operand, snap: &dyn Snapshot) -> Option<Value> {
    match o {
        Operand::Signal { id, default, .. } => snap.value(id).or_else(|| default.as_ref().map(|d| d.value.clone())),
        Operand::Alias { value, .. } => value.clone(),
        Operand::Lit { lit, .. } => Some(lit.value.clone()),
    }
}

fn same(a: &Value, b: &Value) -> bool {
    match (a.num(), b.num()) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// `*`와 `?`만 쓰는 글롭. 되짚는 지점이 하나뿐이라 길이의 곱을 넘지 않는다.
pub fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while j < t.len() {
        match p.get(i) {
            Some('*') => {
                back = Some((i, j));
                i += 1;
            }
            Some(c) if *c == '?' || *c == t[j] => {
                i += 1;
                j += 1;
            }
            _ => match &mut back {
                Some((star, from)) => {
                    *from += 1;
                    i = *star + 1;
                    j = *from;
                }
                None => return false,
            },
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

impl Test {
    /// 여유 폭은 비교에 낀 신호의 것이다.
    fn margin(&self, hyst: &dyn Fn(&str) -> f64) -> f64 {
        let of = |o: &Operand| if let Operand::Signal { id, .. } = o { hyst(id) } else { 0.0 };
        match &self.op {
            Op::Cmp(_, r) => of(&self.left).max(of(r)),
            _ => of(&self.left),
        }
    }

    fn eval(&self, snap: &dyn Snapshot, hyst: &dyn Fn(&str) -> f64, was: bool) -> Option<bool> {
        let l = resolve(&self.left, snap)?;
        let h = if was { self.margin(hyst) } else { 0.0 };
        Some(match &self.op {
            Op::Truthy => matches!(l, Value::Bool(true)),
            Op::Cmp(op, r) => {
                let r = resolve(r, snap)?;
                match op {
                    CmpOp::Eq => same(&l, &r),
                    CmpOp::Ne => !same(&l, &r),
                    _ => {
                        let (a, b) = (l.num()?, r.num()?);
                        match op {
                            CmpOp::Lt => a < b + h,
                            CmpOp::Le => a <= b + h,
                            CmpOp::Gt => a > b - h,
                            _ => a >= b - h,
                        }
                    }
                }
            }
            Op::In { negated, items } => {
                let mut unknown = false;
                let mut hit = false;
                for o in items {
                    match resolve(o, snap) {
                        Some(v) => hit |= same(&l, &v),
                        None => unknown = true,
                    }
                }
                if !hit && unknown {
                    return None;
                }
                hit != *negated
            }
            Op::Range { negated, from, to } => {
                let (v, a, b) = (l.num()?, from.value.num()?, to.value.num()?);
                let inside = if matches!(l, Value::Time(_)) {
                    // 시작 포함, 끝 제외. 시작이 끝보다 늦으면 자정을 넘는다.
                    if a <= b { v >= a && v < b } else { v >= a || v < b }
                } else if *negated {
                    // 밖에 있던 것이 안으로 들어오려면 여유 폭만큼 더 들어와야 한다.
                    v >= a + h && v <= b - h
                } else {
                    v >= a - h && v <= b + h
                };
                inside != *negated
            }
            Op::Contains(r) => match (l, resolve(r, snap)?) {
                (Value::Set(s), Value::Str(x)) => s.contains(&x),
                _ => return None,
            },
            Op::Matches(p) => match l {
                Value::Str(s) => glob(p, &s),
                _ => return None,
            },
        })
    }

    fn currents(&self, snap: &dyn Snapshot) -> Vec<(String, Option<String>)> {
        let mut out = Vec::new();
        let mut add = |o: &Operand| {
            if let Operand::Signal { id, .. } = o {
                out.push((id.clone(), snap.value(id).map(|v| v.to_string())));
            }
        };
        add(&self.left);
        match &self.op {
            Op::Cmp(_, o) | Op::Contains(o) => add(o),
            Op::In { items, .. } => items.iter().for_each(add),
            _ => {}
        }
        out
    }
}

impl Expr {
    /// 모든 부분을 평가한다. 히스테리시스 상태가 어긋나지 않게 중간에 멈추지 않는다.
    pub fn eval(&self, snap: &dyn Snapshot, hyst: &dyn Fn(&str) -> f64, state: &mut TestState) -> Option<bool> {
        match self {
            Expr::Or(v) => fold(v.iter().map(|e| e.eval(snap, hyst, state)).collect(), true),
            Expr::And(v) => fold(v.iter().map(|e| e.eval(snap, hyst, state)).collect(), false),
            Expr::Not(e) => e.eval(snap, hyst, state).map(|b| !b),
            Expr::Test(t) => {
                let r = t.eval(snap, hyst, state.was(t.index));
                state.set(t.index, r == Some(true));
                r
            }
        }
    }

    pub fn explain(&self, snap: &dyn Snapshot, hyst: &dyn Fn(&str) -> f64, state: &TestState) -> Explain {
        let group = |node, v: &[Expr], any| {
            let children: Vec<_> = v.iter().map(|e| e.explain(snap, hyst, state)).collect();
            let result = fold(children.iter().map(|c| c.result).collect(), any);
            Explain { node, text: self.to_string(), result, current: vec![], children }
        };
        match self {
            Expr::Or(v) => group("or", v, true),
            Expr::And(v) => group("and", v, false),
            Expr::Not(e) => {
                let c = e.explain(snap, hyst, state);
                let result = c.result.map(|b| !b);
                Explain { node: "not", text: self.to_string(), result, current: vec![], children: vec![c] }
            }
            Expr::Test(t) => Explain {
                node: "test",
                text: t.to_string(),
                result: t.eval(snap, hyst, state.was(t.index)),
                current: t.currents(snap),
                children: vec![],
            },
        }
    }
}

/// `any`이면 or, 아니면 and. 모름은 결과를 정할 수 없을 때만 남는다.
fn fold(v: Vec<Option<bool>>, any: bool) -> Option<bool> {
    if v.contains(&Some(any)) {
        Some(any)
    } else if v.contains(&None) {
        None
    } else {
        Some(!any)
    }
}
