//! `[launcher]` 설정 (specs/01 §6). 기본값은 명세와 같다.

use std::time::Duration;

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    pub enabled: bool,
    pub palette: PaletteCfg,
    pub search: SearchCfg,
    pub sources: SourcesCfg,
    pub files: FilesCfg,
    pub clipboard: ClipboardCfg,
    pub snippets: SnippetsCfg,
    pub calculator: CalculatorCfg,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            palette: PaletteCfg::default(),
            search: SearchCfg::default(),
            sources: SourcesCfg::default(),
            files: FilesCfg::default(),
            clipboard: ClipboardCfg::default(),
            snippets: SnippetsCfg::default(),
            calculator: CalculatorCfg::default(),
        }
    }
}

impl LauncherConfig {
    /// 설정 구획을 읽는다. 형식이 틀리면 기본값 (설정 검증은 x-config가 따로 한다).
    pub fn from_value(v: &toml::Value) -> Self {
        v.clone().try_into().unwrap_or_else(|e| {
            tracing::warn!(target: "launcher", "설정 해석 실패, 기본값 사용: {e}");
            Self::default()
        })
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct PaletteCfg {
    pub display: String,
    pub close_on_blur: bool,
    pub restore_within: String,
    pub show_preview: bool,
}

impl Default for PaletteCfg {
    fn default() -> Self {
        Self { display: "active-window".into(), close_on_blur: true, restore_within: "90s".into(), show_preview: true }
    }
}

impl PaletteCfg {
    /// 0s–10m (FR-LAU-010).
    pub fn restore_within(&self) -> Duration {
        let secs = x_core::args::parse_duration(&self.restore_within).unwrap_or(90).clamp(0, 600);
        Duration::from_secs(secs as u64)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct SearchCfg {
    pub frecency_half_life_days: f64,
    pub layout_correction: bool,
    pub choseong: bool,
    pub transliteration_aliases: bool,
    pub fallbacks: Vec<String>,
    /// 앱 별칭 (FR-LAU-037): `"앱 ID=이름"`.
    pub app_aliases: Vec<String>,
}

impl Default for SearchCfg {
    fn default() -> Self {
        Self {
            frecency_half_life_days: 14.0,
            layout_correction: true,
            choseong: true,
            transliteration_aliases: true,
            fallbacks: vec!["quicklink:google".into(), "quicklink:naver".into(), "launcher.files.search".into()],
            app_aliases: Vec::new(),
        }
    }
}

impl SearchCfg {
    /// 앱 ID → 별칭들. 형식이 틀린 줄은 무시한다.
    pub fn app_aliases(&self) -> std::collections::HashMap<String, Vec<String>> {
        let mut m: std::collections::HashMap<String, Vec<String>> = Default::default();
        for (id, name) in self.app_aliases.iter().filter_map(|l| l.split_once('=')) {
            if !id.trim().is_empty() && !name.trim().is_empty() {
                m.entry(id.trim().to_string()).or_default().push(name.trim().to_string());
            }
        }
        m
    }
    pub fn half_life(&self) -> f64 {
        self.frecency_half_life_days.clamp(1.0, 90.0)
    }
}

/// 소스 한 개의 설정. 비어 있는 값은 소스별 기본값으로 채운다 (FR-LAU-028).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SourceCfg {
    pub enabled: Option<bool>,
    pub in_root: Option<bool>,
    pub max_in_root: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SourceRule {
    pub enabled: bool,
    pub in_root: bool,
    pub max_in_root: usize,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SourcesCfg {
    pub commands: SourceCfg,
    pub calculator: SourceCfg,
    /// 잠금·재시동 같은 시스템 동작 커맨드.
    pub system: SourceCfg,
    pub apps: SourceCfg,
    pub files: SourceCfg,
    pub clipboard: SourceCfg,
    pub windows: SourceCfg,
    pub snippets: SourceCfg,
    pub quicklinks: SourceCfg,
    /// 다른 모듈과 확장의 검색 제공자.
    pub providers: SourceCfg,
}

impl SourcesCfg {
    fn rule(c: &SourceCfg, in_root: bool, max: usize) -> SourceRule {
        SourceRule {
            enabled: c.enabled.unwrap_or(true),
            in_root: c.in_root.unwrap_or(in_root),
            max_in_root: c.max_in_root.unwrap_or(max),
        }
    }
    pub fn commands(&self) -> SourceRule {
        Self::rule(&self.commands, true, 100)
    }
    pub fn calculator(&self) -> SourceRule {
        Self::rule(&self.calculator, true, 1)
    }
    pub fn system(&self) -> SourceRule {
        Self::rule(&self.system, true, 100)
    }
    pub fn apps(&self) -> SourceRule {
        Self::rule(&self.apps, true, 100)
    }
    pub fn files(&self) -> SourceRule {
        Self::rule(&self.files, true, 5)
    }
    pub fn clipboard(&self) -> SourceRule {
        Self::rule(&self.clipboard, false, 3)
    }
    pub fn snippets(&self) -> SourceRule {
        Self::rule(&self.snippets, true, 5)
    }
    pub fn quicklinks(&self) -> SourceRule {
        Self::rule(&self.quicklinks, true, 5)
    }
    pub fn providers(&self) -> SourceRule {
        Self::rule(&self.providers, true, 5)
    }
    pub fn windows(&self) -> SourceRule {
        Self::rule(&self.windows, true, 5)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct FilesCfg {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub hidden: bool,
}

impl Default for FilesCfg {
    fn default() -> Self {
        Self {
            include: vec!["~".into()],
            exclude: vec!["~/Library".into(), "**/node_modules".into(), "**/.git".into()],
            hidden: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct ClipboardCfg {
    pub enabled: bool,
    pub retention_days: u32,
    pub max_text_kb: u64,
    pub max_image_mb: u64,
    pub max_total_mb: u64,
    pub default_action: String,
    pub exclude_apps: Vec<String>,
    pub hide_when_sharing: bool,
}

impl Default for ClipboardCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            retention_days: 90,
            max_text_kb: 1024,
            max_image_mb: 20,
            max_total_mb: 1024,
            default_action: "paste".into(),
            exclude_apps: Vec::new(),
            hide_when_sharing: false,
        }
    }
}

/// 알려진 암호 관리자 (FR-LAU-075 기본 제외 목록). 식별자는 확인 필요.
pub const DEFAULT_EXCLUDED_APPS: &[&str] = &[
    "com.1password.1password",
    "com.agilebits.onepassword7",
    "com.bitwarden.desktop",
    "com.lastpass.lastpass",
    "com.dashlane.dashlanephonefinal",
    "org.keepassxc.keepassxc",
    "com.apple.keychainaccess",
    "com.apple.passwords",
];

impl ClipboardCfg {
    pub fn max_text_bytes(&self) -> u64 {
        self.max_text_kb * 1024
    }
    pub fn max_image_bytes(&self) -> u64 {
        self.max_image_mb * 1024 * 1024
    }
    pub fn max_total_bytes(&self) -> u64 {
        self.max_total_mb.clamp(100, 20480) * 1024 * 1024
    }
    pub fn is_excluded(&self, app: &str) -> bool {
        let a = app.to_ascii_lowercase();
        DEFAULT_EXCLUDED_APPS.iter().any(|x| *x == a) || self.exclude_apps.iter().any(|x| x.eq_ignore_ascii_case(app))
    }
    pub fn paste_by_default(&self) -> bool {
        self.default_action != "copy"
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct SnippetsCfg {
    pub auto_expand: bool,
    pub match_across_layouts: bool,
    pub exclude_apps: Vec<String>,
}

impl Default for SnippetsCfg {
    fn default() -> Self {
        Self { auto_expand: true, match_across_layouts: true, exclude_apps: Vec::new() }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct CalculatorCfg {
    pub currency: bool,
    /// 전체 환율표를 주는 주소. 비어 있으면 받지 않는다 (제공처 미정, §14-10).
    pub rates_url: String,
    pub decimal_places: u32,
}

impl Default for CalculatorCfg {
    fn default() -> Self {
        Self { currency: false, rates_url: String::new(), decimal_places: 6 }
    }
}

/// 로드 정책 판정: 클립보드 히스토리나 스니펫 자동 확장이 켜져 있으면 시작 시 감시부를 올린다 (§8.1, §14-1).
pub fn eager_if(v: &toml::Value) -> bool {
    let c = LauncherConfig::from_value(v);
    c.enabled && ((c.clipboard.enabled && c.sources.clipboard().enabled) || c.snippets.auto_expand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_spec() {
        let c = LauncherConfig::from_value(&toml::Value::Table(Default::default()));
        assert_eq!(c.search.frecency_half_life_days, 14.0);
        assert_eq!(c.sources.files().max_in_root, 5);
        assert!(!c.sources.clipboard().in_root);
        assert_eq!(c.palette.restore_within(), Duration::from_secs(90));
        assert!(!c.calculator.currency);
        assert!(eager_if(&toml::Value::Table(Default::default())));
    }

    #[test]
    fn partial_source_table() {
        let v: toml::Value = toml::from_str(
            "[sources]\nfiles = { max_in_root = 2 }\n[clipboard]\nenabled = false\n[snippets]\nauto_expand = false",
        )
        .unwrap();
        let c = LauncherConfig::from_value(&v);
        assert_eq!(c.sources.files().max_in_root, 2);
        assert!(c.sources.files().in_root);
        assert!(!eager_if(&v));
    }
}
