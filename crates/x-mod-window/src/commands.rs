//! 커맨드 정의 (specs/02 §5)와 스냅 위치 대응.

use x_core::{ArgKind, ArgSpec, Availability, CommandSpec, Concurrency, Grade, Risk, Tier};
use x_pal::{Permission, Rect};

use crate::geom::{Dir, GridSpan, Position};

/// 순환하는 위치의 모양. 기준 변(모서리)을 고정하고 한 축의 비율만 바꾼다 (FR-WIN-008).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cycled {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Cycled {
    /// 옆 디스플레이로 넘어가는 방향과 거기서 놓일 반대쪽 위치 (FR-WIN-023).
    pub fn across(self) -> (Dir, Cycled) {
        match self {
            Cycled::Left => (Dir::Left, Cycled::Right),
            Cycled::Right => (Dir::Right, Cycled::Left),
            Cycled::Top => (Dir::Up, Cycled::Bottom),
            Cycled::Bottom => (Dir::Down, Cycled::Top),
            Cycled::TopLeft => (Dir::Left, Cycled::TopRight),
            Cycled::TopRight => (Dir::Right, Cycled::TopLeft),
            Cycled::BottomLeft => (Dir::Left, Cycled::BottomRight),
            Cycled::BottomRight => (Dir::Right, Cycled::BottomLeft),
        }
    }

    /// 비율 `a/b`로 위치를 만든다.
    pub fn position(self, (a, b): (u8, u8)) -> Position {
        let g = match self {
            Cycled::Left => GridSpan::new(b, 1, 0, 0, a, 1),
            Cycled::Right => GridSpan::new(b, 1, b - a, 0, a, 1),
            Cycled::Top => GridSpan::new(1, b, 0, 0, 1, a),
            Cycled::Bottom => GridSpan::new(1, b, 0, b - a, 1, a),
            Cycled::TopLeft => GridSpan::new(b, 2, 0, 0, a, 1),
            Cycled::TopRight => GridSpan::new(b, 2, b - a, 0, a, 1),
            Cycled::BottomLeft => GridSpan::new(b, 2, 0, 1, a, 1),
            Cycled::BottomRight => GridSpan::new(b, 2, b - a, 1, a, 1),
        };
        Position::Grid(g)
    }
}

/// 스냅 커맨드가 가리키는 위치.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SnapKind {
    Cycled(Cycled),
    Fixed(Position),
    /// 3분할·2/3: 가로가 긴 디스플레이는 열, 세로가 긴 디스플레이는 행 (FR-WIN-004).
    Thirds {
        start: u8,
        span: u8,
    },
    /// 가운데 2/3. 방향은 3분할과 같다.
    MiddleTwoThirds,
    AlmostMaximize,
    Restore,
}

pub fn snap_kind(cmd: &str) -> Option<SnapKind> {
    use Cycled::*;
    let grid = |c, r, col, row| SnapKind::Fixed(Position::Grid(GridSpan::new(c, r, col, row, 1, 1)));
    Some(match cmd.strip_prefix("window.snap.")? {
        "left-half" => SnapKind::Cycled(Left),
        "right-half" => SnapKind::Cycled(Right),
        "top-half" => SnapKind::Cycled(Top),
        "bottom-half" => SnapKind::Cycled(Bottom),
        "top-left" => SnapKind::Cycled(TopLeft),
        "top-right" => SnapKind::Cycled(TopRight),
        "bottom-left" => SnapKind::Cycled(BottomLeft),
        "bottom-right" => SnapKind::Cycled(BottomRight),
        "first-third" => SnapKind::Thirds { start: 0, span: 1 },
        "center-third" => SnapKind::Thirds { start: 1, span: 1 },
        "last-third" => SnapKind::Thirds { start: 2, span: 1 },
        "first-two-thirds" => SnapKind::Thirds { start: 0, span: 2 },
        "center-two-thirds" => SnapKind::MiddleTwoThirds,
        "row-1" => grid(1, 4, 0, 0),
        "row-2" => grid(1, 4, 0, 1),
        "row-3" => grid(1, 4, 0, 2),
        "row-4" => grid(1, 4, 0, 3),
        "last-two-thirds" => SnapKind::Thirds { start: 1, span: 2 },
        "top-left-sixth" => grid(3, 2, 0, 0),
        "top-center-sixth" => grid(3, 2, 1, 0),
        "top-right-sixth" => grid(3, 2, 2, 0),
        "bottom-left-sixth" => grid(3, 2, 0, 1),
        "bottom-center-sixth" => grid(3, 2, 1, 1),
        "bottom-right-sixth" => grid(3, 2, 2, 1),
        "maximize" => grid(1, 1, 0, 0),
        "almost-maximize" => SnapKind::AlmostMaximize,
        "center" => SnapKind::Fixed(Position::CenterKeepSize),
        "restore" => SnapKind::Restore,
        _ => return None,
    })
}

/// 3분할 위치.
pub fn thirds(work: Rect, start: u8, span: u8) -> Position {
    if work.is_landscape() {
        Position::Grid(GridSpan::new(3, 1, start, 0, span, 1))
    } else {
        Position::Grid(GridSpan::new(1, 3, 0, start, 1, span))
    }
}

/// 가운데 2/3.
pub fn middle_two_thirds(work: Rect) -> Position {
    if work.is_landscape() {
        Position::Grid(GridSpan::new(6, 1, 1, 0, 4, 1))
    } else {
        Position::Grid(GridSpan::new(1, 6, 0, 1, 1, 4))
    }
}

/// (스냅 커맨드 이름, 아이콘, 키워드)
const SNAPS: &[(&str, &str, &[&str])] = &[
    ("left-half", "icon.window.left-half", &["왼쪽", "절반", "반", "left", "half"]),
    ("right-half", "icon.window.right-half", &["오른쪽", "절반", "반", "right", "half"]),
    ("top-half", "icon.window.top-half", &["위", "절반", "반", "top", "half"]),
    ("bottom-half", "icon.window.bottom-half", &["아래", "절반", "반", "bottom", "half"]),
    ("top-left", "icon.window.top-left", &["왼쪽 위", "4분할", "모서리", "top left", "quarter", "corner"]),
    ("top-right", "icon.window.top-right", &["오른쪽 위", "4분할", "모서리", "top right", "quarter", "corner"]),
    ("bottom-left", "icon.window.bottom-left", &["왼쪽 아래", "4분할", "모서리", "bottom left", "quarter", "corner"]),
    (
        "bottom-right",
        "icon.window.bottom-right",
        &["오른쪽 아래", "4분할", "모서리", "bottom right", "quarter", "corner"],
    ),
    ("first-third", "icon.window.first-third", &["첫째", "3분할", "삼분할", "first", "third"]),
    ("center-third", "icon.window.center-third", &["가운데", "3분할", "삼분할", "center", "middle", "third"]),
    ("last-third", "icon.window.last-third", &["마지막", "3분할", "삼분할", "last", "third"]),
    ("first-two-thirds", "icon.window.first-two-thirds", &["첫째", "2/3", "삼분의 이", "first", "two thirds"]),
    ("last-two-thirds", "icon.window.last-two-thirds", &["마지막", "2/3", "삼분의 이", "last", "two thirds"]),
    ("center-two-thirds", "icon.window.center-third", &["가운데", "2/3", "삼분의 이", "center", "two thirds"]),
    ("row-1", "icon.window.third", &["가로 띠", "4분할", "첫째 줄", "row", "band"]),
    ("row-2", "icon.window.third", &["가로 띠", "4분할", "둘째 줄", "row", "band"]),
    ("row-3", "icon.window.third", &["가로 띠", "4분할", "셋째 줄", "row", "band"]),
    ("row-4", "icon.window.third", &["가로 띠", "4분할", "넷째 줄", "row", "band"]),
    ("top-left-sixth", "icon.window.sixth", &["6분할", "왼쪽 위", "sixth", "top left"]),
    ("top-center-sixth", "icon.window.sixth", &["6분할", "가운데 위", "sixth", "top center"]),
    ("top-right-sixth", "icon.window.sixth", &["6분할", "오른쪽 위", "sixth", "top right"]),
    ("bottom-left-sixth", "icon.window.sixth", &["6분할", "왼쪽 아래", "sixth", "bottom left"]),
    ("bottom-center-sixth", "icon.window.sixth", &["6분할", "가운데 아래", "sixth", "bottom center"]),
    ("bottom-right-sixth", "icon.window.sixth", &["6분할", "오른쪽 아래", "sixth", "bottom right"]),
    ("maximize", "icon.window.maximize", &["최대화", "크게", "전체", "maximize", "fill", "full"]),
    ("almost-maximize", "icon.window.almost-maximize", &["거의 최대화", "크게", "almost maximize", "large"]),
    ("center", "icon.window.center", &["가운데", "중앙", "center", "middle"]),
    ("restore", "icon.window.restore", &["원래 크기", "복원", "되돌리기", "restore", "original", "unsnap"]),
];

const COMMON_KW: &[&str] = &["창", "스냅", "배치", "window", "snap"];

fn window_arg() -> ArgSpec {
    ArgSpec::new("window", ArgKind::String)
}

fn placement(id: &str, icon: &str) -> CommandSpec {
    CommandSpec::new(id, icon)
        .arg(window_arg())
        .undoable()
        .concurrency(Concurrency::Queue)
        .permission(Permission::Accessibility)
        .keywords(COMMON_KW)
}

/// §5의 커맨드 전체.
pub fn all() -> Vec<CommandSpec> {
    let mut v = Vec::new();
    for (name, icon, kw) in SNAPS {
        v.push(placement(&format!("window.snap.{name}"), icon).keywords(kw));
    }
    v.push(placement("window.display.previous", "icon.window.display-previous").keywords(&[
        "이전 디스플레이",
        "모니터",
        "화면",
        "previous display",
        "monitor",
        "screen",
    ]));
    v.push(placement("window.display.next", "icon.window.display-next").keywords(&[
        "다음 디스플레이",
        "모니터",
        "화면",
        "next display",
        "monitor",
        "screen",
    ]));
    let desktop = Availability { macos: Grade::X, windows: Grade::B, linux: Grade::A };
    v.push(placement("window.desktop.previous", "icon.window.desktop-previous").availability(desktop).keywords(&[
        "이전 데스크톱",
        "가상 데스크톱",
        "previous desktop",
        "space",
        "workspace",
    ]));
    v.push(placement("window.desktop.next", "icon.window.desktop-next").availability(desktop).keywords(&[
        "다음 데스크톱",
        "가상 데스크톱",
        "next desktop",
        "space",
        "workspace",
    ]));
    v.push(
        CommandSpec::new("window.radial.show", "icon.window.radial")
            .arg(ArgSpec::new("menu", ArgKind::Enum { values: vec!["window".into()] }))
            .concurrency(Concurrency::Ignore)
            .permission(Permission::Accessibility)
            .keywords(&["방사형", "메뉴", "radial", "menu", "pie"])
            .keywords(COMMON_KW),
    );
    v.push(
        placement("window.zone.snap", "icon.window.zone")
            .tier(Tier::Pro)
            .arg(ArgSpec::new("index", ArgKind::Int { min: Some(1), max: Some(288) }).required())
            .arg(ArgSpec::new("set", ArgKind::String))
            .keywords(&["구역", "영역", "zone", "area"]),
    );
    v.push(
        CommandSpec::new("window.zone.activate", "icon.window.zone")
            .tier(Tier::Pro)
            .undoable()
            .arg(ArgSpec::new("set", ArgKind::String).required())
            .arg(ArgSpec::new("display", ArgKind::String))
            .keywords(&["구역 세트", "zone set", "activate"]),
    );
    v.push(
        CommandSpec::new("window.zone.edit", "icon.window.zone-edit")
            .tier(Tier::Pro)
            .arg(ArgSpec::new("set", ArgKind::String))
            .keywords(&["구역 편집", "격자", "zone editor", "grid"]),
    );
    v.push(
        CommandSpec::new("window.rule.apply", "icon.window.rule")
            .tier(Tier::Pro)
            .undoable()
            .permission(Permission::Accessibility)
            .arg(ArgSpec::new("app", ArgKind::String))
            .keywords(&["앱별 규칙", "다시 적용", "app rule", "reapply"]),
    );
    v.push(
        CommandSpec::new("window.layout.save", "icon.window.layout-save")
            .arg(ArgSpec::new("name", ArgKind::String).required())
            .arg(ArgSpec::new("overwrite", ArgKind::Bool))
            .keywords(&["배치 저장", "레이아웃", "save layout", "workspace"]),
    );
    v.push(
        CommandSpec::new("window.layout.apply", "icon.window.layout-apply")
            .undoable()
            .concurrency(Concurrency::CancelPrevious)
            .permission(Permission::Accessibility)
            .arg(ArgSpec::new("name", ArgKind::String).required())
            .arg(ArgSpec::new("launch", ArgKind::Bool))
            .keywords(&["배치 적용", "레이아웃", "복원", "apply layout", "restore"]),
    );
    v.push(
        CommandSpec::new("window.layout.delete", "icon.window.layout-delete")
            .risk(Risk::Confirm)
            .arg(ArgSpec::new("name", ArgKind::String).required())
            .keywords(&["배치 삭제", "레이아웃", "delete layout"]),
    );
    v.push(
        CommandSpec::new("window.drag.toggle", "icon.window.drag")
            .undoable()
            .arg(ArgSpec::new("on", ArgKind::Bool))
            .keywords(&["드래그 스냅", "끌어서", "drag snap", "toggle"]),
    );
    v.push(CommandSpec::new("window.layout.list", "icon.window.layout-apply").keywords(&[
        "배치 목록",
        "레이아웃",
        "layouts",
        "list",
    ]));
    v.push(
        CommandSpec::new("window.layout.rename", "icon.window.layout-save")
            .undoable()
            .arg(ArgSpec::new("name", ArgKind::String).required())
            .arg(ArgSpec::new("to", ArgKind::String).required())
            .keywords(&["배치 이름 바꾸기", "레이아웃", "rename layout"]),
    );
    for (dir, kw) in [
        ("left", ["왼쪽 창", "포커스", "focus left"]),
        ("right", ["오른쪽 창", "포커스", "focus right"]),
        ("up", ["위쪽 창", "포커스", "focus up"]),
        ("down", ["아래쪽 창", "포커스", "focus down"]),
    ] {
        v.push(
            CommandSpec::new(&format!("window.focus.{dir}"), "icon.window.focus")
                .permission(Permission::Accessibility)
                .keywords(&kw)
                .keywords(COMMON_KW),
        );
    }
    let align = |id: &str, kw: &[&str]| {
        CommandSpec::new(&format!("window.align.{id}"), "icon.window.align")
            .undoable()
            .concurrency(Concurrency::Queue)
            .permission(Permission::Accessibility)
            .keywords(kw)
            .keywords(&["정렬", "창", "align", "arrange", "tile"])
    };
    v.extend([
        align("grid", &["격자", "grid"]),
        align("columns", &["가로", "나란히", "horizontal", "side by side"]),
        align("rows", &["세로", "위아래", "vertical", "stacked"]),
        align("stack", &["겹치기", "최대화", "maximize"]),
        align("last", &["마지막", "다시", "last layout"]),
        align("next-display", &["다음 디스플레이", "모니터", "next display"]),
        align("restore", &["복원", "이전 배치", "restore"]),
        align("all-grid", &["모든 앱", "격자", "all apps", "grid"]),
        align("all-columns", &["모든 앱", "가로", "all apps", "horizontal"]),
        align("all-rows", &["모든 앱", "세로", "all apps", "vertical"]),
        align("by-app", &["앱별", "모으기", "stack by app"]),
    ]);
    for (id, kw) in [
        ("slot-1", ["첫째 창", "번호", "slot 1"]),
        ("slot-2", ["둘째 창", "번호", "slot 2"]),
        ("slot-3", ["셋째 창", "번호", "slot 3"]),
        ("slot-4", ["넷째 창", "번호", "slot 4"]),
        ("where", ["창 위치", "어디", "where am i"]),
        ("read", ["창 목록 읽기", "제목", "read windows"]),
    ] {
        v.push(
            CommandSpec::new(&format!("window.focus.{id}"), "icon.window.focus")
                .permission(Permission::Accessibility)
                .keywords(&kw)
                .keywords(COMMON_KW),
        );
    }
    v.extend(internal());
    v.push(
        CommandSpec::new("window.ignore.toggle", "icon.window.ignore")
            .undoable()
            .arg(ArgSpec::new("app", ArgKind::String))
            .keywords(&["제외", "무시", "예외", "ignore", "exclude", "app"])
            .keywords(COMMON_KW),
    );
    v
}

/// 셸이 화면에서 고른 결과를 돌려주는 커맨드. 팔레트에 보이지 않는다.
/// 세대 번호가 지금 상태와 다르면 아무 일도 하지 않는다.
fn internal() -> Vec<CommandSpec> {
    let id = || ArgKind::Int { min: Some(0), max: None };
    let generation = || ArgSpec::new("generation", id()).required();
    let ax = |s: CommandSpec| s.permission(Permission::Accessibility).hidden();
    vec![
        ax(CommandSpec::new("window.drag.drop", "icon.window.drag"))
            .undoable()
            .arg(generation())
            .arg(ArgSpec::new("zone", id())),
        ax(CommandSpec::new("window.zone.drop", "icon.window.zone"))
            .tier(Tier::Pro)
            .undoable()
            .arg(generation())
            .arg(ArgSpec::new("zone", id()).required()),
        ax(CommandSpec::new("window.radial.choose", "icon.window.radial"))
            .undoable()
            .arg(generation())
            .arg(ArgSpec::new("item", ArgKind::Int { min: Some(0), max: Some(7) })),
        CommandSpec::new("window.radial.size", "icon.window.radial")
            .hidden()
            .arg(generation())
            .arg(ArgSpec::new("delta", ArgKind::Int { min: Some(-8), max: Some(8) }).required()),
        CommandSpec::new("window.zone.save", "icon.window.zone-edit")
            .hidden()
            .tier(Tier::Pro)
            .arg(ArgSpec::new("definition", ArgKind::String).required())
            .arg(ArgSpec::new("display", ArgKind::String)),
        CommandSpec::new("window.drag.native", "icon.window.drag")
            .hidden()
            .arg(ArgSpec::new("choice", ArgKind::Enum { values: vec!["x".into(), "os".into()] }).required()),
    ]
}

/// 공개 API가 없어 구현하지 않은 커맨드. macOS에서는 `X` 등급이라 보이지 않는다 (FR-WIN-025, ADR-011).
pub fn unsupported(cmd: &str) -> bool {
    cmd.starts_with("window.desktop.")
}
