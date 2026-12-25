//! 스니펫 (FR-LAU-090, 092, 094, 099): `snippets.toml` 읽기·쓰기, 자리표시자, 저장할 때의 검사.
//!
//! ```toml
//! [[snippet]]
//! name = "집 주소"
//! body = "서울시 …"
//! keyword = ";addr"        # 선택
//! tags = ["개인"]          # 선택
//! expand = "immediate"     # "immediate" | "delimiter"
//! ```
//!
//! 파일은 사람이 고치고 동기화하는 원본이다. X가 고칠 때도 주석과 순서를 지킨다.

use std::path::{Path, PathBuf};

use chrono::{Datelike, Days, Months, NaiveDateTime, Timelike};
use serde::Deserialize;
use unicode_segmentation::UnicodeSegmentation;

use crate::expand::{Script, keystrokes};

/// 확장 시점 (FR-LAU-094).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trigger {
    /// 키워드 마지막 글자에서 바로.
    #[default]
    Immediate,
    /// 공백·문장 부호·Enter 뒤.
    Delimiter,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Trigger::Immediate => "immediate",
            Trigger::Delimiter => "delimiter",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Snippet {
    pub name: String,
    pub body: String,
    pub keyword: Option<String>,
    pub tags: Vec<String>,
    pub expand: Trigger,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnippetError {
    EmptyName,
    EmptyBody,
    DuplicateName,
    DuplicateKeyword(String),
    /// 공백이 들었거나 자판으로 칠 수 없는 글자, 로마자와 한글이 섞인 키워드.
    BadKeyword(String),
    /// 한글로 끝나는 키워드에 즉시 확장을 골랐다.
    HangulNeedsDelimiter(String),
    UnknownPlaceholder(String),
    UnclosedPlaceholder,
    /// 파일을 읽거나 쓰지 못했다.
    File,
}

impl SnippetError {
    pub fn message(&self) -> x_i18n::LocalizedText {
        use x_i18n::LocalizedText as T;
        match self {
            SnippetError::EmptyName => T::new("launcher.snippets.error.name"),
            SnippetError::EmptyBody => T::new("launcher.snippets.error.body"),
            SnippetError::DuplicateName => T::new("launcher.snippets.error.duplicate_name"),
            SnippetError::DuplicateKeyword(k) => {
                T::new("launcher.snippets.error.duplicate_keyword").arg("keyword", k.as_str())
            }
            SnippetError::BadKeyword(k) => T::new("launcher.snippets.error.keyword").arg("keyword", k.as_str()),
            SnippetError::HangulNeedsDelimiter(k) => {
                T::new("launcher.snippets.error.hangul").arg("keyword", k.as_str())
            }
            SnippetError::UnknownPlaceholder(p) => {
                T::new("launcher.snippets.error.placeholder").arg("name", p.as_str())
            }
            SnippetError::UnclosedPlaceholder => T::new("launcher.snippets.error.unclosed"),
            SnippetError::File => T::new("launcher.snippets.error.file"),
        }
    }
}

/// 저장은 하되 알려 줄 것 (FR-LAU-099).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnippetWarning {
    /// 두 키워드 중 하나가 다른 하나의 접두다. 즉시 확장이면 긴 쪽을 칠 수 없다.
    Prefix(String),
    CommonWord(String),
}

impl SnippetWarning {
    pub fn message(&self) -> x_i18n::LocalizedText {
        use x_i18n::LocalizedText as T;
        match self {
            SnippetWarning::Prefix(k) => T::new("launcher.snippets.warn.prefix").arg("keyword", k.as_str()),
            SnippetWarning::CommonWord(k) => T::new("launcher.snippets.warn.common").arg("keyword", k.as_str()),
        }
    }
}

const COMMON_WORDS: &[&str] = &[
    "a", "an", "the", "is", "are", "was", "to", "of", "in", "on", "at", "it", "and", "or", "for", "you", "he", "she",
    "we", "me", "my", "his", "her", "do", "go", "be", "no", "yes", "ok", "hi", "hello", "addr", "address", "mail",
    "email", "name", "date", "time", "today", "thanks", "home", "work", "phone", "test", "sig", "이", "그", "저", "나",
    "너", "네", "예", "것", "수", "등", "및", "안녕", "주소", "이름", "메일", "전화", "날짜", "시간", "오늘", "감사",
    "집", "회사", "우리", "있다", "없다", "하다",
];

impl Snippet {
    /// 저장해도 되는지 검사한다. `others`에는 자기 자신을 넣지 않는다.
    pub fn validate(&self, others: &[Snippet]) -> Result<Vec<SnippetWarning>, SnippetError> {
        if self.name.trim().is_empty() {
            return Err(SnippetError::EmptyName);
        }
        if self.body.is_empty() {
            return Err(SnippetError::EmptyBody);
        }
        if others.iter().any(|o| o.name == self.name) {
            return Err(SnippetError::DuplicateName);
        }
        parse_body(&self.body)?;
        let Some(k) = self.keyword.as_deref() else { return Ok(Vec::new()) };
        let (strokes, script) = keystrokes(k).ok_or_else(|| SnippetError::BadKeyword(k.into()))?;
        if script == Script::Hangul && self.expand == Trigger::Immediate && ends_in_hangul(k) {
            return Err(SnippetError::HangulNeedsDelimiter(k.into()));
        }
        let mut warn = Vec::new();
        for o in others.iter().filter_map(|o| o.keyword.as_deref()) {
            // 자판과 무관하게 찾으므로 글자가 아니라 키 순서로 비교한다 (FR-LAU-095).
            let Some((other, _)) = keystrokes(o) else { continue };
            if other == strokes {
                return Err(SnippetError::DuplicateKeyword(o.into()));
            }
            if other.starts_with(&strokes) || strokes.starts_with(&other) {
                warn.push(SnippetWarning::Prefix(o.into()));
            }
        }
        if COMMON_WORDS.contains(&k.to_lowercase().as_str()) {
            warn.push(SnippetWarning::CommonWord(k.into()));
        }
        Ok(warn)
    }
}

pub fn ends_in_hangul(k: &str) -> bool {
    k.chars().last().is_some_and(|c| x_hangul::is_syllable(c) || x_hangul::is_compat_jamo(c))
}

// ───────────────────────────── 자리표시자 ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OffsetUnit {
    Minute,
    Hour,
    Day,
    Month,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    Text(String),
    Moment { format: String, offsets: Vec<(i32, OffsetUnit)> },
    Clipboard,
    Cursor,
}

const DATE_FORMAT: &str = "YYYY-MM-DD";
const TIME_FORMAT: &str = "HH:mm";

/// 본문을 조각으로 나눈다. `\{`, `\}`, `\\`는 글자 그대로다. 모르는 자리표시자는 오류다 (FR-LAU-092).
pub fn parse_body(body: &str) -> Result<Vec<Part>, SnippetError> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut it = body.chars().peekable();
    let mut cursor = false;
    while let Some(c) = it.next() {
        match c {
            '\\' if matches!(it.peek(), Some('{' | '}' | '\\')) => text.extend(it.next()),
            '{' => {
                let mut inner = String::new();
                loop {
                    match it.next() {
                        Some('}') => break,
                        Some(c) if c != '\n' && inner.chars().count() < 64 => inner.push(c),
                        _ => return Err(SnippetError::UnclosedPlaceholder),
                    }
                }
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)));
                }
                let part = parse_placeholder(&inner)
                    .filter(|p| *p != Part::Cursor || !cursor)
                    .ok_or(SnippetError::UnknownPlaceholder(inner))?;
                cursor |= part == Part::Cursor;
                parts.push(part);
            }
            c => text.push(c),
        }
    }
    if !text.is_empty() {
        parts.push(Part::Text(text));
    }
    Ok(parts)
}

/// `date`, `date:YYYY.MM.DD`, `date:+7d`, `date +7d`, `time:HH시 mm분 -30min`.
fn parse_placeholder(s: &str) -> Option<Part> {
    match s {
        "clipboard" => return Some(Part::Clipboard),
        "cursor" => return Some(Part::Cursor),
        _ => {}
    }
    let (default, rest) = if let Some(r) = s.strip_prefix("date") {
        (DATE_FORMAT, r)
    } else {
        (TIME_FORMAT, s.strip_prefix("time")?)
    };
    if !rest.is_empty() && !rest.starts_with([':', ' ', '+', '-']) {
        return None;
    }
    let mut rest = rest.strip_prefix(':').unwrap_or(rest).trim();
    let mut offsets = Vec::new();
    // 오프셋은 끝에서부터 떼어 낸다. 형식 안의 '-'(YYYY-MM-DD)와 섞이지 않게 숫자로 시작하는 것만 본다.
    while let Some(at) = rest.rfind(['+', '-']) {
        let Some(o) = parse_offset(&rest[at..]) else { break };
        offsets.insert(0, o);
        rest = rest[..at].trim_end();
    }
    let format = if rest.is_empty() { default } else { rest }.to_string();
    // 형식에 아는 토큰이 하나도 없으면 오타로 본다.
    (format_tokens(&format).iter().any(|t| matches!(t, Tok::Field(_)))).then_some(Part::Moment { format, offsets })
}

fn parse_offset(s: &str) -> Option<(i32, OffsetUnit)> {
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let s = &s[1..];
    let n = s.find(|c: char| !c.is_ascii_digit())?;
    let v: i32 = s[..n].parse().ok().filter(|v| *v <= 100_000)?;
    let (k, u) = match &s[n..] {
        "min" => (1, OffsetUnit::Minute),
        "h" => (1, OffsetUnit::Hour),
        "d" => (1, OffsetUnit::Day),
        "w" => (7, OffsetUnit::Day),
        "mo" | "M" => (1, OffsetUnit::Month),
        "y" => (12, OffsetUnit::Month),
        _ => return None,
    };
    Some((sign * v * k, u))
}

enum Tok {
    Field(&'static str),
    Lit(char),
}

fn format_tokens(f: &str) -> Vec<Tok> {
    const FIELDS: [&str; 11] = ["YYYY", "YY", "MM", "M", "DD", "D", "HH", "H", "mm", "ss", "E"];
    let mut out = Vec::new();
    let mut rest = f;
    while let Some(c) = rest.chars().next() {
        if let Some(k) = FIELDS.iter().find(|k| rest.starts_with(**k)) {
            out.push(Tok::Field(k));
            rest = &rest[k.len()..];
        } else {
            out.push(Tok::Lit(c));
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

fn format_moment(now: NaiveDateTime, format: &str, offsets: &[(i32, OffsetUnit)], weekdays: &[String; 7]) -> String {
    let mut t = now;
    for (n, u) in offsets {
        let n = *n;
        let next = match u {
            OffsetUnit::Minute => t.checked_add_signed(chrono::Duration::minutes(n.into())),
            OffsetUnit::Hour => t.checked_add_signed(chrono::Duration::hours(n.into())),
            OffsetUnit::Day if n >= 0 => t.checked_add_days(Days::new(n as u64)),
            OffsetUnit::Day => t.checked_sub_days(Days::new(n.unsigned_abs().into())),
            OffsetUnit::Month if n >= 0 => t.checked_add_months(Months::new(n as u32)),
            OffsetUnit::Month => t.checked_sub_months(Months::new(n.unsigned_abs())),
        };
        t = next.unwrap_or(t);
    }
    let mut out = String::new();
    for tok in format_tokens(format) {
        match tok {
            Tok::Lit(c) => out.push(c),
            Tok::Field(f) => out.push_str(&match f {
                "YYYY" => format!("{:04}", t.year()),
                "YY" => format!("{:02}", t.year().rem_euclid(100)),
                "MM" => format!("{:02}", t.month()),
                "M" => t.month().to_string(),
                "DD" => format!("{:02}", t.day()),
                "D" => t.day().to_string(),
                "HH" => format!("{:02}", t.hour()),
                "H" => t.hour().to_string(),
                "mm" => format!("{:02}", t.minute()),
                "ss" => format!("{:02}", t.second()),
                _ => weekdays[t.weekday().num_days_from_monday() as usize].clone(),
            }),
        }
    }
    out
}

/// 자리표시자를 채울 때 필요한 것.
#[derive(Clone, Debug)]
pub struct RenderCtx {
    pub now: NaiveDateTime,
    pub clipboard: String,
    /// 월요일부터.
    pub weekdays: [String; 7],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    pub text: String,
    /// `{cursor}` 뒤에 남은 글자 수(자소 묶음). 그만큼 왼쪽으로 옮긴다.
    pub cursor_back: usize,
}

pub fn render(body: &str, ctx: &RenderCtx) -> Result<Rendered, SnippetError> {
    let mut text = String::new();
    let mut cursor = None;
    for p in parse_body(body)? {
        match p {
            Part::Text(t) => text.push_str(&t),
            Part::Clipboard => text.push_str(&ctx.clipboard),
            Part::Cursor => cursor = Some(text.len()),
            Part::Moment { format, offsets } => {
                text.push_str(&format_moment(ctx.now, &format, &offsets, &ctx.weekdays));
            }
        }
    }
    let cursor_back = cursor.map_or(0, |at| graphemes(&text) - graphemes(&text[..at]));
    Ok(Rendered { text, cursor_back })
}

pub fn uses_clipboard(body: &str) -> bool {
    parse_body(body).is_ok_and(|p| p.contains(&Part::Clipboard))
}

/// 자소 묶음 수. Backspace와 화살표 한 번이 움직이는 단위다 (§8.6).
pub fn graphemes(s: &str) -> usize {
    s.graphemes(true).count()
}

/// 자리표시자로 해석되지 않게 막는다 (선택한 글을 스니펫으로 저장할 때).
pub fn escape_body(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '{' | '}' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

// ───────────────────────────── 파일 ─────────────────────────────

#[derive(Debug, Deserialize)]
struct FileDoc {
    #[serde(default)]
    snippet: Vec<Snippet>,
}

/// `snippets.toml`. 모든 항목을 검사하고 틀린 항목만 뺀다.
#[derive(Clone, Debug, Default)]
pub struct SnippetFile {
    path: Option<PathBuf>,
    pub items: Vec<Snippet>,
    /// (항목 이름, 이유). 파일 전체를 못 읽으면 이름이 비어 있다.
    pub errors: Vec<(String, SnippetError)>,
}

impl SnippetFile {
    pub fn load(dir: Option<&Path>) -> Self {
        let path = dir.map(|d| d.join("snippets.toml"));
        let Some(p) = &path else { return Self::default() };
        let mut f = Self { path: path.clone(), ..Default::default() };
        let raw = match std::fs::read_to_string(p) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return f,
            Err(_) => {
                f.errors.push((String::new(), SnippetError::File));
                return f;
            }
        };
        let Ok(doc) = toml::from_str::<FileDoc>(&raw) else {
            f.errors.push((String::new(), SnippetError::File));
            return f;
        };
        for mut s in doc.snippet {
            s.keyword = s.keyword.filter(|k| !k.is_empty());
            match s.validate(&f.items) {
                Ok(_) => f.items.push(s),
                // 손으로 고친 파일에서 한글 키워드의 확장 시점을 빼먹었으면 되는 방식으로 읽는다.
                Err(SnippetError::HangulNeedsDelimiter(_)) => {
                    s.expand = Trigger::Delimiter;
                    f.items.push(s);
                }
                Err(e) => f.errors.push((s.name.clone(), e)),
            }
        }
        f
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// 검사하고 파일 끝에 덧붙인다. 경고는 저장한 뒤 돌려준다.
    pub fn add(&mut self, s: Snippet) -> Result<Vec<SnippetWarning>, SnippetError> {
        let warn = s.validate(&self.items)?;
        self.edit(|doc| {
            let mut t = toml_edit::Table::new();
            t["name"] = toml_edit::value(&s.name);
            t["body"] = toml_edit::value(&s.body);
            if let Some(k) = &s.keyword {
                t["keyword"] = toml_edit::value(k);
                t["expand"] = toml_edit::value(s.expand.as_str());
            }
            if !s.tags.is_empty() {
                t["tags"] = toml_edit::value(s.tags.iter().collect::<toml_edit::Array>());
            }
            push_table(doc, "snippet", t)
        })?;
        self.items.push(s);
        Ok(warn)
    }

    pub fn remove(&mut self, name: &str) -> Result<(), SnippetError> {
        self.edit(|doc| remove_table(doc, "snippet", name))?;
        self.items.retain(|s| s.name != name);
        Ok(())
    }

    fn edit(&self, f: impl FnOnce(&mut toml_edit::DocumentMut) -> bool) -> Result<(), SnippetError> {
        let path = self.path.as_ref().ok_or(SnippetError::File)?;
        edit_toml(path, f).map_err(|()| SnippetError::File)
    }
}

/// `[[key]]` 배열에 표를 덧붙인다. 같은 이름이 다른 형식으로 쓰이고 있으면 거짓.
pub(crate) fn push_table(doc: &mut toml_edit::DocumentMut, key: &str, t: toml_edit::Table) -> bool {
    let item = doc.entry(key).or_insert_with(|| toml_edit::Item::ArrayOfTables(Default::default()));
    item.as_array_of_tables_mut().map(|a| a.push(t)).is_some()
}

pub(crate) fn remove_table(doc: &mut toml_edit::DocumentMut, key: &str, name: &str) -> bool {
    let Some(a) = doc.get_mut(key).and_then(|i| i.as_array_of_tables_mut()) else { return false };
    let before = a.len();
    a.retain(|t| t.get("name").and_then(|n| n.as_str()) != Some(name));
    a.len() != before
}

/// 주석과 순서를 지키며 고치고 원자적으로 바꾼다. 해석할 수 없는 파일은 건드리지 않는다.
pub(crate) fn edit_toml(path: &Path, f: impl FnOnce(&mut toml_edit::DocumentMut) -> bool) -> Result<(), ()> {
    let raw = match std::fs::read_to_string(path) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return Err(()),
    };
    let mut doc: toml_edit::DocumentMut = raw.parse().map_err(|_| ())?;
    if !f(&mut doc) {
        return Err(());
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|_| ())?;
    }
    // 심볼릭 링크(닷파일 저장소)면 링크가 가리키는 파일을 바꾼다.
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let tmp = real.with_extension("toml.tmp");
    std::fs::write(&tmp, doc.to_string()).map_err(|_| ())?;
    std::fs::rename(&tmp, &real).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> RenderCtx {
        RenderCtx {
            now: chrono::NaiveDate::from_ymd_opt(2026, 12, 25).unwrap().and_hms_opt(9, 5, 7).unwrap(),
            clipboard: "복사한 글".into(),
            weekdays: ["월", "화", "수", "목", "금", "토", "일"].map(String::from),
        }
    }

    fn sn(name: &str, kw: &str, expand: Trigger) -> Snippet {
        Snippet {
            name: name.into(),
            body: "본문".into(),
            keyword: (!kw.is_empty()).then(|| kw.into()),
            expand,
            ..Default::default()
        }
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("x-snip-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn placeholders_fr_lau_092() {
        let r = |b: &str| render(b, &ctx()).unwrap().text;
        assert_eq!(r("{date}"), "2026-12-25");
        assert_eq!(r("{time}"), "09:05");
        assert_eq!(r("{date:YYYY년 M월 D일 (E)}"), "2026년 12월 25일 (금)");
        assert_eq!(r("{date:+7d}"), "2027-01-01");
        assert_eq!(r("{date +1mo}"), "2027-01-25");
        assert_eq!(r("{date:YYYY-MM-DD -1w}"), "2026-12-18");
        assert_eq!(r("{date:YY/MM/DD +1y -1d}"), "27/12/24");
        assert_eq!(r("{time:HH:mm:ss +90min}"), "10:35:07");
        assert_eq!(r("[{clipboard}]"), "[복사한 글]");
        assert_eq!(r(r"\{date\} \\ a\b }"), r"{date} \ a\b }");
        let c = render("안녕 {cursor}하세요👨‍👩‍👧", &ctx()).unwrap();
        assert_eq!((c.text.as_str(), c.cursor_back), ("안녕 하세요👨‍👩‍👧", 4), "가족 이모지는 한 글자다");
        assert_eq!(render("{cursor}", &ctx()).unwrap().cursor_back, 0);
    }

    #[test]
    fn unknown_placeholders_are_errors_fr_lau_092() {
        for (b, name) in [("{dat}", "dat"), ("{datex}", "datex"), ("{}", ""), ("{date:zzz}", "date:zzz")] {
            assert_eq!(parse_body(b), Err(SnippetError::UnknownPlaceholder(name.into())), "{b}");
        }
        assert_eq!(parse_body("{cursor}{cursor}"), Err(SnippetError::UnknownPlaceholder("cursor".into())));
        assert_eq!(parse_body("a {date"), Err(SnippetError::UnclosedPlaceholder));
        let bad = Snippet { name: "a".into(), body: "{nope}".into(), ..Default::default() };
        assert!(matches!(bad.validate(&[]), Err(SnippetError::UnknownPlaceholder(_))));
    }

    #[test]
    fn hangul_keyword_needs_delimiter_fr_lau_094() {
        assert!(matches!(
            sn("a", ";주소", Trigger::Immediate).validate(&[]),
            Err(SnippetError::HangulNeedsDelimiter(_))
        ));
        assert_eq!(sn("a", ";주소", Trigger::Delimiter).validate(&[]), Ok(vec![]));
        // 한글이 들어도 끝이 문장 부호면 조합이 이미 끝났다.
        assert_eq!(sn("a", ";주소;", Trigger::Immediate).validate(&[]), Ok(vec![]));
    }

    #[test]
    fn save_warnings_fr_lau_099() {
        let others = [sn("a", ";addr", Trigger::Immediate)];
        let v = |k: &str| sn("b", k, Trigger::Delimiter).validate(&others);
        assert_eq!(v(";ad"), Ok(vec![SnippetWarning::Prefix(";addr".into())]));
        assert_eq!(v(";addr2"), Ok(vec![SnippetWarning::Prefix(";addr".into())]));
        assert_eq!(v("the"), Ok(vec![SnippetWarning::CommonWord("the".into())]));
        assert_eq!(v("주소"), Ok(vec![SnippetWarning::CommonWord("주소".into())]));
        assert_eq!(v(";tel"), Ok(vec![]));
        assert_eq!(v(";addr"), Err(SnippetError::DuplicateKeyword(";addr".into())));
        // 자판만 다르고 키가 같으면 겹친다.
        assert_eq!(v(";ㅁㅇㅇㄱ"), Err(SnippetError::DuplicateKeyword(";addr".into())));
        for bad in ["a b", "é", "주소a"] {
            assert_eq!(v(bad), Err(SnippetError::BadKeyword(bad.into())));
        }
        assert_eq!(sn("a", "", Trigger::Immediate).validate(&others), Err(SnippetError::DuplicateName));
    }

    #[test]
    fn file_round_trip_keeps_comments_fr_lau_099() {
        let d = dir("rt");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("snippets.toml");
        std::fs::write(&p, "# 내 스니펫\n[[snippet]]\nname = \"서명\" # 회사\nbody = \"\"\"\n감사합니다.\n홍길동\"\"\"\nkeyword = \";sig\"\n\n[[snippet]]\nname = \"틀림\"\nbody = \"{x}\"\n\n[[snippet]]\nname = \"한글\"\nbody = \"b\"\nkeyword = \"집주소\"\n").unwrap();
        let mut f = SnippetFile::load(Some(&d));
        assert_eq!(f.items.len(), 2);
        assert_eq!(f.items[0].body, "감사합니다.\n홍길동");
        assert_eq!(f.items[1].expand, Trigger::Delimiter);
        assert_eq!(f.errors, vec![("틀림".into(), SnippetError::UnknownPlaceholder("x".into()))]);
        let new = Snippet { tags: vec!["t".into()], ..sn("새 것", ";n", Trigger::Delimiter) };
        assert_eq!(f.add(new.clone()), Ok(vec![]));
        assert_eq!(f.add(new.clone()), Err(SnippetError::DuplicateName));
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.starts_with("# 내 스니펫\n") && raw.contains("# 회사") && raw.contains("\"틀림\""), "{raw}");
        assert_eq!(SnippetFile::load(Some(&d)).items.last(), Some(&new));
        f.remove("새 것").unwrap();
        assert_eq!(SnippetFile::load(Some(&d)).items.len(), 2);
        // 깨진 파일은 읽지도 덮어쓰지도 않는다.
        std::fs::write(&p, "[[snippet").unwrap();
        let mut f = SnippetFile::load(Some(&d));
        assert_eq!(f.errors, vec![(String::new(), SnippetError::File)]);
        assert_eq!(f.add(new), Err(SnippetError::File));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "[[snippet");
        let _ = std::fs::remove_dir_all(d);
    }

    proptest::proptest! {
        #[test]
        fn escaped_text_is_verbatim_fr_lau_092(s in ".{0,60}") {
            let r = render(&escape_body(&s), &ctx()).unwrap();
            proptest::prop_assert_eq!(r.text, s);
        }

        #[test]
        fn parser_never_panics_fr_lau_092(s in "[{}\\\\a-z:+0-9dwYM가 -]{0,40}") {
            let _ = render(&s, &ctx());
        }
    }
}
