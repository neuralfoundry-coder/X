//! `MenuBarItems`의 가짜 구현. 결함 주입: 항목 수 불일치, 표시 구역이 가려짐, 복원 무시, 적용 도중 죽음.

use std::collections::BTreeSet;

use x_pal::*;

use crate::Fake;

/// 가짜 메뉴바. 영구 상태를 바꾸는(더 까다로운) 백엔드를 흉내 낸다: 죽어도 숨긴 항목이 저절로 돌아오지 않는다.
#[derive(Default)]
pub struct BarWorld {
    pub items: Vec<BarItem>,
    pub divider: bool,
    pub always_divider: bool,
    /// 백엔드가 숨긴 항목.
    pub hidden: BTreeSet<ItemKey>,
    /// OS가 공간 부족으로 가린 항목.
    pub clipped: BTreeSet<ItemKey>,
    pub areas: Vec<BarArea>,
    pub spacing: Option<i32>,
    pub images: bool,
    pub buttons: Vec<ClickButton>,
    pub per_item: bool,
    pub os_version: [u32; 3],
    pub os_build: String,
    pub listeners: Vec<Listener<BarEvent>>,
    pub plans: Vec<BarPlan>,
    pub restores: u32,
    pub activated: Vec<(ItemKey, ClickButton)>,
    /// 활성화한 순간 항목이 보였는가.
    pub visible_when_activated: Vec<bool>,
    pub image_requests: u32,
    pub os_settings_opened: u32,
    // ── 결함 ──
    /// 적용할 때마다 항목 하나를 잃는다.
    pub lose_item_on_apply: bool,
    /// 적용하면 표시 구역 항목도 안 보인다.
    pub hide_everything_on_apply: bool,
    /// 구분선을 만들지 못한다.
    pub no_divider: bool,
    /// 이 횟수만큼 복원이 아무 일도 하지 않는다.
    pub ignore_restores: u32,
    /// 이 횟수째 적용 도중 오류로 끝난다 (절반만 적용).
    pub die_during_apply: Option<u32>,
}

impl BarWorld {
    fn shows(&self, k: &ItemKey) -> bool {
        !self.hidden.contains(k) && !self.clipped.contains(k)
    }
}

impl Fake {
    pub fn bar<R>(&self, f: impl FnOnce(&mut BarWorld) -> R) -> R {
        self.with(|w| f(&mut w.menubar))
    }

    /// 메뉴바를 채운다: (앱, 항목, 제목). 왼쪽부터이고 모두 표시 구역이다.
    pub fn set_bar_items(&self, items: &[(&str, &str, &str)]) {
        self.bar(|b| {
            b.os_version = [27, 2, 1];
            b.os_build = "26B131".into();
            b.buttons = vec![ClickButton::Left, ClickButton::Right, ClickButton::AltLeft];
            b.items = items
                .iter()
                .enumerate()
                .map(|(i, (app, item, title))| BarItem {
                    key: ItemKey::new(*app, *item),
                    app_name: app.rsplit('.').next().unwrap_or(app).to_string(),
                    title: (!title.is_empty()).then(|| title.to_string()),
                    frame: Rect::new(1000 + i as i32 * 30, 0, 30, 24),
                    zone: Zone::Shown,
                    visible: true,
                    locked: false,
                    stable: true,
                })
                .collect();
            b.areas = vec![BarArea {
                display: DisplayId("main".into()),
                frame: Rect::new(0, 0, 1920, 25),
                notch: None,
                menu_end: Some(400),
                free_width: None,
                visible: true,
                pointer: true,
            }];
        });
    }

    pub fn bar_visible(&self) -> Vec<String> {
        self.bar(|b| b.items.iter().filter(|i| b.shows(&i.key)).map(|i| i.key.to_string()).collect())
    }

    pub fn emit_bar(&self, ev: BarEvent) {
        // 콜백이 다시 가짜를 부를 수 있으므로 잠금을 놓고 부른다.
        let ls = self.bar(|b| std::mem::take(&mut b.listeners));
        for l in &ls {
            l(ev.clone());
        }
        self.bar(|b| {
            let mut ls = ls;
            ls.append(&mut b.listeners);
            b.listeners = ls;
        });
    }
}

impl MenuBarItems for Fake {
    fn capabilities(&self) -> Capability {
        if self.profile.os() == OsKind::Linux {
            return Capability::unsupported("pal.common.unsupported");
        }
        self.cap("menubar")
    }

    fn backend(&self) -> Backend {
        let all = MenuBarItems::capabilities(self);
        let cap = |name| if all.is_available() { self.cap(name) } else { all.clone() };
        let activate = match cap("menubar.activate") {
            Capability::Available(()) => Capability::Available(self.bar(|b| b.buttons.clone())),
            Capability::Blocked { reason, remedy } => Capability::Blocked { reason, remedy },
            Capability::Unsupported { reason } => Capability::Unsupported { reason },
        };
        let caps = BarCaps {
            hide: cap("menubar.hide"),
            enumerate: cap("menubar.enumerate"),
            reorder: cap("menubar.reorder"),
            activate,
            image: cap("menubar.image"),
            decorate: cap("menubar.decorate"),
            spacing: cap("menubar.spacing"),
            pointer: cap("menubar.pointer"),
        };
        let (os_version, os_build) = self.bar(|b| (b.os_version, b.os_build.clone()));
        Backend {
            id: if matches!(all, Capability::Unsupported { .. }) { "none" } else { "fake" }.into(),
            os_version,
            os_build,
            caps,
            volatile: false,
            private_api: false,
            per_item: self.bar(|b| b.per_item),
            moves_pointer: false,
        }
    }

    fn areas(&self) -> PalResult<Vec<BarArea>> {
        Ok(self.bar(|b| b.areas.clone()))
    }

    fn snapshot(&self) -> PalResult<BarSnapshot> {
        self.check("menubar")?;
        self.check("menubar.snapshot")?;
        Ok(self.bar(|b| BarSnapshot {
            items: b.items.iter().map(|i| BarItem { visible: b.shows(&i.key), ..i.clone() }).collect(),
            divider: b.divider,
            always_divider: b.always_divider,
        }))
    }

    fn apply(&self, plan: &BarPlan) -> PalResult<()> {
        self.check("menubar")?;
        self.check("menubar.apply")?;
        self.bar(|b| {
            b.plans.push(plan.clone());
            b.hidden = plan.hide.iter().cloned().collect();
            if let Some(n) = &mut b.die_during_apply {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    b.die_during_apply = None;
                    return Err(PalError::Os("died".into()));
                }
            }
            b.divider = plan.divider && !b.no_divider;
            b.always_divider = plan.always_divider && !b.no_divider;
            if let Some(layout) = &plan.layout {
                let mut next: Vec<BarItem> = layout
                    .iter()
                    .filter_map(|(k, z)| {
                        b.items.iter().find(|i| i.key == *k).map(|i| BarItem { zone: *z, ..i.clone() })
                    })
                    .collect();
                let moved: BTreeSet<_> = next.iter().map(|i| i.key.clone()).collect();
                next.reverse();
                for slot in b.items.iter_mut().filter(|i| moved.contains(&i.key)) {
                    *slot = next.pop().expect("옮긴 항목 수는 자리 수와 같다");
                }
            }
            if b.lose_item_on_apply {
                b.items.pop();
            }
            if b.hide_everything_on_apply {
                b.hidden = b.items.iter().map(|i| i.key.clone()).collect();
            }
            Ok(())
        })
    }

    fn restore(&self, original: &BarOriginal) -> PalResult<()> {
        self.check("menubar.restore")?;
        self.bar(|b| {
            b.restores += 1;
            if b.ignore_restores > 0 {
                b.ignore_restores -= 1;
                return;
            }
            b.divider = false;
            b.always_divider = false;
            b.hidden = original.hidden.iter().filter(|k| !b.clipped.contains(k)).cloned().collect();
            let pos = |k: &ItemKey| original.order.iter().position(|o| o == k).unwrap_or(usize::MAX);
            b.items.sort_by_key(|i| pos(&i.key));
        });
        Ok(())
    }

    fn activate(&self, key: &ItemKey, button: ClickButton) -> PalResult<()> {
        self.check("menubar.activate")?;
        self.bar(|b| {
            if !b.items.iter().any(|i| i.key == *key) {
                return Err(PalError::NotFound);
            }
            let v = b.shows(key);
            b.visible_when_activated.push(v);
            b.activated.push((key.clone(), button));
            Ok(())
        })
    }

    fn image(&self, _: &ItemKey) -> PalResult<Vec<u8>> {
        self.check("menubar.image")?;
        self.bar(|b| {
            b.image_requests += 1;
            if b.images { Ok(vec![0x89, b'P', b'N', b'G']) } else { Err(PalError::NotFound) }
        })
    }

    fn spacing(&self) -> PalResult<Option<i32>> {
        self.check("menubar.spacing")?;
        Ok(self.bar(|b| b.spacing))
    }

    fn set_spacing(&self, pt: Option<i32>) -> PalResult<()> {
        self.check("menubar.spacing")?;
        self.bar(|b| b.spacing = pt);
        Ok(())
    }

    fn open_os_settings(&self) -> PalResult<()> {
        self.check("menubar.os_settings")?;
        self.bar(|b| b.os_settings_opened += 1);
        Ok(())
    }

    fn watch(&self, f: Listener<BarEvent>) {
        self.bar(|b| b.listeners.push(f));
    }
}
