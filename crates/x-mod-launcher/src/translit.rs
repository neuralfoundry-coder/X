//! 음차 별칭 (FR-LAU-037): 영어 이름만 있는 앱을 한글 표기로 찾는다.
//! 사용자 별칭은 `quicklinks.toml`이 아니라 설정 `launcher.search.app_aliases`에 둔다.

/// 영어 낱말 → 한글 표기. 이름의 낱말마다 바꿔 전체 표기도 만든다.
const TABLE: &[(&str, &[&str])] = &[
    ("acrobat", &["아크로뱃"]),
    ("adobe", &["어도비"]),
    ("android", &["안드로이드"]),
    ("arc", &["아크"]),
    ("atom", &["아톰"]),
    ("blender", &["블렌더"]),
    ("brave", &["브레이브"]),
    ("chrome", &["크롬"]),
    ("claude", &["클로드"]),
    ("code", &["코드"]),
    ("cursor", &["커서"]),
    ("discord", &["디스코드"]),
    ("docker", &["도커"]),
    ("dropbox", &["드롭박스"]),
    ("edge", &["엣지", "에지"]),
    ("evernote", &["에버노트"]),
    ("excel", &["엑셀"]),
    ("figma", &["피그마"]),
    ("finder", &["파인더"]),
    ("firefox", &["파이어폭스"]),
    ("ghostty", &["고스티"]),
    ("github", &["깃허브", "깃헙"]),
    ("google", &["구글"]),
    ("illustrator", &["일러스트레이터"]),
    ("instagram", &["인스타그램"]),
    ("intellij", &["인텔리제이"]),
    ("keynote", &["키노트"]),
    ("line", &["라인"]),
    ("linear", &["리니어"]),
    ("messenger", &["메신저"]),
    ("microsoft", &["마이크로소프트"]),
    ("netflix", &["넷플릭스"]),
    ("notion", &["노션"]),
    ("numbers", &["넘버스"]),
    ("obsidian", &["옵시디언"]),
    ("office", &["오피스"]),
    ("onedrive", &["원드라이브"]),
    ("onenote", &["원노트"]),
    ("opera", &["오페라"]),
    ("outlook", &["아웃룩"]),
    ("pages", &["페이지스"]),
    ("photoshop", &["포토샵"]),
    ("postman", &["포스트맨"]),
    ("powerpoint", &["파워포인트"]),
    ("premiere", &["프리미어"]),
    ("pycharm", &["파이참"]),
    ("safari", &["사파리"]),
    ("signal", &["시그널"]),
    ("sketch", &["스케치"]),
    ("skype", &["스카이프"]),
    ("slack", &["슬랙"]),
    ("spotify", &["스포티파이"]),
    ("steam", &["스팀"]),
    ("studio", &["스튜디오"]),
    ("sublime", &["서브라임"]),
    ("teams", &["팀즈"]),
    ("telegram", &["텔레그램"]),
    ("terminal", &["터미널"]),
    ("todoist", &["투두이스트"]),
    ("trello", &["트렐로"]),
    ("unity", &["유니티"]),
    ("visual", &["비주얼"]),
    ("vivaldi", &["비발디"]),
    ("warp", &["워프"]),
    ("whale", &["웨일"]),
    ("whatsapp", &["왓츠앱"]),
    ("word", &["워드"]),
    ("xcode", &["엑스코드"]),
    ("youtube", &["유튜브"]),
    ("zed", &["제드"]),
    ("zoom", &["줌"]),
];

/// 이름에서 만들 수 있는 한글 표기. 낱말별 표기와, 모든 낱말을 바꿀 수 있으면 이어 붙인 표기.
pub fn aliases(name: &str) -> Vec<String> {
    let words: Vec<String> =
        name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect();
    let find = |w: &String| TABLE.iter().find(|(e, _)| e == w).map(|(_, k)| *k);
    let mut out: Vec<String> = words.iter().filter_map(find).flatten().map(|s| s.to_string()).collect();
    if words.len() > 1 {
        let all: Option<Vec<&str>> = words.iter().map(|w| find(w).map(|k| k[0])).collect();
        out.extend(all.map(|v| v.join(" ")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_and_full_forms_fr_lau_037() {
        assert_eq!(aliases("Google Chrome"), ["구글", "크롬", "구글 크롬"]);
        assert_eq!(aliases("Slack"), ["슬랙"]);
        assert_eq!(aliases("Visual Studio Code").last().unwrap(), "비주얼 스튜디오 코드");
        assert_eq!(aliases("GitHub Copilot"), ["깃허브", "깃헙"]);
        assert!(aliases("카카오톡").is_empty());
        assert!(TABLE.windows(2).all(|w| w[0].0 < w[1].0), "정렬돼 있고 겹치지 않는다");
    }
}
