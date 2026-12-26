//! 설정 파일 감시 (09 §5). 200 ms 동안 모아 한 번에 다시 읽는다.

use std::sync::mpsc;
use std::sync::{Arc, Weak};
use std::time::Duration;

use notify::{RecursiveMode, Watcher};

use crate::issue::ConfigError;
use crate::store::{ConfigChange, ConfigFile, ConfigStore};

/// 변경을 모으는 시간.
pub const DEBOUNCE: Duration = Duration::from_millis(200);

/// 감시 핸들. 버리면 감시가 멈춘다.
pub struct ConfigWatcher {
    _watcher: notify::RecommendedWatcher,
}

impl std::fmt::Debug for ConfigWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigWatcher").finish_non_exhaustive()
    }
}

impl ConfigStore {
    /// 설정 디렉터리를 감시한다. 파일 내용이 마지막으로 읽은 것과 달라졌을 때만
    /// (자기 쓰기는 이미 읽었으므로 걸러진다) 다시 읽고, 바뀐 구획이나 문제가 있으면 `on_change`를 부른다.
    pub fn watch(
        self: &Arc<Self>,
        on_change: impl Fn(ConfigChange) + Send + 'static,
    ) -> Result<ConfigWatcher, ConfigError> {
        std::fs::create_dir_all(&self.dirs().config)?;
        let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
        let mut watcher = notify::recommended_watcher(move |ev| {
            let _ = tx.send(ev);
        })?;
        watcher.watch(&self.dirs().config, RecursiveMode::NonRecursive)?;
        let weak: Weak<ConfigStore> = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("x-config-watch".into())
            .spawn(move || run(rx, weak, on_change))
            .map_err(ConfigError::Io)?;
        Ok(ConfigWatcher { _watcher: watcher })
    }
}

fn relevant(ev: &notify::Result<notify::Event>) -> bool {
    match ev {
        Ok(e) => e
            .paths
            .iter()
            .any(|p| p.file_name().and_then(|n| n.to_str()).and_then(ConfigFile::from_file_name).is_some()),
        Err(_) => false,
    }
}

fn run(rx: mpsc::Receiver<notify::Result<notify::Event>>, store: Weak<ConfigStore>, on_change: impl Fn(ConfigChange)) {
    while let Ok(ev) = rx.recv() {
        if !relevant(&ev) {
            continue;
        }
        // 조용해질 때까지 모은다.
        loop {
            match rx.recv_timeout(DEBOUNCE) {
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
        let Some(store) = store.upgrade() else { return };
        if store.disk_hashes() == store.loaded_hashes() {
            continue;
        }
        let before = store.issues();
        let change = store.reload();
        if !change.sections.is_empty() || change.errors != before {
            on_change(change);
        }
    }
}
