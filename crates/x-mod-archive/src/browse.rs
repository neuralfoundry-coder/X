//! 탐색 창 (FR-ARC-030–036). 창 하나가 워커 하나를 물고, 창이 닫히면 함께 끝난다.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use x_core::{ArgValue, CommandError, Invocation, Origin};
use x_i18n::LocalizedText;
use x_ipc::archive::*;
use x_ipc::sources::Sources;
use x_viewmodel::archive::*;

use crate::ask::{Asks, size};
use crate::config::Conflict;
use crate::keys::Keys;
use crate::memory::Remembered;
use crate::ops::{Core, ExtractReq, Place, Res, fail, file_name, text};
use crate::parts;
use crate::session::Session;
use crate::tree::{Column, Node, Tree};

/// 한 번에 보내는 행 수. 화면보다 넉넉하고, 10만 항목에서도 뷰 모델이 작다.
const WINDOW: u32 = 400;
const PREVIEW_PIXELS: u32 = 1024;
/// 솔리드 압축의 예상 시간에 쓰는 해제 속도 (바이트/초). 재지 않은 어림값이다.
const SOLID_RATE: u64 = 100 << 20;

pub type Browsers = Mutex<HashMap<u64, mpsc::UnboundedSender<Intent>>>;

/// 셸의 의도.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "intent", rename_all = "snake_case")]
pub enum Intent {
    Range {
        offset: u32,
    },
    Toggle {
        path: String,
    },
    Sort {
        column: String,
    },
    Search {
        text: String,
    },
    Select {
        paths: Vec<String>,
    },
    Preview {
        path: String,
    },
    ClosePreview,
    Encoding {
        value: String,
    },
    Extract {
        paths: Vec<String>,
    },
    ExtractAll,
    /// 두 번 누름: 폴더는 펼치고 압축 파일은 새 창으로 연다.
    Open {
        path: String,
    },
    /// 밖으로 끌어냈다. `dest`에 정확히 그 이름으로 푼다.
    Promise {
        token: u64,
        path: String,
        dest: String,
    },
    Close,
}

struct Browser {
    core: Arc<Core>,
    id: u64,
    path: PathBuf,
    fp: Option<String>,
    memory: Remembered,
    session: Option<Session>,
    opened: Opened,
    entries: Vec<EntryInfo>,
    tree: Tree,
    offset: u32,
    selected: Vec<String>,
    /// 통한 것이 확인된 암호.
    password: Option<Secret>,
    keys: Keys,
    /// 미리보기에 암호를 하나 주고 결과를 기다린다.
    trying: bool,
    preview: Option<EntryPreviewVm>,
    previewing: Option<u32>,
    notice: String,
    /// 창을 닫을 때 지울 폴더 (압축 안의 압축).
    temp: Option<PathBuf>,
}

/// 창을 연다. 첫 목록을 받을 때까지 기다린다.
pub async fn open(core: &Arc<Core>, path: PathBuf, temp: Option<PathBuf>) -> Res<()> {
    let name = file_name(&path);
    let sources = Arc::new(Sources::reading(core.parts(&path).await?));
    let (fp, memory) = core.remembered(&sources.paths()[0]).await;
    let read = core.read_opts(None, memory.encoding.clone(), None).await;
    let session =
        core.open_session(JobKind::Browse(read), sources, None, false).await.map_err(|_| fail("worker", &name))?;
    let id = core.asks.next_id();
    let (tx, rx) = mpsc::unbounded_channel();
    let keys = Keys::new(fp.clone(), &memory);
    let mut b = Browser {
        core: core.clone(),
        id,
        path,
        fp,
        memory,
        session: Some(session),
        opened: Opened::default(),
        entries: Vec::new(),
        tree: Tree::default(),
        offset: 0,
        selected: Vec::new(),
        password: None,
        keys,
        trying: false,
        preview: None,
        previewing: None,
        notice: String::new(),
        temp,
    };
    b.load().await?;
    core.browsers.lock().insert(id, tx);
    b.push();
    core.ctx.tasks.spawn(b.run(rx));
    Ok(())
}

pub fn intent(core: &Core, id: u64, i: Intent) {
    let tx = core.browsers.lock().get(&id).cloned();
    if let Some(tx) = tx {
        let _ = tx.send(i);
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.core.browsers.lock().remove(&self.id);
        if let Some(t) = self.temp.take() {
            let _ = std::fs::remove_dir_all(t);
        }
    }
}

impl Browser {
    fn asks(&self) -> &Asks {
        &self.core.asks
    }

    /// 목록을 (다시) 받는다.
    async fn load(&mut self) -> Res<()> {
        let name = file_name(&self.path);
        let Some(s) = self.session.as_mut() else { return Err(fail("crashed", &name)) };
        self.entries.clear();
        loop {
            match s.next(|| false).await.map_err(|e| crate::ops::explain(e, &name))? {
                FromWorker::Opened(o) => self.opened = *o,
                FromWorker::Entries { items, last } => {
                    self.entries.extend(items);
                    if last {
                        break;
                    }
                }
                FromWorker::Question(q) => {
                    let a = match q {
                        Question::Password { wrong, tried } => {
                            Answer::Password(self.keys.next(&self.core, &name, (wrong, tried), true).await?)
                        }
                        Question::Limit { archive_bytes, written, entries } => {
                            if self.core.asks.limit(archive_bytes, written, entries).await {
                                Answer::Continue
                            } else {
                                Answer::Stop
                            }
                        }
                    };
                    s.send(&ToWorker::Answer(a)).map_err(|e| crate::ops::explain(e, &name))?;
                }
                _ => {}
            }
        }
        // 이름까지 암호화한 파일은 목록이 왔으면 암호가 맞은 것이다. 그때에만 저장한다 (FR-ARC-056).
        self.accept().await;
        let entries = std::mem::take(&mut self.entries);
        let (tree, entries) = self.core.blocking(move || (Tree::new(&entries), entries)).await;
        (self.tree, self.entries) = (tree, entries);
        self.notice = if self.opened.mismatch {
            self.asks().render(LocalizedText::new("archive.browser.mismatch").arg("format", &self.opened.format))
        } else {
            self.opened.comment.chars().take(500).collect()
        };
        Ok(())
    }

    /// 준 암호가 통했다. 저장하기로 했으면 저장하고 순서를 올린다.
    async fn accept(&mut self) {
        self.trying = false;
        self.keys.confirm();
        self.password = self.keys.working().cloned().or(self.password.take());
        if self.keys.settle(&self.core).await && !self.memory.has_secret {
            self.memory.has_secret = true;
            self.core.remember(self.fp.clone(), self.memory.clone()).await;
        }
    }

    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Intent>) {
        loop {
            let i = match self.session.as_mut() {
                Some(s) => tokio::select! {
                    i = rx.recv() => i,
                    m = s.wait() => {
                        match m {
                            Ok(FromWorker::Preview { index, data }) => self.on_preview(index, data).await,
                            Ok(_) => {}
                            Err(_) => {
                                self.session = None;
                                self.notice = self.asks().text("archive.browser.lost");
                                self.push();
                            }
                        }
                        continue;
                    }
                },
                None => rx.recv().await,
            };
            let Some(i) = i else { return };
            if matches!(i, Intent::Close) {
                self.asks().send(VIEW_BROWSER, &BrowserVm { visible: false, ..self.vm() });
                return;
            }
            self.on(i).await;
        }
    }

    async fn on(&mut self, i: Intent) {
        match i {
            Intent::Range { offset } => self.offset = offset.saturating_sub(WINDOW / 4),
            Intent::Toggle { path } => self.tree.toggle(&path),
            Intent::Sort { column } => {
                if let Some(c) = Column::from_id(&column) {
                    self.tree.sort_by(c);
                }
            }
            Intent::Search { text } => {
                self.tree.search = text;
                self.tree.refresh();
                self.offset = 0;
            }
            Intent::Select { paths } => self.selected = paths,
            Intent::ClosePreview => self.preview = None,
            Intent::Preview { path } => return self.start_preview(&path),
            Intent::Encoding { value } => {
                let Some(s) = &self.session else { return };
                if s.send(&ToWorker::Reencode(value.clone())).is_err() || self.load().await.is_err() {
                    self.session = None;
                    self.notice = self.asks().text("archive.browser.lost");
                } else {
                    // 고른 인코딩을 기억한다 (FR-ARC-025).
                    self.memory.encoding = Some(value);
                    self.core.remember(self.fp.clone(), self.memory.clone()).await;
                }
                self.offset = 0;
                self.preview = None;
            }
            Intent::Extract { paths } if paths.is_empty() => return,
            Intent::Extract { paths } => {
                let start = self.path.parent().map(text).unwrap_or_default();
                return self.invoke("archive.extract.entries", Some((paths, start)));
            }
            Intent::ExtractAll => return self.invoke("archive.extract.smart", None),
            Intent::Open { path } => {
                let Some(n) = self.tree.find(&path).map(|i| self.tree.nodes[i].clone()) else { return };
                if n.dir {
                    self.tree.toggle(&path);
                } else if parts::looks_like_archive(&n.name) && n.rejected.is_none() {
                    self.open_nested(n);
                    return;
                } else {
                    // 풀린 파일을 열거나 실행하지 않는다 (FR-ARC-078). 미리보기만 한다.
                    return self.start_preview(&path);
                }
            }
            Intent::Promise { token, path, dest } => return self.promise(token, path, dest.into()),
            Intent::Close => return,
        }
        self.push();
    }

    fn request(&self, path: String, place: Place) -> ExtractReq {
        ExtractReq {
            path: self.path.clone(),
            place,
            select: Some(vec![path]),
            password: self.password.clone(),
            encoding: Some(self.opened.encoding.encoding.clone()).filter(|e| !e.is_empty()),
            conflict: Conflict::Rename,
            strict: false,
            interactive: true,
            background: false,
            delete_source: false,
        }
    }

    fn promise(&self, token: u64, path: String, dest: PathBuf) {
        let (core, req) = (self.core.clone(), self.request(path, Place::Exact(dest)));
        self.core.ctx.tasks.spawn(async move {
            let ok = core.extract(req).await.is_ok();
            core.asks.send(VIEW_PROMISE, &PromiseVm { token, ok });
        });
    }

    /// 압축 파일 안의 압축 파일 (FR-ARC-036): 그 항목만 캐시에 풀고 새 창을 연다.
    fn open_nested(&self, n: Node) {
        let dir = self.core.ctx.env.cache_dir.join("archive-nested").join(format!("{}-{:?}", self.id, n.index));
        // 이름은 정책을 거친 마지막 마디라 경로 구분자가 없다.
        let file = dir.join(&n.name);
        let (core, req) = (self.core.clone(), self.request(n.path, Place::Exact(file.clone())));
        self.core.ctx.tasks.spawn(async move {
            let d = dir.clone();
            let ready = core
                .blocking(move || {
                    let _ = std::fs::remove_dir_all(&d);
                    std::fs::create_dir_all(&d).is_ok()
                })
                .await;
            let r = async {
                if !ready {
                    return Err(fail("dest", &file_name(&file)));
                }
                core.extract(req).await?;
                open(&core, file, Some(dir.clone())).await
            }
            .await;
            if let Err(e) = r {
                let _ = core.blocking(move || std::fs::remove_dir_all(dir)).await;
                core.show_error(&e);
            }
        });
    }

    /// 버튼은 커맨드로 이어진다. HUD와 되돌리기가 다른 표면과 같게 동작한다.
    fn invoke(&self, command: &str, entries: Option<(Vec<String>, String)>) {
        let s = |v: String| ArgValue::Str(v);
        let mut inv = Invocation::new(command, Origin::Panel);
        let path = s(text(&self.path));
        inv = inv.with_arg("path", if entries.is_some() { path } else { ArgValue::List(vec![path]) });
        if !self.opened.encoding.encoding.is_empty() {
            inv = inv.with_arg("encoding", s(self.opened.encoding.encoding.clone()));
        }
        if let Some(p) = &self.password {
            inv = inv.with_arg("password", s(p.expose().to_string()));
        }
        let core = self.core.clone();
        self.core.ctx.tasks.spawn(async move {
            if let Some((paths, start)) = entries {
                let Some(dest) = core.pick_dest(&start).await else { return };
                inv = inv
                    .with_arg("entries", ArgValue::List(paths.into_iter().map(ArgValue::Str).collect()))
                    .with_arg("dest", ArgValue::Str(text(&dest)));
            }
            let _ = core.ctx.env.invoker.invoke(inv).await;
        });
    }

    fn start_preview(&mut self, path: &str) {
        let Some(n) = self.tree.find(path).map(|i| self.tree.nodes[i].clone()) else { return };
        let (Some(index), false, Some(s)) = (n.index, n.dir, &self.session) else { return };
        let max = self.core.cfg.read().extract.preview_max_mb.clamp(1, 2048) << 20;
        self.previewing = Some(index);
        let _ = s.send(&ToWorker::Preview { index, max_bytes: max, max_pixels: PREVIEW_PIXELS });
        self.preview = Some(EntryPreviewVm {
            path: n.path,
            title: n.name,
            note: self.asks().text("archive.preview.loading"),
            ..EntryPreviewVm::default()
        });
        self.push();
    }

    async fn on_preview(&mut self, index: u32, data: PreviewData) {
        if self.previewing != Some(index) {
            return;
        }
        if let PreviewData::Unavailable(PreviewReason::Password) = data {
            let name = file_name(&self.path);
            let next = self.keys.next(&self.core, &name, (self.trying, 0), true).await;
            self.trying = next.is_ok();
            if let (Ok(p), Some(s)) = (next, &self.session) {
                let _ = s.send(&ToWorker::Answer(Answer::Password(p)));
                let max = self.core.cfg.read().extract.preview_max_mb.clamp(1, 2048) << 20;
                let _ = s.send(&ToWorker::Preview { index, max_bytes: max, max_pixels: PREVIEW_PIXELS });
                return;
            }
        } else if self.trying && !matches!(data, PreviewData::Unavailable(_)) {
            self.accept().await;
        }
        let note = |r: PreviewReason| {
            self.asks().text(match r {
                PreviewReason::TooLarge => "archive.preview.too_large",
                PreviewReason::Executable => "archive.preview.executable",
                PreviewReason::NotPreviewable => "archive.preview.none",
                PreviewReason::Unreadable => "archive.preview.unreadable",
                PreviewReason::Password => "archive.preview.password",
            })
        };
        let truncated = self.asks().text("archive.preview.truncated");
        let note = match &data {
            PreviewData::Unavailable(r) => note(*r),
            PreviewData::Text { truncated: true, .. } => truncated,
            _ => String::new(),
        };
        if let Some(v) = &mut self.preview {
            v.note = note;
            match data {
                PreviewData::Text { text, .. } => v.text = text,
                // 크기가 맞지 않는 픽셀은 넘기지 않는다. 셸이 그대로 메모리로 읽는다.
                PreviewData::Image { width, height, rgba } if rgba.len() as u64 == width as u64 * height as u64 * 4 => {
                    v.rgba = base64::engine::general_purpose::STANDARD.encode(rgba);
                    (v.width, v.height) = (width, height);
                }
                _ => {}
            }
        }
        self.push();
    }

    fn status(&self) -> String {
        let a = self.asks();
        if self.selected.is_empty() {
            return a.render(
                LocalizedText::new("archive.browser.status")
                    .arg("n", self.opened.entries)
                    .arg("size", size(self.opened.total_bytes))
                    .arg("format", &self.opened.format),
            );
        }
        let (bytes, last) = self.tree.selection(&self.selected);
        let mut s = a.render(
            LocalizedText::new("archive.browser.selected").arg("n", self.selected.len()).arg("size", size(bytes)),
        );
        if self.opened.solid {
            // 앞부분을 먼저 풀어야 한다 (FR-ARC-033).
            let before: u64 = self.entries.iter().filter(|e| e.index <= last).filter_map(|e| e.size).sum();
            s.push_str(" · ");
            s.push_str(&a.render(LocalizedText::new("archive.browser.solid").arg("n", before / SOLID_RATE + 1)));
        }
        s
    }

    fn row(&self, (i, depth): (usize, u32)) -> EntryRowVm {
        let n = &self.tree.nodes[i];
        let flat = !self.tree.search.trim().is_empty();
        EntryRowVm {
            path: n.path.clone(),
            name: if flat { n.path.clone() } else { n.name.clone() },
            icon: if n.dir {
                "icon.launcher.folder"
            } else if n.symlink {
                "icon.archive.link"
            } else if parts::looks_like_archive(&n.name) {
                "icon.archive"
            } else {
                "icon.launcher.file"
            }
            .into(),
            depth,
            dir: n.dir && !flat,
            expanded: self.tree.expanded.contains(&i),
            size: size(n.size),
            packed: size(n.packed),
            modified: n.mtime.and_then(local_time).unwrap_or_default(),
            encrypted: n.encrypted,
            warning: n.rejected.map(|r| self.asks().text(&format!("archive.reason.{}", r.id()))).unwrap_or_default(),
        }
    }

    fn vm(&self) -> BrowserVm {
        let a = self.asks();
        let total = self.tree.rows.len() as u32;
        let offset = self.offset.min(total.saturating_sub(1));
        let enc = &self.opened.encoding;
        let auto = enc.undeclared && self.memory.encoding.is_none();
        BrowserVm {
            id: self.id,
            visible: true,
            title: file_name(&self.path),
            notice: self.notice.clone(),
            search: self.tree.search.clone(),
            search_label: a.text("archive.browser.search"),
            columns: Column::ALL
                .iter()
                .map(|c| ColumnVm { id: c.id().into(), label: a.text(&format!("archive.column.{}", c.id())) })
                .collect(),
            sort: self.tree.sort.id().into(),
            descending: self.tree.descending,
            total,
            offset,
            rows: self.tree.rows.iter().skip(offset as usize).take(WINDOW as usize).map(|r| self.row(*r)).collect(),
            status: self.status(),
            encodings: if enc.undeclared { a.encodings(enc) } else { vec![] },
            encoding: enc.encoding.clone(),
            encoding_label: a.text(if auto { "archive.browser.encoding_auto" } else { "archive.browser.encoding" }),
            preview: self.preview.clone(),
            extract_selected: a.text("archive.browser.extract_selected"),
            extract_all: a.text("archive.browser.extract_all"),
        }
    }

    fn push(&self) {
        self.asks().send(VIEW_BROWSER, &self.vm());
    }
}

fn local_time(t: i64) -> Option<String> {
    use chrono::TimeZone;
    Some(chrono::Local.timestamp_opt(t, 0).single()?.format("%Y-%m-%d %H:%M").to_string())
}

impl Core {
    /// 대상 폴더를 고르고 최근 목록에 넣는다 (FR-ARC-012).
    pub async fn pick_dest(&self, start: &str) -> Option<PathBuf> {
        let m = self.memory.clone();
        let recent = self.blocking(move || m.recent()).await;
        let p = self.asks.pick(true, start, recent).await?.into_iter().next()?;
        self.used_dest(&p).await;
        Some(p)
    }

    pub async fn used_dest(&self, p: &std::path::Path) {
        let (m, p) = (self.memory.clone(), text(p));
        self.blocking(move || m.recent_add(&p)).await;
    }

    /// 커맨드를 거치지 않은 동작의 실패를 HUD로 알린다.
    pub fn show_error(&self, e: &CommandError) {
        if matches!(e, CommandError::Cancelled) {
            return;
        }
        self.ctx.env.shell.hud(x_viewmodel::HudVm {
            kind: x_viewmodel::HudKind::Error,
            icon: "icon.error".into(),
            text: self.ctx.env.localizer.render(&e.message()),
            action: None,
            secondary: None,
            duration_ms: 4000,
            progress: None,
        });
    }

    /// 목록을 JSON으로 (`archive.browse.list`).
    pub fn listing_json(l: &crate::ops::Listing) -> serde_json::Value {
        let entries: Vec<_> = l
            .entries
            .iter()
            .map(|e| {
                json!({
                    "path": e.path,
                    "kind": format!("{:?}", e.kind).to_lowercase(),
                    "size": e.size,
                    "packed": e.packed,
                    "modified": e.mtime,
                    "encrypted": e.encrypted,
                    "rejected": e.rejected.map(Reason::id),
                })
            })
            .collect();
        json!({
            "format": l.opened.format,
            "encoding": l.opened.encoding.encoding,
            "encoding_confidence": l.opened.encoding.confidence,
            "bytes": l.opened.total_bytes,
            "comment": l.opened.comment,
            "entries": entries,
        })
    }
}
