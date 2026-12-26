//! 퀵링크와 웹 검색 키워드 (FR-LAU-050, 106–108): `quicklinks.toml`, 템플릿, URL 판정.
//!
//! ```toml
//! disabled = ["youtube"]            # 뺄 기본 검색
//!
//! [[quicklink]]
//! name = "사내 위키"
//! url = "https://wiki.example.com/search?q={query}"
//! keyword = "w"                     # 선택. "w 검색어"
//! app = "com.google.Chrome"         # 선택. 여는 앱
//! ```

use std::path::{Path, PathBuf};

use serde::Deserialize;
use x_i18n::LocalizedText;

use crate::palette::url_encode;
use crate::snippets::{edit_toml, push_table, remove_table};

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Quicklink {
    pub name: String,
    pub url: String,
    pub keyword: Option<String>,
    pub app: Option<String>,
    /// 내장 목록의 ID (`google`). 폴백 설정이 이 이름으로 가리킨다.
    #[serde(skip)]
    pub builtin: Option<&'static str>,
}

/// (ID, 이름, 키워드, 템플릿)
const BUILTIN: &[(&str, &str, &str, &str)] = &[
    ("google", "Google", "g", "https://www.google.com/search?q={query}"),
    ("naver", "NAVER", "n", "https://search.naver.com/search.naver?query={query}"),
    ("youtube", "YouTube", "yt", "https://www.youtube.com/results?search_query={query}"),
    ("duckduckgo", "DuckDuckGo", "ddg", "https://duckduckgo.com/?q={query}"),
    ("daum", "Daum", "d", "https://search.daum.net/search?q={query}"),
    ("wikipedia", "Wikipedia", "wiki", "https://ko.wikipedia.org/w/index.php?search={query}"),
    ("github", "GitHub", "gh", "https://github.com/search?q={query}"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    EmptyName,
    DuplicateName,
    DuplicateKeyword,
    /// 공백이 든 키워드.
    BadKeyword,
    /// 비었거나 해석할 수 없거나 열어서는 안 되는 스킴.
    BadUrl,
    UnknownPlaceholder,
    File,
}

impl LinkError {
    pub fn message(self) -> LocalizedText {
        LocalizedText::new(match self {
            LinkError::EmptyName => "launcher.quicklinks.error.name",
            LinkError::DuplicateName => "launcher.quicklinks.error.duplicate_name",
            LinkError::DuplicateKeyword => "launcher.quicklinks.error.duplicate_keyword",
            LinkError::BadKeyword => "launcher.quicklinks.error.keyword",
            LinkError::BadUrl => "launcher.quicklinks.error.url",
            LinkError::UnknownPlaceholder => "launcher.quicklinks.error.placeholder",
            LinkError::File => "launcher.quicklinks.error.file",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    Web,
    /// 앱 URL 스킴 (`slack://`).
    Scheme,
    File,
}

/// 템플릿에 넣을 값.
#[derive(Clone, Debug, Default)]
pub struct Values {
    pub query: String,
    pub clipboard: String,
    pub selection: String,
}

const PLACEHOLDERS: [&str; 3] = ["query", "clipboard", "selection"];

fn scheme(url: &str) -> Option<&str> {
    let (s, _) = url.split_once(':')?;
    let mut c = s.chars();
    (c.next()?.is_ascii_alphabetic() && c.all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))).then_some(s)
}

/// 대상의 종류. 스크립트를 실행하는 스킴은 받지 않는다.
pub fn link_kind(url: &str) -> Option<LinkKind> {
    if url.starts_with('/') || url.starts_with("~/") {
        return Some(LinkKind::File);
    }
    let s = scheme(url)?.to_ascii_lowercase();
    match s.as_str() {
        "http" | "https" => {
            // 호스트 자리에 값이 들어가면 어디로 갈지 알 수 없다.
            let host = url.split_once("://")?.1.split(['/', '?', '#']).next()?;
            (!host.is_empty() && !host.contains(['{', '@', ' '])).then_some(LinkKind::Web)
        }
        "javascript" | "data" | "vbscript" | "file" | "blob" | "about" => None,
        _ => (url.len() > s.len() + 1).then_some(LinkKind::Scheme),
    }
}

impl Quicklink {
    pub fn kind(&self) -> Option<LinkKind> {
        link_kind(&self.url)
    }

    pub fn needs_query(&self) -> bool {
        self.url.contains("{query}")
    }

    pub fn uses(&self, placeholder: &str) -> bool {
        self.url.contains(&format!("{{{placeholder}}}"))
    }

    pub fn row_id(&self) -> String {
        format!("link:{}", self.builtin.unwrap_or(&self.name))
    }

    pub fn validate(&self, others: &[Quicklink]) -> Result<(), LinkError> {
        if self.name.trim().is_empty() {
            return Err(LinkError::EmptyName);
        }
        if others.iter().any(|o| o.name.eq_ignore_ascii_case(&self.name)) {
            return Err(LinkError::DuplicateName);
        }
        if let Some(k) = &self.keyword {
            if k.is_empty() || k.chars().any(char::is_whitespace) {
                return Err(LinkError::BadKeyword);
            }
            if others.iter().filter_map(|o| o.keyword.as_ref()).any(|o| o.eq_ignore_ascii_case(k)) {
                return Err(LinkError::DuplicateKeyword);
            }
        }
        self.kind().ok_or(LinkError::BadUrl)?;
        self.fill(&Values::default()).map(|_| ())
    }

    /// 템플릿을 채운다. URL에는 인코딩해서, 파일 경로에는 그대로 넣는다 (FR-LAU-106).
    /// 채운 값 안의 `{…}`는 다시 해석하지 않는다.
    pub fn fill(&self, v: &Values) -> Result<String, LinkError> {
        let encode = self.kind() != Some(LinkKind::File);
        let mut out = String::new();
        let mut rest = self.url.as_str();
        while let Some(i) = rest.find('{') {
            out.push_str(&rest[..i]);
            let end = rest[i..].find('}').ok_or(LinkError::UnknownPlaceholder)? + i;
            let value = match PLACEHOLDERS.iter().position(|p| *p == &rest[i + 1..end]) {
                Some(0) => &v.query,
                Some(1) => &v.clipboard,
                Some(_) => &v.selection,
                None => return Err(LinkError::UnknownPlaceholder),
            };
            if encode {
                out.push_str(&url_encode(value));
            } else {
                out.push_str(value);
            }
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }
}

// ───────────────────────────── 파일 ─────────────────────────────

#[derive(Debug, Default, Deserialize)]
struct FileDoc {
    #[serde(default)]
    disabled: Vec<String>,
    #[serde(default)]
    quicklink: Vec<Quicklink>,
}

/// 사용자 퀵링크와 기본 검색을 합친 목록.
#[derive(Clone, Debug, Default)]
pub struct LinkFile {
    path: Option<PathBuf>,
    /// 사용자 항목이 먼저다.
    pub items: Vec<Quicklink>,
    pub errors: Vec<(String, LinkError)>,
}

impl LinkFile {
    pub fn load(dir: Option<&Path>) -> Self {
        let path = dir.map(|d| d.join("quicklinks.toml"));
        let mut f = Self { path, ..Default::default() };
        let raw = match f.path.as_ref().map(std::fs::read_to_string) {
            None => String::new(),
            Some(Ok(r)) => r,
            Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Some(Err(_)) => {
                f.errors.push((String::new(), LinkError::File));
                String::new()
            }
        };
        let doc: FileDoc = toml::from_str(&raw).unwrap_or_else(|_| {
            f.errors.push((String::new(), LinkError::File));
            FileDoc::default()
        });
        for l in doc.quicklink {
            match l.validate(&f.items) {
                Ok(()) => f.items.push(l),
                Err(e) => f.errors.push((l.name.clone(), e)),
            }
        }
        // 이름이 같은 사용자 항목은 기본 검색을 대신한다. 키워드가 겹치면 사용자 것이 이긴다.
        for (id, name, kw, url) in BUILTIN {
            let same = |n: &str| n.eq_ignore_ascii_case(id) || n.eq_ignore_ascii_case(name);
            if doc.disabled.iter().any(|d| same(d)) || f.items.iter().any(|l| same(&l.name)) {
                continue;
            }
            let taken = f.items.iter().filter_map(|l| l.keyword.as_ref()).any(|k| k.eq_ignore_ascii_case(kw));
            f.items.push(Quicklink {
                name: name.to_string(),
                url: url.to_string(),
                keyword: (!taken).then(|| kw.to_string()),
                app: None,
                builtin: Some(id),
            });
        }
        f
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// 이름이나 내장 ID로 찾는다.
    pub fn find(&self, name: &str) -> Option<&Quicklink> {
        self.items
            .iter()
            .find(|l| l.name.eq_ignore_ascii_case(name))
            .or_else(|| self.items.iter().find(|l| l.builtin == Some(name)))
    }

    pub fn by_keyword(&self, kw: &str) -> Option<&Quicklink> {
        self.items.iter().find(|l| l.keyword.as_deref().is_some_and(|k| k.eq_ignore_ascii_case(kw)))
    }

    pub fn add(&mut self, l: Quicklink) -> Result<(), LinkError> {
        let user: Vec<Quicklink> = self.items.iter().filter(|x| x.builtin.is_none()).cloned().collect();
        l.validate(&user)?;
        self.edit(|doc| {
            let mut t = toml_edit::Table::new();
            t["name"] = toml_edit::value(&l.name);
            t["url"] = toml_edit::value(&l.url);
            if let Some(k) = &l.keyword {
                t["keyword"] = toml_edit::value(k);
            }
            if let Some(a) = &l.app {
                t["app"] = toml_edit::value(a);
            }
            push_table(doc, "quicklink", t)
        })?;
        self.reload();
        Ok(())
    }

    /// 사용자 항목은 지우고, 기본 검색은 `disabled`에 적는다.
    pub fn remove(&mut self, name: &str) -> Result<(), LinkError> {
        let Some(l) = self.find(name).cloned() else { return Err(LinkError::File) };
        self.edit(|doc| match l.builtin {
            None => remove_table(doc, "quicklink", &l.name),
            Some(id) => {
                let item = doc.entry("disabled").or_insert_with(|| toml_edit::value(toml_edit::Array::new()));
                item.as_array_mut().map(|a| a.push(id)).is_some()
            }
        })?;
        self.reload();
        Ok(())
    }

    fn reload(&mut self) {
        let dir = self.path.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf);
        *self = Self::load(dir.as_deref());
    }

    fn edit(&self, f: impl FnOnce(&mut toml_edit::DocumentMut) -> bool) -> Result<(), LinkError> {
        let path = self.path.as_ref().ok_or(LinkError::File)?;
        edit_toml(path, f).map_err(|()| LinkError::File)
    }
}

// ───────────────────────────── URL 형태의 질의 ─────────────────────────────

/// 파일 확장자와 겹치지 않고 흔히 쓰는 최상위 도메인. 스킴이 없을 때만 본다.
const TLDS: &[&str] = &[
    "com", "net", "org", "io", "dev", "app", "kr", "jp", "cn", "uk", "de", "fr", "eu", "us", "co", "ai", "me", "tv",
    "gov", "edu", "info", "biz", "xyz", "site", "shop", "cloud", "blog", "tech", "wiki", "gg", "page", "news",
];

/// 질의가 URL이면 열 주소를 돌려준다 (FR-LAU-108). 스킴이 없으면 https를 붙인다.
pub fn url_query(q: &str) -> Option<String> {
    let q = q.trim();
    if q.is_empty() || q.len() > 2048 || q.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = q.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return (link_kind(q) == Some(LinkKind::Web)).then(|| q.to_string());
    }
    let host_port = q.split(['/', '?', '#']).next()?;
    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };
    if port.is_some_and(|p| p.parse::<u16>().is_err()) {
        return None;
    }
    // 내 컴퓨터의 개발 서버는 대개 http다.
    if host.eq_ignore_ascii_case("localhost") && (port.is_some() || q.len() > host.len()) {
        return Some(format!("http://{q}"));
    }
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return (port.is_some() || q.len() > host_port.len()).then(|| format!("http://{q}"));
    }
    let labels: Vec<&str> = host.split('.').collect();
    let ok = labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty()
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_alphanumeric() || c == '-')
        })
        && TLDS.contains(&labels[labels.len() - 1].to_ascii_lowercase().as_str());
    ok.then(|| format!("https://{q}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(name: &str, url: &str, kw: Option<&str>) -> Quicklink {
        Quicklink { name: name.into(), url: url.into(), keyword: kw.map(Into::into), ..Default::default() }
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("x-link-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn templates_fr_lau_106() {
        let v = Values { query: "a b&c/한".into(), clipboard: "{query}".into(), selection: "s".into() };
        let f = |u: &str| link("x", u, None).fill(&v);
        assert_eq!(f("https://e.com/?q={query}").unwrap(), "https://e.com/?q=a%20b%26c%2F%ED%95%9C");
        assert_eq!(f("https://e.com/{clipboard}/{selection}").unwrap(), "https://e.com/%7Bquery%7D/s");
        assert_eq!(f("~/문서/{query}").unwrap(), "~/문서/a b&c/한", "파일 경로는 인코딩하지 않는다");
        assert_eq!(f("https://e.com/{q}"), Err(LinkError::UnknownPlaceholder));
        assert_eq!(f("https://e.com/{query"), Err(LinkError::UnknownPlaceholder));
    }

    #[test]
    fn kinds_and_validation_fr_lau_106() {
        assert_eq!(link_kind("https://e.com"), Some(LinkKind::Web));
        assert_eq!(link_kind("slack://channel?id={query}"), Some(LinkKind::Scheme));
        assert_eq!(link_kind("mailto:a@b.c"), Some(LinkKind::Scheme));
        assert_eq!(link_kind("/Applications"), Some(LinkKind::File));
        for bad in [
            "javascript:alert(1)",
            "DATA:text/html,x",
            "file:///etc/passwd",
            "https://{query}/",
            "https://",
            "e.com",
            "",
        ] {
            assert_eq!(link_kind(bad), None, "{bad}");
        }
        let ok = link("위키", "https://e.com/{query}", Some("w"));
        assert_eq!(ok.validate(&[]), Ok(()));
        assert_eq!(ok.validate(std::slice::from_ref(&ok)), Err(LinkError::DuplicateName));
        assert_eq!(link("b", "https://e.com", Some("W")).validate(&[ok]), Err(LinkError::DuplicateKeyword));
        assert_eq!(link("b", "https://e.com", Some("a b")).validate(&[]), Err(LinkError::BadKeyword));
        assert_eq!(link(" ", "https://e.com", None).validate(&[]), Err(LinkError::EmptyName));
    }

    #[test]
    fn defaults_can_be_overridden_and_removed_fr_lau_107() {
        let d = dir("ov");
        let mut f = LinkFile::load(Some(&d));
        assert_eq!(f.by_keyword("G").unwrap().name, "Google");
        assert_eq!(f.find("naver").unwrap().keyword.as_deref(), Some("n"));
        // 키워드를 빼앗고, 이름으로 덮고, 지운다.
        f.add(link("내 검색", "https://my.example/?q={query}", Some("g"))).unwrap();
        assert_eq!(f.by_keyword("g").unwrap().name, "내 검색");
        assert!(f.find("google").is_some(), "키워드만 빼앗긴다");
        f.add(link("youtube", "https://yt.example/{query}", Some("yt"))).unwrap();
        assert_eq!(f.items.iter().filter(|l| l.name.eq_ignore_ascii_case("youtube")).count(), 1);
        f.remove("naver").unwrap();
        assert!(f.find("naver").is_none());
        let again = LinkFile::load(Some(&d));
        assert!(again.find("naver").is_none() && again.errors.is_empty());
        f.remove("내 검색").unwrap();
        assert_eq!(f.by_keyword("g").unwrap().builtin, Some("google"));
        // 파일이 깨져도 기본 검색은 남고 파일은 그대로다.
        std::fs::write(d.join("quicklinks.toml"), "x = [").unwrap();
        let mut f = LinkFile::load(Some(&d));
        assert_eq!(f.errors, vec![(String::new(), LinkError::File)]);
        assert!(f.find("google").is_some());
        assert_eq!(f.add(link("a", "https://a.com", None)), Err(LinkError::File));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn url_like_queries_fr_lau_108() {
        for (q, want) in [
            ("https://a.b/c?d", "https://a.b/c?d"),
            ("example.com", "https://example.com"),
            ("www.naver.com/x", "https://www.naver.com/x"),
            ("한글.kr", "https://한글.kr"),
            ("localhost:3000/a", "http://localhost:3000/a"),
            ("192.168.0.1/admin", "http://192.168.0.1/admin"),
        ] {
            assert_eq!(url_query(q).as_deref(), Some(want), "{q}");
        }
        for q in [
            "3.14",
            "readme.md",
            "main.rs",
            "hello",
            "a b.com",
            "1.2.3.4",
            "localhost",
            "a..com",
            "x.com:abc",
            "https://",
            "",
        ] {
            assert_eq!(url_query(q), None, "{q}");
        }
    }

    proptest::proptest! {
        /// 채운 값이 URL 구조를 바꾸지 못한다.
        #[test]
        fn filled_value_cannot_escape_query_fr_lau_106(q in ".{0,40}") {
            let out = link("x", "https://e.com/?q={query}&z=1", None)
                .fill(&Values { query: q, ..Default::default() }).unwrap();
            let mid = out.strip_prefix("https://e.com/?q=").unwrap().strip_suffix("&z=1").unwrap();
            let clean = mid.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~%".contains(&b));
            proptest::prop_assert!(clean);
        }

        #[test]
        fn url_query_never_panics_fr_lau_108(q in ".{0,60}") {
            let _ = url_query(&q);
        }
    }
}
