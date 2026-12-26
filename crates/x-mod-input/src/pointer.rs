//! OS 포인터 설정의 적용과 복원 (FR-INP-040–045).
//!
//! 바꾸기 전에 원래 값을 복구 장부에 적는다. 장부의 종류는 전체가 [`LEDGER_POINTER`], 장치마다
//! `pointer:<장치>`, 사용자 곡선이 `pointer.curve`다. 장부만으로 모두 되돌릴 수 있다.

use x_core::store::Ledger;
use x_pal::{PalError, PalResult, Platform, PointerValues};

use crate::{LEDGER_POINTER, MODULE_ID};

const DEVICE_PREFIX: &str = "pointer:";
const LEDGER_CURVE: &str = "pointer.curve";
const EMPTY: PointerValues = PointerValues { speed: None, acceleration: None };

/// 적용할 값. 비어 있는 항목은 "OS 그대로"다.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PointerPlan {
    pub global: PointerValues,
    /// 전체 값과 다른 장치만.
    pub devices: Vec<(String, PointerValues)>,
    pub curve: Option<Vec<(f64, f64)>>,
}

fn originals(ledger: &dyn Ledger) -> Vec<(String, PointerValues)> {
    ledger
        .entries(MODULE_ID)
        .into_iter()
        .filter(|e| e.kind == LEDGER_POINTER || e.kind.starts_with(DEVICE_PREFIX))
        .filter_map(|e| Some((e.kind, serde_json::from_value(e.original).ok()?)))
        .collect()
}

fn record(ledger: &dyn Ledger, kind: &str, v: PointerValues) -> PalResult<()> {
    let v = serde_json::to_value(v).map_err(|e| PalError::Os(e.to_string()))?;
    ledger.record(MODULE_ID, kind, v).map_err(PalError::Os)
}

fn restore_device(p: &Platform, ledger: &dyn Ledger, kind: &str, original: PointerValues) -> PalResult<()> {
    match p.pointer.restore_device(&kind[DEVICE_PREFIX.len()..], original) {
        // 빠진 장치의 값은 장치와 함께 사라졌다.
        Ok(()) | Err(PalError::NotFound) => {
            ledger.clear(MODULE_ID, kind);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn clear_curve(p: &Platform, ledger: &dyn Ledger) -> PalResult<()> {
    if ledger.entries(MODULE_ID).iter().any(|e| e.kind == LEDGER_CURVE) {
        p.pointer.set_curve(None)?;
        ledger.clear(MODULE_ID, LEDGER_CURVE);
    }
    Ok(())
}

/// 장부의 원래 포인터 값으로 되돌리고 장부를 지운다 (FR-INP-045). 장부가 없으면 아무것도 안 한다.
/// 하나가 실패해도 나머지는 되돌리고, 실패한 것은 장부에 남긴다.
pub fn restore_pointer(p: &Platform, ledger: &dyn Ledger) -> PalResult<()> {
    let mut result = clear_curve(p, ledger);
    let all = originals(ledger);
    // 전체 값은 모든 장치에 쓰이므로 먼저, 장치별 값은 그 뒤에 되돌린다.
    if let Some((_, v)) = all.iter().find(|(k, _)| k == LEDGER_POINTER) {
        match p.pointer.restore(*v) {
            Ok(()) => ledger.clear(MODULE_ID, LEDGER_POINTER),
            Err(e) => result = result.and(Err(e)),
        }
    }
    for (kind, v) in all.iter().filter(|(k, _)| k != LEDGER_POINTER) {
        result = result.and(restore_device(p, ledger, kind, *v));
    }
    result
}

/// 포인터 설정을 적용한다. 이 OS에서 할 수 없어 건너뛴 것의 이유(문자열 키)를 돌려준다.
pub(crate) fn apply_pointer(p: &Platform, ledger: &dyn Ledger, plan: &PointerPlan) -> PalResult<Vec<String>> {
    if *plan == PointerPlan::default() {
        restore_pointer(p, ledger)?;
        return Ok(Vec::new());
    }
    p.pointer.capabilities().require()?;
    let mut notes = Vec::new();
    let mut skip = |e: PalError| match e {
        PalError::Unsupported { reason } => {
            notes.push(reason.key.clone());
            Ok(())
        }
        e => Err(e),
    };

    let known = originals(ledger);
    let original = |kind: &str| known.iter().find(|(k, _)| k == kind).map(|(_, v)| *v);
    let global_original = original(LEDGER_POINTER);

    // 1. 장치의 원래 값을 적는다. 전체 값을 바꾸면 장치 값도 바뀌므로 그 전에 한다.
    let mut devices = Vec::new();
    match p.pointer.device_capabilities().require() {
        Ok(()) => {
            for (id, want) in &plan.devices {
                let kind = format!("{DEVICE_PREFIX}{id}");
                let first = match original(&kind) {
                    Some(o) => o,
                    None => {
                        let current = match p.pointer.get_device(id) {
                            Ok(v) => v,
                            Err(PalError::NotFound) => continue,
                            Err(e) => return Err(e),
                        };
                        // 이미 바꾼 전체 값이 이 장치에도 들어가 있으면 지금 값은 원래 값이 아니다.
                        let o = match global_original {
                            Some(o) if p.pointer.get()? == current => o,
                            _ => current,
                        };
                        record(ledger, &kind, o)?;
                        o
                    }
                };
                devices.push((id, fill(*want, first)));
            }
        }
        Err(e) if !plan.devices.is_empty() => skip(e)?,
        Err(_) => {}
    }
    // 2. 더는 따로 정하지 않는 장치를 되돌린다.
    let mut dirty = false;
    for (kind, o) in known.iter().filter(|(k, _)| k.starts_with(DEVICE_PREFIX)) {
        if !plan.devices.iter().any(|(id, _)| kind[DEVICE_PREFIX.len()..] == *id) {
            restore_device(p, ledger, kind, *o)?;
            dirty = true;
        }
    }
    // 3. 전체 값.
    if plan.global == EMPTY {
        if let Some(o) = global_original {
            p.pointer.restore(o)?;
            ledger.clear(MODULE_ID, LEDGER_POINTER);
        }
    } else {
        let current = p.pointer.get()?;
        let first = match global_original {
            Some(o) => o,
            None => {
                record(ledger, LEDGER_POINTER, current)?;
                current
            }
        };
        let want = fill(plan.global, first);
        if want != current || dirty {
            p.pointer.set(want)?;
        }
    }
    // 4. 장치별 값은 전체 값 위에 덮는다.
    for (id, want) in devices {
        match p.pointer.get_device(id) {
            Ok(now) if now == want => {}
            Ok(_) => p.pointer.set_device(id, want)?,
            Err(PalError::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    // 5. 사용자 곡선 (FR-INP-044).
    match &plan.curve {
        None => clear_curve(p, ledger)?,
        Some(points) => match p.pointer.curve_capabilities().require() {
            Ok(()) => {
                ledger.record(MODULE_ID, LEDGER_CURVE, serde_json::Value::Null).map_err(PalError::Os)?;
                p.pointer.set_curve(Some(points))?;
            }
            Err(e) => skip(e)?,
        },
    }
    Ok(notes)
}

fn fill(want: PointerValues, original: PointerValues) -> PointerValues {
    PointerValues { speed: want.speed.or(original.speed), acceleration: want.acceleration.or(original.acceleration) }
}
