//! 범용 액션의 대상 (FR-LAU-062–066): 분류와 커맨드 인자 채우기.

use x_core::{ArgKind, ArgValue, ArgValues, CommandSpec, SelectionKind};

use crate::quicklinks::url_query;

/// 액션을 적용할 대상.
#[derive(Clone, PartialEq, Eq)]
pub enum Subject {
    Text(String),
    Url(String),
    Files(Vec<String>),
}

impl std::fmt::Debug for Subject {
    /// 선택한 내용을 남기지 않는다.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Subject::{:?}", self.kind())
    }
}

impl Subject {
    /// 파일 목록, URL, 글 순으로 가린다 (FR-LAU-063). 빈 선택은 `None`.
    pub fn classify(text: Option<String>, files: Vec<String>) -> Option<Self> {
        if !files.is_empty() {
            return Some(Subject::Files(files));
        }
        let t = text.filter(|t| !t.trim().is_empty())?;
        let one = t.trim();
        let web = one.starts_with("http://") || one.starts_with("https://") || one.starts_with("www.");
        Some(match url_query(one).filter(|_| web) {
            Some(u) => Subject::Url(u),
            None => Subject::Text(t),
        })
    }

    pub fn kind(&self) -> SelectionKind {
        match self {
            Subject::Text(_) => SelectionKind::Text,
            Subject::Url(_) => SelectionKind::Url,
            Subject::Files(_) => SelectionKind::Files,
        }
    }

    pub fn text(&self) -> String {
        match self {
            Subject::Text(t) | Subject::Url(t) => t.clone(),
            Subject::Files(f) => f.join("\n"),
        }
    }

    /// 커맨드가 이 대상을 받겠다고 선언했으면 채운 인자 (FR-LAU-064).
    /// 인자 하나짜리 경로에 파일이 여럿이면 받지 못한다.
    pub fn args_for(&self, spec: &CommandSpec) -> Option<ArgValues> {
        // URL은 글로도 볼 수 있다.
        let ok = spec.accepts.contains(&self.kind())
            || (self.kind() == SelectionKind::Url && spec.accepts.contains(&SelectionKind::Text));
        if !ok {
            return None;
        }
        let str_val = |s: &String| ArgValue::Str(s.clone());
        let (name, value) = match self {
            Subject::Files(files) => spec.args.iter().find_map(|a| match &a.kind {
                ArgKind::List { item } if matches!(**item, ArgKind::Path | ArgKind::String) => {
                    Some((a.name.clone(), ArgValue::List(files.iter().map(str_val).collect())))
                }
                ArgKind::Path if files.len() == 1 => Some((a.name.clone(), str_val(&files[0]))),
                _ => None,
            })?,
            Subject::Text(t) | Subject::Url(t) => {
                let a = spec.args.iter().find(|a| a.kind == ArgKind::String && !a.sensitive)?;
                (a.name.clone(), str_val(t))
            }
        };
        Some(ArgValues::from([(name, value)]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use x_core::ArgSpec;

    #[test]
    fn classification_fr_lau_063() {
        let c = |t: &str| Subject::classify(Some(t.into()), vec![]);
        assert_eq!(c(" https://a.com/x \n"), Some(Subject::Url("https://a.com/x".into())));
        assert_eq!(c("www.a.com"), Some(Subject::Url("https://www.a.com".into())));
        assert_eq!(c("a.com 참고"), Some(Subject::Text("a.com 참고".into())));
        assert_eq!(c("  \n"), None);
        assert_eq!(Subject::classify(None, vec![]), None);
        let f = Subject::classify(Some("a.txt".into()), vec!["/a.txt".into()]).unwrap();
        assert_eq!(f, Subject::Files(vec!["/a.txt".into()]), "파일이 이름보다 먼저다");
        assert!(!format!("{f:?}").contains("a.txt"));
    }

    #[test]
    fn accepting_commands_get_args_fr_lau_064() {
        let list = CommandSpec::new("archive.create.zip", "i")
            .arg(ArgSpec::new("level", ArgKind::Int { min: None, max: None }))
            .arg(ArgSpec::new("paths", ArgKind::List { item: Box::new(ArgKind::Path) }))
            .accepts(&[SelectionKind::Files]);
        let one = CommandSpec::new("archive.open.file", "i")
            .arg(ArgSpec::new("path", ArgKind::Path))
            .accepts(&[SelectionKind::Files]);
        let text = CommandSpec::new("ext.ai.ask", "i")
            .arg(ArgSpec::new("prompt", ArgKind::String))
            .accepts(&[SelectionKind::Text]);
        let two = Subject::Files(vec!["/a".into(), "/b".into()]);
        assert!(matches!(&two.args_for(&list).unwrap()["paths"], ArgValue::List(l) if l.len() == 2));
        assert!(two.args_for(&one).is_none() && two.args_for(&text).is_none());
        assert!(Subject::Files(vec!["/a".into()]).args_for(&one).is_some());
        assert_eq!(Subject::Url("https://a".into()).args_for(&text).unwrap()["prompt"].as_str(), Some("https://a"));
        assert!(Subject::Text("x".into()).args_for(&list).is_none());
        // 선언하지 않은 커맨드에는 인자가 맞아도 넣지 않는다.
        let mut silent = text.clone();
        silent.accepts.clear();
        assert!(Subject::Text("x".into()).args_for(&silent).is_none());
    }
}
