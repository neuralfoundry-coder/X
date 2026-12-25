//! 암호를 하나씩 시도하기 (FR-ARC-055–057, specs/04 §8.8).
//!
//! 저장된 암호를 워커에 한꺼번에 넘기지 않는다. 워커가 물을 때마다 하나씩만 답한다: 먼저 이 파일에 저장된 것,
//! 다음은 목록에서 최근에 통한 순서로 [`MAX_TRIES`]개까지. 다 틀리면 사용자에게 묻는다.
//! 통한 것이 확인된 암호만 저장하고 순서를 올린다.

use std::collections::VecDeque;

use x_core::CommandError;
use x_ipc::archive::Secret;

use crate::memory::{self, Remembered};
use crate::ops::{Core, fail};

/// 목록에서 자동으로 시도하는 수. 악성 압축 파일을 여는 것만으로 저장된 암호가 모두 넘어가지 않게 한다.
pub const MAX_TRIES: usize = 10;

#[derive(Default)]
pub struct Keys {
    fp: Option<String>,
    has_secret: bool,
    loaded: Option<Vec<Secret>>,
    queue: VecDeque<Secret>,
    /// 방금 준 암호와, 맞으면 이 파일의 암호로 저장할지. 다음 질문이나 작업의 끝이 맞았는지를 알려 준다.
    last: Option<(Secret, bool)>,
    /// 통한 것들.
    good: Vec<(Secret, bool)>,
    /// 지금까지 자동으로 시도한 수.
    tried: u32,
    /// 마지막 답은 사용자가 넣은 것이다.
    typed: bool,
}

impl Keys {
    pub fn new(fp: Option<String>, m: &Remembered) -> Self {
        Self { fp, has_secret: m.has_secret, ..Self::default() }
    }

    /// 마지막으로 준 암호가 통했다.
    pub fn confirm(&mut self) {
        if let Some(k) = self.last.take()
            && !self.good.iter().any(|g| g.0 == k.0 && g.1 >= k.1)
        {
            self.good.push(k);
        }
    }

    /// 통한 암호. 탐색 창이 이어서 쓴다.
    pub fn working(&self) -> Option<&Secret> {
        self.good.last().map(|k| &k.0)
    }

    /// 다음에 줄 암호. `q`는 워커의 질문이다: (방금 준 것이 틀렸는가, 인자로 받아 이미 시도한 수).
    pub async fn next(
        &mut self,
        core: &Core,
        name: &str,
        q: (bool, u32),
        interactive: bool,
    ) -> Result<Secret, CommandError> {
        let (wrong, given) = q;
        if wrong {
            self.last = None;
        } else {
            // 새로 물었다: 앞의 항목은 풀렸고, 이 항목은 다른 암호다. 처음부터 다시 시도한다.
            self.confirm();
        }
        if self.loaded.is_none() {
            self.loaded = Some(core.saved(self.fp.clone().filter(|_| self.has_secret)).await);
        }
        if !wrong {
            self.queue =
                self.loaded.iter().flatten().filter(|s| !self.good.iter().any(|g| g.0 == **s)).cloned().collect();
        }
        if let Some(p) = self.queue.pop_front() {
            self.tried += 1;
            self.typed = false;
            self.last = Some((p.clone(), false));
            return Ok(p);
        }
        if !interactive {
            return Err(fail(
                if wrong || self.tried + given > 0 { "wrong_password" } else { "password_required" },
                name,
            ));
        }
        let offer = core.cfg.read().extract.offer_keychain;
        // 사용자가 넣은 것이 틀렸을 때만 틀렸다고 보인다. 자동으로 시도한 수는 따로 알린다.
        let (p, save) = core.asks.password(name, wrong && self.typed, self.tried, offer).await?;
        self.last = Some((p.clone(), save));
        self.typed = true;
        Ok(p)
    }

    /// 통한 암호를 저장하고 최근 순서를 올린다. 이 파일의 암호를 새로 저장했으면 참.
    pub async fn settle(&mut self, core: &Core) -> bool {
        let mut saved = false;
        for (p, save) in std::mem::take(&mut self.good) {
            if save {
                saved |= core.save_password(self.fp.clone(), p.clone()).await;
            }
            core.touch_password(p).await;
        }
        saved
    }
}

impl Core {
    /// 자동으로 시도할 암호: 이 파일에 저장한 것, 그다음 목록에서 최근에 통한 순서로 몇 개.
    async fn saved(&self, fp: Option<String>) -> Vec<Secret> {
        let list = self.cfg.read().extract.auto_try_passwords;
        self.ctx
            .blocking(move |p| {
                let mut v: Vec<Secret> = Vec::new();
                v.extend(fp.and_then(|f| memory::file_password(p.secrets.as_ref(), &f)));
                if list {
                    let own = v.first().cloned();
                    let more = memory::passwords(p.secrets.as_ref()).into_iter().map(|s| s.password);
                    v.extend(more.filter(|s| Some(s) != own.as_ref()).take(MAX_TRIES));
                }
                v
            })
            .await
    }
}
