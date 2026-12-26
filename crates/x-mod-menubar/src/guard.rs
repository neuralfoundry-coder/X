//! 복원 가드 (specs/03 §8.5). 모듈 상태를 쓰지 않고 복구 장부와 PAL만으로 되돌린다.
//!
//! 장부 종류:
//! - `arrangement`: 손대기 전의 순서와 보이지 않던 항목. 모듈을 멈추거나 재시작하면 되돌리고 지운다.
//! - `spacing`: 항목 간격의 원래 값. 다시 로그인해야 반영되므로 종료·크래시로는 되돌리지 않고
//!   모듈을 끄거나 지울 때, 또는 설정을 기본값으로 돌릴 때 되돌린다.

use serde_json::json;
use x_core::store::{Ledger, StateStore};
use x_core::{RecoveryContext, RecoveryReason};
use x_pal::{Backend, BarOriginal, BarPlan, BarSnapshot, ItemKey, MenuBarItems, PalError};

use crate::MODULE_ID;

pub const ARRANGEMENT: &str = "arrangement";
pub const SPACING: &str = "spacing";
/// 상태 저장소: 적용 중 표식. 남아 있으면 적용 도중에 죽은 것이다.
pub const APPLYING: &str = "applying";
/// 상태 저장소: X가 숨기는 항목. 되돌린 뒤 이것들이 보이는지 확인한다.
pub const HIDDEN: &str = "hidden";
/// 상태 저장소: 사용자가 다시 적용할 때까지 멈춘 이유 (`user` | `crash`).
pub const HOLD: &str = "hold";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyError {
    /// 적용 전후 항목 수가 다르다.
    ItemCount,
    /// X 구분선이 계획과 다르다.
    Divider,
    /// 표시 구역 항목이 보이지 않는다.
    ShownItemMissing,
}

#[derive(Debug)]
pub enum ApplyError {
    /// 장부에 적지 못해 아무것도 바꾸지 않았다.
    Journal,
    Pal(PalError),
    Verify(VerifyError),
}

/// 적용 결과 검증 (FR-MNB-083). 적용 전부터 안 보이던 항목은 X가 숨겼거나 OS가 가린 것이라
/// 드러낼 자리가 모자랄 수 있다. 보이던 것이 사라졌을 때만 실패로 본다.
pub fn verify(before: &BarSnapshot, plan: &BarPlan, after: &BarSnapshot) -> Result<(), VerifyError> {
    if before.items.len() != after.items.len() {
        return Err(VerifyError::ItemCount);
    }
    if after.divider != plan.divider || after.always_divider != plan.always_divider {
        return Err(VerifyError::Divider);
    }
    let was_visible = |k: &ItemKey| before.items.iter().any(|b| b.key == *k && b.visible);
    if after.items.iter().any(|i| !i.visible && !plan.hide.contains(&i.key) && was_visible(&i.key)) {
        return Err(VerifyError::ShownItemMissing);
    }
    Ok(())
}

/// 바꾸기 전에 원래 모습과 바꿀 내용을 적는다 (FR-MNB-080).
pub fn journal(
    ledger: &dyn Ledger,
    state: &dyn StateStore,
    b: &Backend,
    before: &BarSnapshot,
    plan: &BarPlan,
) -> Result<(), ApplyError> {
    let original = BarOriginal {
        order: before.items.iter().map(|i| i.key.clone()).collect(),
        hidden: before.items.iter().filter(|i| !i.visible).map(|i| i.key.clone()).collect(),
        backend: b.id.clone(),
        os_build: b.os_build.clone(),
    };
    let value = serde_json::to_value(original).map_err(|_| ApplyError::Journal)?;
    ledger.record(MODULE_ID, ARRANGEMENT, value).map_err(|_| ApplyError::Journal)?;
    state.set(MODULE_ID, HIDDEN, json!(plan.hide));
    state.set(MODULE_ID, APPLYING, json!(true));
    Ok(())
}

/// 적고 → 바꾸고 → 확인한다. 실패하면 곧바로 되돌린다.
pub fn apply(
    p: &dyn MenuBarItems,
    ledger: &dyn Ledger,
    state: &dyn StateStore,
    b: &Backend,
    before: &BarSnapshot,
    plan: &BarPlan,
) -> Result<BarSnapshot, ApplyError> {
    journal(ledger, state, b, before, plan)?;
    let attempt = |before: &BarSnapshot| -> Result<BarSnapshot, ApplyError> {
        p.apply(plan).map_err(ApplyError::Pal)?;
        let after = p.snapshot().map_err(ApplyError::Pal)?;
        verify(before, plan, &after).map_err(ApplyError::Verify)?;
        Ok(after)
    };
    let mut r = attempt(before);
    if matches!(r, Err(ApplyError::Verify(VerifyError::ItemCount))) {
        // 적용하는 사이에 앱이 켜지거나 꺼졌을 수 있다. 새 목록으로 한 번만 다시 본다.
        if let Ok(now) = p.snapshot() {
            r = attempt(&now);
        }
    }
    if r.is_err() {
        let _ = restore(p, ledger, state);
    }
    state.remove(MODULE_ID, APPLYING);
    r
}

/// 모든 항목을 보이게 하고 구분선을 없앤다 (FR-MNB-081). 되돌릴 것이 없으면 거짓.
pub fn restore(p: &dyn MenuBarItems, ledger: &dyn Ledger, state: &dyn StateStore) -> Result<bool, PalError> {
    let Some(entry) = ledger.entries(MODULE_ID).into_iter().find(|e| e.kind == ARRANGEMENT) else { return Ok(false) };
    let original: BarOriginal = serde_json::from_value(entry.original).unwrap_or_default();
    let mut must_show: Vec<ItemKey> =
        state.get(MODULE_ID, HIDDEN).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    must_show.retain(|k| !original.hidden.contains(k));
    force_show(p, &original, &must_show)?;
    ledger.clear(MODULE_ID, ARRANGEMENT);
    state.remove(MODULE_ID, HIDDEN);
    state.remove(MODULE_ID, APPLYING);
    Ok(true)
}

/// 되돌리고 확인한다. 두 번 안 되면 구분선 제거만이라도 한다 (§8.5 복원 실패).
fn force_show(p: &dyn MenuBarItems, original: &BarOriginal, must_show: &[ItemKey]) -> Result<(), PalError> {
    let mut last = PalError::Os("restore".into());
    for o in [original, original, &BarOriginal::default()] {
        match p.restore(o).and_then(|_| p.snapshot()) {
            Ok(s) => {
                let shown = s.items.iter().all(|i| i.visible || !must_show.contains(&i.key));
                if !s.divider && !s.always_divider && shown {
                    return Ok(());
                }
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// 항목 간격을 바꾼다 (FR-MNB-064). `None`이면 원래 값으로 돌리고 장부를 지운다.
pub fn set_spacing(p: &dyn MenuBarItems, ledger: &dyn Ledger, pt: Option<i32>) -> Result<bool, ApplyError> {
    let recorded = ledger.entries(MODULE_ID).into_iter().find(|e| e.kind == SPACING);
    match (pt, recorded) {
        (Some(v), _) => {
            let now = p.spacing().map_err(ApplyError::Pal)?;
            if now == Some(v) {
                return Ok(false);
            }
            ledger.record(MODULE_ID, SPACING, json!(now)).map_err(|_| ApplyError::Journal)?;
            p.set_spacing(Some(v)).map_err(ApplyError::Pal)?;
            Ok(true)
        }
        (None, Some(e)) => {
            p.set_spacing(serde_json::from_value(e.original).unwrap_or(None)).map_err(ApplyError::Pal)?;
            ledger.clear(MODULE_ID, SPACING);
            Ok(true)
        }
        (None, None) => Ok(false),
    }
}

/// 비상: 모듈이 꺼져 있어도, 안전 모드에서도 모두 보이게 하고 멈춘다 (FR-MNB-082).
pub fn show_all(p: &dyn MenuBarItems, ledger: &dyn Ledger, state: &dyn StateStore) -> Result<(), PalError> {
    // 되돌리기에 실패해도 다시 숨기지는 않도록 먼저 멈춘다.
    state.set(MODULE_ID, HOLD, json!("user"));
    if !restore(p, ledger, state)? && p.backend().caps.hide.is_available() {
        // 장부가 없어도 구분선이 남아 있을 수 있다.
        force_show(p, &BarOriginal::default(), &[])?;
    }
    Ok(())
}

pub fn recover(ctx: &RecoveryContext, reason: RecoveryReason) -> Result<(), PalError> {
    let (p, ledger, state) = (ctx.platform.menubar.as_ref(), ctx.ledger.as_ref(), ctx.state.as_ref());
    if matches!(reason, RecoveryReason::CrashRestart | RecoveryReason::SafeMode)
        && state.get(MODULE_ID, APPLYING).is_some()
    {
        // 적용하다가 죽었다. 원인이 이 모듈일 수 있으므로 사용자가 부를 때까지 다시 적용하지 않는다.
        state.set(MODULE_ID, HOLD, json!("crash"));
    }
    restore(p, ledger, state)?;
    if !matches!(reason, RecoveryReason::CrashRestart | RecoveryReason::SafeMode) {
        set_spacing(p, ledger, None).map_err(|e| match e {
            ApplyError::Pal(e) => e,
            _ => PalError::Os("ledger".into()),
        })?;
    }
    Ok(())
}
