//! 설정 (specs/04 §6).

use serde::Deserialize;
use x_ipc::archive::{CreateFormat, Limits, Normalize, Preset};

/// 이름이 겹칠 때의 정책 (FR-ARC-015).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Conflict {
    #[default]
    Ask,
    Overwrite,
    Skip,
    Rename,
}

impl Conflict {
    pub fn from_id(s: &str) -> Option<Self> {
        Some(match s {
            "ask" => Self::Ask,
            "overwrite" => Self::Overwrite,
            "skip" => Self::Skip,
            "rename" => Self::Rename,
            _ => return None,
        })
    }

    /// 물을 수 없는 표면에서의 정책. 덮어쓰기는 인자로 명시했을 때만 한다 (specs/04 §5).
    pub fn effective(arg: Option<Self>, configured: Self, interactive: bool) -> Self {
        match (arg, interactive) {
            (Some(Self::Ask), false) => Self::Rename,
            (Some(c), _) => c,
            (None, true) => configured,
            (None, false) if matches!(configured, Self::Ask | Self::Overwrite) => Self::Rename,
            (None, false) => configured,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Config {
    pub open_action: OpenAction,
    pub max_parallel_jobs: Jobs,
    pub extract: Extract,
    pub create: Create,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenAction {
    #[default]
    Smart,
    Browse,
    Here,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Jobs(pub u32);

impl Default for Jobs {
    fn default() -> Self {
        Self(2)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Extract {
    pub conflict: Conflict,
    pub open_after: bool,
    pub delete_source: bool,
    pub normalize: String,
    pub preview_max_mb: u64,
    pub offer_keychain: bool,
    pub auto_try_passwords: bool,
    pub limits: LimitsConfig,
}

impl Default for Extract {
    fn default() -> Self {
        Self {
            conflict: Conflict::Ask,
            open_after: false,
            delete_source: false,
            normalize: "auto".into(),
            preview_max_mb: 100,
            offer_keychain: true,
            auto_try_passwords: true,
            limits: LimitsConfig::default(),
        }
    }
}

impl Extract {
    /// `auto`는 세 OS 모두 NFC다. APFS는 두 형태를 같은 이름으로 본다.
    pub fn normalize(&self) -> Normalize {
        match self.normalize.as_str() {
            "nfd" => Normalize::Nfd,
            "keep" => Normalize::Keep,
            _ => Normalize::Nfc,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LimitsConfig {
    pub ratio: u64,
    pub ratio_min_gb: u64,
    pub size_gb: u64,
    pub entries: u64,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self { ratio: 200, ratio_min_gb: 1, size_gb: 50, entries: 1_000_000 }
    }
}

impl From<LimitsConfig> for Limits {
    fn from(c: LimitsConfig) -> Self {
        let gb = |n: u64| n.saturating_mul(1 << 30);
        Limits { ratio: c.ratio, ratio_min_bytes: gb(c.ratio_min_gb), size_bytes: gb(c.size_gb), entries: c.entries }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Create {
    pub format: String,
    pub preset: String,
    pub threads: u32,
    pub normalize: String,
    pub exclude: Vec<String>,
    pub store_compressed: bool,
    pub solid: bool,
    pub encrypt_names: bool,
    pub split_mb: u64,
    pub follow_symlinks: bool,
}

impl Default for Create {
    fn default() -> Self {
        Self {
            format: "zip".into(),
            preset: "normal".into(),
            threads: 0,
            normalize: "nfc".into(),
            exclude: vec![".DS_Store".into(), "__MACOSX".into()],
            store_compressed: true,
            solid: true,
            encrypt_names: true,
            split_mb: 0,
            follow_symlinks: false,
        }
    }
}

impl Create {
    pub fn format(&self) -> CreateFormat {
        CreateFormat::from_id(&self.format).unwrap_or(CreateFormat::Zip)
    }
    pub fn preset(&self) -> Preset {
        Preset::from_id(&self.preset).unwrap_or_default()
    }
    pub fn normalize(&self) -> Normalize {
        if self.normalize == "keep" { Normalize::Keep } else { Normalize::Nfc }
    }
    /// 저전력이면 절반 (FR-ARC-043).
    pub fn threads(&self, low_power: bool) -> u32 {
        let all = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
        let n = if self.threads == 0 { all } else { self.threads.min(256) };
        if low_power { (n / 2).max(1) } else { n }
    }
}

impl Config {
    pub fn parse(v: &toml::Value) -> Self {
        v.clone().try_into().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "압축 설정을 읽지 못해 기본값을 쓴다");
            Self::default()
        })
    }

    pub fn parallel(&self) -> usize {
        self.max_parallel_jobs.0.clamp(1, 8) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_arc_015_conflict_policy_per_surface() {
        use Conflict::*;
        for (arg, cfg, interactive, want) in [
            (None, Ask, true, Ask),
            (None, Ask, false, Rename),
            (None, Overwrite, true, Overwrite),
            (None, Overwrite, false, Rename),
            (Some(Overwrite), Ask, false, Overwrite),
            (Some(Ask), Skip, false, Rename),
            (None, Skip, false, Skip),
        ] {
            assert_eq!(Conflict::effective(arg, cfg, interactive), want);
        }
    }

    #[test]
    fn fr_arc_043_low_power_halves_threads() {
        let c = Create { threads: 8, ..Create::default() };
        assert_eq!((c.threads(false), c.threads(true)), (8, 4));
        assert_eq!(Create { threads: 1, ..Create::default() }.threads(true), 1);
        assert!(Create::default().threads(false) >= 1);
    }
}
