//! 잠자기 방지 요청 모델 (specs/06 §4.1, §8.1). 순수 함수와 데이터만 둔다.

use chrono::{Days, Local, NaiveTime, TimeZone};
use serde::{Deserialize, Serialize};
use x_i18n::LocalizedText;

/// 요청의 소유자 (FR-PWR-013).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Owner {
    /// 사용자 세션 (최대 1개).
    User,
    /// 규칙 소유 요청 (규칙 액션당 1개). 저장하지 않는다.
    Rule(String),
}

/// 잠자기 방지 요청 하나. 시각은 모두 벽시계 유닉스 초다(잠든 시간도 경과로 친다, FR-PWR-002).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    #[serde(skip)]
    pub id: u64,
    pub owner: Owner,
    pub started: i64,
    /// 기간·시각 세션의 끝 (둘 다 주면 먼저 오는 쪽).
    pub deadline: Option<i64>,
    /// 시각 세션이면 사용자가 준 `HH:MM`.
    #[serde(default)]
    pub until: Option<String>,
    /// 앱 세션: 하나라도 실행 중인 동안 유지 (FR-PWR-004).
    #[serde(default)]
    pub while_apps: Vec<String>,
    /// 충전 세션 (FR-PWR-005).
    #[serde(default)]
    pub while_charging: bool,
    /// 충전 상한에 닿을 때까지 (FR-PWR-020).
    #[serde(default)]
    pub until_limit: bool,
    /// 디스플레이도 깨워 두는가 (FR-PWR-009).
    pub display: bool,
    /// 배터리 하한 (%). 0이면 끔 (FR-PWR-006).
    pub min_battery: u8,
    /// 덮개를 닫아도 깨어 있다 (FR-PWR-011).
    #[serde(default)]
    pub closed_lid: bool,
}

impl Request {
    /// 시작 시각과 마감 말고는 같은 요청인가.
    pub fn same_terms(&self, o: &Self) -> bool {
        let key = |r: &Self| Self { id: 0, started: 0, deadline: None, ..r.clone() };
        key(self) == key(o)
    }

    pub fn is_user(&self) -> bool {
        self.owner == Owner::User
    }
    pub fn remaining(&self, now: i64) -> Option<i64> {
        self.deadline.map(|d| (d - now).max(0))
    }
}

/// `HH:MM` → 다음에 오는 그 지역 시각(유닉스 초). 이미 지났으면 다음 날 (FR-PWR-003).
pub fn next_local_time(now: i64, hhmm: &str) -> Option<i64> {
    let (h, m) = hhmm.split_once(':')?;
    let t = NaiveTime::from_hms_opt(h.trim().parse().ok()?, m.trim().parse().ok()?, 0)?;
    let now_local = Local.timestamp_opt(now, 0).single()?;
    let mut day = now_local.date_naive();
    for _ in 0..3 {
        // 서머타임 전환으로 없는 시각이면 다음 날로 넘어간다.
        if let Some(dt) = Local.from_local_datetime(&day.and_time(t)).earliest()
            && dt.timestamp() > now
        {
            return Some(dt.timestamp());
        }
        day = day.checked_add_days(Days::new(1))?;
    }
    None
}

/// 유닉스 초 → 지역 `HH:MM`.
pub fn local_hhmm(ts: i64) -> String {
    Local.timestamp_opt(ts, 0).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_else(|| "--:--".into())
}

/// 남은 시간 문구. 분 단위로 올림한다 ("1시간 59분 남음").
pub fn remaining_text(secs: i64) -> LocalizedText {
    let mins = (secs.max(0) + 59) / 60;
    let (h, m) = (mins / 60, mins % 60);
    match (h, m) {
        (0, m) => LocalizedText::new("power.left.m").arg("m", m),
        (h, 0) => LocalizedText::new("power.left.h").arg("h", h),
        (h, m) => LocalizedText::new("power.left.hm").arg("h", h).arg("m", m),
    }
}

/// 기간 문구 ("2시간", "30분").
pub fn duration_text(secs: i64) -> LocalizedText {
    let mins = (secs.max(0) + 59) / 60;
    let (h, m) = (mins / 60, mins % 60);
    match (h, m) {
        (0, m) => LocalizedText::new("power.dur.m").arg("m", m),
        (h, 0) => LocalizedText::new("power.dur.h").arg("h", h),
        (h, m) => LocalizedText::new("power.dur.hm").arg("h", h).arg("m", m),
    }
}

/// 세션 종류를 한 줄로. 타일 부제와 피드백에 쓴다.
pub fn describe(req: &Request, now: i64) -> LocalizedText {
    if !req.while_apps.is_empty() {
        return LocalizedText::new("power.desc.app").arg("apps", req.while_apps.join(", "));
    }
    if let Some(left) = req.remaining(now) {
        return match &req.until {
            Some(t) => LocalizedText::new("power.desc.until").arg("time", t),
            None => remaining_text(left),
        };
    }
    if req.until_limit {
        return LocalizedText::new("power.desc.until_limit");
    }
    if req.while_charging {
        return LocalizedText::new("power.desc.charging");
    }
    match &req.owner {
        Owner::Rule(r) => LocalizedText::new("power.desc.rule").arg("rule", r),
        Owner::User => LocalizedText::new("power.desc.indefinite"),
    }
}

/// `describe`에 없는 종료 조건들 (FR-PWR-016).
pub fn conditions(req: &Request, now: i64) -> Vec<LocalizedText> {
    let mut out = Vec::new();
    if !req.while_apps.is_empty()
        && let Some(left) = req.remaining(now)
    {
        out.push(remaining_text(left));
    }
    if req.while_charging && (!req.while_apps.is_empty() || req.deadline.is_some()) {
        out.push(LocalizedText::new("power.desc.charging"));
    }
    if req.min_battery > 0 {
        out.push(LocalizedText::new("power.cond.battery").arg("percent", req.min_battery));
    }
    if req.closed_lid {
        out.push(LocalizedText::new("arg.closed-lid"));
    }
    out
}

/// OS 도구에 보일 사유 (FR-PWR-012). 앱 이름만 넣고 창 제목·경로는 넣지 않는다 (§12).
/// 남은 시간 대신 끝 시각을 쓴다(사유는 어서션을 다시 만들 때만 바뀐다).
pub fn reason_detail(req: &Request) -> LocalizedText {
    if !req.while_apps.is_empty() {
        return LocalizedText::new("power.desc.app").arg("apps", req.while_apps.join(", "));
    }
    if let Some(d) = req.deadline {
        return LocalizedText::new("power.desc.until").arg("time", local_hhmm(d));
    }
    if req.until_limit {
        return LocalizedText::new("power.desc.until_limit");
    }
    if req.while_charging {
        return LocalizedText::new("power.desc.charging");
    }
    match &req.owner {
        Owner::Rule(r) => LocalizedText::new("power.desc.rule").arg("rule", r),
        Owner::User => LocalizedText::new("power.desc.indefinite"),
    }
}

/// 앱 이름 일치 (식별자, 이름, 지역화 이름; 대소문자 무시).
pub fn app_matches(want: &str, app: &x_pal::AppEntry) -> bool {
    let w = want.trim();
    app.id.eq_ignore_ascii_case(w)
        || app.name.eq_ignore_ascii_case(w)
        || app.localized_names.iter().any(|(_, n)| n.eq_ignore_ascii_case(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn until_is_in_next_24h() {
        let now = 1_800_000_000;
        for hhmm in ["00:00", "07:30", "23:59", "12:00"] {
            let t = next_local_time(now, hhmm).unwrap();
            assert!(t > now && t <= now + 25 * 3600, "{hhmm}");
            assert_eq!(local_hhmm(t), hhmm);
        }
        assert!(next_local_time(now, "25:00").is_none());
    }

    #[test]
    fn remaining_rounds_up_to_minutes() {
        assert_eq!(remaining_text(7199).args, vec![("h".into(), "2".into())]);
        assert_eq!(remaining_text(7140 - 1).key, "power.left.hm");
        assert_eq!(remaining_text(61).args, vec![("m".into(), "2".into())]);
    }

    #[test]
    fn user_session_serializes_without_id() {
        let r = Request {
            id: 9,
            owner: Owner::User,
            started: 1,
            deadline: Some(100),
            until: None,
            while_apps: vec!["Xcode".into()],
            while_charging: false,
            until_limit: false,
            display: true,
            min_battery: 20,
            closed_lid: false,
        };
        let v = serde_json::to_value(&r).unwrap();
        assert!(v.get("id").is_none());
        let back: Request = serde_json::from_value(v).unwrap();
        assert_eq!(back, Request { id: 0, ..r });
    }
}
