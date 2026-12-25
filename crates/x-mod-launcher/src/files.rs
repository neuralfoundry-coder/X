//! 파일 검색 화면의 필터 (FR-LAU-042): `종류:pdf 수정:7일 보고서`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileKind {
    Folder,
    /// 확장자 목록 (소문자).
    Ext(Vec<String>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileFilter {
    pub text: String,
    pub kind: Option<FileKind>,
    /// 최근 며칠 안에 수정한 것만.
    pub modified_days: Option<u32>,
}

const GROUPS: &[(&[&str], &[&str])] = &[
    (&["이미지", "그림", "image"], &["png", "jpg", "jpeg", "gif", "heic", "webp", "tiff", "svg"]),
    (
        &["문서", "document", "doc"],
        &["pdf", "docx", "doc", "hwp", "hwpx", "txt", "md", "pages", "rtf", "pptx", "xlsx", "key", "numbers"],
    ),
    (&["동영상", "비디오", "영상", "video"], &["mp4", "mov", "mkv", "avi", "webm", "m4v"]),
    (&["음악", "오디오", "audio", "music"], &["mp3", "m4a", "flac", "wav", "aac", "ogg"]),
    (&["압축", "archive"], &["zip", "7z", "tar", "gz", "rar", "xz", "dmg"]),
];

fn kind(v: &str) -> Option<FileKind> {
    let v = v.trim_start_matches('.').to_lowercase();
    if matches!(v.as_str(), "폴더" | "folder") {
        return Some(FileKind::Folder);
    }
    if let Some((_, exts)) = GROUPS.iter().find(|(names, _)| names.contains(&v.as_str())) {
        return Some(FileKind::Ext(exts.iter().map(|e| e.to_string()).collect()));
    }
    (!v.is_empty() && v.len() <= 10 && v.chars().all(|c| c.is_ascii_alphanumeric())).then(|| FileKind::Ext(vec![v]))
}

fn days(v: &str) -> Option<u32> {
    let named = match v.to_lowercase().as_str() {
        "오늘" | "today" => Some(1),
        "이번주" | "week" => Some(7),
        "이번달" | "month" => Some(31),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let at = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
    let n: u32 = v[..at].parse().ok()?;
    let unit = match &v[at..] {
        "" | "일" | "d" => 1,
        "주" | "w" => 7,
        "개월" | "달" | "mo" => 31,
        "년" | "y" => 366,
        _ => return None,
    };
    n.checked_mul(unit).filter(|d| (1..=36_600).contains(d))
}

impl FileFilter {
    pub fn parse(q: &str) -> Self {
        let mut f = Self::default();
        let mut words = Vec::new();
        for w in q.split_whitespace() {
            match w.split_once(':') {
                Some(("종류" | "kind", v)) if kind(v).is_some() => f.kind = kind(v),
                Some(("수정" | "modified", v)) if days(v).is_some() => f.modified_days = days(v),
                _ => words.push(w),
            }
        }
        f.text = if f.kind.is_none() && f.modified_days.is_none() { q.trim().into() } else { words.join(" ") };
        f
    }

    /// OS 색인에 보낼 이름들. 이름 없이 종류만 있으면 확장자로 찾는다.
    pub fn queries(&self) -> Vec<String> {
        match (&self.kind, self.text.is_empty()) {
            (_, false) => vec![self.text.clone()],
            (Some(FileKind::Ext(e)), true) => e.iter().map(|e| format!(".{e}")).collect(),
            _ => Vec::new(),
        }
    }

    pub fn accepts_kind(&self, name: &str, is_dir: bool) -> bool {
        match &self.kind {
            None => true,
            Some(FileKind::Folder) => is_dir,
            Some(FileKind::Ext(exts)) => {
                !is_dir && name.rsplit_once('.').is_some_and(|(_, e)| exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
            }
        }
    }

    pub fn accepts_modified(&self, modified: Option<i64>, now: i64) -> bool {
        self.modified_days.is_none_or(|d| modified.is_some_and(|m| m >= now - i64::from(d) * 86_400))
    }
}

/// 사람이 읽는 크기.
pub fn human_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[i]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_fr_lau_042() {
        let f = FileFilter::parse("종류:pdf 수정:2주 보고서 최종");
        assert_eq!(f.text, "보고서 최종");
        assert_eq!(f.modified_days, Some(14));
        assert!(f.accepts_kind("a.PDF", false) && !f.accepts_kind("a.txt", false) && !f.accepts_kind("x.pdf", true));
        assert!(f.accepts_modified(Some(100 * 86_400), 114 * 86_400));
        assert!(!f.accepts_modified(Some(100 * 86_400), 114 * 86_400 + 1) && !f.accepts_modified(None, 0));
        assert!(FileFilter::parse("종류:폴더 a").accepts_kind("a", true));
        assert!(FileFilter::parse("kind:image").queries().contains(&".png".to_string()));
        // 모르는 조건은 이름의 일부다.
        assert_eq!(FileFilter::parse("종류:?? 수정:x a:b").text, "종류:?? 수정:x a:b");
        assert!(FileFilter::parse("").queries().is_empty());
        assert_eq!((human_size(999), human_size(1_500_000)), ("999 B".into(), "1.5 MB".into()));
    }

    proptest::proptest! {
        #[test]
        fn never_panics_fr_lau_042(q in ".{0,40}") {
            let _ = FileFilter::parse(&q).queries();
        }
    }
}
