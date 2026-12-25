//! 구역 모델: 배정 + 임시 덮어쓰기 + 드러냄 상태 → 적용할 모습 (specs/03 §8.1). 순수 계산만 한다.

use std::collections::BTreeMap;

use x_pal::{BarPlan, BarSnapshot, ItemKey, Zone};

use crate::config::{Config, Mode};

/// 드러난 구역.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Revealed {
    pub hidden: bool,
    pub always: bool,
}

pub struct Inputs<'a> {
    pub snap: &'a BarSnapshot,
    pub cfg: &'a Config,
    /// 임시 덮어쓰기: 참이면 표시, 거짓이면 숨김 (FR-MNB-070).
    pub overrides: &'a BTreeMap<ItemKey, bool>,
    /// 덮어쓰기 때문에 옮긴 항목의 원래 구역 (단순 모드에서는 위치가 곧 배정이라 따로 기억한다).
    pub home: &'a BTreeMap<ItemKey, Zone>,
    pub revealed: Revealed,
    /// 클릭 대행 때문에 잠시 드러낸 항목.
    pub temp: Option<&'a ItemKey>,
    /// 백엔드가 항목을 옮길 수 있는가.
    pub reorder: bool,
    /// 백엔드가 항목마다 따로 숨길 수 있는가.
    pub per_item: bool,
    /// 이번 한 번 적용할 순서 (편집기에서 옮겼을 때).
    pub order: Option<&'a [ItemKey]>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    /// 항목마다의 유효 구역. 잠긴 항목은 언제나 표시.
    pub zones: BTreeMap<ItemKey, Zone>,
    pub plan: BarPlan,
}

/// 덮어쓰기를 빼고 본 구역.
pub fn base_zone(cfg: &Config, key: &ItemKey, physical: Zone, can_assign: bool) -> Zone {
    match cfg.mode {
        // 단순 모드에는 항상 숨김이 없다.
        Mode::Simple if physical == Zone::Shown => Zone::Shown,
        Mode::Simple => Zone::Hidden,
        Mode::Sections if can_assign => cfg.assigned(key).map(|a| a.zone).unwrap_or(cfg.new_item),
        Mode::Sections => physical,
    }
}

pub fn resolve(i: &Inputs<'_>) -> Resolved {
    let can_assign = i.reorder || i.per_item;
    let mut zones = BTreeMap::new();
    for it in &i.snap.items {
        let zone = if it.locked {
            Zone::Shown
        } else {
            let physical = i.home.get(&it.key).copied().unwrap_or(it.zone);
            let base = base_zone(i.cfg, &it.key, physical, can_assign);
            match i.overrides.get(&it.key).filter(|_| can_assign) {
                Some(true) => Zone::Shown,
                Some(false) if base == Zone::Shown => Zone::Hidden,
                _ => base,
            }
        };
        zones.insert(it.key.clone(), zone);
    }
    let hide = i
        .snap
        .items
        .iter()
        .filter(|it| match zones[&it.key] {
            Zone::Shown => false,
            Zone::Hidden => !i.revealed.hidden,
            Zone::AlwaysHidden => !i.revealed.always,
        })
        .filter(|it| i.temp != Some(&it.key))
        .map(|it| it.key.clone())
        .collect();
    let layout = i.reorder.then(|| layout(i, &zones)).flatten();
    let plan = BarPlan { divider: true, always_divider: i.cfg.mode == Mode::Sections, hide, layout };
    Resolved { zones, plan }
}

/// 옮길 필요가 있으면 새 배치. 이미 맞으면 `None`이라 메뉴바를 건드리지 않는다.
fn layout(i: &Inputs<'_>, zones: &BTreeMap<ItemKey, Zone>) -> Option<Vec<(ItemKey, Zone)>> {
    let movable: Vec<_> = i.snap.items.iter().filter(|it| !it.locked).collect();
    let rank = |k: &ItemKey| -> usize {
        if let Some(o) = i.order {
            return o.iter().position(|x| x == k).unwrap_or(usize::MAX);
        }
        if i.cfg.pin_order {
            return i.cfg.assigned(k).and_then(|a| a.position).map(|p| p as usize).unwrap_or(usize::MAX);
        }
        usize::MAX
    };
    let mut want: Vec<(ItemKey, Zone)> = movable.iter().map(|it| (it.key.clone(), zones[&it.key])).collect();
    // 안정 정렬: 순서가 정해지지 않은 항목은 지금 순서를 지킨다.
    want.sort_by_key(|(k, z)| (*z, rank(k)));
    let same = want.iter().zip(&movable).all(|((k, z), it)| *k == it.key && *z == it.zone);
    (!same).then_some(want)
}

/// 메뉴바가 이미 이 모습인가.
pub fn satisfied(snap: &BarSnapshot, plan: &BarPlan) -> bool {
    plan.layout.is_none()
        && snap.divider == plan.divider
        && snap.always_divider == plan.always_divider
        && snap.items.iter().all(|i| !i.visible || !plan.hide.contains(&i.key))
}

/// 편집기에서 `key`를 `zone`의 `index`번째에 놓은 뒤의 그 구역 순서.
pub fn place(current: &[ItemKey], key: &ItemKey, index: usize) -> Vec<ItemKey> {
    let mut v: Vec<ItemKey> = current.iter().filter(|k| *k != key).cloned().collect();
    v.insert(index.min(v.len()), key.clone());
    v
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use x_pal::{BarItem, Rect};

    use super::*;
    use crate::config::Assignment;

    fn cfg(mode: Mode) -> Config {
        Config { mode, ..Config::parse(&toml::Value::Table(toml::Table::new())) }
    }

    fn item(n: usize, zone: Zone, locked: bool) -> BarItem {
        BarItem {
            key: ItemKey::new(format!("app{n}"), "0"),
            app_name: String::new(),
            title: None,
            frame: Rect::new(n as i32 * 10, 0, 10, 24),
            zone,
            visible: true,
            locked,
            stable: true,
        }
    }

    fn inputs<'a>(
        snap: &'a BarSnapshot,
        cfg: &'a Config,
        ov: &'a BTreeMap<ItemKey, bool>,
        home: &'a BTreeMap<ItemKey, Zone>,
    ) -> Inputs<'a> {
        Inputs {
            snap,
            cfg,
            overrides: ov,
            home,
            revealed: Revealed::default(),
            temp: None,
            reorder: true,
            per_item: false,
            order: None,
        }
    }

    #[test]
    fn fr_mnb_021_simple_mode_uses_divider_position() {
        let snap = BarSnapshot {
            items: vec![item(0, Zone::Hidden, false), item(1, Zone::Shown, false)],
            ..Default::default()
        };
        let (c, ov, home) = (cfg(Mode::Simple), BTreeMap::new(), BTreeMap::new());
        let r = resolve(&inputs(&snap, &c, &ov, &home));
        assert_eq!(r.plan.hide, [ItemKey::new("app0", "0")]);
        assert_eq!(r.plan.layout, None, "사용자가 정한 배치를 건드리지 않는다");
        assert!(r.plan.divider && !r.plan.always_divider);
    }

    #[test]
    fn fr_mnb_022_always_hidden_needs_its_own_reveal() {
        let snap = BarSnapshot { items: vec![item(0, Zone::AlwaysHidden, false)], ..Default::default() };
        let mut c = cfg(Mode::Sections);
        c.items.push(Assignment { key: ItemKey::new("app0", "0"), zone: Zone::AlwaysHidden, position: None });
        let (ov, home) = (BTreeMap::new(), BTreeMap::new());
        let mut i = inputs(&snap, &c, &ov, &home);
        i.revealed.hidden = true;
        assert_eq!(resolve(&i).plan.hide.len(), 1, "일반 드러내기로는 안 나온다");
        i.revealed.always = true;
        assert!(resolve(&i).plan.hide.is_empty());
    }

    fn zone() -> impl Strategy<Value = Zone> {
        prop_oneof![Just(Zone::Shown), Just(Zone::Hidden), Just(Zone::AlwaysHidden)]
    }

    proptest! {
        /// 어떤 배정·덮어쓰기·드러냄에서도: 잠긴 항목은 숨기지 않고, 배치는 옮길 수 있는 항목의 순열이며,
        /// 배치를 적용한 뒤 다시 계산하면 더 옮길 것이 없다.
        #[test]
        fn fr_mnb_020_plan_is_consistent(
            items in prop::collection::vec((zone(), any::<bool>(), prop::option::of(zone()), prop::option::of(any::<bool>()), prop::option::of(0u32..9)), 0..14),
            sections in any::<bool>(), pin in any::<bool>(), hidden in any::<bool>(), always in any::<bool>(),
        ) {
            let snap = BarSnapshot { items: items.iter().enumerate().map(|(n, x)| item(n, x.0, x.1)).collect(), ..Default::default() };
            let mut c = cfg(if sections { Mode::Sections } else { Mode::Simple });
            c.pin_order = pin;
            let mut ov = BTreeMap::new();
            for (n, x) in items.iter().enumerate() {
                let key = ItemKey::new(format!("app{n}"), "0");
                if let Some(z) = x.2 { c.items.push(Assignment { key: key.clone(), zone: z, position: x.4 }); }
                if let Some(o) = x.3 { ov.insert(key, o); }
            }
            let home = snap.items.iter().map(|i| (i.key.clone(), i.zone)).collect();
            let mut i = inputs(&snap, &c, &ov, &home);
            i.revealed = Revealed { hidden, always };
            let r = resolve(&i);
            for it in &snap.items {
                let hides = r.plan.hide.contains(&it.key);
                prop_assert!(!(it.locked && hides));
                let expect = match r.zones[&it.key] { Zone::Shown => false, Zone::Hidden => !hidden, Zone::AlwaysHidden => !always };
                prop_assert_eq!(hides, expect);
            }
            if let Some(l) = &r.plan.layout {
                let mut a: Vec<_> = l.iter().map(|x| x.0.clone()).collect();
                let mut b: Vec<_> = snap.items.iter().filter(|i| !i.locked).map(|i| i.key.clone()).collect();
                prop_assert!(l.windows(2).all(|w| w[0].1 <= w[1].1));
                let next = BarSnapshot { items: l.iter().map(|(k, z)| {
                    let old = snap.items.iter().find(|i| i.key == *k).unwrap();
                    BarItem { zone: *z, ..old.clone() }
                }).collect(), ..Default::default() };
                let mut j = inputs(&next, &c, &ov, &home);
                j.revealed = i.revealed;
                prop_assert_eq!(resolve(&j).plan.layout, None);
                a.sort(); b.sort();
                prop_assert_eq!(a, b);
            }
        }

        #[test]
        fn fr_mnb_056_place_keeps_every_item(n in 1usize..8, at in 0usize..12, pick in 0usize..8) {
            let v: Vec<_> = (0..n).map(|i| ItemKey::new(format!("a{i}"), "0")).collect();
            let key = v[pick % n].clone();
            let out = place(&v, &key, at);
            prop_assert_eq!(out.len(), n);
            prop_assert_eq!(out.iter().position(|k| *k == key), Some(at.min(n - 1)));
        }
    }
}
