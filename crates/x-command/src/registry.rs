//! 커맨드 레지스트리 (FR-CMD-001–004). 모듈을 로드하지 않고 매니페스트만으로 전체 목록을 안다.

use std::collections::{BTreeMap, BTreeSet};

use x_core::{CommandId, CommandSpec, Grade, ModuleManifest};
use x_pal::OsKind;

#[derive(Clone, Debug)]
pub struct RegistryEntry {
    pub spec: CommandSpec,
    pub module: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct Registry {
    entries: BTreeMap<CommandId, RegistryEntry>,
    /// 이 기기에 하드웨어가 없어 숨긴 커맨드 (모듈별).
    absent: BTreeMap<String, BTreeSet<CommandId>>,
}

impl Registry {
    pub fn from_manifests(manifests: &[ModuleManifest]) -> Self {
        let mut entries = BTreeMap::new();
        for m in manifests {
            for c in &m.commands {
                debug_assert!(x_core::CommandId::is_valid(c.id.as_str()), "{}", c.id);
                debug_assert_eq!(c.id.module(), m.id, "커맨드 {}는 모듈 {} 접두를 가져야 한다", c.id, m.id);
                entries.insert(c.id.clone(), RegistryEntry { spec: c.clone(), module: m.id });
            }
        }
        Self { entries, absent: BTreeMap::new() }
    }

    /// 사용자 커맨드(프리셋·매크로)를 통째로 바꾼다.
    pub fn set_user(&mut self, specs: Vec<CommandSpec>) {
        self.replace_user(specs, |id| !id.starts_with("user.script."));
    }

    /// 스크립트 커맨드를 통째로 바꾼다.
    pub fn set_scripts(&mut self, specs: Vec<CommandSpec>) {
        self.replace_user(specs, |id| id.starts_with("user.script."));
    }

    fn replace_user(&mut self, specs: Vec<CommandSpec>, old: impl Fn(&str) -> bool) {
        self.entries.retain(|id, e| e.module != crate::USER_MODULE || !old(id.as_str()));
        for spec in specs {
            self.entries.insert(spec.id.clone(), RegistryEntry { spec, module: crate::USER_MODULE });
        }
    }

    /// 확장이 선언한 커맨드를 통째로 바꾼다.
    pub fn set_extensions(&mut self, specs: Vec<CommandSpec>) {
        self.entries.retain(|_, e| e.module != crate::EXT_MODULE);
        for spec in specs.into_iter().filter(|s| s.id.module() == crate::EXT_MODULE) {
            self.entries.insert(spec.id.clone(), RegistryEntry { spec, module: crate::EXT_MODULE });
        }
    }

    pub fn get(&self, id: &CommandId) -> Option<&RegistryEntry> {
        self.entries.get(id)
    }

    pub fn all(&self) -> impl Iterator<Item = &RegistryEntry> {
        self.entries.values()
    }

    /// 현재 OS에서 보이는 커맨드 (FR-CMD-004: `X` 등급은 나타나지 않는다).
    pub fn visible(&self, os: OsKind) -> impl Iterator<Item = &RegistryEntry> {
        self.entries.values().filter(move |e| {
            e.spec.availability.grade(os) != Grade::X
                && !e.spec.hidden
                && !self.absent.values().any(|a| a.contains(&e.spec.id))
        })
    }

    /// 하드웨어가 없는 기기에서 커맨드를 목록에서 뺀다 (FR-PWR-036). 직접 부르면 모듈이 이유를 돌려준다.
    pub fn set_absent(&mut self, module: &str, ids: Vec<CommandId>) {
        self.absent.insert(module.to_string(), ids.into_iter().collect());
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
