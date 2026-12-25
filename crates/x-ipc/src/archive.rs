//! 압축 작업의 메시지 (specs/04 §8).
//!
//! 흐름: 에이전트 `Hello` → 워커 `Hello` → 에이전트 `Start`(+핸들) → 워커가 샌드박스에 들어가고 `Ready`
//! → 작업별 메시지 → 워커 `Done` 또는 `Failed` → 종료.
//!
//! 원본은 워커가 `Need`로 달라고 할 때 에이전트가 묶음으로 열어 `Sources`로 넘긴다 (`crate::sources`).

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// 암호. 버릴 때 지우고 `Debug`에 값을 내지 않는다 (FR-ARC-058).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// 자동 추정의 후보 (FR-ARC-021).
pub const CANDIDATES: [&str; 6] = ["cp949", "shift-jis", "gbk", "big5", "cp437", "utf-8"];

/// 전체 목록에서 고를 수 있는 인코딩 (여섯 후보 다음에 보인다).
pub const OTHERS: [&str; 22] = [
    "euc-jp",
    "iso-2022-jp",
    "gb18030",
    "windows-1250",
    "windows-1251",
    "windows-1252",
    "windows-1253",
    "windows-1254",
    "windows-1255",
    "windows-1256",
    "windows-1257",
    "windows-1258",
    "windows-874",
    "ibm866",
    "koi8-r",
    "koi8-u",
    "iso-8859-2",
    "iso-8859-5",
    "iso-8859-7",
    "iso-8859-15",
    "macintosh",
    "x-mac-cyrillic",
];

/// 압축 폭탄 한도 (FR-ARC-074).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub ratio: u64,
    /// 풀린 크기가 이 값 이하면 비율을 보지 않는다.
    pub ratio_min_bytes: u64,
    pub size_bytes: u64,
    pub entries: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self { ratio: 200, ratio_min_bytes: 1 << 30, size_bytes: 50 << 30, entries: 1_000_000 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Normalize {
    #[default]
    Nfc,
    Nfd,
    Keep,
}

/// 대상 파일 시스템의 이름 규칙 (FR-ARC-019).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameRules {
    /// Windows 계열(NTFS·FAT·exFAT·SMB): 예약 이름, 금지 문자, 끝의 점·공백을 바꾼다.
    pub windows: bool,
    pub case_sensitive: bool,
    /// 이름 하나의 최대 길이 (UTF-8 바이트).
    pub max_bytes: u32,
}

impl Default for NameRules {
    fn default() -> Self {
        Self { windows: false, case_sensitive: false, max_bytes: 255 }
    }
}

/// 압축 파일을 읽는 작업의 공통 옵션.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReadOpts {
    /// `None`이면 추정한다.
    pub encoding: Option<String>,
    /// 추정의 사전 확률에 쓰는 언어 코드 (`ko`, `ja`, `zh-Hant` …).
    pub locale: String,
    /// 먼저 시도할 암호들.
    pub passwords: Vec<Secret>,
    /// `Question::Password`로 물을 수 있는가. 아니면 암호가 없을 때 바로 실패한다.
    pub ask_password: bool,
    pub limits: Limits,
    pub normalize: Normalize,
    pub rules: NameRules,
    /// 지역 시각과 UTC의 차(초). 형식이 지역 시각만 저장할 때 쓴다. 워커는 시간대 파일을 읽지 못한다.
    pub utc_offset: i32,
}

/// 이름이 겹치는 항목을 처리하는 방법.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Collision {
    #[default]
    Rename,
    Overwrite,
    Skip,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExtractOpts {
    pub read: ReadOpts,
    /// 고른 항목(목록에 보인 경로). 폴더는 하위 전체를 뜻한다. 결과 경로는 고른 항목의 상위 폴더를 뗀 것이다.
    pub select: Option<Vec<String>>,
    pub collision: Collision,
    /// 거부가 하나라도 있으면 실패로 끝낸다 (FR-ARC-079).
    pub strict: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CreateFormat {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    TarLz4,
}

impl CreateFormat {
    pub const ALL: [CreateFormat; 8] =
        [Self::Zip, Self::SevenZ, Self::Tar, Self::TarGz, Self::TarBz2, Self::TarXz, Self::TarZst, Self::TarLz4];

    /// 설정과 커맨드 인자에 쓰는 이름이자 확장자.
    pub fn id(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::SevenZ => "7z",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarXz => "tar.xz",
            Self::TarZst => "tar.zst",
            Self::TarLz4 => "tar.lz4",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.id() == s)
    }

    /// 암호와 분할을 지원하는가 (FR-ARC-045, 046).
    pub fn supports_password(self) -> bool {
        matches!(self, Self::Zip | Self::SevenZ)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Preset {
    Store,
    Fast,
    #[default]
    Normal,
    Max,
}

impl Preset {
    pub const ALL: [Preset; 4] = [Self::Store, Self::Fast, Self::Normal, Self::Max];
    pub fn id(self) -> &'static str {
        match self {
            Self::Store => "store",
            Self::Fast => "fast",
            Self::Normal => "normal",
            Self::Max => "max",
        }
    }
    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == s)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateOpts {
    pub format: CreateFormat,
    pub preset: Preset,
    /// 스테이징 안에 만들 파일 이름. 분할이면 뒤에 `.001`이 붙는다.
    pub file_name: String,
    pub password: Option<Secret>,
    pub encrypt_names: bool,
    /// 0이면 나누지 않는다.
    pub split_bytes: u64,
    pub threads: u32,
    pub normalize: Normalize,
    pub exclude: Vec<String>,
    pub store_compressed: bool,
    pub solid: bool,
    pub follow_symlinks: bool,
    pub utc_offset: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum JobKind {
    /// 탐색 창. 목록을 보내고 창이 닫힐 때까지 요청을 받는다.
    Browse(ReadOpts),
    Extract(ExtractOpts),
    Verify(ReadOpts),
    /// 손상된 ZIP에서 읽을 수 있는 항목만 골라 새 ZIP으로 쓴다 (FR-ARC-086). 값은 새 파일 이름.
    Repair(ReadOpts, String),
    Create(CreateOpts),
    /// 이미지 하나를 해독해 픽셀을 두 번째 핸들에 쓴다 (`crate::media`).
    Image,
    /// 첫 핸들에서 픽셀 프레임을 읽어 두 번째 핸들에 GIF로 쓴다 (FR-CAP-052).
    Gif {
        fps: u32,
    },
}

/// 작업 시작. 핸들 순서: 원본들(`held`이면), 그 뒤에 스테이징 폴더(`staging`이면).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub kind: JobKind,
    /// 첫 원본의 파일 이름. 읽기 작업에서 확장자를 본다.
    pub name: String,
    /// 원본의 수. 읽기 작업에서는 이어 읽을 조각이고, 압축에서는 넣을 항목이다.
    pub sources: u32,
    /// 원본의 핸들을 이 메시지에 실었다. 아니면 워커가 [`FromWorker::Need`]로 달라고 한다.
    pub held: bool,
    pub staging: bool,
    /// 핸들 없이 경로로 읽어도 되는 곳 (압축할 폴더). 샌드박스의 허용 목록이 된다.
    pub reach: Vec<std::path::PathBuf>,
}

impl Job {
    /// 핸들을 모두 함께 보내는 작업.
    pub fn held(kind: JobKind, name: impl Into<String>, sources: u32) -> Self {
        Self { kind, name: name.into(), sources, held: true, staging: false, reach: Vec::new() }
    }
}

/// 한 번에 주고받는 원본의 수.
pub const SOURCE_BATCH: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceKind {
    /// 파일이나 폴더. 핸들이 순서대로 딸려 온다.
    Handle,
    /// 고른 것이 심볼릭 링크다. 따라가지 않는다 (FR-ARC-049).
    Link { target: Vec<u8>, mtime: i64 },
    /// 장치, FIFO, 소켓.
    Special,
    /// 그 사이에 사라졌거나 열 수 없다 (FR-ARC-050).
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceInfo {
    pub name: String,
    pub kind: SourceKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ToWorker {
    Hello {
        version: u32,
    },
    Start(Box<Job>),
    /// [`FromWorker::Need`]의 답. 핸들이 딸려 온다.
    Sources(Vec<SourceInfo>),
    /// `Opened` 뒤: 인코딩을 바꿔 다시 해석한다. 압축 파일을 다시 읽지 않는다.
    Reencode(String),
    /// `Proceed` 앞: 목록이 길어 나눠 보내는 뺄 항목들.
    Skip(Vec<u32>),
    /// `Opened` 뒤: 이 항목들을 빼고 쓰기 시작한다.
    Proceed {
        skip: Vec<u32>,
    },
    Answer(Answer),
    Pause(bool),
    Cancel,
    /// 탐색: 항목 하나를 미리 본다.
    Preview {
        index: u32,
        max_bytes: u64,
        max_pixels: u32,
    },
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    Password(Secret),
    /// 한도를 넘어도 계속한다.
    Continue,
    Stop,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Question {
    /// `wrong`이면 방금 받은 암호가 틀렸다. `tried`는 미리 받은 암호 중 시도한 개수다.
    Password { wrong: bool, tried: u32 },
    /// 압축 폭탄 한도 (FR-ARC-074).
    Limit { archive_bytes: u64, written: u64, entries: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Hardlink,
    Special,
}

/// 항목을 만들지 않은 이유 (specs/04 §8.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Reason {
    PathTraversal,
    LinkEscape,
    SpecialFile,
    NameInvalid,
    Checksum,
    /// 지원하지 않는 압축 방식.
    Unsupported,
    /// 읽을 수 없었다 (손상, 압축 중 사라진 원본).
    Unreadable,
    /// 따라가면 자기 상위 폴더로 돌아오거나 같은 폴더를 거듭 넣게 되는 링크.
    LinkLoop,
}

impl Reason {
    pub fn id(self) -> &'static str {
        match self {
            Self::PathTraversal => "path-traversal",
            Self::LinkEscape => "link-escape",
            Self::SpecialFile => "special-file",
            Self::NameInvalid => "name-invalid",
            Self::Checksum => "checksum",
            Self::Unsupported => "unsupported-method",
            Self::Unreadable => "unreadable",
            Self::LinkLoop => "link-loop",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntryInfo {
    pub index: u32,
    /// 정책을 거친 상대 경로. 거부될 항목은 디코딩한 이름 그대로다.
    pub path: String,
    pub kind: EntryKind,
    pub size: Option<u64>,
    pub packed: Option<u64>,
    /// 유닉스 초.
    pub mtime: Option<i64>,
    pub encrypted: bool,
    pub rejected: Option<Reason>,
}

/// 인코딩 후보 하나와 그 인코딩으로 읽은 표본 이름 (FR-ARC-024).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub encoding: String,
    pub score: f32,
    pub samples: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EncodingReport {
    /// 적용한 인코딩.
    pub encoding: String,
    pub confidence: f32,
    /// 이름 인코딩이 선언되지 않은 항목이 있다. 거짓이면 화면에 인코딩을 보이지 않는다.
    pub undeclared: bool,
    /// 물어봐야 할 만큼 확신이 낮다 (FR-ARC-023).
    pub ambiguous: bool,
    pub candidates: Vec<Candidate>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Opened {
    /// 실제 형식 이름 (`zip`, `tar.gz` …).
    pub format: String,
    /// 확장자가 가리키는 형식과 다르다 (FR-ARC-001).
    pub mismatch: bool,
    pub encoding: EncodingReport,
    pub entries: u64,
    /// 선언된 풀린 크기의 합. 믿지 않는다.
    pub total_bytes: u64,
    /// 최상위 항목 이름. `__MACOSX`와 `.DS_Store`는 빼고 최대 둘 (FR-ARC-010).
    pub top: Vec<String>,
    /// 앞부분을 먼저 풀어야 하는 솔리드 압축.
    pub solid: bool,
    pub encrypted: bool,
    pub comment: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub bytes: u64,
    pub total_bytes: u64,
    pub entries: u64,
    pub total_entries: u64,
    pub current: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub name: String,
    pub reason: Reason,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub entries: u64,
    pub bytes: u64,
    /// (원래 이름, 바꾼 이름)
    pub renamed: Vec<(String, String)>,
    pub skipped: Vec<String>,
    pub rejected: Vec<Problem>,
    /// 풀지 않은 macOS 부가 정보 항목 수 (`__MACOSX`, `.DS_Store`).
    pub metadata: u64,
    /// 통한 암호가 미리 받은 목록의 몇 번째였는가.
    pub password_index: Option<u32>,
    /// 만든 파일 이름 (압축, 복구).
    pub files: Vec<String>,
    /// 끝 표시가 없는 tar였다. 항목 사이에서 잘렸으면 뒤의 항목이 더 있었는지 알 수 없다.
    pub unterminated: bool,
}

/// 메시지 하나에 담는 목록의 어림 크기. 프레임 한도보다 넉넉히 작다.
pub const CHUNK_BYTES: usize = 4 << 20;

impl Report {
    /// 앞서 온 묶음의 목록을 앞에 붙인다.
    pub fn after(mut self, mut early: Report) -> Self {
        early.renamed.append(&mut self.renamed);
        early.skipped.append(&mut self.skipped);
        early.rejected.append(&mut self.rejected);
        Self { renamed: early.renamed, skipped: early.skipped, rejected: early.rejected, ..self }
    }

    /// 목록이 차지하는 어림 크기.
    pub fn weight(&self) -> usize {
        let r: usize = self.renamed.iter().map(|(a, b)| a.len() + b.len() + 64).sum();
        let s: usize = self.skipped.iter().map(|s| s.len() + 32).sum();
        r + s + self.rejected.iter().map(|p| p.name.len() + 40).sum::<usize>()
    }

    /// 한 메시지에 들어가도록 나눈다. 마지막 것이 `Done`에 실린다.
    pub fn split(mut self) -> (Vec<Report>, Report) {
        let (mut out, mut now, mut size) = (Vec::new(), Report::default(), 0);
        if self.weight() <= CHUNK_BYTES {
            return (out, self);
        }
        let mut grow = |now: &mut Report, n: usize| {
            size += n;
            if size > CHUNK_BYTES {
                size = n;
                out.push(std::mem::take(now));
            }
        };
        for x in std::mem::take(&mut self.renamed) {
            grow(&mut now, x.0.len() + x.1.len() + 64);
            now.renamed.push(x);
        }
        for x in std::mem::take(&mut self.skipped) {
            grow(&mut now, x.len() + 32);
            now.skipped.push(x);
        }
        for x in std::mem::take(&mut self.rejected) {
            grow(&mut now, x.name.len() + 40);
            now.rejected.push(x);
        }
        out.push(now);
        (out, self)
    }
}

/// `strict`로 끝난 작업이 이름을 알려 주는 항목 수. 전체 수는 따로 보낸다.
pub const MAX_STRICT: usize = 1000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PreviewData {
    /// 앞부분 글자. `truncated`면 뒤가 더 있다.
    Text {
        text: String,
        truncated: bool,
    },
    /// 워커가 해석한 픽셀 (RGBA, 행 순서). 셸은 원본 이미지 바이트를 해석하지 않는다.
    Image {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    Unavailable(PreviewReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreviewReason {
    TooLarge,
    /// 실행 파일·스크립트·설치 파일 (FR-ARC-078).
    Executable,
    NotPreviewable,
    Unreadable,
    Password,
}

/// 작업 전체의 실패.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum Failure {
    #[error("cancelled")]
    Cancelled,
    /// 아는 형식이지만 지원하지 않는다. 값은 형식이나 방식 이름.
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("not an archive")]
    UnknownFormat,
    #[error("corrupt")]
    Corrupt,
    #[error("password required")]
    PasswordRequired,
    #[error("wrong password")]
    WrongPassword,
    #[error("limit exceeded")]
    Limit,
    #[error("no space left")]
    NoSpace,
    #[error("needs more memory: {0} MiB")]
    Memory(u64),
    #[error("rejected entries in strict mode")]
    Strict { items: Vec<Problem>, total: u64 },
    #[error("nothing to do")]
    Empty,
    #[error("sandbox unavailable")]
    Sandbox,
    #[error("io")]
    Io,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum FromWorker {
    Hello {
        version: u32,
    },
    /// 샌드박스에 들어갔다. 값은 격리 수단 이름이고, 격리하지 못하는 OS면 `None`이다.
    Ready {
        sandbox: Option<String>,
    },
    /// 원본 `first`부터 `count`개를 열어 달라. 답은 [`ToWorker::Sources`]다.
    Need {
        first: u32,
        count: u32,
    },
    Opened(Box<Opened>),
    /// 목록 묶음. `last`면 끝이다.
    Entries {
        items: Vec<EntryInfo>,
        last: bool,
    },
    Question(Question),
    Progress(Progress),
    Preview {
        index: u32,
        data: PreviewData,
    },
    /// `Done` 앞: 길어서 나눠 보내는 결과 목록.
    Partial(Box<Report>),
    Done(Box<Report>),
    Failed(Failure),
}

/// 겹치는 이름에 번호를 붙인다: `이름 2.확장자` (FR-ARC-015). `.tar.gz` 같은 겹 확장자는 통째로 둔다.
pub fn numbered_name(name: &str, n: u32) -> String {
    let dot = match name.rfind('.') {
        Some(0) | None => return format!("{name} {n}"),
        Some(i) => i,
    };
    // `v1.2 자료`처럼 점 뒤가 확장자로 보이지 않으면 끝에 붙인다.
    if name[dot + 1..].is_empty() || name[dot + 1..].len() > 12 || name[dot + 1..].contains(' ') {
        return format!("{name} {n}");
    }
    let stem = &name[..dot];
    let cut = match stem.to_ascii_lowercase().strip_suffix(".tar") {
        Some(s) if !s.is_empty() => s.len(),
        _ => dot,
    };
    format!("{} {n}{}", &name[..cut], &name[cut..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_arc_079_long_reports_split_and_join() {
        let name = |i: usize| format!("{i}{}", "가".repeat(300));
        let r = Report {
            entries: 7,
            renamed: (0..9000).map(|i| (name(i), name(i + 1))).collect(),
            skipped: (0..9000).map(name).collect(),
            rejected: (0..9000).map(|i| Problem { name: name(i), reason: Reason::Checksum }).collect(),
            ..Report::default()
        };
        let (early, last) = r.clone().split();
        assert!(early.len() > 3);
        for m in &early {
            assert!(crate::encode(&FromWorker::Partial(Box::new(m.clone()))).unwrap().len() < 2 * CHUNK_BYTES);
        }
        let early = early.into_iter().reduce(|a, b| b.after(a)).unwrap();
        assert_eq!(last.after(early), r);
        assert_eq!(Report::default().split().0.len(), 0);
    }

    #[test]
    fn fr_arc_015_numbering() {
        for (name, want) in [
            ("자료.zip", "자료 2.zip"),
            ("a.tar.gz", "a 2.tar.gz"),
            ("폴더", "폴더 2"),
            (".bashrc", ".bashrc 2"),
            ("v1.2 최종", "v1.2 최종 2"),
            ("끝점.", "끝점. 2"),
        ] {
            assert_eq!(numbered_name(name, 2), want);
        }
    }
}
