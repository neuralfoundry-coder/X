# 용어집과 표기 규약

모든 설계 문서는 이 문서의 용어와 표기를 따른다. 새 용어가 필요하면 먼저 여기에 추가한다.

## 1. 제품과 구성 요소

| 용어 | 식별자 | 정의 |
|---|---|---|
| X | — | 제품 코드명. 정식 이름은 [01-product-vision.md](01-product-vision.md)의 후보 중에서 정한다. |
| 코어 (Core) | `x-core` 외 | Rust로 작성한 공통 로직 전체. 모든 OS에서 같은 코드가 돈다. |
| 셸 (Shell) | `apps/macos` 등 | OS별 네이티브 UI 계층. macOS는 Swift(SwiftUI/AppKit), Windows는 C#(WinUI 3), Linux는 Rust(GTK4/libadwaita). 화면을 그리고 입력을 받을 뿐, 기능 로직은 갖지 않는다. |
| PAL | `x-pal-*` | 플랫폼 추상화 계층(Platform Abstraction Layer). 코어가 OS 기능을 쓰는 유일한 통로인 트레이트 집합과 그 OS별 구현. |
| X Agent | `x-agent` | 상주 메인 프로세스. 셸과 코어가 한 프로세스 안에서 돈다. |
| X Helper | `x-helper` | 특권(root/SYSTEM) 헬퍼. 충전 제어처럼 관리자 권한이 필요한 최소한의 작업만 수행한다. |
| X Worker | `x-worker` | 필요할 때만 뜨는 샌드박스 작업 프로세스. 압축 해제, 인코딩, 색인, Linux의 OCR처럼 무겁거나 신뢰할 수 없는 입력을 다루는 일을 맡는다. |
| X Extension Host | `x-exthost` | 서드파티 확장(WASM)을 실행하는 격리 프로세스. |
| X Input Daemon | `x-inputd` | Linux 전용. evdev 장치를 그랩해 입력을 변환하는 최소 프로세스. `x-agent`가 멈춰도 입력이 끊기지 않도록 분리한다. |
| xctl | `xctl` | 명령줄 도구. 커맨드 실행과 설정 조회·변경을 한다. |

## 2. 모듈

모듈은 독립적으로 켜고 끌 수 있는 기능 단위다. 꺼진 모듈은 메모리에 올라오지 않는다.

| 모듈 | ID | 요구사항 접두어 | 역할 | 명세 |
|---|---|---|---|---|
| 런처 | `launcher` | `LAU` | 검색, 앱 실행, 클립보드 히스토리, 스니펫, 계산기, 퀵링크 | [specs/01](specs/01-launcher.md) |
| 창 관리 | `window` | `WIN` | 창 스냅, 레이아웃, 방사형 메뉴, 작업공간 복원 | [specs/02](specs/02-window.md) |
| 메뉴바 | `menubar` | `MNB` | 메뉴바/트레이 항목 숨김과 정리 | [specs/03](specs/03-menubar.md) |
| 압축 | `archive` | `ARC` | 압축, 해제, 미리보기 | [specs/04](specs/04-archive.md) |
| 모니터 | `monitor` | `MON` | CPU/메모리/디스크/네트워크/센서 표시와 알림 | [specs/05](specs/05-monitor.md) |
| 전원 | `power` | `PWR` | 배터리 충전 제한, 잠자기 방지 | [specs/06](specs/06-power.md) |
| 입력 | `input` | `INP` | 마우스 가속, 스크롤 방향·부드러움, 버튼 매핑 | [specs/07](specs/07-input.md) |
| 캡처 | `capture` | `CAP` | 스크린샷, 주석, 녹화, OCR | [specs/08](specs/08-capture.md) |
| 컨텍스트 엔진 | `context` | `CTX` | 신호 → 규칙 → 액션 자동화, 프로필 | [specs/09](specs/09-context-engine.md) |
| 커맨드 시스템 | `command` | `CMD` | 커맨드 레지스트리, 단축키, CLI, URL 스킴 | [specs/10](specs/10-command-system.md) |
| 설정 | `settings` | `SET` | 설정, 온보딩, 가져오기, 동기화 | [specs/11](specs/11-settings-onboarding.md) |

앞의 8개가 **기능 모듈**, 뒤의 3개가 **시스템 모듈**이다. 시스템 모듈은 끌 수 없다.

## 3. 핵심 개념

| 용어 | 정의 |
|---|---|
| 커맨드 (Command) | X가 할 수 있는 일 하나. 고유 ID, 이름, 인자 스키마, 실행 함수를 가진다. 모든 기능은 커맨드로 노출된다. |
| 표면 (Surface) | 사용자가 커맨드를 호출하는 진입점. 팔레트, 단축키, X 패널, 방사형 메뉴, 규칙, `xctl`, URL 스킴, 컨텍스트 메뉴가 있다. |
| 팔레트 (Palette) | 런처 창. 단축키로 띄워 검색하고 커맨드를 실행한다. |
| X 패널 (Panel) | 메뉴바/트레이의 X 아이콘을 누르면 뜨는 통합 패널. 모듈별 타일로 구성된다. |
| HUD | 커맨드 실행 결과를 잠깐 보여주는 작은 알림. 되돌리기 버튼을 포함할 수 있다. |
| 오버레이 (Overlay) | 화면 위에 그리는 투명 레이어. 스냅 미리보기, 캡처 영역 선택, 방사형 메뉴가 쓴다. |
| 신호 (Signal) | 컨텍스트 엔진이 관찰하는 상태 값. 예: 전원 연결 여부, 배터리 잔량, 연결된 디스플레이, 활성 앱. |
| 규칙 (Rule) | 트리거(신호 변화) + 조건 + 액션(커맨드 호출 목록). |
| 프로필 (Profile) | 이름이 붙은 설정 덮어쓰기 묶음. 예: "데스크", "이동 중", "발표". 규칙의 액션이나 사용자가 직접 켠다. |
| 구역 (Zone) | 사용자가 화면을 나눠 정의한 스냅 영역. 구역 편집기로 만들고 구역 세트로 묶는다. 커맨드는 `window.zone.*`. 명세에서 "영역"이라고만 쓰면 작업 영역·캡처 영역 같은 일반적인 화면 영역을 뜻한다. |
| 레이아웃 (Layout) | 저장해 둔 창 배치(어느 앱의 창이 어느 디스플레이의 어디에 있는가). 작업공간 저장·복원에 쓴다. 커맨드는 `window.layout.*`. 창 모듈 명세는 이것을 "배치"라고 쓴다. |
| 비상 해제 | 양쪽 Shift를 누른 채 Esc를 누르면 X의 모든 입력 변환과 단축키 가로채기가 즉시 멈추는 안전 장치. 정의의 원본은 [07-architecture.md](07-architecture.md) §6.1 규칙 7. |
| 세션 (Awake Session) | 잠자기 방지가 켜져 있는 구간. 종료 조건(시간, 앱 종료, 배터리 임계값 등)을 가진다. |
| 충전 정책 (Charge Policy) | 충전 상한, 방전 허용, 열 보호 등 배터리 충전 동작을 정하는 설정. |
| 확장 (Extension) | 서드파티가 만든 WASM 컴포넌트. 선언한 권한 안에서 커맨드와 UI를 추가한다. |
| 스크립트 커맨드 | 사용자가 등록한 셸 스크립트를 커맨드로 노출한 것. |
| 리소스 영수증 | 모듈별 CPU·메모리·깨어남 횟수를 사용자에게 보여주는 화면. |
| 안전 모드 | 연속 크래시가 감지되면 문제 모듈을 끈 채로 뜨는 복구 모드. |
| 복구 장부 | 모듈이 시스템 상태를 바꾸기 전에 원래 상태를 적어 두는 기록. `state.db`의 전용 테이블이며 모듈의 `recover()`가 이것만으로 원상 복구한다. 메뉴바 명세의 "복원 가드"는 메뉴바 모듈의 `recover()` 구현을 가리킨다. |

## 4. 플랫폼 용어

| 용어 | 정의 |
|---|---|
| AX | macOS 접근성 API(`AXUIElement`). 다른 앱의 창을 읽고 움직이는 데 쓴다. |
| TCC | macOS의 개인정보 권한 체계. 접근성, 화면 기록, 입력 모니터링 권한을 관리한다. |
| 이벤트 탭 | macOS `CGEventTap`. 전역 키보드·마우스 이벤트를 가로채거나 수정한다. Windows의 저수준 훅, Linux의 evdev 그랩에 대응한다. |
| SMC | Mac의 시스템 관리 컨트롤러. 충전 제어, 온도·팬 센서 값을 읽고 쓴다. |
| UIA | Windows UI Automation. |
| UIPI | Windows의 권한 격리. 일반 권한 프로세스는 관리자 권한 창을 조작할 수 없다. |
| 포털 | Linux `xdg-desktop-portal`. 샌드박스·Wayland 환경에서 화면 캡처, 전역 단축키 등을 사용자 동의하에 제공하는 D-Bus 인터페이스. |
| 컴포지터 | Wayland에서 창을 합성하고 관리하는 프로세스(GNOME Shell/Mutter, KWin, Sway, Hyprland 등). 창 제어 가능 범위가 컴포지터마다 다르다. |

## 5. 표기 규약

### 5.1 요구사항 ID

- 기능 요구사항: `FR-<접두어>-<세 자리 번호>` (예: `FR-WIN-012`)
- 비기능 요구사항: `NFR-<분류>-<번호>`. 분류는 `PERF`(성능), `REL`(안정성), `SEC`(보안), `PRIV`(프라이버시), `A11Y`(접근성), `I18N`(다국어), `COMPAT`(호환성)

번호는 한 번 부여하면 재사용하지 않는다. 폐기한 요구사항은 지우지 않고 "폐기"로 표시한다.

### 5.2 우선순위와 티어

| 표기 | 의미 |
|---|---|
| `P0` | 해당 OS의 1.0 출시에 반드시 필요. 1.0에 포함할 Pro 기능은 모두 `P0`다 |
| `P1` | 1.0 이후 첫 두 차례 마이너 릴리스 안에 제공 |
| `P2` | 그 이후. 설계상 자리는 마련해 둔다 |
| `Free` | 무료 코어에 포함 |
| `Pro` | 유료 Pro에 포함 |

### 5.3 OS 지원 등급

기능이 각 OS에서 어디까지 가능한지를 네 등급으로 적는다. 근거는 [08-platform-abstraction.md](08-platform-abstraction.md)에 모은다.

| 등급 | 의미 |
|---|---|
| `A` | 완전 지원. 공식 API로 안정적으로 구현할 수 있다. |
| `B` | 부분 지원. 일부 기능이 빠지거나 동작이 다르다. 차이를 명세에 적는다. |
| `C` | 조건부 지원. 특정 하드웨어, 특정 컴포지터, 추가 구성 요소 설치가 있어야 동작한다. |
| `X` | 지원 불가. OS가 허용하지 않거나 대응 개념이 없다. |

Linux는 X11과 Wayland의 차이가 크면 `A (X11) / C (Wayland)`처럼 나눠 적는다.

### 5.4 커맨드 ID

`<모듈 ID>.<기능 그룹>.<동작>` 세 마디로 쓴다. 각 마디는 소문자와 하이픈만 사용한다.

```
window.snap.left-half
power.awake.start
capture.screenshot.area
archive.extract.smart
```

확장이 등록하는 커맨드는 `ext.<확장 ID>.<동작>` 형식이다. 확장 ID가 역방향 도메인이라 점이 더 들어가므로(`ext.dev.example.github.search-repos`) 세 마디 규칙의 예외다. 마지막 마디가 동작이고 그 앞 전체가 그룹이다. 사용자가 만든 커맨드는 `user.preset.<이름>`, `user.macro.<이름>`, `user.script.<이름>`이다. 문법과 전체 목록 관리 방식은 [specs/10-command-system.md](specs/10-command-system.md)에 있다.

### 5.5 설정 키

TOML 경로로 쓴다. 최상위 테이블은 모듈 ID와 같다.

```toml
[window]
gap = 8

[power.charge]
limit = 80
```

문서에서 설정을 가리킬 때는 `window.gap`, `power.charge.limit`처럼 점으로 이어 쓴다. 키 이름은 소문자와 밑줄(`snake_case`)로 쓴다(`retention_days`, `gap_outer`). 커맨드 ID와 신호 ID의 하이픈 표기와 다르다는 점에 주의한다. 스키마는 [09-data-config.md](09-data-config.md)에 있다.

### 5.6 신호 ID

신호는 두 종류다.

- **환경 신호**: 컨텍스트 엔진이 직접 관찰하는 OS 상태. `env.`로 시작한다. 기능 모듈이 꺼져 있어도 존재한다.
- **모듈 신호**: 모듈이 내보내는 자기 상태. `<모듈 ID>.`로 시작한다. 모듈이 꺼져 있으면 값이 없다.

```
env.power.source         "ac" | "battery"
env.battery.percent      0–100
env.display.external     외장 디스플레이 수
env.app.frontmost        활성 앱 식별자
power.awake.active       잠자기 방지 세션 진행 여부
monitor.cpu.percent      CPU 사용률
```

전체 목록은 [specs/09-context-engine.md](specs/09-context-engine.md)에서 관리한다.

### 5.7 성능 수치

성능 목표는 "p95 50 ms 이하"처럼 백분위와 단위를 함께 적는다. 측정 조건(기준 기기, 측정 구간)은 [12-performance-reliability.md](12-performance-reliability.md)의 정의를 따른다. 문서에 적힌 수치는 모두 **설계 목표**이며 측정 결과가 아니다.

### 5.8 확인 필요 표시

검증하지 못한 플랫폼 사실에는 문장 끝에 `(확인 필요)`를 붙이고 [17-risks-open-issues.md](17-risks-open-issues.md)의 미결 사항 목록에 올린다.
