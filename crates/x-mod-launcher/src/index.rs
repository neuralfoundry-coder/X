//! 메모리 색인과 순위 (FR-LAU-020–028, 034–035, 040–041, 045, §8.3).
//!
//! 점수 = S × (0.7·M + 0.3·F) + 학습 가산. M이 0이면 나오지 않는다.
//! 동점은 소스 우선순위 → 제목 코드포인트 → ID 순으로 가른다(결정적).

use std::collections::HashMap;
use std::sync::Arc;

use x_core::args::match_tokens;
use x_core::{ArgValues, CommandEntry, CommandSpec, Localizer};
use x_i18n::{Lang, LocalizedText};
use x_pal::{AppEntry, FileHit, WindowId, WindowInfo};

use crate::matcher::{Matcher, Prepared, PreparedQuery, TieredMatcher};
use crate::usage::{Usage, learn_key};

/// 결과 출처. 순서가 동점 시 우선순위다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    Calc,
    Command,
    App,
    Window,
    File,
    Clipboard,
    Fallback,
    Arg,
}

impl Source {
    /// 소스 가중 S (§8.3).
    pub fn weight(self) -> f32 {
        match self {
            Source::Calc | Source::Command | Source::App | Source::Arg => 1.0,
            Source::Window => 0.8,
            Source::File => 0.7,
            Source::Clipboard => 0.6,
            Source::Fallback => 0.5,
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Source::Calc => "launcher.source.calc",
            Source::Command => "launcher.source.command",
            Source::App => "launcher.source.app",
            Source::Window => "launcher.source.window",
            Source::File => "launcher.source.file",
            Source::Clipboard => "launcher.source.clipboard",
            Source::Fallback => "launcher.source.fallback",
            Source::Arg => "launcher.source.arg",
        }
    }
}

/// 결과를 실행할 때 필요한 것.
#[derive(Clone, Debug)]
pub enum Target {
    Command {
        spec: Arc<CommandSpec>,
        disabled: Option<LocalizedText>,
    },
    App {
        id: String,
        path: String,
    },
    File {
        path: String,
        is_dir: bool,
    },
    Window {
        id: WindowId,
    },
    Clip {
        id: i64,
    },
    Calc {
        copy: String,
        expr: String,
    },
    /// 폴백: `quicklink:<이름>` 또는 커맨드 ID. 질의 전체가 첫 인자다.
    Fallback {
        target: String,
        query: String,
    },
    ArgValue {
        value: x_core::ArgValue,
    },
    None,
}

/// 화면에 보일 결과 한 줄의 고정 정보.
#[derive(Clone, Debug)]
pub struct RowData {
    pub id: String,
    pub source: Source,
    pub title: String,
    pub subtitle: String,
    pub icon: String,
    pub shortcut: String,
    pub target: Target,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub data: Arc<RowData>,
    /// (키, 가중). 0번은 표시 제목이다.
    pub keys: Vec<(Prepared, f32)>,
}

/// 묶음(구획). 결과는 구획 단위로 모여 보인다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Calc,
    Recent,
    Commands,
    Apps,
    Windows,
    Files,
    Pinned,
    Clipboard,
    Fallback,
    Args,
}

impl Section {
    pub fn title_key(self) -> &'static str {
        match self {
            Section::Calc => "launcher.section.calc",
            Section::Recent => "launcher.section.recent",
            Section::Commands => "launcher.section.commands",
            Section::Apps => "launcher.section.apps",
            Section::Windows => "launcher.section.windows",
            Section::Files => "launcher.section.files",
            Section::Pinned => "launcher.section.pinned",
            Section::Clipboard => "launcher.section.clipboard",
            Section::Fallback => "launcher.section.fallback",
            Section::Args => "launcher.section.args",
        }
    }
    pub fn of(source: Source) -> Self {
        match source {
            Source::Calc => Section::Calc,
            Source::Command => Section::Commands,
            Source::App => Section::Apps,
            Source::Window => Section::Windows,
            Source::File => Section::Files,
            Source::Clipboard => Section::Clipboard,
            Source::Fallback => Section::Fallback,
            Source::Arg => Section::Args,
        }
    }
}

/// 순위가 매겨진 결과.
#[derive(Clone, Debug)]
pub struct Hit {
    pub data: Arc<RowData>,
    pub score: f32,
    pub section: Section,
    /// 제목 강조 위치.
    pub ranges: Vec<(u32, u32)>,
    /// 입력창에서 바로 받은 인자 (FR-LAU-007).
    pub args: Option<ArgValues>,
    /// 학습 기록에 쓸 질의 (인자 부분 제외).
    pub learn_query: String,
}

impl Hit {
    pub fn plain(data: Arc<RowData>, score: f32, section: Section) -> Self {
        Self { data, score, section, ranges: Vec::new(), args: None, learn_query: String::new() }
    }
    pub fn id(&self) -> &str {
        &self.data.id
    }
}

/// 결정적 정렬: 점수 내림차순 → 소스 → 제목 코드포인트 → ID.
pub fn sort_hits(hits: &mut [Hit]) {
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.data.source.cmp(&b.data.source))
            .then_with(|| a.data.title.cmp(&b.data.title))
            .then_with(|| a.data.id.cmp(&b.data.id))
    });
}

/// 정렬된 결과를 구획으로 모은다. 가장 맞는 결과가 든 구획이 먼저 온다. 계산 결과는 항상 맨 위.
pub fn group_hits(hits: Vec<Hit>) -> Vec<Hit> {
    let mut order: Vec<Section> = Vec::new();
    if hits.iter().any(|h| h.section == Section::Calc) {
        order.push(Section::Calc);
    }
    for h in &hits {
        if !order.contains(&h.section) {
            order.push(h.section);
        }
    }
    let mut out = Vec::with_capacity(hits.len());
    let mut buckets: HashMap<Section, Vec<Hit>> = HashMap::new();
    for h in hits {
        buckets.entry(h.section).or_default().push(h);
    }
    for s in order {
        if let Some(v) = buckets.remove(&s) {
            out.extend(v);
        }
    }
    out
}

#[derive(Clone, Debug)]
pub struct SearchOpts {
    pub layout_correction: bool,
    pub choseong: bool,
    pub half_life: f64,
    pub now: i64,
    pub commands: bool,
    pub apps: bool,
    pub apps_max: usize,
    pub windows: bool,
    pub windows_max: usize,
}

impl Default for SearchOpts {
    fn default() -> Self {
        Self {
            layout_correction: true,
            choseong: true,
            half_life: 14.0,
            now: 0,
            commands: true,
            apps: true,
            apps_max: usize::MAX,
            windows: false,
            windows_max: usize::MAX,
        }
    }
}

/// (점수, 키 번호, 강조 위치)
type KeyMatch = (f32, usize, Vec<(u32, u32)>);

pub struct Engine {
    matcher: Box<dyn Matcher>,
    pub commands: Vec<Entry>,
    pub apps: Vec<Entry>,
    pub windows: Vec<Entry>,
    /// 커맨드 키 캐시: ID → (서명, 키). 사전 문자열이 같으면 다시 만들지 않는다.
    cmd_cache: HashMap<String, (String, Vec<(Prepared, f32)>)>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("commands", &self.commands.len())
            .field("apps", &self.apps.len())
            .field("windows", &self.windows.len())
            .finish()
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

fn dedup_push(v: &mut Vec<String>, s: String) {
    if !s.trim().is_empty() && !v.contains(&s) {
        v.push(s);
    }
}

impl Engine {
    pub fn new() -> Self {
        Self {
            matcher: Box::new(TieredMatcher),
            commands: Vec::new(),
            apps: Vec::new(),
            windows: Vec::new(),
            cmd_cache: HashMap::new(),
        }
    }

    pub fn matcher(&self) -> &dyn Matcher {
        self.matcher.as_ref()
    }

    /// 커맨드 색인: 모든 언어의 제목, 키워드, 별칭, ID (FR-LAU-035, 040).
    pub fn set_commands(&mut self, entries: &[CommandEntry], loc: &Localizer) {
        let mut out = Vec::with_capacity(entries.len());
        let mut seen = std::collections::HashSet::new();
        for e in entries {
            if e.spec.hidden || !seen.insert(e.spec.id.0.clone()) {
                continue;
            }
            let title = loc.render(&e.spec.title);
            let mut titles = vec![title.clone()];
            for t in loc.all_langs(&e.spec.title) {
                dedup_push(&mut titles, t);
            }
            let mut words = Vec::new();
            for k in &e.spec.keywords {
                let known = Lang::ALL.iter().any(|l| loc.catalog.has(*l, k));
                if known {
                    for t in loc.all_langs(&LocalizedText::new(k.clone())) {
                        dedup_push(&mut words, t);
                    }
                } else {
                    dedup_push(&mut words, k.clone());
                }
            }
            let aliases: Vec<String> = e.aliases.clone();
            let sig = format!("{}\u{1}{}\u{1}{}", titles.join("\u{2}"), words.join("\u{2}"), aliases.join("\u{2}"));
            let id = e.spec.id.0.clone();
            let keys = match self.cmd_cache.get(&id) {
                Some((s, k)) if *s == sig => k.clone(),
                _ => {
                    let mut k: Vec<(Prepared, f32)> = titles.iter().map(|t| (self.matcher.prepare(t), 1.0)).collect();
                    k.extend(aliases.iter().map(|a| (self.matcher.prepare(a), 1.0)));
                    k.extend(words.iter().map(|w| (self.matcher.prepare(w), 0.95)));
                    k.push((self.matcher.prepare(&id), 0.8));
                    self.cmd_cache.insert(id.clone(), (sig, k.clone()));
                    k
                }
            };
            out.push(Entry {
                data: Arc::new(RowData {
                    id: format!("cmd:{id}"),
                    source: Source::Command,
                    title,
                    subtitle: loc.render(&e.spec.description),
                    icon: e.spec.icon.clone(),
                    shortcut: e.shortcut.clone().unwrap_or_default(),
                    target: Target::Command { spec: Arc::new(e.spec.clone()), disabled: e.disabled_reason.clone() },
                }),
                keys,
            });
        }
        self.commands = out;
    }

    /// 앱 색인: 표시 이름 + 언어별 이름 (FR-LAU-034).
    pub fn set_apps(&mut self, apps: &[AppEntry], lang: Lang) {
        self.apps = apps
            .iter()
            .map(|a| {
                let display = a
                    .localized_names
                    .iter()
                    .find(|(l, _)| Lang::from_code(l) == Some(lang))
                    .map(|(_, n)| n.clone())
                    .unwrap_or_else(|| a.name.clone());
                let mut names = vec![display.clone()];
                dedup_push(&mut names, a.name.clone());
                for (_, n) in &a.localized_names {
                    dedup_push(&mut names, n.clone());
                }
                Entry {
                    keys: names.iter().map(|n| (self.matcher.prepare(n), 1.0)).collect(),
                    data: Arc::new(RowData {
                        id: format!("app:{}", a.id),
                        source: Source::App,
                        title: display,
                        subtitle: String::new(),
                        icon: if a.path.is_empty() { "icon.launcher.app".into() } else { format!("app:{}", a.path) },
                        shortcut: String::new(),
                        target: Target::App { id: a.id.clone(), path: a.path.clone() },
                    }),
                }
            })
            .collect();
    }

    /// 창 목록 (FR-LAU-045). 제목과 앱 이름으로 찾는다. 제목은 로그에 남기지 않는다.
    pub fn set_windows(&mut self, windows: &[WindowInfo], app_names: &HashMap<String, String>) {
        self.windows = windows
            .iter()
            .filter(|w| !w.is_dialog)
            .map(|w| {
                let app = app_names
                    .get(&w.app_id)
                    .cloned()
                    .unwrap_or_else(|| w.app_id.rsplit('.').next().unwrap_or(&w.app_id).to_string());
                let title = w.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| app.clone());
                let mut keys = vec![(self.matcher.prepare(&title), 1.0)];
                keys.push((self.matcher.prepare(&app), 0.9));
                Entry {
                    keys,
                    data: Arc::new(RowData {
                        id: format!("win:{}", w.id.0),
                        source: Source::Window,
                        title,
                        subtitle: app,
                        icon: "icon.launcher.window".into(),
                        shortcut: String::new(),
                        target: Target::Window { id: w.id },
                    }),
                }
            })
            .collect();
    }

    /// 파일 결과를 점수와 함께 만든다. OS 색인은 이름 외의 이유로도 맞출 수 있어 M 하한을 둔다.
    pub fn file_hits(&self, files: &[FileHit], query: &str, opts: &SearchOpts) -> Vec<Hit> {
        let pq = self.matcher.prepare_query(query, opts.layout_correction, false);
        files
            .iter()
            .map(|f| {
                let m = self.matcher.score(&pq, &self.matcher.prepare(&f.name));
                let (mscore, ranges) = m.map(|m| (m.score, m.ranges)).unwrap_or((0.3, Vec::new()));
                let data = Arc::new(RowData {
                    id: format!("file:{}", f.path),
                    source: Source::File,
                    title: f.name.clone(),
                    subtitle: abbreviate_home(&f.path),
                    icon: format!("file:{}", f.path),
                    shortcut: String::new(),
                    target: Target::File { path: f.path.clone(), is_dir: f.is_dir },
                });
                let mut h = Hit::plain(data, Source::File.weight() * 0.7 * mscore, Section::Files);
                h.ranges = ranges;
                h.learn_query = query.to_string();
                h
            })
            .collect()
    }

    fn score_entries(
        &self,
        (pq, qkey): (&PreparedQuery, &str),
        entries: &[Entry],
        usage: &Usage,
        opts: &SearchOpts,
        max: usize,
        out: &mut Vec<Hit>,
    ) {
        let start = out.len();
        for e in entries {
            if usage.hidden.contains(&e.data.id) {
                continue;
            }
            let mut best: Option<KeyMatch> = None;
            for (i, (k, w)) in e.keys.iter().enumerate() {
                if let Some(m) = self.matcher.score(pq, k) {
                    let s = m.score * w;
                    if best.as_ref().is_none_or(|b| s > b.0) {
                        best = Some((s, i, m.ranges));
                    }
                }
            }
            let Some((m, key_idx, ranges)) = best else { continue };
            let f = usage.frecency(&e.data.id, opts.now, opts.half_life);
            let s = e.data.source.weight() * (0.7 * m + 0.3 * f) + usage.learned_bonus(qkey, &e.data.id);
            out.push(Hit {
                data: e.data.clone(),
                score: s,
                section: Section::of(e.data.source),
                ranges: if key_idx == 0 { ranges } else { Vec::new() },
                args: None,
                learn_query: pq.raw.clone(),
            });
        }
        if out.len() - start > max {
            sort_hits(&mut out[start..]);
            out.truncate(start + max);
        }
    }

    /// 메모리 소스 검색 (커맨드, 앱, 창).
    pub fn search(&self, query: &str, usage: &Usage, opts: &SearchOpts) -> Vec<Hit> {
        let pq = self.matcher.prepare_query(query, opts.layout_correction, opts.choseong);
        if pq.is_empty() {
            return Vec::new();
        }
        let qkey = learn_key(query);
        let mut out = Vec::new();
        if opts.commands {
            self.score_entries((&pq, &qkey), &self.commands, usage, opts, usize::MAX, &mut out);
        }
        if opts.apps {
            self.score_entries((&pq, &qkey), &self.apps, usage, opts, opts.apps_max, &mut out);
        }
        if opts.windows {
            self.score_entries((&pq, &qkey), &self.windows, usage, opts, opts.windows_max, &mut out);
        }
        sort_hits(&mut out);
        out
    }

    /// "awake 2h": 앞 토큰으로 커맨드를 찾고 나머지를 인자로 대어 본다 (FR-LAU-007, specs/10 §8.3).
    pub fn inline_args(&self, query: &str, usage: &Usage, opts: &SearchOpts) -> Option<Hit> {
        let tokens: Vec<&str> = query.split_whitespace().collect();
        if tokens.len() < 2 {
            return None;
        }
        for k in (1..tokens.len()).rev() {
            let head = tokens[..k].join(" ");
            let pq = self.matcher.prepare_query(&head, opts.layout_correction, opts.choseong);
            let mut hits = Vec::new();
            self.score_entries((&pq, &learn_key(&head)), &self.commands, usage, opts, usize::MAX, &mut hits);
            sort_hits(&mut hits);
            for h in hits.into_iter().take(3) {
                let Target::Command { spec, .. } = &h.data.target else { continue };
                if spec.args.is_empty() || h.score < 0.4 {
                    continue;
                }
                let (args, leftover) = match_tokens(&spec.args, &tokens[k..]);
                if leftover.is_empty() && !args.is_empty() {
                    let mut h = h.clone();
                    h.score += 1.0;
                    h.args = Some(args);
                    h.learn_query = head.clone();
                    return Some(h);
                }
            }
        }
        None
    }

    /// 빈 질의의 "최근" (FR-LAU-011).
    pub fn recent(&self, usage: &Usage, opts: &SearchOpts, n: usize) -> Vec<Hit> {
        let ids = usage.top(opts.now, opts.half_life, n * 2);
        let mut out = Vec::new();
        for id in ids {
            if usage.hidden.contains(&id) {
                continue;
            }
            let found = self.commands.iter().chain(self.apps.iter()).find(|e| e.data.id == id);
            if let Some(e) = found {
                out.push(Hit::plain(e.data.clone(), usage.frecency(&id, opts.now, opts.half_life), Section::Recent));
            }
            if out.len() >= n {
                break;
            }
        }
        out
    }

    pub fn find(&self, id: &str) -> Option<&Entry> {
        self.commands.iter().chain(self.apps.iter()).chain(self.windows.iter()).find(|e| e.data.id == id)
    }
}

/// 홈 디렉터리를 `~`로 줄인다 (표시용).
pub fn abbreviate_home(path: &str) -> String {
    if let Some(home) = std::env::var_os("HOME").and_then(|h| h.into_string().ok())
        && !home.is_empty()
        && let Some(rest) = path.strip_prefix(&home)
    {
        return format!("~{rest}");
    }
    path.to_string()
}
