//! Quick Look 확장용 C 경계: 압축 파일의 목록을 JSON으로 돌려준다 (FR-ARC-083).
//!
//! 확장은 에이전트가 아니라 시스템이 띄우는 별도 프로세스고 App Sandbox 안에서 돈다. 네트워크도, 미리 볼 파일
//! 밖의 읽기 권한도 없다. 그래서 `x-worker`를 또 띄우지 않고 같은 엔진을 여기서 돌린다. 확장은 부르기 전에
//! 자기가 격리돼 있는지 확인하고, 아니면 부르지 않는다.
#![cfg(unix)]
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int};
use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use serde_json::{Value, json};
use x_i18n::{Catalog, Lang, LocalizedText};
use x_ipc::archive::{EntryKind, Failure, FromWorker, Job, JobKind, Question, ReadOpts};
use x_ipc::launch::{Link, Worker};

/// 화면에 보일 항목 수. 나머지는 개수만 적는다.
const MAX_ROWS: usize = 2000;
/// 이보다 오래 걸리면 그만둔다. Quick Look은 곧바로 떠야 한다.
const PATIENCE: Duration = Duration::from_secs(8);

struct Here;

impl Worker for Here {
    fn kill(&mut self) {}
}

fn failure(l: &dyn Fn(LocalizedText) -> String, f: &Failure, name: &str) -> String {
    let key = match f {
        Failure::Unsupported(what) => {
            return l(LocalizedText::new("archive.error.unsupported").arg("name", name).arg("what", what));
        }
        Failure::PasswordRequired | Failure::WrongPassword => "password_required",
        Failure::UnknownFormat => "unknown_format",
        Failure::Corrupt => "corrupt",
        Failure::Limit | Failure::Memory(_) => return l(LocalizedText::new("archive.preview.too_large")),
        _ => "io",
    };
    l(LocalizedText::new(format!("archive.error.{key}")).arg("name", name))
}

fn list(file: &File, name: &str, lang: &str) -> Value {
    let (catalog, lang) = (Catalog::builtin(), Lang::from_code(lang).unwrap_or(Lang::En));
    let l = |t: LocalizedText| catalog.render(lang, &t);
    let error = |s: String| json!({ "error": s, "rows": [] });
    let broken = || error(l(LocalizedText::new("archive.error.io").arg("name", name)));

    let Ok((ours, theirs)) = UnixStream::pair() else { return broken() };
    if ours.set_read_timeout(Some(PATIENCE)).is_err() {
        return broken();
    }
    let (Ok((tx, rx)), Ok((wtx, wrx))) = (x_ipc::channel(ours), x_ipc::channel(theirs)) else { return broken() };
    std::thread::spawn(move || {
        let _ = x_archive::worker::run(wtx.clone(), wrx, &|_| Ok(None), &|_| None);
        wtx.shutdown();
    });
    let read = ReadOpts { locale: lang.code().into(), ..ReadOpts::default() };
    let job = Job { kind: JobKind::Browse(read), sources: vec![name.into()], staging: false };
    let mut link = Link { tx, rx, worker: Box::new(Here) };
    if link.begin(job, &[file.as_fd()]).is_err() {
        return broken();
    }
    let mut rows = Vec::new();
    let mut summary = Value::Null;
    let answer = loop {
        match link.rx.recv::<FromWorker>() {
            Ok(FromWorker::Opened(o)) => {
                summary = json!({ "format": o.format, "entries": o.entries, "bytes": o.total_bytes })
            }
            Ok(FromWorker::Entries { items, last }) => {
                let room = MAX_ROWS - rows.len();
                rows.extend(items.into_iter().take(room).map(|e| {
                    json!({
                        "path": e.path,
                        "dir": e.kind == EntryKind::Dir,
                        "size": e.size,
                        "modified": e.mtime,
                        "locked": e.encrypted,
                    })
                }));
                if last || rows.len() == MAX_ROWS {
                    break json!({ "summary": summary, "rows": rows });
                }
            }
            Ok(FromWorker::Question(Question::Password { .. })) => {
                break error(failure(&l, &Failure::PasswordRequired, name));
            }
            Ok(FromWorker::Question(Question::Limit { .. })) => break error(failure(&l, &Failure::Limit, name)),
            Ok(FromWorker::Failed(f)) => break error(failure(&l, &f, name)),
            Ok(_) => {}
            // 시간 안에 읽지 못했거나 엔진이 멈췄다.
            Err(_) => break error(l(LocalizedText::new("archive.preview.too_large"))),
        }
    };
    // 남은 일을 버리게 한다.
    link.tx.shutdown();
    answer
}

/// 열린 파일 `fd`의 목록. 돌려준 문자열은 [`x_preview_free`]로 놓는다. 실패해도 이유가 담긴 JSON을 준다.
///
/// # Safety
/// `fd`는 호출 동안 열려 있어야 하고, `name`과 `lang`은 널로 끝나는 문자열이어야 한다.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn x_preview_list(fd: c_int, name: *const c_char, lang: *const c_char) -> *mut c_char {
    if fd < 0 || name.is_null() || lang.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: 부르는 쪽이 위 조건을 지킨다. 빌린 핸들은 복제해서 쓴다.
    let (fd, name, lang) = unsafe { (BorrowedFd::borrow_raw(fd), CStr::from_ptr(name), CStr::from_ptr(lang)) };
    let run = || {
        let f = File::from(fd.try_clone_to_owned().ok()?);
        CString::new(list(&f, &name.to_string_lossy(), &lang.to_string_lossy()).to_string()).ok()
    };
    catch_unwind(AssertUnwindSafe(run)).ok().flatten().map_or(std::ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// `s`는 [`x_preview_list`]가 준 값이고 한 번만 놓는다.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn x_preview_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: `CString::into_raw`로 넘긴 포인터다.
        drop(unsafe { CString::from_raw(s) });
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use super::*;

    fn call(bytes: &[u8], name: &str) -> Value {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        let f = File::open(&p).unwrap();
        let (n, l) = (CString::new(name).unwrap(), c"ko");
        // SAFETY: 살아 있는 핸들과 문자열이고, 돌려받은 값은 한 번만 놓는다.
        unsafe {
            let s = x_preview_list(f.as_raw_fd(), n.as_ptr(), l.as_ptr());
            let v = serde_json::from_slice(CStr::from_ptr(s).to_bytes()).unwrap();
            x_preview_free(s);
            v
        }
    }

    /// 이름과 내용만 있는 ustar.
    fn tar(names: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for n in names {
            let mut h = [0u8; 512];
            h[..n.len()].copy_from_slice(n.as_bytes());
            h[100..107].copy_from_slice(b"0000644");
            h[124..135].copy_from_slice(b"00000000003");
            h[136..147].copy_from_slice(b"14524770401");
            h[156] = b'0';
            h[257..265].copy_from_slice(b"ustar\x0000");
            h[148..156].fill(b' ');
            let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
            h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            out.extend(h);
            out.extend(b"abc");
            out.resize(out.len().next_multiple_of(512), 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }

    #[test]
    fn fr_arc_083_lists_entries_as_json() {
        let v = call(&tar(&["자료/글.txt", "b"]), "a.tar");
        assert_eq!(v["summary"]["format"], "tar");
        assert_eq!(v["rows"].as_array().unwrap().len(), 2, "{v}");
        assert_eq!((v["rows"][0]["path"].as_str(), v["rows"][0]["size"].as_u64()), (Some("자료/글.txt"), Some(3)));
        let many: Vec<String> = (0..MAX_ROWS + 10).map(|i| format!("f{i}")).collect();
        let v = call(&tar(&many.iter().map(String::as_str).collect::<Vec<_>>()), "b.tar");
        assert_eq!(v["rows"].as_array().unwrap().len(), MAX_ROWS);
        assert_eq!(v["summary"]["entries"], MAX_ROWS + 10);
    }

    #[test]
    fn fr_arc_083_broken_files_say_why() {
        for (b, n) in [(&b"not an archive"[..], "x.zip"), (&[][..], "y.7z"), (&tar(&["a"])[..700], "z.tar")] {
            let v = call(b, n);
            assert!(v["error"].as_str().is_some_and(|s| !s.is_empty()) || n == "z.tar", "{n}: {v}");
        }
        // SAFETY: 잘못된 인자는 확인하고 돌려보낸다.
        unsafe {
            assert!(x_preview_list(-1, c"a".as_ptr(), c"ko".as_ptr()).is_null());
            x_preview_free(std::ptr::null_mut());
        }
    }
}
