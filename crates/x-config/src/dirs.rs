//! 디렉터리 배치 (09 §1).

use std::io;
use std::path::{Path, PathBuf};

use x_i18n::{PRODUCT_ID, PRODUCT_NAME};

/// 설정 디렉터리를 바꾸는 환경 변수.
pub const CONFIG_DIR_ENV: &str = "X_CONFIG_DIR";
/// 기본 설정 디렉터리에 두는 한 줄짜리 위치 파일.
pub const LOCATION_FILE: &str = "location";

/// X가 쓰는 디렉터리 묶음.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirs {
    /// 사람이 정한 설정 (동기화 안전).
    pub config: PathBuf,
    /// 앱이 쌓는 데이터 (`state.db`, `config-history/` 등).
    pub data: PathBuf,
    pub cache: PathBuf,
    pub logs: PathBuf,
    /// 소켓, 잠금 (사용자 전용, 0700).
    pub runtime: PathBuf,
}

impl Dirs {
    /// 현재 OS의 기본 배치에 `X_CONFIG_DIR`과 `location` 파일을 반영한다.
    pub fn resolve() -> Dirs {
        let mut d = Self::platform_default();
        let env = std::env::var_os(CONFIG_DIR_ENV).map(PathBuf::from);
        d.config = resolve_config_dir(&d.config, env.as_deref());
        d
    }

    /// 덮어쓰기를 반영하지 않은 OS 기본 배치.
    pub fn platform_default() -> Dirs {
        let home = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
        if cfg!(target_os = "macos") {
            let support = home.join("Library/Application Support").join(PRODUCT_NAME);
            Dirs {
                config: support.join("config"),
                data: support.join("data"),
                cache: home.join("Library/Caches").join(PRODUCT_NAME),
                logs: home.join("Library/Logs").join(PRODUCT_NAME),
                runtime: std::env::temp_dir().join(format!("{PRODUCT_ID}-{}", current_uid())),
            }
        } else if cfg!(windows) {
            let roaming = dirs::config_dir().unwrap_or_else(|| home.join("AppData/Roaming"));
            let local = dirs::data_local_dir().unwrap_or_else(|| home.join("AppData/Local"));
            let base = local.join(PRODUCT_NAME);
            Dirs {
                config: roaming.join(PRODUCT_NAME).join("config"),
                data: base.join("data"),
                cache: base.join("cache"),
                logs: base.join("logs"),
                // Windows는 명명된 파이프를 쓴다. 잠금 파일 등을 위한 자리.
                runtime: base.join("run"),
            }
        } else {
            let cfg = dirs::config_dir().unwrap_or_else(|| home.join(".config"));
            let data = dirs::data_dir().unwrap_or_else(|| home.join(".local/share"));
            let cache = dirs::cache_dir().unwrap_or_else(|| home.join(".cache"));
            let state = dirs::state_dir().unwrap_or_else(|| home.join(".local/state"));
            let runtime = dirs::runtime_dir()
                .map(|r| r.join(PRODUCT_ID))
                .unwrap_or_else(|| std::env::temp_dir().join(format!("{PRODUCT_ID}-{}", current_uid())));
            Dirs {
                config: cfg.join(PRODUCT_ID),
                data: data.join(PRODUCT_ID),
                cache: cache.join(PRODUCT_ID),
                logs: state.join(PRODUCT_ID).join("logs"),
                runtime,
            }
        }
    }

    /// 테스트용: 모든 디렉터리를 `root` 아래에 둔다.
    pub fn with_root(root: impl AsRef<Path>) -> Dirs {
        let r = root.as_ref();
        Dirs {
            config: r.join("config"),
            data: r.join("data"),
            cache: r.join("cache"),
            logs: r.join("logs"),
            runtime: r.join("run"),
        }
    }

    /// 디렉터리를 만든다. 런타임 디렉터리는 사용자 전용(0700)으로 맞춘다.
    pub fn ensure(&self) -> io::Result<()> {
        for d in [&self.config, &self.data, &self.cache, &self.logs] {
            std::fs::create_dir_all(d)?;
        }
        std::fs::create_dir_all(&self.runtime)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.runtime, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    /// 제어 소켓 경로.
    pub fn control_socket(&self) -> PathBuf {
        self.runtime.join("control.sock")
    }

    /// 상태 데이터베이스 경로.
    pub fn state_db(&self) -> PathBuf {
        self.data.join("state.db")
    }

    /// 설정 백업 디렉터리 (09 §4.2).
    pub fn config_history(&self) -> PathBuf {
        self.data.join("config-history")
    }

    /// 다음 시작을 안전 모드로 하라는 표식 파일.
    pub fn safe_mode_marker(&self) -> PathBuf {
        self.data.join("safe-mode-next")
    }
}

/// 설정 디렉터리 결정: 환경 변수 > `location` 파일 > 기본.
pub fn resolve_config_dir(default_config: &Path, env: Option<&Path>) -> PathBuf {
    if let Some(e) = env.filter(|p| !p.as_os_str().is_empty()) {
        return expand_tilde(e);
    }
    if let Ok(s) = std::fs::read_to_string(default_config.join(LOCATION_FILE)) {
        let line = s.lines().next().unwrap_or("").trim();
        if !line.is_empty() {
            return expand_tilde(Path::new(line));
        }
    }
    default_config.to_path_buf()
}

/// 경로 앞의 `~`를 홈 디렉터리로 푼다 (09 §2.3).
pub fn expand_tilde(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s == "~" {
        return dirs::home_dir().unwrap_or_else(|| p.to_path_buf());
    }
    if let Some(rest) = s.strip_prefix("~/")
        && let Some(h) = dirs::home_dir()
    {
        return h.join(rest);
    }
    p.to_path_buf()
}

#[cfg(unix)]
fn current_uid() -> u32 {
    nix::unistd::getuid().as_raw()
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_beats_location_file() {
        let t = tempfile::tempdir().unwrap();
        let def = t.path().join("default");
        std::fs::create_dir_all(&def).unwrap();
        assert_eq!(resolve_config_dir(&def, None), def);
        std::fs::write(def.join(LOCATION_FILE), format!("{}\n", t.path().join("dotfiles").display())).unwrap();
        assert_eq!(resolve_config_dir(&def, None), t.path().join("dotfiles"));
        let env = t.path().join("env");
        assert_eq!(resolve_config_dir(&def, Some(&env)), env);
    }

    #[test]
    fn macos_layout_uses_product_name() {
        let d = Dirs::platform_default();
        if cfg!(target_os = "macos") {
            assert!(d.config.ends_with("Library/Application Support/X/config"));
            assert!(d.cache.ends_with("Library/Caches/X"));
            assert!(d.logs.ends_with("Library/Logs/X"));
            assert!(d.runtime.file_name().unwrap().to_string_lossy().starts_with("x-"));
        }
    }
}
