//! 캡처 기록 (FR-CAP-033, 075–079). 원본·썸네일은 `blobs/`에 파일마다, 글로 된 값은 DB 열마다 암호화한다.
//!
//! 모든 함수는 블로킹이다.

use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use x_pal::{PixelImage, Secrets};
use x_store::captures::{CaptureColumn, CaptureFilter, CaptureRow, CaptureStore};

use crate::annot::Doc;
use crate::image::{Format, decode_png, encode, fit};

pub const SECRET_KEY: &str = "capture.key";
const THUMB: u32 = 480;

/// 새 기록 한 건.
#[derive(Clone, Debug, Default)]
pub struct NewCapture<'a> {
    pub video: bool,
    pub mode: &'a str,
    pub app_id: &'a str,
    pub app_name: &'a str,
    pub title: &'a str,
    pub file: Option<&'a Path>,
}

/// 풀어 읽은 한 건 (이미지 제외).
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: i64,
    pub created_at: i64,
    pub video: bool,
    pub mode: String,
    pub app_name: String,
    pub title: String,
    pub w: u32,
    pub h: u32,
    pub kept: bool,
    pub file: Option<PathBuf>,
    pub has_doc: bool,
}

pub struct History {
    db: CaptureStore,
    cipher: Aes256Gcm,
    blobs: PathBuf,
}

impl std::fmt::Debug for History {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("History")
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl History {
    pub fn open(data_dir: &Path, secrets: &dyn Secrets) -> Result<Self, String> {
        let key: [u8; 32] = match secrets.get(SECRET_KEY).map_err(err)? {
            Some(k) => k.try_into().map_err(|_| "bad key length")?,
            None => {
                let k: [u8; 32] = rand::random();
                secrets.set(SECRET_KEY, &k).map_err(err)?;
                k
            }
        };
        let blobs = data_dir.join("blobs").join("capture");
        std::fs::create_dir_all(&blobs).map_err(err)?;
        let h = Self {
            db: CaptureStore::open(&data_dir.join("state.db")).map_err(err)?,
            cipher: Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key)),
            blobs,
        };
        h.sweep()?;
        Ok(h)
    }

    /// `purpose`를 묶어 다른 자리의 암호문을 옮겨 넣지 못하게 한다.
    fn seal(&self, purpose: &str, data: &[u8]) -> Result<Vec<u8>, String> {
        let nonce: [u8; 12] = rand::random();
        let ct = self
            .cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: data, aad: purpose.as_bytes() })
            .map_err(|_| "encrypt failed")?;
        Ok([&nonce[..], &ct].concat())
    }

    fn unseal(&self, purpose: &str, data: &[u8]) -> Result<Vec<u8>, String> {
        let (n, ct) = data.split_at_checked(12).ok_or("too short")?;
        self.cipher
            .decrypt(Nonce::from_slice(n), Payload { msg: ct, aad: purpose.as_bytes() })
            .map_err(|_| "decrypt failed".into())
    }

    fn unseal_text(&self, purpose: &str, data: &Option<Vec<u8>>) -> Option<String> {
        String::from_utf8(self.unseal(purpose, data.as_deref()?).ok()?).ok()
    }

    fn write_blob(&self, bytes: &[u8]) -> Result<(String, u64), String> {
        let name = format!("{:032x}", rand::random::<u128>());
        let sealed = self.seal(&name, bytes)?;
        let (tmp, dst) = (self.blobs.join(format!("{name}.tmp")), self.blobs.join(&name));
        std::fs::write(&tmp, &sealed).map_err(err)?;
        std::fs::rename(&tmp, &dst).map_err(err)?;
        Ok((name, sealed.len() as u64))
    }

    fn read_blob(&self, name: &str) -> Result<Vec<u8>, String> {
        self.unseal(name, &std::fs::read(self.blobs.join(name)).map_err(err)?)
    }

    fn remove_files(&self, names: &[String]) {
        for n in names {
            let _ = std::fs::remove_file(self.blobs.join(n));
        }
    }

    fn pins(&self) -> PathBuf {
        self.blobs.with_file_name("pins")
    }

    /// 고정 창의 이미지. 기록을 꺼도, 기록에서 지워도 고정 창은 남아야 하므로 따로 둔다 (FR-CAP-042).
    pub fn save_pin(&self, img: &PixelImage) -> Result<String, String> {
        std::fs::create_dir_all(self.pins()).map_err(err)?;
        let name = format!("{:032x}", rand::random::<u128>());
        let sealed = self.seal(&name, &encode(img, Format::Png, 100)?)?;
        std::fs::write(self.pins().join(&name), sealed).map_err(err)?;
        Ok(name)
    }

    pub fn load_pin(&self, name: &str) -> Result<PixelImage, String> {
        let name = Path::new(name).file_name().and_then(|n| n.to_str()).ok_or("bad name")?;
        decode_png(&self.unseal(name, &std::fs::read(self.pins().join(name)).map_err(err)?)?)
    }

    /// `keep`에 없는 고정 이미지를 지운다.
    pub fn keep_pins(&self, keep: &[String]) {
        for e in std::fs::read_dir(self.pins()).into_iter().flatten().flatten() {
            if !e.file_name().to_str().is_some_and(|n| keep.iter().any(|k| k == n)) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    /// 쓰다 죽은 파일과 행이 없는 파일을 지운다.
    fn sweep(&self) -> Result<(), String> {
        let known = self.db.files().map_err(err)?;
        for e in std::fs::read_dir(&self.blobs).map_err(err)?.flatten() {
            if e.file_name().to_str().is_some_and(|n| !known.contains(n)) {
                let _ = std::fs::remove_file(e.path());
            }
        }
        Ok(())
    }

    fn store_image(&self, img: &PixelImage, video: bool) -> Result<CaptureRow, String> {
        let thumb = fit(img, THUMB);
        let (t, tb) = self.write_blob(&encode(&thumb, Format::Png, 100)?)?;
        // 녹화는 파일이 원본이고 여기에는 대표 프레임만 둔다.
        let (b, bb) = if video {
            (None, 0)
        } else {
            let (n, s) = self.write_blob(&encode(img, Format::Png, 100)?)?;
            (Some(n), s)
        };
        Ok(CaptureRow {
            w: img.w,
            h: img.h,
            scale: img.scale.into(),
            bytes: tb + bb,
            blob: b,
            thumb: Some(t),
            ..Default::default()
        })
    }

    pub fn add(&self, img: &PixelImage, n: &NewCapture<'_>, at: i64) -> Result<i64, String> {
        let base = self.store_image(img, n.video)?;
        let files = [base.blob.clone(), base.thumb.clone()];
        let row = CaptureRow {
            created_at: at,
            kind: if n.video { "video" } else { "image" }.into(),
            mode: n.mode.into(),
            app_id: n.app_id.into(),
            app_name: n.app_name.into(),
            title_enc: (!n.title.is_empty()).then(|| self.seal("title", n.title.as_bytes())).transpose()?,
            file_enc: n.file.map(|f| self.seal("file", f.to_string_lossy().as_bytes())).transpose()?,
            ..base
        };
        self.db.insert(&row).map_err(|e| {
            self.remove_files(&files.into_iter().flatten().collect::<Vec<_>>());
            err(e)
        })
    }

    fn entry(&self, r: CaptureRow) -> Entry {
        Entry {
            id: r.id,
            created_at: r.created_at,
            video: r.kind == "video",
            title: self.unseal_text("title", &r.title_enc).unwrap_or_default(),
            file: self.unseal_text("file", &r.file_enc).map(PathBuf::from),
            mode: r.mode,
            app_name: r.app_name,
            w: r.w,
            h: r.h,
            kept: r.kept,
            has_doc: r.doc_enc.is_some(),
        }
    }

    pub fn get(&self, id: i64) -> Option<Entry> {
        self.db.get(id).ok().flatten().map(|r| self.entry(r))
    }

    pub fn latest(&self) -> Option<Entry> {
        self.list(&CaptureFilter::default(), "", 0, 1).0.pop()
    }

    /// 이미지 원본. 녹화면 대표 프레임.
    pub fn image(&self, id: i64) -> Result<PixelImage, String> {
        let r = self.db.get(id).map_err(err)?.ok_or("not found")?;
        decode_png(&self.read_blob(r.blob.as_ref().or(r.thumb.as_ref()).ok_or("no image")?)?)
    }

    pub fn thumb(&self, id: i64) -> Result<PixelImage, String> {
        let r = self.db.get(id).map_err(err)?.ok_or("not found")?;
        decode_png(&self.read_blob(r.thumb.as_ref().ok_or("no image")?)?)
    }

    /// 주석. 있는데 읽지 못하면 오류다: 가림이 빠진 채로 내보내면 안 된다.
    pub fn doc(&self, id: i64) -> Result<Doc, String> {
        let r = self.db.get(id).map_err(err)?.ok_or("not found")?;
        match r.doc_enc {
            Some(d) => serde_json::from_slice(&self.unseal("doc", &d)?).map_err(err),
            None => Ok(Doc::default()),
        }
    }

    fn set(&self, id: i64, col: CaptureColumn, purpose: &str, v: &[u8]) -> Result<(), String> {
        self.db.set_column(id, col, Some(&self.seal(purpose, v)?)).map_err(err)
    }

    pub fn set_doc(&self, id: i64, doc: &Doc) -> Result<(), String> {
        if *doc == Doc::default() {
            return self.db.set_column(id, CaptureColumn::Doc, None).map_err(err);
        }
        self.set(id, CaptureColumn::Doc, "doc", &serde_json::to_vec(doc).map_err(err)?)
    }

    pub fn set_file(&self, id: i64, file: &Path) -> Result<(), String> {
        self.set(id, CaptureColumn::File, "file", file.to_string_lossy().as_bytes())
    }

    pub fn set_link(&self, id: i64, link: &str) -> Result<(), String> {
        self.set(id, CaptureColumn::Link, "link", link.as_bytes())
    }

    pub fn set_text(&self, id: i64, text: &str) -> Result<(), String> {
        self.set(id, CaptureColumn::Text, "text", text.as_bytes())
    }

    pub fn set_kept(&self, id: i64, kept: bool) -> Result<(), String> {
        self.db.set_kept(id, kept).map_err(err)
    }

    /// 원본을 버리고 가림까지 합친 이미지로 바꾼다 (FR-CAP-085).
    pub fn replace_original(&self, id: i64, flat: &PixelImage) -> Result<(), String> {
        let old = self.db.get(id).map_err(err)?.ok_or("not found")?;
        let new = self.store_image(flat, false)?;
        self.db.replace_image(id, &new).map_err(err)?;
        self.remove_files(&[old.blob, old.thumb].into_iter().flatten().collect::<Vec<_>>());
        Ok(())
    }

    /// 거른 목록과 뒤에 더 있는지. `query`는 인식한 글자·창 제목·앱 이름에서 찾는다.
    pub fn list(&self, f: &CaptureFilter, query: &str, offset: usize, limit: usize) -> (Vec<Entry>, bool) {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let (mut out, mut skipped, mut more) = (Vec::new(), 0, false);
        let r = self.db.scan(f, |r| {
            if !words.is_empty() {
                let mut hay = self.unseal_text("text", &r.text_enc).unwrap_or_default();
                hay.push('\n');
                hay.push_str(&self.unseal_text("title", &r.title_enc).unwrap_or_default());
                hay.push('\n');
                hay.push_str(&r.app_name);
                let hay = hay.to_lowercase();
                if !words.iter().all(|w| hay.contains(w.as_str())) {
                    return true;
                }
            }
            if skipped < offset {
                skipped += 1;
                return true;
            }
            if out.len() == limit {
                more = true;
                return false;
            }
            out.push(self.entry(r));
            true
        });
        if let Err(e) = r {
            tracing::warn!(error = %e, "캡처 기록을 읽지 못했다");
        }
        (out, more)
    }

    pub fn apps(&self) -> Vec<(String, String)> {
        self.db.apps().unwrap_or_default()
    }

    pub fn unindexed(&self, limit: u32) -> Vec<i64> {
        self.db.unindexed(limit).unwrap_or_default()
    }

    /// 행과 `blobs/`의 파일을 지운다. 사용자가 저장한 파일은 건드리지 않는다 (FR-CAP-079).
    pub fn delete(&self, ids: &[i64]) -> Result<usize, String> {
        let files = self.db.delete(ids).map_err(err)?;
        self.remove_files(&files);
        Ok(ids.len())
    }

    /// `before`보다 오래된 것을 지운다. 보관한 항목은 남긴다.
    pub fn clear(&self, before: Option<i64>) -> Result<usize, String> {
        let mut ids = Vec::new();
        self.db
            .scan(&CaptureFilter { until: before, ..Default::default() }, |r| {
                if !r.kept {
                    ids.push(r.id);
                }
                true
            })
            .map_err(err)?;
        self.delete(&ids)
    }

    /// 보존 규칙 적용 (FR-CAP-078).
    pub fn enforce(&self, now: i64, days: u32, max_mb: u64) -> Result<usize, String> {
        let before = (days > 0).then(|| now - i64::from(days) * 86_400);
        let ids = self.db.expired(before, max_mb.saturating_mul(1 << 20)).map_err(err)?;
        self.delete(&ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annot::{Shape, Style};
    use x_pal_fake::{Fake, Profile};

    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("x-cap-hist-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn img(c: u8) -> PixelImage {
        PixelImage::filled(600, 40, 2.0, [c, 1, 2, 255])
    }

    fn files(d: &Path) -> usize {
        std::fs::read_dir(d.join("blobs/capture")).unwrap().count()
    }

    fn contains(d: &Path, needle: &[u8]) -> bool {
        let mut stack = vec![d.to_path_buf()];
        while let Some(p) = stack.pop() {
            if p.is_dir() {
                stack.extend(std::fs::read_dir(p).unwrap().map(|e| e.unwrap().path()));
            } else if std::fs::read(p).unwrap().windows(needle.len()).any(|w| w == needle) {
                return true;
            }
        }
        false
    }

    #[test]
    fn fr_cap_075_stored_encrypted_and_reopened() {
        let (d, f) = (dir("enc"), Fake::new(Profile::Macos));
        let h = History::open(&d, &f).unwrap();
        let n = NewCapture {
            mode: "window",
            app_id: "com.a",
            app_name: "A",
            title: "SECRET-TITLE",
            file: Some(Path::new("/SECRET-PATH/x.png")),
            ..Default::default()
        };
        let id = h.add(&img(7), &n, 100).unwrap();
        h.set_text(id, "SECRET-TEXT 안녕").unwrap();
        let mut doc = Doc::default();
        doc.add(Shape::Text { at: (1.0, 2.0), text: "SECRET-NOTE".into() }, Style::default());
        h.set_doc(id, &doc).unwrap();
        drop(h);
        for s in ["SECRET-TITLE", "SECRET-PATH", "SECRET-TEXT", "SECRET-NOTE", "\u{89}PNG", "IHDR"] {
            assert!(!contains(&d, s.as_bytes()), "{s}가 평문으로 남았다");
        }
        let h = History::open(&d, &f).unwrap();
        let e = h.get(id).unwrap();
        assert_eq!((e.title.as_str(), e.file.as_deref()), ("SECRET-TITLE", Some(Path::new("/SECRET-PATH/x.png"))));
        assert_eq!(h.image(id).unwrap(), img(7));
        assert_eq!(h.thumb(id).unwrap().w, 480);
        assert_eq!(h.doc(id).unwrap(), doc, "FR-CAP-033: 주석을 다시 고칠 수 있다");
        // Windows는 열린 파일을 지우지 못한다.
        drop(h);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn fr_cap_077_search_recognized_text() {
        let (d, f) = (dir("search"), Fake::new(Profile::Macos));
        let h = History::open(&d, &f).unwrap();
        let ids: Vec<i64> = (0..5).map(|i| h.add(&img(i), &NewCapture::default(), i.into()).unwrap()).collect();
        assert_eq!(h.unindexed(2), [ids[4], ids[3]]);
        h.set_text(ids[1], "오류 Code 42").unwrap();
        h.set_text(ids[3], "code 7").unwrap();
        let find = |q: &str| h.list(&CaptureFilter::default(), q, 0, 9).0.iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(find("CODE"), [ids[3], ids[1]]);
        assert_eq!(find("42 오류"), [ids[1]]);
        assert!(find("없음").is_empty());
        let (page, more) = h.list(&CaptureFilter::default(), "", 1, 2);
        assert_eq!((page.iter().map(|e| e.id).collect::<Vec<_>>(), more), (vec![ids[3], ids[2]], true));
        // Windows는 열린 파일을 지우지 못한다.
        drop(h);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn fr_cap_078_079_retention_deletes_blobs_not_user_files() {
        let (d, f) = (dir("keep"), Fake::new(Profile::Macos));
        let h = History::open(&d, &f).unwrap();
        let mine = d.join("mine.png");
        std::fs::write(&mine, b"user file").unwrap();
        let day = 86_400;
        let old = NewCapture { file: Some(&mine), ..Default::default() };
        let a = h.add(&img(1), &old, 0).unwrap();
        let b = h.add(&img(2), &NewCapture::default(), 0).unwrap();
        let c = h.add(&img(3), &NewCapture::default(), 40 * day).unwrap();
        h.set_kept(b, true).unwrap();
        assert_eq!(files(&d), 6);
        assert_eq!(h.enforce(41 * day, 0, 1024).unwrap(), 0, "0이면 기간 제한이 없다");
        assert_eq!(h.enforce(41 * day, 30, 1024).unwrap(), 1);
        assert!(h.get(a).is_none() && h.get(b).is_some() && h.get(c).is_some());
        assert_eq!(files(&d), 4);
        assert!(mine.exists());
        assert_eq!(h.clear(None).unwrap(), 1);
        assert_eq!(files(&d), 2, "보관한 항목만 남는다");
        // Windows는 열린 파일을 지우지 못한다.
        drop(h);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn fr_cap_085_original_is_replaced_and_strays_are_swept() {
        let (d, f) = (dir("redact"), Fake::new(Profile::Macos));
        let h = History::open(&d, &f).unwrap();
        let id = h.add(&img(1), &NewCapture::default(), 0).unwrap();
        let mut doc = Doc::default();
        doc.add(Shape::Step { at: (1.0, 2.0) }, Style::default());
        h.set_doc(id, &doc).unwrap();
        h.set_text(id, "a@b.com").unwrap();
        h.replace_original(id, &img(9)).unwrap();
        assert_eq!(h.image(id).unwrap(), img(9));
        assert_eq!(h.doc(id).unwrap(), Doc::default());
        assert!(h.list(&CaptureFilter::default(), "a@b.com", 0, 9).0.is_empty(), "옛 글자도 남지 않는다");
        assert_eq!(files(&d), 2);
        std::fs::write(d.join("blobs/capture/dead.tmp"), b"x").unwrap();
        drop(h);
        let h = History::open(&d, &f).unwrap();
        assert_eq!(files(&d), 2);
        // Windows는 열린 파일을 지우지 못한다.
        drop(h);
        std::fs::remove_dir_all(d).unwrap();
    }
}
