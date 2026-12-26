# 10. 커맨드 시스템 명세

| 항목 | 값 |
|---|---|
| 모듈 ID | `command` |
| 요구사항 접두어 | `CMD` |
| 흡수 대상 | Raycast·Alfred의 커맨드/단축키 체계, Raycast 스크립트 커맨드와 딥링크 |
| 로드 방식 | 시작 시 즉시 (시스템 모듈, 끌 수 없음) |
| 필요 권한 | 전역 단축키: macOS 입력 모니터링 또는 접근성 / Windows 없음 / Linux 포털 동의 또는 `input` 그룹 |

## 1. 목적

X의 모든 기능을 **커맨드**라는 하나의 형식으로 통일한다. 커맨드는 어느 표면에서 호출하든 같은 검증, 같은 실행 경로, 같은 피드백 규칙을 거친다. 사용자는 기능마다 다른 조작법을 익힐 필요가 없고, 개발자는 기능을 한 번 만들면 팔레트·단축키·규칙·CLI에 자동으로 노출된다.

## 2. 흡수하는 장점과 고치는 약점

| 출처 | 가져오는 것 | 고치는 것 |
|---|---|---|
| Raycast | 모든 것이 검색되는 커맨드, 커맨드별 단축키와 별칭, 딥링크, 스크립트 커맨드 | 창 관리·캡처 같은 내장 기능과 확장이 섞여 있어 단축키 충돌을 스스로 알기 어렵다. |
| Alfred | 키워드로 바로 실행, 인자 전달, 범용 액션 | 워크플로를 만들기 전에는 기능 간 연결이 없다. |
| 개별 유틸리티 전부 | — | 앱마다 단축키 설정 화면이 따로 있어 충돌을 한 곳에서 볼 수 없다. |

## 3. 사용자 시나리오

1. **검색으로 실행**: 사용자가 팔레트에 "왼쪽"을 치면 `window.snap.left-half`가 뜨고 Enter로 실행한다. 결과 옆에 배정된 단축키가 보여 다음부터는 단축키를 쓴다.
2. **충돌 해결**: 사용자가 캡처에 `⌘⇧4`를 배정하려 하자 X가 "macOS 스크린샷이 이 조합을 쓰고 있습니다"라고 알리고 선택지를 준다: X가 가로채기, 다른 조합 쓰기.
3. **인자 있는 실행**: 팔레트에 "awake 2h"를 치면 `power.awake.start`가 `duration=2h`로 채워진 채 제안된다.
4. **스크립트에서 호출**: 개발자가 빌드 스크립트 끝에 `xctl run power.awake.stop`을 넣는다.
5. **링크로 호출**: 팀 위키의 `x://run/window.layout.apply?name=review` 링크를 누르면 확인 후 레이아웃이 적용된다.
6. **되돌리기**: 창을 잘못 스냅했다. HUD의 "되돌리기"를 누르거나 `command.history.undo` 단축키를 누르면 이전 위치로 돌아간다.

## 4. 기능 요구사항

### 4.1 커맨드 레지스트리

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CMD-001 | 모든 모듈은 매니페스트로 커맨드를 선언한다. 레지스트리는 모듈을 로드하지 않고도 전체 커맨드 목록을 안다. | P0 | Free | A | A | A |
| FR-CMD-002 | 커맨드는 ID, 다국어 이름·설명, 아이콘, 키워드, 인자 스키마, 필요 권한, 티어, 되돌리기 가능 여부, 위험도를 가진다. | P0 | Free | A | A | A |
| FR-CMD-003 | 꺼진 모듈의 커맨드는 "모듈이 꺼져 있음" 상태로 검색되고, 선택하면 모듈을 켤지 묻는다. | P0 | Free | A | A | A |
| FR-CMD-004 | 현재 OS에서 지원 등급이 `X`인 커맨드는 검색에 나타나지 않는다. `C`인데 조건이 충족되지 않은 커맨드는 이유와 함께 비활성으로 나타난다. | P0 | Free | A | A | A |
| FR-CMD-005 | 사용자는 커맨드에 별칭(짧은 키워드)을 붙일 수 있다. | P0 | Free | A | A | A |
| FR-CMD-006 | 사용자는 인자를 미리 채운 커맨드를 새 이름으로 저장할 수 있다(프리셋). 프리셋도 커맨드처럼 검색되고 단축키를 가질 수 있다. | P1 | Free | A | A | A |
| FR-CMD-007 | 여러 커맨드를 순서대로 실행하는 매크로를 만들 수 있다. 중간 실패 시 중단·계속을 선택한다. | P0 | Pro | A | A | A |
| FR-CMD-046 | 커맨드의 티어는 호출 표면에 따라 다르게 선언할 수 있다(예: 직접 실행은 Free, 규칙에서 호출은 Pro). | P0 | Free | A | A | A |
| FR-CMD-047 | 커맨드는 자신이 바꿀 수 있는 신호를 선언한다. 컨텍스트 엔진이 규칙 간 순환을 검사하는 데 쓴다. | P0 | Free | A | A | A |

### 4.2 호출 표면

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CMD-010 | 전역 단축키로 커맨드를 실행한다. | P0 | Free | A | A | A (X11) / B (Wayland) |
| FR-CMD-011 | 팔레트에서 검색해 실행한다(런처 모듈이 꺼져 있어도 커맨드 검색만 하는 최소 팔레트를 제공한다). | P0 | Free | A | A | A |
| FR-CMD-012 | X 패널의 타일과 버튼은 커맨드에 연결된다. | P0 | Free | A | A | A |
| FR-CMD-013 | `xctl run <id> [--arg k=v]`로 실행한다. 종료 코드와 JSON 출력으로 결과를 돌려준다. 목록 인자는 `--arg k=v`를 반복해 준다. 암호 같은 비밀 인자는 명령줄에 쓰지 않고 `--arg-stdin k`(표준 입력) 또는 대화형 입력으로 받는다. | P0 | Free | A | A | A |
| FR-CMD-014 | `x://run/<id>?k=v` URL로 실행한다. 외부에서 온 URL은 실행 전에 확인을 받는다(§4.5). | P1 | Free | A | A | A |
| FR-CMD-015 | 규칙의 액션으로 실행한다. | P0 | Free | A | A | A |
| FR-CMD-016 | 방사형 메뉴에 커맨드를 배치해 마우스로 실행한다. | P1 | Free | A | A | A (X11) / C (Wayland) |
| FR-CMD-017 | 파일 관리자의 컨텍스트 메뉴에 커맨드를 노출한다(압축 모듈 등이 사용). | P0 | Free | A | A | B |
| FR-CMD-018 | 순차 단축키(코드)를 지원한다. 예: `Mod+W` 다음 `L`. 첫 키 입력 후 가능한 다음 키를 HUD로 보여준다. | P1 | Free | A | A | A (X11) / B (Wayland) |
| FR-CMD-019 | 마우스 버튼과 수식키 조합, 트랙패드 제스처를 단축키로 쓸 수 있다(입력 모듈이 켜져 있을 때). | P1 | Free | A | B | B |

Wayland의 `B`: 전역 단축키는 포털의 GlobalShortcuts 인터페이스를 쓰며, 조합 선택 화면을 컴포지터가 제공한다. X가 조합을 임의로 등록하거나 충돌을 직접 감지할 수 없다. 포털이 없는 환경에서는 사용자가 컴포지터 설정에 `xctl run …`을 직접 묶도록 안내한다.

### 4.3 단축키 관리

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CMD-020 | 모든 단축키를 한 화면에서 모듈별·키별로 보고 검색하고 바꾼다. | P0 | Free | A | A | A |
| FR-CMD-021 | X 내부의 중복 배정을 즉시 감지하고 저장을 막는다. | P0 | Free | A | A | A |
| FR-CMD-022 | OS 예약 단축키와의 충돌을 알린다. | P0 | Free | A | A | B |
| FR-CMD-023 | 다른 앱이 이미 등록한 전역 단축키와의 충돌을 가능한 범위에서 감지한다. | P0 | Free | B | B | X |
| FR-CMD-024 | 앱별 예외: 특정 앱이 활성일 때 지정한 단축키를 X가 가로채지 않는다. | P0 | Free | A | A | B |
| FR-CMD-025 | 단축키 세트를 프로필별로 다르게 둘 수 있다. | P1 | Free | A | A | A |
| FR-CMD-026 | "키보드 치트시트" 커맨드로 현재 유효한 단축키 전체를 오버레이로 보여준다. | P1 | Free | A | A | A |
| FR-CMD-027 | 기존 앱(Raycast, Alfred, Rectangle, Magnet 등)의 단축키를 가져온다. 상세는 [11-settings-onboarding.md](11-settings-onboarding.md). | P0 | Free | A | X | X |

FR-CMD-023의 `B`: 다른 앱의 등록 단축키를 조회하는 공식 API가 없다. macOS에서는 등록 시도 실패와 알려진 앱의 설정 파일 읽기로, Windows에서는 `RegisterHotKey` 실패로 일부만 감지한다.

### 4.4 실행, 피드백, 되돌리기

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CMD-030 | 실행 전에 인자를 스키마로 검증한다. 실패하면 어떤 인자가 왜 틀렸는지 돌려준다. | P0 | Free | A | A | A |
| FR-CMD-031 | 실행 결과는 표면에 맞는 방식으로 알린다(§7.2). | P0 | Free | A | A | A |
| FR-CMD-032 | 되돌릴 수 있는 커맨드는 되돌리기 정보를 반환한다. `command.history.undo`는 가장 최근의 되돌릴 수 있는 실행을 취소한다. | P0 | Free | A | A | A |
| FR-CMD-033 | 되돌리기 스택은 최근 50개를 유지하고 재시작 시 비운다. | P0 | Free | A | A | A |
| FR-CMD-038 | 규칙이 실행한 커맨드는 사용자의 되돌리기 스택에 넣지 않는다. 규칙의 되돌리기 정보는 그 규칙이 보관하고 상태 규칙의 이탈 시 쓴다. | P0 | Free | A | A | A |
| FR-CMD-039 | 되돌리기 정보에는 소유자(사용자 또는 규칙 ID)가 붙는다. 사용자가 손으로 바꾼 값은 규칙의 되돌리기가 덮어쓰지 않는다. | P0 | Free | A | A | A |
| FR-CMD-034 | 오래 걸리는 커맨드는 진행률을 보고하고 취소할 수 있다. | P0 | Free | A | A | A |
| FR-CMD-035 | 같은 커맨드의 중복 실행 정책(무시, 대기열, 이전 것 취소)을 커맨드가 선언한다. | P0 | Free | A | A | A |
| FR-CMD-036 | `command.history.repeat`으로 마지막 커맨드를 다시 실행한다. | P1 | Free | A | A | A |
| FR-CMD-037 | 활동 기록에 언제, 어느 표면에서, 어떤 커맨드가, 어떤 결과로 실행됐는지 남긴다. 인자 중 민감 표시된 값은 가린다. | P0 | Free | A | A | A |

### 4.5 안전

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CMD-040 | 커맨드는 위험도를 선언한다: `safe`, `confirm`(되돌릴 수 없는 변경), `privileged`(헬퍼 필요). 인자 값에 따라 위험도가 달라지는 커맨드는 인자별 위험도를 선언할 수 있다(예: 충전 상한을 OS 공식 범위 밖으로 설정). | P0 | Free | A | A | A |
| FR-CMD-041 | `confirm` 커맨드는 사용자 표면에서 확인을 받는다. 규칙과 CLI에서는 사용자가 해당 커맨드를 미리 허용해 두어야 실행된다. | P0 | Free | A | A | A |
| FR-CMD-042 | URL 스킴으로 온 호출은 `safe` 커맨드라도 처음에는 확인을 받는다. 사용자는 출처별·커맨드별로 "항상 허용"할 수 있다. | P1 | Free | A | A | A |
| FR-CMD-043 | 외부 제어 API는 같은 사용자의 프로세스만 연결할 수 있다. | P0 | Free | A | A | A |
| FR-CMD-045 | 커맨드는 X의 OS 권한(화면 기록, 접근성, 클립보드, 파일 접근)을 쓰는지 선언한다. `xctl` 외의 클라이언트가 이런 커맨드를 호출하면 클라이언트별로 사용자 승인을 받는다([../11-security-privacy.md](../11-security-privacy.md) §3.1). | P0 | Free | A | A | A |
| FR-CMD-044 | 확장이 다른 커맨드를 호출하려면 매니페스트에 선언하고 사용자의 허용을 받아야 한다. | P1 | Free | A | A | A |

**위험도와 표면에 따른 실행 규칙**

| 위험도 | 단축키 · 팔레트 · X 패널 | 규칙 | `xctl` · 스크립트 커맨드 | URL · 그 밖의 제어 API 클라이언트 | 확장 |
|---|---|---|---|---|---|
| `safe` | 바로 실행 | 바로 실행 | 바로 실행 | URL은 처음에 확인(출처별 "항상 허용" 가능). OS 권한을 쓰는 커맨드는 클라이언트별 승인(FR-CMD-045) | 매니페스트에 선언한 것만. 기존 파일을 다루거나 내용을 밖으로 보낼 수 있는 커맨드는 매번 확인 |
| `confirm` | 매번 확인 | 규칙별 사전 승인 | 커맨드별 사전 허용이 있어야 실행, 없으면 거부 | 매번 확인 | 매번 확인 |
| `privileged` | 헬퍼가 설치·승인돼 있으면 바로 실행. 없으면 설치 안내 | 규칙별 사전 승인 | 커맨드별 사전 허용이 있어야 실행 | 매번 확인. "항상 허용" 없음 | 호출 불가 |

- 신뢰하지 않은 출처(URL, `xctl` 외의 클라이언트, 확장)가 파일 **경로** 인자를 주면(내보내기뿐 아니라 압축·해제처럼 읽는 것도) 위험도와 상관없이 매번 확인한다. 확인 문구에 그 경로와 덮어쓰기·원본 지우기 같은 선택을 보이고 "항상 허용"은 제공하지 않는다. 경로가 많으면 앞의 셋과 나머지 개수를 적고, 놓을 자리는 따로 적는다. 확장은 주소 인자와, 경로나 주소로 읽히는 글 인자도 매번 확인한다.
- 되돌리기(`command.history.undo`)와 반복(`command.history.repeat`)도 같은 검사를 거친다. 반복은 이전 실행에서 커맨드와 인자만 가져오고, 호출자는 지금 부른 쪽이다.
- `privileged`가 사용자 표면에서 바로 실행되는 이유: 값의 범위는 헬퍼가 스스로 검증하고, 사용자는 헬퍼 설치 때 이미 승인했다. X 패널의 충전 상한 조절이 매번 묻지 않는 근거다.
- 규칙의 사전 승인과 CLI의 사전 허용은 기기별이다. 동기화나 가져오기로 넘어오지 않는다([../09-data-config.md](../09-data-config.md) §7.2).

### 4.6 스크립트 커맨드

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CMD-050 | 지정한 디렉터리의 실행 파일을 커맨드로 등록한다. 파일 머리의 주석으로 이름, 설명, 인자, 출력 방식을 선언한다. | P1 | Free | A | A | A |
| FR-CMD-051 | 출력 방식: 없음, HUD, 팔레트에 전체 출력, 클립보드로 복사. | P1 | Free | A | A | A |
| FR-CMD-052 | 스크립트는 사용자 권한의 하위 프로세스로 실행하며 시간 제한을 둔다. 처음 실행할 때 내용을 보여주고 신뢰 여부를 묻는다. 파일이 바뀌면 다시 묻는다. | P1 | Free | A | A | A |

### 4.7 X 패널

X 패널은 커맨드 시스템이 소유하는 표면이다. 모듈은 타일을 선언할 뿐 패널 자체를 만들지 않는다.

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CMD-060 | 메뉴바·트레이의 X 아이콘을 누르면 X 패널이 열린다. `command.panel.toggle`로도 여닫는다. | P0 | Free | A | A | A |
| FR-CMD-061 | 모듈은 매니페스트로 타일을 선언한다: 타일 ID, 크기(1×1, 2×1, 2×2), 누를 때 실행할 커맨드, 상세 화면 유무, 표시할 상태(뷰 모델). 꺼진 모듈의 타일은 나오지 않는다. | P0 | Free | A | A | A |
| FR-CMD-062 | 사용자가 타일을 추가, 제거, 재배치한다. 구성은 `command.panel.tiles`에 저장한다. | P0 | Free | A | A | A |
| FR-CMD-063 | 패널 위쪽 검색란에서 커맨드를 찾아 실행한다(최소 팔레트와 같은 검색). | P0 | Free | A | A | A |
| FR-CMD-064 | 타일은 패널이 보이는 동안에만 상태 갱신을 구독한다. 패널이 닫히면 구독을 푼다. | P0 | Free | A | A | A |
| FR-CMD-065 | 패널 아래쪽에 가장 최근의 자동화 활동을 한 줄로 보이고, 누르면 활동 기록을 연다. | P1 | Free | A | A | A |
| FR-CMD-066 | X 아이콘을 쓸 수 없는 환경(트레이 호스트 없음, 아이콘이 가려짐)에서는 `command.panel.toggle`이 패널을 작은 창으로 연다. | P0 | Free | A | A | A |

- 타일 ID는 `<모듈 ID>.<이름>` 두 마디다(예: `power.awake`, `monitor.overview`).
- `monitor.panel.toggle`은 X 패널을 모니터 타일의 상세 화면이 펼쳐진 상태로 여닫는다. 별도의 창이 아니다.
- 화면 구성은 [../06-wireframes.md](../06-wireframes.md) §2, 컴포넌트는 [../05-design-system.md](../05-design-system.md) §4.5.

## 5. 커맨드

커맨드 시스템 자신이 등록하는 커맨드다.

| 커맨드 ID | 이름 | 인자 | 기본 단축키 | 되돌리기 |
|---|---|---|---|---|
| `command.history.undo` | 마지막 동작 되돌리기 | — | `Mod+Z` | — |
| `command.history.repeat` | 마지막 커맨드 반복 | — | `Mod+.` | — |
| `command.history.show` | 활동 기록 보기 | — | — | — |
| `command.keymap.show` | 키보드 치트시트 | — | `Mod+/` | — |
| `command.keymap.edit` | 단축키 설정 열기 | `command?` | — | — |
| `command.hotkeys.pause` | 단축키 일시 정지 / 재개 | `duration?` | — | — |
| `command.palette.toggle` | 최소 팔레트 열기 / 닫기 (커맨드 검색만) | — | 런처가 꺼져 있을 때 팔레트 단축키 | — |
| `command.panel.toggle` | X 패널 열기 / 닫기 | `tile?` | — | — |
| `command.radial.show` | 방사형 메뉴 열기 | `menu?` | (입력 모듈에서 마우스 버튼에 배정) | — |
| `command.macro.run` | 매크로 실행 | `name` | — | 구성 커맨드에 따름 |
| `command.script.reload` | 스크립트 커맨드 다시 읽기 | — | — | — |

## 6. 기본 단축키 배정표

모듈 간 충돌을 막기 위해 기본 단축키는 이 표에서만 관리한다. `Mod`, `Mod2`의 뜻은 [00-template.md](00-template.md)에 있다. 표에 없는 커맨드는 기본 단축키가 없다.

| 조합 | 커맨드 | 모듈 |
|---|---|---|
| `⌥Space` / `Alt+Space` | `launcher.palette.toggle` | launcher |
| `Mod+V` | `launcher.clipboard.show` | launcher |
| `Mod+←` `→` `↑` `↓` | `window.snap.left-half` `right-half` `top-half` `bottom-half` | window |
| `Mod+U` `I` `J` `K` | `window.snap.top-left` `top-right` `bottom-left` `bottom-right` | window |
| `Mod+D` `F` `G` | `window.snap.first-third` `center-third` `last-third` | window |
| `Mod+E` `T` | `window.snap.first-two-thirds` `last-two-thirds` | window |
| `Mod+Enter` | `window.snap.maximize` | window |
| `Mod+C` | `window.snap.center` | window |
| `Mod+Backspace` | `window.snap.restore` | window |
| `Mod2+←` `→` | `window.display.previous` `next` | window |
| `Mod+Space` | `window.radial.show` | window |
| `Mod+B` | `menubar.hidden.toggle` | menubar |
| `Mod+A` | `power.awake.toggle` | power |
| `Mod+1` | `capture.screenshot.area` | capture |
| `Mod+2` | `capture.screenshot.window` | capture |
| `Mod+3` | `capture.screenshot.screen` | capture |
| `Mod+4` | `capture.record.toggle` | capture |
| `Mod+5` | `capture.text.recognize` | capture |
| `Mod+M` | `monitor.panel.toggle` | monitor |
| `Mod+,` | `settings.window.open` | settings |
| `Mod+Z` | `command.history.undo` | command |
| `Mod+.` | `command.history.repeat` | command |
| `Mod+/` | `command.keymap.show` | command |

macOS는 AutoAlignPanels와 Magnet의 배열을 따라 다음을 덮어쓴다(코드의 `MAC_BINDINGS`).

| 조합 | 커맨드 |
|---|---|
| `⌃⇧P` `H` `V` `F` | `window.align.grid` `columns` `rows` `stack` |
| `⌃⇧L` `Z` `D` `S` | `window.align.last` `restore` `next-display` `by-app` |
| `⌃⇧⌘P` `H` `V` | `window.align.all-grid` `all-columns` `all-rows` |
| `⌃⇧` 방향키 | `window.focus.*` |
| `⌃⌥1`–`4` | `window.focus.slot-1` … `slot-4` |
| `⌃⇧R` `W` | `window.focus.read` `where` |
| `⌃⌥R` | `window.snap.center-two-thirds` |
| `⌃⌥⌘U I O J K L` | 6분할 |
| `⌃⌥⌘1`–`4` | `window.snap.row-1` … `row-4` |
| `⌃⌥⌘←` `→` | 이전·다음 디스플레이 (`Mod2+←` `→`도 된다) |
| `⌃⇧1`–`5` | 영역·창·화면 캡처, 녹화, 글자 인식 (창 번호와 겹쳐 옮겼다) |

**팔레트 단축키의 대상**: `⌥Space` / `Alt+Space`는 런처 모듈이 켜져 있으면 `launcher.palette.toggle`에, 꺼져 있으면 `command.palette.toggle`(FR-CMD-011의 최소 팔레트)에 연결된다. 사용자에게는 같은 단축키가 항상 팔레트를 연다.

**예약 조합**: 양쪽 Shift를 누른 채 Esc는 비상 해제([../07-architecture.md](../07-architecture.md) §6.1 규칙 7)에 예약돼 있다. 커맨드에 배정할 수 없다. 사용자는 미리 정한 후보 조합 중에서만 바꿀 수 있고 끌 수 없다. 비상 해제가 걸리면 단축키 가로채기도 멈추며, 다시 켜기 전까지 X의 단축키는 동작하지 않는다.

창 관리 기본값은 Rectangle의 기본 배정과 같은 자리로 맞췄다. 가장 널리 쓰이는 배치라 옮겨 오는 사용자가 다시 익힐 필요가 없다. 온보딩에서 Magnet 방식 등 다른 세트를 고를 수 있다.

## 7. 화면과 상호작용

### 7.1 단축키 설정 화면

- 왼쪽에 모듈 목록, 오른쪽에 커맨드와 배정된 조합의 표.
- 위쪽 검색창은 커맨드 이름과 키 조합 모두로 찾는다. "키로 찾기"를 켜고 조합을 누르면 그 조합을 쓰는 커맨드가 나온다.
- 조합 입력 중 충돌이 있으면 입력란 바로 아래에 충돌 대상과 해결 선택지를 보여준다.
- 와이어프레임: [../06-wireframes.md](../06-wireframes.md).

### 7.2 표면별 피드백 규칙

| 호출 표면 | 성공 시 | 실패 시 |
|---|---|---|
| 단축키 | 눈에 보이는 결과가 있으면 HUD 생략(창이 움직인 것 자체가 피드백). 보이지 않는 변화면 HUD. | HUD에 이유 한 줄 |
| 팔레트 | 팔레트를 닫고 단축키와 같은 규칙 | 팔레트 안에 오류 표시, 닫지 않음 |
| X 패널 | 타일 상태 갱신 | 타일에 오류 표시 |
| 규칙 | 활동 기록에만 남김. 사용자가 규칙에 "알림 표시"를 켜면 HUD. | 활동 기록 + 알림 센터 알림(반복 시 묶음) |
| `xctl` | 표준 출력에 JSON, 종료 코드 0 | 표준 오류에 메시지, 종료 코드 ≠ 0 |
| URL | 단축키와 같음 | HUD |

확인이나 권한 허용처럼 버튼이 필요한 실패는 팔레트에서 불렀어도 HUD로 보인다. 팔레트는 실행하면서 닫히고, 2초 안에 실패하면 입력하던 질의 그대로 다시 열려 이유를 보인다. 더 늦으면 하던 일을 막지 않게 HUD로 알린다.

HUD는 되돌릴 수 있는 커맨드라면 되돌리기 버튼과 그 단축키를 함께 보여준다.

## 8. 설계

### 8.1 구성 요소

```mermaid
flowchart LR
    subgraph Surfaces["표면"]
        HK["단축키 인식기"]
        PAL["팔레트"]
        PN["X 패널"]
        RL["규칙 엔진"]
        CT["제어 API<br/>(xctl · URL)"]
    end
    Surfaces --> DSP["디스패처"]
    DSP --> REG["레지스트리"]
    DSP --> POL["정책 검사<br/>(권한 · 티어 · 위험도)"]
    DSP --> MM["모듈 관리자"]
    DSP --> UND["되돌리기 스택"]
    DSP --> LOG["활동 기록"]
    DSP --> FB["피드백 라우터 → HUD"]
    REG --- MAN["모듈 매니페스트 · 확장 매니페스트 · 스크립트 · 프리셋"]
    HK --- IH["입력 허브"]
```

### 8.2 커맨드 정의

```rust
pub struct CommandSpec {
    pub id: CommandId,                 // "window.snap.left-half"
    pub title: LocalizedText,
    pub description: LocalizedText,
    pub keywords: Vec<LocalizedText>,  // 검색용 동의어
    pub icon: IconRef,
    pub args: ArgSchema,               // 인자 이름, 타입, 기본값, 범위
    pub risk: Risk,                    // Safe | Confirm | Privileged
    pub tier: Tier,                    // Free | Pro
    pub undo: UndoSupport,             // None | Supported | OwnerScoped (이 호출이 만든 변경만 되돌림. 상태 규칙의 이탈에 쓴다)
    pub concurrency: Concurrency,      // Ignore | Queue | CancelPrevious | Parallel(모듈이 스스로 줄을 세운다)
    pub availability: Availability,    // OS별 지원 등급과 조건
    pub permissions: Vec<Permission>,  // 실행에 필요한 OS 권한
    pub uses_os_grants: bool,          // X의 OS 권한을 쓰는가 (FR-CMD-045)
    pub accepts: Vec<SelectionKind>,   // 범용 액션으로 받을 수 있는 선택 종류 (텍스트, 파일, 이미지, URL)
    pub affects_signals: Vec<SignalId>,// 이 커맨드가 바꿀 수 있는 신호 (FR-CMD-047)
}

pub struct Invocation {
    pub command: CommandId,
    pub args: ArgValues,
    pub origin: Origin,                // Hotkey | Palette | Panel | Rule(id) | Cli | Url(source) | Extension(id)
    pub context: InvocationContext,    // 호출 시점의 활성 창, 선택 파일 등. 규칙이 호출하면 그 규칙의 우선순위를 포함한다
}

pub struct Outcome {
    pub status: Status,                // Done | Failed(reason) | Cancelled
    pub undo: Option<UndoToken>,
    pub feedback: Option<Feedback>,    // HUD에 보일 내용
    pub result: Option<serde_json::Value>, // xctl·확장에 돌려줄 값
}
```

인자 타입은 다음으로 제한한다: 불리언, 정수, 실수, 문자열, 열거, 기간(`2h`, `90s`), 시각(`07:00`, `오후 5시`), 비율(`80%`), 파일 경로, 이 타입들의 목록. 제한하는 이유는 팔레트가 인자 입력 UI를, `xctl`이 인자 파싱을, 규칙 편집기가 입력 폼을 스키마에서 자동으로 만들기 때문이다.

### 8.3 인자의 자연어 해석

팔레트 입력 "awake 2h"가 `power.awake.start duration=2h`로 해석되는 과정:

1. 첫 토큰으로 커맨드 후보를 찾는다(이름, 키워드, 별칭).
2. 나머지 토큰을 후보의 인자 스키마에 대어 본다. 타입별 파서(기간, 비율, 숫자, 열거 값)가 순서대로 시도한다.
3. 모든 필수 인자가 채워지면 "실행 준비됨"으로, 아니면 인자 입력 단계로 제안한다.

기계 학습을 쓰지 않는 결정적 파서다. 같은 입력은 항상 같은 결과를 낸다.

### 8.4 단축키 인식

- 인식은 입력 허브의 훅 스레드에서 한다([../07-architecture.md](../07-architecture.md) §6.1). 조합 → 커맨드 표는 설정이 바뀔 때 완전 해시 테이블로 다시 만들어 원자적으로 교체한다.
- 가로챈 키 이벤트는 대상 앱에 전달하지 않는다. 앱별 예외에 해당하면 통과시킨다.
- 순차 단축키는 첫 키 후 1.5초(설정 가능) 동안 다음 키를 기다린다. 시간이 지나거나 해당 없는 키가 오면 취소하며, 삼킨 첫 키는 재생하지 않는다.
- 보안 입력 상태(암호 입력란)에서는 OS가 이벤트를 주지 않으므로 단축키가 동작하지 않는다. 이를 감지하면 메뉴바 아이콘에 표시한다(macOS).

### 8.5 OS별 구현 방식

| 기능 | macOS | Windows | Linux |
|---|---|---|---|
| 전역 단축키 | 입력 허브의 `CGEventTap` | 입력 허브의 저수준 키보드 훅. 단순 조합은 `RegisterHotKey` | X11: `XGrabKey`/XInput2. Wayland: 포털 GlobalShortcuts, 없으면 컴포지터별 바인딩 안내 |
| URL 스킴 | `CFBundleURLTypes` | 레지스트리 프로토콜 등록 | `.desktop`의 `x-scheme-handler` |
| 파일 관리자 메뉴 | Finder Sync 확장 또는 서비스 메뉴 | `IExplorerCommand` (패키지 ID 필요) | Nautilus·Dolphin·Thunar별 확장/서비스 메뉴 파일 |
| 제어 소켓 | 사용자 전용 Unix 소켓 | 사용자 SID로 ACL을 건 명명된 파이프 | `$XDG_RUNTIME_DIR` 아래 Unix 소켓 |

### 8.6 데이터

| 데이터 | 위치 | 보존 |
|---|---|---|
| 단축키 배정, 별칭 | `keymap.toml` | 영구 |
| 프리셋, 매크로 | `commands.toml` | 영구 |
| 활동 기록 | SQLite `activity` 테이블 | 기본 30일, 설정 가능 |
| 되돌리기 스택 | 메모리 | 재시작 시 소멸 |
| URL·스크립트 신뢰 목록 | SQLite `trust` 테이블 | 영구, 설정에서 철회 가능 |

### 8.7 설정과 파일 형식

**`config.toml`의 `[command]`**

```toml
[command]
key_mode = "physical"            # "physical"(물리 키 위치) | "character"(문자 기준)
chord_timeout_ms = 1500          # 순차 단축키의 다음 키 대기. 500–5000
pause_in_fullscreen = false      # 전체 화면 앱에서 단축키 일시 정지
activity_retention_days = 30     # 활동 기록 보존. 1–365
script_dirs = ["scripts"]        # 스크립트 커맨드 디렉터리. 설정 디렉터리 기준 상대 경로 또는 절대 경로
script_timeout_s = 30            # 1–600

[command.panel]
tiles = ["power.awake", "capture.screenshot", "capture.record", "power.battery",
         "menubar.hidden", "monitor.overview", "window.layout", "context.profile"]

[[command.radial]]               # 사용자 정의 방사형 메뉴. 창 배치용 기본 메뉴는 [window.radial]
name = "tools"
items = { up = "capture.screenshot.area", right = "launcher.clipboard.show", down = "power.awake.toggle" }
```

방사형 메뉴의 방향 키는 `up`, `down`, `left`, `right`, `up_left`, `up_right`, `down_left`, `down_right`다. 값은 커맨드 ID이거나 `{ command = "…", args = { … } }`다. `command.radial.show menu=<name>`으로 연다. 메뉴 편집 화면은 설정 창의 단축키 화면에 둔다(P1, FR-CMD-016).

**`keymap.toml`**

```toml
schema = 1

[bindings]                       # 커맨드 ID = 조합. 여러 개면 목록. 빈 문자열은 기본 배정 해제
"window.snap.left-half" = "Mod+Left"
"capture.screenshot.area" = ["Mod+1", "Cmd+Shift+4"]
"launcher.clipboard.show" = ""
"user.preset.awake-2h" = "Mod2+A"

[chords]                         # 순차 단축키: 첫 조합 = { 다음 키 = 커맨드 ID }
"Mod+W" = { L = "window.snap.left-half", R = "window.snap.right-half" }

[aliases]                        # 별칭 = 커맨드 ID
lh = "window.snap.left-half"

[[exceptions]]                   # 앱별 예외
apps = ["com.example.game"]
passthrough = ["Mod+Left", "Mod+Right"]   # ["*"]는 모든 단축키

[os.windows.bindings]            # OS별 덮어쓰기
"launcher.palette.toggle" = "Alt+Space"
```

- 이 파일에 없는 커맨드는 §6의 기본 배정을 쓴다. 파일에는 기본값과 다른 것만 적는다.
- 조합 표기: 수식키 `Cmd`, `Ctrl`, `Alt`(macOS의 Option), `Shift`, `Super`(Windows 키), 가상 수식키 `Mod`·`Mod2`([00-template.md](00-template.md)). 키 이름은 글자, 숫자, `Left`·`Right`·`Up`·`Down`, `Enter`, `Space`, `Backspace`, `Esc`, `F1`–`F24`, 기호는 그 문자. 마우스 버튼은 `Mouse3`–`Mouse9`(입력 모듈이 켜져 있을 때).
- 가져온 단축키([11-settings-onboarding.md](11-settings-onboarding.md))는 `[bindings]`에 들어간다.

**`commands.toml`**

```toml
schema = 1

[[preset]]
name = "awake-2h"                # 커맨드 ID: user.preset.awake-2h
title = "2시간 동안 깨어 있기"
command = "power.awake.start"
args = { duration = "2h" }

[[macro]]
name = "focus"                   # 커맨드 ID: user.macro.focus
title = "집중 시작"
on_error = "stop"                # "stop" | "continue"
steps = [
  { command = "context.profile.activate", args = { name = "집중" } },
  { command = "power.awake.start", args = { duration = "1h" } },
]
```

사용자가 만든 커맨드의 ID는 `user.preset.<이름>`, `user.macro.<이름>`, `user.script.<파일 이름>`이다. 세 마디 규칙을 따른다.

### 8.8 제어 API와 `xctl`

제어 API는 JSON-RPC 2.0이다. 공개 인터페이스이며 유의적 버전을 따른다.

| 메서드 | 인자 | 결과 |
|---|---|---|
| `command.run` | `id`, `args` | `Outcome`(상태, 결과 값). 오래 걸리면 진행 알림 |
| `command.cancel` | 실행 ID | — |
| `command.list` | `module?`, `query?` | 커맨드 요약 목록(가용 상태 포함) |
| `command.describe` | `id` | 인자 스키마, 위험도, 티어, 가용 상태와 이유 |
| `config.get` | `key`, `explain?` | 유효 값. `explain`이면 출처([../09-data-config.md](../09-data-config.md) §3) |
| `config.set` | `key`, `value`, `target?`(`config` \| `local`) | — |
| `config.check` | — | 검증 결과 목록 |
| `signal.get` | `id` | 현재 값 |
| `signal.list` | `prefix?` | 신호 목록 |
| `events.subscribe` | 주제 목록(신호 ID, 커맨드 결과, 모듈 상태) | 알림 스트림 |
| `app.status` | — | 버전, 모듈 상태, 안전 모드 여부 |

**`xctl` 외의 클라이언트** (FR-CMD-045 결정): 같은 사용자의 프로세스라도 설정을 바꾸거나 화면·활동을 엿보는 통로가 되지 않게 한다.

- `config.set`은 매번 확인한다. 확인 문구에 키를 보이고 "항상 허용"은 없다. `config.export`·`config.import`는 대응하는 커맨드와 같은 확인을 거친다.
- 활성 앱, 창 제목, 네트워크 이름처럼 사용자의 행동이나 위치를 드러내는 신호의 조회·구독과 `rule.log`는 클라이언트별로 한 번 승인을 받는다. 승인 전의 `signal.list`에는 그 신호의 값이 없다.

클립보드 히스토리, 캡처 내용, 활동 기록의 내용을 돌려주는 메서드는 두지 않는다([../11-security-privacy.md](../11-security-privacy.md) T-07).

| `xctl` 명령 | 대응 |
|---|---|
| `xctl run <id> [--arg k=v]… [--arg-stdin k] [--start]` | `command.run` |
| `xctl list [--module m]`, `xctl describe <id>` | `command.list`, `command.describe` |
| `xctl config get\|set\|check\|path\|schema\|export\|import` | `config.*` ([../09-data-config.md](../09-data-config.md) §10) |
| `xctl signal get <id>`, `xctl signal watch <id>…` | `signal.get`, `events.subscribe` |
| `xctl status` | `app.status` |
| `xctl ext …` | 확장 개발 도구 ([../10-extension-sdk.md](../10-extension-sdk.md) §7.1) |
| `xctl safe-mode` | 다음 시작을 안전 모드로 |
| `xctl recover` | 에이전트 없이 동작한다. 복구 장부로 원상 복구하고 헬퍼와 `x-inputd`를 기본 상태로 되돌린다 |

## 9. 컨텍스트 엔진 연동

- 내보내는 신호: `command.last.id`(마지막 실행 커맨드), `command.secure-input.active`(보안 입력 상태).
- 규칙의 액션은 전부 커맨드 호출이다. 규칙 엔진은 디스패처의 한 표면일 뿐이다.

## 10. 성능 예산

| 항목 | 목표 | 측정 방법 |
|---|---|---|
| 키 이벤트 → 단축키 판정 | p99 50 µs 이하 | 훅 콜백 내부 타이머 |
| 단축키 → 핸들러 진입 (모듈 로드됨) | p95 2 ms 이하 | 디스패처 계측 |
| 단축키 → 핸들러 진입 (모듈 첫 로드) | p95 80 ms 이하 | 디스패처 계측 |
| 레지스트리 전체 검색 (커맨드 2,000개) | p95 2 ms 이하 | 벤치마크 |
| `xctl run` 왕복 (safe 커맨드) | p95 15 ms 이하 | CLI 벤치마크 |
| X 아이콘 클릭 또는 `command.panel.toggle` → 패널 첫 프레임 | p95 60 ms 이하 | 셸 계측 |
| 커맨드 시스템 상주 메모리 | 3 MB 이하 | 리소스 회계 |

## 11. 엣지 케이스와 실패 처리

| 상황 | 동작 |
|---|---|
| 필요한 OS 권한이 없는 커맨드 호출 | 실행하지 않고, 어떤 권한이 왜 필요한지와 설정 화면 바로가기를 보여준다. |
| Pro 커맨드를 Free 사용자가 호출 | 실행하지 않고 Pro 안내를 보여준다. 규칙에서는 활동 기록에 "티어 제한"으로 남긴다. |
| 확장 커맨드의 확장이 제거됨 | 단축키 배정은 남겨 두고 "대상 없음"으로 표시한다. |
| 단축키 훅이 OS에 의해 해제됨 | 즉시 재설치. 반복되면 알림과 진단 기록. |
| 전체 화면 게임 등 단축키를 원치 않는 상황 | 앱별 예외 또는 "전체 화면 앱에서 일시 정지" 옵션. `command.hotkeys.pause` 커맨드로 수동 정지. |
| 키보드 배열 변경(두벌식, 영문, 드보락) | 단축키는 기본적으로 물리 키 위치 기준이다. 설정에서 문자 기준으로 바꿀 수 있다. 한글 입력 상태에서도 같은 단축키가 동작해야 한다. |
| 규칙이 서로를 유발하는 커맨드를 호출 | 컨텍스트 엔진의 루프 보호가 처리한다([09-context-engine.md](09-context-engine.md)). |
| `xctl`이 에이전트가 꺼진 상태에서 호출됨 | 종료 코드 69와 "X가 실행 중이 아닙니다" 메시지. `--start` 옵션이 있으면 에이전트를 띄운 뒤 실행한다. |

## 12. 보안·프라이버시 고려

- 전역 키 훅은 모든 키 입력을 볼 수 있다. 단축키 판정에 쓰고 **버린다.** 키 입력 내용은 어디에도 저장하거나 기록하지 않는다.
- 활동 기록에는 커맨드 ID와 민감하지 않은 인자만 남긴다. 파일 경로와 텍스트 인자는 기본적으로 가린다.
- 외부 제어 API와 URL 스킴은 권한 상승 통로가 될 수 있다. `privileged` 커맨드는 외부 표면에서 항상 확인을 받고 "항상 허용"을 제공하지 않는다.

## 13. 수용 기준

- [ ] 8개 기능 모듈의 모든 커맨드가 매니페스트만으로 팔레트에 검색된다(모듈 미로드 상태).
- [ ] 같은 커맨드를 단축키, 팔레트, X 패널, 규칙, `xctl`, URL로 호출했을 때 결과가 같다.
- [ ] 내부 중복 단축키 저장이 차단되고 충돌 대상이 표시된다.
- [ ] 한글 입력기가 켜진 상태에서 모든 기본 단축키가 동작한다.
- [ ] 훅 콜백 지연 p99가 예산 안이다(1시간 타이핑·스크롤 부하 테스트).
- [ ] 에이전트를 강제 종료했을 때 키보드·마우스 입력이 끊기지 않고, 재시작 후 1초 안에 단축키가 복구된다.
- [ ] 되돌리기가 선언된 모든 커맨드에 대해 실행 → 되돌리기 → 원상태 확인 테스트가 통과한다.
- [ ] 외부 URL로 `confirm`·`privileged` 커맨드를 호출하면 반드시 확인 창이 뜬다.

## 14. 미결 사항

- Wayland 포털의 GlobalShortcuts 지원 범위가 컴포지터마다 다르다. 지원 현황은 [../08-platform-abstraction.md](../08-platform-abstraction.md)에서 추적한다.
- Windows에서 `Alt+Space`는 창 시스템 메뉴와 겹친다. 기본값을 유지하고 가로챌지, Windows만 다른 기본값을 둘지 사용성 테스트로 정한다.
- Windows와 Linux의 `Mod`(`Ctrl+Alt`) 기본 조합은 OS별 충돌 검토를 거치지 않았다. Windows의 일부 자판에서 `Ctrl+Alt`는 AltGr과 같게 취급되고, Linux 데스크톱 환경은 `Ctrl+Alt` 조합 일부를 기본 단축키로 쓴다. M0의 키맵 고정 전에 OS별 기본 배정표를 검토해 확정한다([../17-risks-open-issues.md](../17-risks-open-issues.md) O-16). Wayland에서는 X가 기본 조합을 직접 등록할 수 없다는 점(FR-CMD-010)도 함께 다룬다.
