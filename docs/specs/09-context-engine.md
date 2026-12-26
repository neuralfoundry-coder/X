# 09. 컨텍스트 엔진 명세

| 항목 | 값 |
|---|---|
| 모듈 ID | `context` |
| 요구사항 접두어 | `CTX` |
| 흡수 대상 | Amphetamine의 트리거, Bartender의 조건부 표시와 프로필, AlDente의 일정, Alfred 워크플로의 조건 실행 |
| 로드 방식 | 시작 시 즉시 (시스템 모듈, 끌 수 없음). 켜진 규칙과 프로필이 없으면 아무 신호도 관찰하지 않는다. |
| 필요 권한 | 기본 없음. `env.wifi.ssid`: 위치 권한(macOS, Windows). `env.app.frontmost`·`env.window.fullscreen`: Wayland에서는 컴포지터 백엔드 또는 동반 구성 요소 |

## 1. 목적

컨텍스트 엔진은 컴퓨터의 상황(전원, 디스플레이, 활성 앱, 네트워크, 시간)을 **신호**로 관찰하고, 사용자가 정한 **규칙**에 따라 커맨드를 실행하거나 **프로필**을 켠다. 앱마다 따로 있던 트리거·조건부 표시·일정 기능을 하나로 합쳐, 한 조건으로 여러 모듈을 함께 움직인다. X의 주된 차별점이다([../01-product-vision.md](../01-product-vision.md) §6.1).

## 2. 흡수하는 장점과 고치는 약점

| 출처 앱 | 가져오는 것 | 고치는 것 |
|---|---|---|
| Amphetamine | Wi-Fi, 앱, 배터리, 일정, 디스플레이 트리거 | 트리거가 잠자기 방지에만 쓰인다. 같은 조건으로 모든 모듈의 커맨드를 실행한다. |
| Bartender | 조건부 표시, 프로필 | 메뉴바 전용이다. 프로필은 모든 모듈의 설정을 덮어쓴다. |
| AlDente | 일정에 따른 정책 변경 | 시간 조건만 있다. 시간은 여러 신호 중 하나가 된다. |
| Alfred | 조건에 따라 동작을 잇는 워크플로 | 직접 만들기 전에는 아무것도 없다. 추천 규칙 갤러리를 함께 제공한다. |
| 전부 | — | 자동화가 왜 실행됐는지 알기 어렵다. 활동 기록, 시뮬레이터, 드라이런을 기본 제공한다. |

## 3. 사용자 시나리오

1. **책상에 앉기**: 노트북을 독에 꽂는다. 5초 뒤 창 레이아웃 "데스크"가 적용되고, 잠자기 방지가 켜지고, 충전 상한이 80%가 된다. 독에서 뽑으면 잠자기 방지와 충전 상한은 원래대로 돌아가고 창은 그대로 둔다.
2. **배터리 부족**: 배터리가 20% 이하로 내려가면 프로필 "저전력"이 켜져 모니터 갱신 주기가 길어지고 부드러운 스크롤이 꺼진다. 어댑터를 꽂으면 프로필이 꺼진다. 잔량이 20%와 21%를 오가도 프로필이 깜박이지 않는다.
3. **발표**: 사용자가 팔레트에서 "프로필 발표 2h"를 실행한다. 2시간 동안 수동 프로필이 규칙이 켠 프로필보다 우선한다.
4. **수동 변경 존중**: 규칙이 잠자기 방지를 켜 둔 상태에서 사용자가 `Mod+A`로 끈다. 조건이 여전히 참이어도 다시 켜지지 않는다. 독을 뽑았다 다시 꽂으면 그때 다시 적용된다.
5. **왜 실행됐지**: 한밤에 충전 상한이 100%가 됐다. 활동 기록에 "규칙 '이동 중에는 완충' 진입 — `env.wifi.ssid` = 'cafe-guest'"와 실행한 커맨드가 적혀 있다.
6. **다른 OS로 옮기기**: macOS에서 쓰던 `rules.toml`을 Linux로 복사한다. 집중 모드를 쓰는 규칙 하나만 "이 OS에서 지원하지 않는 신호"로 비활성 표시되고 나머지는 동작한다.

## 4. 기능 요구사항

### 4.1 신호

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CTX-001 | 신호 저장소는 신호마다 타입 있는 현재 값, 마지막 변경 시각, 사용 가능 상태(PAL의 `Capability`)를 가진다. | P0 | Free | A | A | A |
| FR-CTX-002 | 엔진은 §4.2의 환경 신호를 직접 관찰한다. 기능 모듈이 모두 꺼져 있어도 존재한다. | P0 | Free | 신호별 | 신호별 | 신호별 |
| FR-CTX-003 | 모듈은 매니페스트에 모듈 신호(ID, 타입, 단위, 기본 안정화 값)를 선언한다. 모듈이 꺼져 있으면 값이 없다. | P0 | Free | A | A | A |
| FR-CTX-004 | 지연 관찰: 켜진 규칙, 모듈, 시뮬레이터 중 어느 것도 참조하지 않는 신호는 OS에 구독을 걸지 않는다. 권한이 필요한 신호는 처음 참조될 때 이유와 함께 권한을 요청한다. | P0 | Free | A | A | A |
| FR-CTX-005 | 경계 통지: 수치·기간·시각 신호는 규칙이 참조하는 경계값을 넘을 때만 엔진에 통지된다. 엔진은 값을 주기적으로 읽지 않는다. | P0 | Free | A | A | A |
| FR-CTX-006 | 신호마다 기본 안정화 시간이 있고(§4.2), 값이 그 시간 동안 유지돼야 변화로 인정한다. | P0 | Free | A | A | A |
| FR-CTX-007 | `env.display.layout`은 현재 디스플레이 구성의 지문이다. 같은 물리 구성이면 재부팅과 포트 변경 뒤에도 같은 값이다(§8.6). | P0 | Free | A | A | A |
| FR-CTX-008 | 별칭: 지문, 앱 식별자, 장치 ID 같은 값에 이름을 붙여 조건에서 `@이름`으로 쓴다. 별칭 값은 OS별로 다르게 줄 수 있다. | P1 | Free | A | A | A |
| FR-CTX-009 | 제어 API와 `xctl`로 신호의 현재 값을 조회하고 변화를 구독한다([../07-architecture.md](../07-architecture.md) §9.2). | P0 | Free | A | A | A |

### 4.2 환경 신호 목록

등급은 [../08-platform-abstraction.md](../08-platform-abstraction.md) §3.9를 따른다. Linux 열의 `/`는 `X11 / Wayland`다.

| 신호 ID | 타입 | 값 | macOS | Windows | Linux | 기본 안정화 |
|---|---|---|---|---|---|---|
| `env.power.source` | 열거 | `ac`, `battery` | A | A | A | 2 s |
| `env.battery.present` | 불리언 | 배터리가 있는 기기인지 | A | A | A | — |
| `env.battery.percent` | 정수 | 0–100 | A | A | A | 히스테리시스 3 |
| `env.battery.charging` | 불리언 | 충전 전류가 흐르는 중 | A | A | A | 5 s |
| `env.display.count` | 정수 | 켜진 디스플레이 수 | A | A | A | 3 s |
| `env.display.external` | 정수 | 외장 디스플레이 수 | A | A | A | 3 s |
| `env.display.layout` | 문자열 | 구성 지문 (`d:` + 16진수 12자) | A | A | A | 3 s |
| `env.display.mirrored` | 불리언 | 미러링 중 (확인 필요) | A | A | A | 3 s |
| `env.lid.closed` | 불리언 | 덮개가 닫힘. 덮개 없는 기기는 사용 불가 | A | A | A | 1 s |
| `env.app.frontmost` | 문자열 | 활성 앱 식별자 | A | A | A / C | 300 ms |
| `env.app.running` | 문자열 집합 | 실행 중인 앱 식별자 | A | A | A | 1 s |
| `env.window.fullscreen` | 불리언 | 활성 창이 전체 화면 | A | A | A / C | 500 ms |
| `env.idle.duration` | 기간 | 마지막 입력 이후 경과 | A | A | A / B | 경계 통지 |
| `env.session.locked` | 불리언 | 화면 잠금 | A | A | A | — |
| `env.wifi.ssid` | 문자열 | 연결된 Wi-Fi 이름. 없으면 `''` | B | B | A | 5 s |
| `env.network.kind` | 열거 | `none`, `wifi`, `ethernet`, `other` (기본 경로 기준) | A | A | A | 5 s |
| `env.usb.devices` | 문자열 집합 | 연결된 USB 장치 (`제조사ID:제품ID`) | A | A | A | 2 s |
| `env.bluetooth.devices` | 문자열 집합 | 연결된 블루투스 장치 이름 | A | A | A | 2 s |
| `env.audio.output` | 문자열 | 기본 출력 장치 이름 | A | A | A | 1 s |
| `env.time.clock` | 시각 | 로컬 `HH:MM` | A | A | A | 경계 통지 |
| `env.time.weekday` | 열거 | `mon` … `sun` | A | A | A | 경계 통지 |
| `env.focus.active` | 불리언 | OS 집중 모드가 켜짐 | B | B | X | 1 s |

- 앱 식별자는 OS마다 다르다: macOS 번들 ID, Windows 실행 파일 이름 또는 앱 사용자 모델 ID (확인 필요), Linux 데스크톱 파일 ID. OS 간 이식에는 별칭(FR-CTX-008)을 쓴다.
- `env.wifi.ssid`의 `B`: 위치 권한이 있어야 한다. 없으면 `Blocked { GrantPermission(위치) }`다.
- `env.focus.active`의 `B`: 켜짐 여부만 안다. 어떤 모드인지는 알 수 없다. macOS의 `INFocusStatusCenter`는 사용자 승인이 필요하고, 통신 알림 자격이 없으면 늘 꺼짐으로 답한다는 개발자 포럼 보고가 있다(Apple의 답은 없음, 확인 필요). Linux에는 대응 개념이 없다.
- `env.app.frontmost`·`env.window.fullscreen`의 `C`: 활성 창을 알려주는 컴포지터 백엔드가 있어야 한다(08 §5.3).
- `env.idle.duration`의 `B`: Wayland에서는 컴포지터의 유휴 알림 지원에 따른다 (확인 필요).

### 4.3 규칙

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CTX-020 | 이벤트 규칙("X가 일어나면 Y"): 트리거 식이 거짓에서 참이 되는 순간(`on`) 또는 지정 신호의 값이 바뀌는 순간(`on_change`)에 액션을 한 번 실행한다. `if` 조건은 그 순간에만 검사한다. | P0 | Free | A | A | A |
| FR-CTX-021 | 상태 규칙("X인 동안 Y 유지"): `while` 조건이 참이 되면 진입 액션을 실행하고, 거짓이 되면 자동으로 되돌린다. | P0 | Free | A | A | A |
| FR-CTX-022 | 조건은 §6.3의 표현식 언어로 쓴다. 저장할 때 구문과 타입을 검사한다. | P0 | Free | A | A | A |
| FR-CTX-023 | 액션은 커맨드 호출뿐이다. 디스패처를 `origin = Rule(id)`로 거치며 적힌 순서대로 실행한다. 중간 실패 시 중단(기본)·계속을 규칙이 정한다. | P0 | Free | A | A | A |
| FR-CTX-024 | 위험도가 `confirm`·`privileged`인 커맨드를 쓰는 규칙은 사용자가 그 규칙의 그 액션을 미리 승인해야 실행된다. 승인은 (규칙 ID, 커맨드, 인자)에 묶이며 어느 하나가 바뀌면 다시 받는다. 승인 전에는 "승인 대기"다. | P0 | Free | A | A | A |
| FR-CTX-025 | 상태 규칙의 종료 처리: 진입 액션마다 `on_exit`가 `revert`(되돌리기 정보로 취소)인지 `keep`(그대로 둠)인지 정한다. 그와 별도로 명시적 종료 액션(`[[rule.exit]]`)을 둘 수 있다. 되돌릴 수 없는 커맨드는 편집기에 "종료 시 되돌려지지 않음"으로 표시한다. | P0 | Free | A | A | A |
| FR-CTX-026 | 여러 상태 규칙이 같은 대상(`<모듈>.<기능 그룹>`)을 붙잡으면 `priority`가 높은 규칙, 같으면 나중에 진입한 규칙의 값이 유효하다. 그 규칙이 끝나면 다음 순위의 값이 다시 유효해진다. | P0 | Free | A | A | A |
| FR-CTX-027 | 규칙을 켜고 끈다. 끌 때 기간을 주면 그 뒤 자동으로 다시 켜진다. 꺼지는 상태 규칙은 종료 처리를 한다. | P0 | Free | A | A | A |
| FR-CTX-028 | 규칙별 `settle`(조건이 이 시간 동안 유지돼야 실행)과 `cooldown`(이벤트 규칙의 최소 실행 간격)을 정한다. | P0 | Free | A | A | A |
| FR-CTX-029 | 규칙마다 현재 상태를 보인다: 대기, 적용 중, 꺼짐, 승인 대기, 신호 사용 불가, 모듈 꺼짐, 티어 제한, 일시 정지(루프 보호), 오류. | P0 | Free | A | A | A |
| FR-CTX-030 | 이 OS·환경에서 쓸 수 없는 신호나 커맨드를 참조하는 규칙은 평가하지 않고 "비활성"으로 표시하며 PAL이 준 이유와 해결 방법을 함께 보인다. 말없이 무시하지 않는다. | P0 | Free | A | A | A |
| FR-CTX-031 | 이식성: 같은 `rules.toml`을 세 OS에서 쓴다. 지원하지 않는 규칙도 파일에서 지우거나 바꾸지 않으며 모르는 키는 보존한다. | P0 | Free | A | A | A |
| FR-CTX-032 | 기본값 연산자 `??`: 사용 불가이거나 값이 없는 신호 대신 쓸 값을 조건 안에 적는다. 이 연산자가 붙은 신호는 FR-CTX-030의 비활성 사유가 되지 않는다. | P1 | Free | A | A | A |
| FR-CTX-033 | `context.rule.run`으로 조건과 무관하게 규칙의 액션을 한 번 실행한다. 상태 규칙이면 진입 액션만 실행하고 자동 되돌리기는 걸지 않는다. | P0 | Free | A | A | A |
| FR-CTX-034 | 시간 조건: 시각 범위(자정을 넘는 범위 포함)와 요일. 엔진은 다음 경계 시각에 일회성 타이머 하나만 건다. | P0 | Free | A | A | A |
| FR-CTX-035 | 규칙별 `notify`를 켜면 실행할 때 HUD를 보인다. 기본은 활동 기록에만 남긴다([10-command-system.md](10-command-system.md) §7.2). | P0 | Free | A | A | A |
| FR-CTX-036 | Free는 켜진 규칙 5개까지, Pro는 무제한이다. 한도를 넘는 규칙은 파일 순서로 뒤의 것부터 "티어 제한"으로 비활성 표시하고 지우지 않는다. | P0 | Free / Pro | A | A | A |
| FR-CTX-037 | 규칙의 액션으로 매크로(`command.macro.run`, [10-command-system.md](10-command-system.md) FR-CMD-007)를 실행한다. | P0 | Pro | A | A | A |
| FR-CTX-038 | 추천 규칙 갤러리를 앱과 함께 제공한다. 템플릿을 고르면 별칭과 인자만 채워 규칙으로 추가된다. 이 OS에서 쓸 수 없는 템플릿은 이유와 함께 흐리게 보인다. | P1 | Free | A | A | A |

### 4.4 프로필

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CTX-040 | 프로필은 이름이 붙은 설정 덮어쓰기 묶음이다. 설정 파일과 같은 키 구조로 `profiles.toml`에 적는다. | P0 | Free | A | A | A |
| FR-CTX-041 | 사용자가 프로필을 직접 켜고 끈다. 기간을 주면 그 뒤 자동으로 꺼진다. 수동으로 켠 프로필은 재시작 뒤에도 유지된다. | P0 | Free | A | A | A |
| FR-CTX-042 | 규칙이 `context.profile.activate`로 프로필을 켠다. 상태 규칙이 켠 프로필은 규칙이 끝나면 꺼진다. | P0 | Free | A | A | A |
| FR-CTX-043 | 여러 프로필이 동시에 켜질 수 있다. 키별 유효 값은 §8.5의 순서로 정한다. 프로필이 꺼지면 그 프로필이 정하던 키만 다음 순위 값으로 돌아간다. | P0 | Free | A | A | A |
| FR-CTX-044 | 배타 그룹: 같은 `group`의 프로필은 한 번에 하나만 적용한다. 여럿이 켜져 있으면 §8.5의 순서로 가장 앞선 하나만 적용하고 나머지는 "가려짐"으로 표시한다. | P1 | Free | A | A | A |
| FR-CTX-045 | 설정 화면은 모든 항목에 유효 값을 보이고, 프로필이 정한 값이면 어느 프로필인지와 기본 설정 값을 함께 보인다. `xctl`의 설정 조회도 같은 정보를 준다. | P0 | Free | A | A | A |
| FR-CTX-046 | 덮어쓸 수 없는 키: 설정 스키마에 그렇게 표시된 키(동의·보안·라이선스·헬퍼 관련, 규칙 승인)는 프로필에 적어도 무시하고 경고한다. | P0 | Free | A | A | A |
| FR-CTX-047 | 프로필이 정한 값을 사용자가 설정 화면에서 바꾸려 하면 선택지를 준다: 프로필의 값 바꾸기, 지금만 바꾸기, 기본 설정 바꾸기. | P0 | Free | A | A | A |
| FR-CTX-048 | 프로필의 `menubar.*` 덮어쓰기와, 규칙으로 메뉴바 표시를 바꾸는 것은 Pro다. | P0 | Pro | A | A | A |
| FR-CTX-049 | 켜진 프로필을 X 패널에 보이고 거기서 끌 수 있다. | P0 | Free | A | A | A |
| FR-CTX-050 | 프로필은 단축키 세트를 덮어쓸 수 있다([10-command-system.md](10-command-system.md) FR-CMD-025). | P1 | Free | A | A | A |

FR-CTX-048의 등급은 엔진 쪽 기준이다. 메뉴바 기능 자체의 OS별 등급은 [03-menubar.md](03-menubar.md)를 따른다.

### 4.5 편집과 저장

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CTX-055 | 규칙은 `rules.toml`에 저장한다. 파일과 GUI 편집기는 같은 데이터의 두 편집기다. 어느 쪽에서 바꿔도 재시작 없이 반영되고, GUI가 저장할 때 주석과 순서를 보존한다. | P0 | Free | A | A | A |
| FR-CTX-056 | 규칙 하나의 오류(구문, 타입, 없는 신호·커맨드)는 그 규칙만 "오류" 상태로 만들고 나머지는 계속 동작한다. 오류 위치와 이유를 보인다. | P0 | Free | A | A | A |
| FR-CTX-057 | GUI 편집기는 규칙을 "조건 / 실행" 카드로 보인다. 카드로 표현하기 어려운 식은 텍스트 입력으로 전환해 편집한다. 어느 쪽으로 편집해도 저장 결과가 같다. | P0 | Free | A | A | A |
| FR-CTX-058 | 편집기는 신호 선택 목록에 현재 값을 함께 보이고, 액션의 인자 입력란을 커맨드의 인자 스키마에서 만든다. 사용 불가 신호와 커맨드는 이유와 함께 표시한다. | P0 | Free | A | A | A |
| FR-CTX-059 | 규칙과 프로필을 TOML 조각으로 복사·붙여넣기·파일로 내보내고 가져온다. 가져온 규칙은 꺼진 채로 추가된다. | P1 | Free | A | A | A |

### 4.6 견고성

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CTX-060 | 디바운스: 신호의 안정화 시간과 규칙의 `settle`이 지나기 전에 값이 되돌아가면 아무 일도 일어나지 않는다. 같은 순간에 들어온 여러 신호 변화는 한 번에 묶어 평가한다. | P0 | Free | A | A | A |
| FR-CTX-061 | 히스테리시스: 수치 비교는 참이 된 뒤 값이 경계에서 여유 폭만큼 더 벗어나야 거짓이 된다. 여유 폭은 신호별 기본값이 있고 규칙에서 바꿀 수 있다. | P0 | Free | A | A | A |
| FR-CTX-062 | 루프 보호(깊이): 규칙의 액션이 바꾼 신호로 다른 규칙이 실행되는 사슬의 깊이를 센다. 한도(기본 4)를 넘으면 그 실행을 취소하고 사슬에 든 규칙을 일시 정지한다. | P0 | Free | A | A | A |
| FR-CTX-063 | 루프 보호(빈도): 한 규칙이 60초 안에 5회 넘게 실행(상태 규칙은 진입)되면 일시 정지한다. 일시 정지한 규칙은 알림과 활동 기록으로 보고하고, 사용자가 다시 켤 때까지 실행하지 않는다. | P0 | Free | A | A | A |
| FR-CTX-064 | 저장할 때 규칙 사이의 순환 가능성(규칙 A의 커맨드가 바꾸는 신호를 규칙 B가 읽고, 그 반대도 성립)을 검사해 편집기에 경고한다. 저장을 막지는 않는다. | P1 | Free | A | A | A |
| FR-CTX-065 | 시작 시 평가: 참조 신호의 첫 값을 모은 뒤 상태 규칙은 조건이 참이면 진입한다. 이벤트 규칙은 `at_startup`을 켠 것만 실행한다. | P0 | Free | A | A | A |
| FR-CTX-066 | 깨어난 뒤 평가: 안정화 시간(기본 3초)을 기다린 뒤 모든 참조 신호를 다시 읽고, 잠들기 전 값과 달라진 것을 보통의 변화로 처리한다. 그 사이에는 상태 규칙을 종료하지 않는다. | P0 | Free | A | A | A |
| FR-CTX-067 | 수동 변경 우선: 규칙이 붙잡고 있는 대상을 사용자가 직접 바꾸면 규칙은 그 대상을 양보한다. 조건이 계속 참이어도 다시 적용하지 않으며, 조건이 거짓이 됐다가 다시 참이 되는 다음 진입에서 적용한다. | P0 | Free | A | A | A |
| FR-CTX-068 | `context.engine.pause`로 모든 규칙의 실행을 멈춘다(기간 지정 가능). 안전 모드에서는 규칙을 실행하지 않는다. | P0 | Free | A | A | A |
| FR-CTX-069 | 액션 실행은 평가를 막지 않는다. 액션마다 시한(기본 10초)이 있고, 넘으면 실패로 처리한다. 한 규칙의 액션은 순서를 지키고 서로 다른 규칙은 독립적으로 실행한다. | P0 | Free | A | A | A |

### 4.7 설명 가능성

| ID | 요구사항 | 우선순위 | 티어 | macOS | Windows | Linux |
|---|---|---|---|---|---|---|
| FR-CTX-070 | 활동 기록: 규칙이 실행(진입·종료 포함)될 때마다 시각, 규칙, 원인이 된 신호 변화, 조건에 쓰인 신호들의 그때 값, 실행한 커맨드와 결과를 남긴다. | P0 | Free | A | A | A |
| FR-CTX-071 | 실행하지 않은 이유도 남긴다: 수동 변경으로 양보, 쿨다운, 승인 대기, 티어 제한, 루프 보호, 엔진 일시 정지. | P0 | Free | A | A | A |
| FR-CTX-072 | 시뮬레이터: 현재 신호 값과 함께 규칙별 조건의 참·거짓을, 식의 어느 부분이 참이고 거짓인지까지 보인다. | P0 | Free | A | A | A |
| FR-CTX-073 | 시뮬레이터에서 신호에 가상 값을 넣어 "이 상황이면 어떤 규칙이 실행되는가"를 본다. 액션은 실행하지 않는다. | P1 | Free | A | A | A |
| FR-CTX-074 | 드라이런: 규칙별(`dry_run`) 또는 엔진 전체로 켠다. 평가와 기록은 그대로 하되 커맨드를 실행하지 않고 "실행했을 것"으로 기록한다. | P0 | Free | A | A | A |
| FR-CTX-075 | 액션이 실패하면 활동 기록과 알림 센터로 알린다. 같은 규칙의 반복 실패는 하나로 묶는다. | P0 | Free | A | A | A |
| FR-CTX-076 | `xctl`과 제어 API로 규칙 목록·상태와 활동 기록을 조회한다. | P1 | Free | A | A | A |

## 5. 커맨드

| 커맨드 ID | 이름 | 인자 | 기본 단축키 | 되돌리기 |
|---|---|---|---|---|
| `context.profile.activate` | 프로필 켜기 | `name`, `duration?` | — | 지원 (이 호출이 켠 것만 끔) |
| `context.profile.deactivate` | 프로필 끄기 | `name?` (생략하면 수동으로 켠 것 전부) | — | 지원 |
| `context.profile.toggle` | 프로필 켜기 / 끄기 | `name` | — | — |
| `context.rule.enable` | 규칙 켜기 (일시 정지 해제 포함) | `id` | — | 지원 |
| `context.rule.disable` | 규칙 끄기 | `id`, `duration?` | — | 지원 |
| `context.rule.run` | 규칙의 액션 지금 실행 | `id` | — | 구성 커맨드에 따름 |
| `context.rule.edit` | 규칙 편집기 열기 | `id?` | — | — |
| `context.engine.pause` | 모든 규칙 일시 정지 / 재개 | `duration?` | — | — |
| `context.log.show` | 규칙 활동 기록 보기 | `rule?` | — | — |
| `context.simulator.show` | 시뮬레이터 열기 | — | — | — |
| `context.gallery.show` | 추천 규칙 갤러리 열기 | — | — | — |

모두 위험도 `safe`다. `name`은 프로필 ID 또는 이름이다. `context.rule.run`이 실행하는 액션에는 그 규칙에 준 승인이 그대로 적용된다.

## 6. 설정

### 6.1 엔진 설정 (`config.toml`)

```toml
[context]
dry_run = false               # 엔진 전체 드라이런
startup_settle = "5s"         # 시작 시 첫 값을 기다리는 최대 시간
wake_settle = "3s"            # 깨어난 뒤 평가를 미루는 시간. 0s–30s
action_timeout = "10s"
log_retention_days = 30       # 1–365

[context.limits]
chain_depth = 4               # 2–8
rate_count = 5                # 규칙당 rate_window 안의 최대 실행 횟수
rate_window = "60s"
causal_window = "2s"          # 액션 뒤 이 시간 안의 신호 변화를 그 규칙이 원인인 것으로 본다

[context.settle]              # 신호별 안정화 시간 덮어쓰기
"env.display.layout" = "5s"
```

### 6.2 `rules.toml`의 키

| 키 | 타입 | 기본값 | 설명 |
|---|---|---|---|
| `id` | 문자열 | 필수 | 소문자·숫자·하이픈. 파일 안에서 유일하다. |
| `name` | 문자열 | `id` | 화면에 보이는 이름 |
| `kind` | `"event"` \| `"state"` | 필수 | |
| `enabled` | 불리언 | `true` | |
| `on` / `on_change` | 표현식 / 신호 ID | 이벤트 규칙에 둘 중 하나 필수 | `on`: 거짓 → 참 순간. `on_change`: 값이 바뀔 때마다 |
| `if` | 표현식 | 참 | 이벤트 규칙. 실행 순간에 검사하는 추가 조건 |
| `while` | 표현식 | 상태 규칙에 필수 | |
| `settle` | 기간 | `0s` | 신호의 안정화 시간에 더해 조건이 유지돼야 하는 시간 |
| `cooldown` | 기간 | `0s` | 이벤트 규칙의 최소 실행 간격 |
| `priority` | 정수 | `0` | 겹침 해소와 평가 순서. 클수록 우선 |
| `at_startup` | 불리언 | `false` | 이벤트 규칙. 시작 시 트리거가 이미 참이면 실행 |
| `notify`, `dry_run` | 불리언 | `false` | |
| `on_error` | `"stop"` \| `"continue"` | `"stop"` | 액션 실패 시 |
| `[rule.hysteresis]` | 신호 ID → 수 | 신호 기본값 | 이 규칙에서 쓸 여유 폭 |
| `[[rule.do]]` | `run`, `args`, `on_exit` | — | 액션. `on_exit`는 상태 규칙 전용: `"revert"`(되돌릴 수 있으면 기본) \| `"keep"` |
| `[[rule.exit]]` | `run`, `args` | — | 상태 규칙. 되돌리기 뒤에 실행할 종료 액션 |
| `[alias]` (파일 최상위) | 이름 → 값 또는 `{ macos, windows, linux }` | — | 조건에서 `@이름`으로 참조 |

한 규칙의 액션은 16개까지다.

### 6.3 조건 표현식

```ebnf
expr     = and_expr { "or" and_expr } ;
and_expr = unary { "and" unary } ;
unary    = [ "not" ] atom ;
atom     = "(" expr ")" | test ;
test     = value [ cmp_op value
                 | [ "not" ] "in" ( list | range )
                 | "contains" value
                 | "matches" string ] ;
value    = signal [ "??" literal ] | alias | literal ;
signal   = ident "." ident "." ident ;        (* env.power.source, power.awake.active *)
ident    = letter { letter | digit | "-" } ;     (* 소문자, 숫자, 하이픈. command.secure-input.active, @office-dock *)
alias    = "@" ident ;
list     = "[" value { "," value } "]" ;
range    = literal ".." literal ;
cmp_op   = "==" | "!=" | "<" | "<=" | ">" | ">=" ;
literal  = "true" | "false" | 정수 | 실수 | 비율 (80%) | 기간 (90s, 10m, 2h)
         | 시각 (HH:MM) | 문자열 ('…' 또는 "…") ;
```

- 타입: 불리언, 정수, 실수, 문자열, 열거(문자열로 적음), 기간, 시각, 문자열 집합. 비교하는 양쪽의 타입이 다르면 저장할 때 오류다.
- `<` 계열은 수·기간·시각에만 쓴다. 비교 없이 값만 쓴 `test`는 불리언이어야 한다.
- `in a..b`: 수는 양 끝 포함. 시각은 시작 포함·끝 제외이며 시작이 끝보다 늦으면 자정을 넘는 범위다.
- `contains`: 왼쪽은 문자열 집합. `matches`: `*`와 `?`만 쓰는 글롭. 정규식은 없다.
- `??`는 어떤 비교보다 먼저 묶인다. 괄호는 불리언 식을 묶는 데만 쓴다.
- 산술, 함수, 변수, 반복, 스크립트는 없다. 식의 값은 신호 스냅숏만으로 정해지며 같은 스냅숏이면 항상 같은 결과다.
- 한 식은 노드 64개, 깊이 8까지다.

```
env.display.external >= 1 and env.power.source == 'ac'
env.time.weekday in ['mon','tue','wed','thu','fri'] and env.time.clock in 09:00..18:00
env.time.clock in 22:00..07:00
env.app.running contains @zoom or (env.app.frontmost == @keynote and env.window.fullscreen)
env.wifi.ssid ?? '' not in ['', 'home-5g', 'office']
env.idle.duration >= 10m and not power.awake.active
monitor.cpu.percent > 80 and env.power.source == 'battery'
env.audio.output matches '*AirPods*'
```

### 6.4 규칙 예시

비전 문서의 대표 예([../01-product-vision.md](../01-product-vision.md) §6.1):

```toml
[[rule]]
id = "desk"
name = "데스크 환경"
kind = "state"
while = "env.display.external >= 1 and env.power.source == 'ac'"
settle = "5s"

  [[rule.do]]
  run = "window.layout.apply"
  args = { name = "데스크" }
  on_exit = "keep"                    # 창 배치는 되돌리지 않는다

  [[rule.do]]
  run = "power.awake.start"           # 종료 시 이 규칙이 만든 요청만 끝난다

  [[rule.do]]
  run = "power.charge.set-limit"      # privileged: 저장할 때 한 번 승인
  args = { limit = "80%" }

  [[rule.do]]
  run = "context.profile.activate"    # menubar 덮어쓰기를 담은 프로필 (Pro)
  args = { name = "넓은 화면" }
```

배터리 부족(같은 절의 두 번째 예). 설정 변경은 프로필에 담는다:

```toml
[[rule]]
id = "low-battery"
name = "배터리 부족"
kind = "state"
while = "env.power.source == 'battery' and env.battery.percent <= 20"

  [rule.hysteresis]
  "env.battery.percent" = 5           # 25%를 넘어야 끝난다

  [[rule.do]]
  run = "power.awake.stop"
  on_exit = "keep"

  [[rule.do]]
  run = "context.profile.activate"
  args = { name = "저전력" }
```

이벤트 규칙. 특정 독이 연결되는 순간 한 번 실행한다:

```toml
[alias]
office-dock = "17ef:30b4"
zoom = { macos = "us.zoom.xos", windows = "Zoom.exe", linux = "us.zoom.Zoom" }

[[rule]]
id = "dock-connected"
name = "사무실 독 연결"
kind = "event"
on = "env.usb.devices contains @office-dock"
if = "not env.session.locked"
cooldown = "1m"
notify = true

  [[rule.do]]
  run = "window.layout.apply"
  args = { name = "사무실" }
```

우선순위와 기본값 연산자. 아는 Wi-Fi 밖에서 충전하면 100%까지 채운다. `desk`와 겹치면 이 규칙이 이긴다. Wi-Fi가 없거나 신호를 쓸 수 없으면(위치 권한 없음) 조건은 거짓이다:

```toml
[[rule]]
id = "travel-full-charge"
name = "이동 중에는 완충"
kind = "state"
while = "env.power.source == 'ac' and env.wifi.ssid ?? '' not in ['', 'home-5g', 'office']"
settle = "2m"
priority = 20

  [[rule.do]]
  run = "power.charge.set-limit"
  args = { limit = "100%" }
```

### 6.5 `profiles.toml`

```toml
[[profile]]
id = "low-power"
name = "저전력"
priority = 50

  [profile.set.monitor]
  interval = "10s"

  [profile.set.input.scroll]          # 키 이름은 입력 모듈 명세가 정한다 (예시)
  smooth = false

[[profile]]
id = "wide"
name = "넓은 화면"
group = "menubar-layout"              # 같은 그룹은 하나만 적용된다

  [profile.set.menubar]               # Pro
  mode = "sections"
```

`set` 아래는 `config.toml`과 같은 스키마다. 스키마 검증과 FR-CTX-046의 제한을 똑같이 받는다.

## 7. 화면과 상호작용

와이어프레임: [../06-wireframes.md](../06-wireframes.md).

### 7.1 규칙 목록과 편집기

```
┌ 데스크 환경 ─────────────────────── 상태 규칙 · 적용 중 · [켜짐] ┐
│ 동안  [외장 디스플레이 ≥ 1]  그리고  [전원 = 어댑터]   5초 유지 │
│ 실행  1 창 레이아웃 적용 "데스크"           종료 시: 그대로 둠  │
│       2 잠자기 방지 시작                    종료 시: 되돌림     │
│       3 충전 상한 80%   [승인됨]            종료 시: 되돌림     │
│ 마지막 진입 오늘 09:12 · 기록 보기 · 지금 실행 · 텍스트로 편집  │
└─────────────────────────────────────────────────────────────────┘
```

- 목록은 규칙마다 이름, 종류, 상태(FR-CTX-029), 마지막 실행 시각을 보인다. 비활성 규칙은 이유를 한 줄로 적고, 해결 방법이 있으면 버튼을 둔다(권한 허용, 모듈 켜기, 승인).
- 조건 칩에는 현재 값을 함께 보인다("전원 = 어댑터 · 지금: 배터리").
- Free 사용자가 6번째 규칙을 켜려 하면 한도와 Pro 안내를 보이고 켜지 않는다.

### 7.2 활동 기록과 시뮬레이터

- 활동 기록(`context.log.show`)은 시간순 목록이다. 항목을 펼치면 원인 신호("`env.display.external` 0 → 1"), 조건에 쓰인 신호의 그때 값, 액션별 결과가 나온다. 규칙·결과로 거른다.
- 시뮬레이터(`context.simulator.show`)는 왼쪽에 신호 목록과 현재 값, 오른쪽에 규칙별 참·거짓을 보인다. 신호 값을 눌러 가상 값으로 바꾸면 오른쪽이 즉시 다시 계산된다. 가상 값을 쓰는 동안 창 위쪽에 "가상 값 — 실제로 실행되지 않습니다"를 고정한다.

### 7.3 설정 화면의 유효 값 표시

프로필이 정한 항목 옆에 "프로필 '데스크' · 기본 설정 값: 8"을 보인다. 값을 바꾸려 하면 FR-CTX-047의 세 선택지를 묻는다.

## 8. 설계

### 8.1 구성 요소

```mermaid
flowchart LR
    SRC["신호 원천<br/>PAL · 샘플러 · 창 서비스 · 모듈"] --> ST["신호 저장소<br/>(안정화 · 경계 통지)"]
    ST --> IDX["의존 색인<br/>신호 → 규칙"]
    IDX --> EV["평가기<br/>(컴파일된 식)"]
    EV --> SM["규칙 상태 기계"]
    SM --> GD["가드<br/>승인 · 티어 · 루프 보호 · 양보"]
    GD --> DSP["디스패처<br/>origin = Rule(id)"]
    DSP --> HT["보유 표<br/>(되돌리기 토큰)"]
    SM --> PR["프로필 결정기"] --> CFG["유효 설정 → on_config_changed"]
    SM --> LOG["활동 기록"]
    GD --> LOG
    FILES["rules.toml · profiles.toml"] --> CMP["파서 · 타입 검사 · 컴파일"] --> IDX
    SCH["스케줄러 (일회성 타이머)"] --> SM
```

엔진은 커맨드 디스패처의 한 표면이다([10-command-system.md](10-command-system.md) §9). 모듈을 직접 부르지 않는다.

### 8.2 사용하는 PAL 서비스와 공유 서비스

| 신호 | 원천 |
|---|---|
| `env.power.*`, `env.lid.*`, `env.session.*`, `env.idle.*`, `env.focus.*` | PAL `SystemState` |
| `env.battery.*` | PAL `Battery` (샘플러 경유) |
| `env.display.*` | PAL `Displays` |
| `env.app.frontmost`, `env.window.fullscreen` | 창 서비스(PAL `Windows`) |
| `env.app.running` | PAL `Processes` |
| `env.wifi.*`, `env.network.*` | PAL `Network` |
| `env.usb.*`, `env.bluetooth.*`, `env.audio.*` | `Peripherals` ([../08-platform-abstraction.md](../08-platform-abstraction.md) §2.3) |
| `env.time.*` | 스케줄러의 일회성 타이머 |

### 8.3 평가 과정

1. 신호 원천이 변화를 알린다. 저장소는 안정화 시간이 지난 뒤 값을 확정한다.
2. 같은 순간에 확정된 변화를 묶어 한 스냅숏으로 만든다(독 연결 시 디스플레이와 전원이 따로 바뀌어도 한 번만 평가).
3. 의존 색인으로 영향받는 규칙만 고른다. `priority` 내림차순, 같으면 파일 순서로 평가한다.
4. 규칙 상태 기계를 진행시킨다. 같은 묶음 안에서는 종료를 진입보다 먼저 처리한다.
5. 가드를 통과한 액션을 디스패처에 넘기고 결과를 기록한다.

```mermaid
stateDiagram-v2
    state "대기" as Idle
    state "진입 안정화" as Entering
    state "적용 중" as Applied
    state "종료 안정화" as Leaving
    state "일시 정지" as Paused
    [*] --> Idle
    Idle --> Entering: while 참
    Entering --> Idle: settle 전에 거짓
    Entering --> Applied: settle 경과 → 진입 액션
    Applied --> Leaving: while 거짓 (히스테리시스 밖)
    Leaving --> Applied: settle 전에 다시 참
    Leaving --> Idle: settle 경과 → 되돌리기 · 종료 액션
    Applied --> Paused: 루프 보호
    Paused --> Idle: 사용자가 다시 켬
```

이벤트 규칙은 트리거가 거짓 → 참으로 확정되는 순간 `if`와 `cooldown`을 검사하고 실행한다. 시간·유휴·수치 조건은 식에서 뽑은 경계값을 원천에 등록해 두고 그 경계를 넘을 때만 깨어난다. 주기적으로 도는 작업은 없다.

### 8.4 보유, 겹침, 양보

- **보유**: 상태 규칙의 진입 액션이 성공하면 (규칙, 액션, 되돌리기 토큰)을 보유 표에 넣는다. 종료할 때 `on_exit = "revert"`인 보유를 역순으로 되돌리고, 그 뒤 `[[rule.exit]]`를 실행한다.
- **소유자 단위 되돌리기**: `power.awake.start`, `power.charge.set-limit`, `context.profile.activate`처럼 "이 규칙의 요청"을 만드는 커맨드는 되돌리기가 그 요청만 없앤다. 유효 값은 모듈이 남은 요청에서 다시 계산하므로 여러 규칙이 겹쳐도 순서 문제가 없다(FR-CTX-026). 엔진은 호출 문맥에 규칙의 `priority`를 실어 보낸다.
- **평범한 되돌리기만 있는 커맨드**: 진입 뒤 같은 대상 그룹에 다른 실행이 없었을 때만 되돌린다. 있었으면 되돌리지 않고 기록한다.
- **양보**: 규칙이 아닌 표면(단축키, 팔레트, 패널, `xctl`, URL, 확장)에서 같은 대상 그룹의 커맨드가 실행되거나, 프로필이 덮어쓴 설정 키를 사용자가 바꾸면, 그 대상에 대한 규칙의 보유는 양보 상태가 된다. 양보한 보유는 다시 적용하지 않고 종료할 때 되돌리지도 않는다. 규칙이 종료됐다가 다시 진입하면 양보가 풀린다(FR-CTX-067).
- 규칙이 실행한 커맨드의 되돌리기 토큰은 사용자의 되돌리기 스택에 넣지 않는다. `Mod+Z`는 사용자가 한 일만 되돌린다.
- 규칙 소유 상태는 모듈이 저장하지 않는다. 재시작하면 모듈은 규칙 소유 요청 없이 시작하고 엔진이 FR-CTX-065에 따라 다시 적용한다.

### 8.5 프로필의 유효 값 결정

키마다 위에서부터 먼저 값을 가진 층이 이긴다.

| 순위 | 층 | 같은 층 안의 순서 | 사라지는 때 |
|---|---|---|---|
| 1 | "지금만 바꾸기"로 고정한 값 | — | 그 키를 정하던 프로필이 꺼지거나 다시 켜질 때 |
| 2 | 수동으로 켠 프로필 | `priority` 큰 것, 같으면 나중에 켠 것 | 사용자가 끄거나 기간이 끝날 때 |
| 3 | 규칙이 켠 프로필 | 위와 같음 | 규칙이 끝날 때 |
| 4 | 기본 설정 (`config.toml`) | — | — |

결정기는 유효 설정의 차이만 계산해 보통의 설정 변경과 같은 경로([../07-architecture.md](../07-architecture.md) §12)로 모듈에 전달한다. 모듈은 프로필의 존재를 모른다.

### 8.6 디스플레이 구성 지문

- 입력: 켜진 디스플레이 각각의 식별 정보(제조사, 제품, 일련번호. 일련번호가 없으면 모델과 기본 해상도)와 상대 배치(주 디스플레이 기준 방향).
- 포트·커넥터 번호, 해상도 배율, 주사율은 넣지 않는다. 같은 모니터를 다른 포트에 꽂아도 같은 지문이다.
- 식별 정보를 정렬해 해시한 값의 앞 12자리를 쓴다. 원본 일련번호는 저장하지 않는다.
- 일련번호 없는 같은 모델 두 대는 배치 위치로만 구분한다. OS가 식별 정보를 어디까지 주는지는 확인하지 못했다 (확인 필요).
- 편집기의 "현재 구성에 이름 붙이기"가 지문을 별칭으로 저장한다.

### 8.7 OS별 구현 방식

엔진의 로직은 코어에 있어 OS 차이가 없다. 차이는 신호의 사용 가능 여부뿐이며 §4.2의 주석과 [../08-platform-abstraction.md](../08-platform-abstraction.md) §3.9·§5.3에 있다. 엔진은 OS를 직접 구분하지 않고 각 신호 원천의 `capabilities()`만 본다.

### 8.8 데이터

| 데이터 | 위치 | 보존 |
|---|---|---|
| 규칙, 별칭 | `rules.toml` | 영구 |
| 프로필 | `profiles.toml` | 영구 |
| 규칙 승인 | SQLite `trust` 테이블. 파일에 두지 않는다. | 영구, 철회 가능 |
| 규칙 상태(적용 여부, 일시 정지), 수동 프로필, 잠들기 전 신호 값 | SQLite `context_state` 테이블 | 갱신 시 덮어씀 |
| 활동 기록 | SQLite `activity` 테이블(커맨드 기록과 연결) | 기본 30일 |

## 9. 컨텍스트 엔진 연동

엔진 자신이 내보내는 신호: `context.profile.active`(문자열 집합, 켜진 프로필 ID), `context.engine.paused`(불리언).

모듈 신호 등록부. 이 표가 전체 목록의 원본이며 각 모듈 명세가 확정될 때 갱신한다.

| 신호 ID | 타입 | 출처 |
|---|---|---|
| `power.awake.active`, `power.awake.display`, `power.awake.closed-lid` | 불리언 | [06-power.md](06-power.md) |
| `power.charge.limit` | 정수 | 06 |
| `power.charge.status` | 열거 | 06 |
| `power.charge.top-up`, `power.charge.overshoot` | 불리언 | 06 |
| `power.battery.temperature` | 실수 | 06 |
| `command.last.id` | 문자열 | [10-command-system.md](10-command-system.md) |
| `command.secure-input.active` | 불리언 | 10 |
| `monitor.cpu.percent`, `monitor.memory.percent`, `monitor.memory.pressure`, `monitor.disk.free-percent`, `monitor.network.down-rate`, `monitor.network.up-rate`, `monitor.gpu.percent`, `monitor.temp.cpu`, `monitor.temp.gpu`, `monitor.fan.rpm`, `monitor.power.watts` | 수·열거 (Pro) | [05-monitor.md](05-monitor.md) §9 |
| `monitor.alert.active` | 문자열 집합 (Pro) | 05 |
| `window.layout.active` | 문자열 | [02-window.md](02-window.md) §9 |
| `window.drag.active` | 불리언 | 02 |
| `menubar.backend.state` | 열거 | [03-menubar.md](03-menubar.md) §9 |
| `menubar.hidden.revealed`, `menubar.items.clipped`, `menubar.own.collapsed` | 불리언 | 03 |
| `menubar.items.count`, `menubar.items.hidden-count` | 정수 | 03 |
| `input.transform.state` | 열거 | [07-input.md](07-input.md) §9 |
| `input.mouse.connected` | 불리언 | 07 |
| `archive.job.active` | 불리언 | [04-archive.md](04-archive.md) §9 |
| `archive.job.count` | 정수 | 04 |
| `capture.record.active`, `capture.selection.active` | 불리언 | [08-capture.md](08-capture.md) §9 |
| `capture.pin.count` | 정수 | 08 |
| `launcher.palette.visible`, `launcher.clipboard.paused`, `launcher.snippets.paused` | 불리언 | [01-launcher.md](01-launcher.md) §9 |
| `settings.safe-mode.active`, `settings.update.available` | 불리언 | [11-settings-onboarding.md](11-settings-onboarding.md) §9 |
| `settings.permissions.blocked` | 정수 | 11 |
| `settings.sync.state` | 열거 | 11 |

신호의 타입과 값의 정의는 각 모듈 명세의 §9가 원본이다. 이 표와 어긋나면 모듈 명세를 따르고 이 표를 고친다.

모듈이 지켜야 할 계약:

- 수치 신호는 엔진이 등록한 경계값을 넘을 때만 내보낸다(FR-CTX-005).
- 규칙에서 "유지"할 만한 커맨드는 소유자 단위 되돌리기를 구현한다(§8.4).
- 규칙이 실행한 변경을 사용자 설정 파일에 쓰지 않는다.

## 10. 성능 예산

| 항목 | 목표 | 측정 방법 |
|---|---|---|
| 신호 변화 → 규칙 평가 완료 (규칙 200개) | p95 5 ms 이하 | 엔진 계측. 안정화 대기와 액션 실행 시간 제외 |
| 주기 작업 | 없음. 신호가 바뀌지 않으면 깨어남 0회 | 리소스 회계의 깨어남 횟수 |
| 상주 메모리 (규칙 200개, 프로필 20개) | 5 MB 이하 | 리소스 회계 |
| `rules.toml` 다시 읽기·컴파일 (규칙 200개) | p95 30 ms 이하 | 벤치마크 |
| 시뮬레이터 가상 값 변경 → 화면 갱신 | p95 16 ms 이하 | UI 계측 |
| 시작 경로에 더하는 시간 (초기 평가 제외) | 10 ms 이하 | 시작 계측 |
| 활동 기록 쓰기 | 평가 경로를 막지 않음 (비동기 묶음 쓰기) | 코드 검토 + 계측 |

## 11. 엣지 케이스와 실패 처리

| 상황 | 동작 |
|---|---|
| `rules.toml` 전체가 TOML로 읽히지 않음 | 직전 정상본으로 계속 동작하고 오류 위치를 알린다. |
| 규칙 ID 중복 | 뒤에 나온 규칙을 오류 상태로 둔다. |
| 규칙이 꺼진 모듈의 커맨드나 신호를 씀 | "모듈 꺼짐"으로 비활성. 모듈을 자동으로 켜지 않고 켜기 버튼을 보인다. |
| 진입 액션 실행 중 조건이 거짓이 됨 | 진입을 끝까지 실행한 뒤 종료 처리한다. 순서를 섞지 않는다. |
| 종료 시 되돌리기 실패 | 기록하고 알린 뒤 나머지 보유를 계속 되돌린다. |
| 규칙이 일시 정지됨(루프 보호) | 보유를 되돌린 뒤 정지한다. 알림에 사슬에 든 규칙 이름을 적는다. |
| 적용 중인 규칙을 편집해 저장 | 옛 규칙을 종료 처리한 뒤 새 규칙을 대기 상태에서 다시 평가한다. |
| 권한이 철회됨 (예: 위치) | 신호가 사용 불가가 된다. 의존 규칙은 종료 처리 후 비활성으로 표시한다. |
| 시스템 시각·시간대 변경, 일광 절약 시간 | 시간 타이머를 다시 계산하고 시간 조건을 다시 평가한다. |
| 동기화나 외부 편집으로 위험 커맨드를 쓰는 규칙이 추가됨 | "승인 대기"로 두고 알린다. 승인은 기기마다 따로 받는다. |
| Pro가 만료돼 규칙이 5개를 넘음 | FR-CTX-036에 따라 뒤의 규칙부터 비활성. 파일은 그대로다. |
| 깨어난 직후 디스플레이·Wi-Fi가 순서대로 돌아옴 | `wake_settle` 동안 평가를 미루고 종료를 막는다(FR-CTX-066). |
| 프로필이 모르는 설정 키를 가짐 (다른 OS 전용, 꺼진 모듈) | 그 키만 건너뛰고 설정 화면에 표시한다. 파일은 보존한다. |
| 안전 모드로 시작 | 규칙을 실행하지 않는다. 수동 프로필도 적용하지 않고 기본 설정으로 뜬다. |

## 12. 보안·프라이버시 고려

- Wi-Fi 이름, 실행 중인 앱, 연결된 장치는 사용자의 위치와 행동을 드러낸다. 신호 값과 활동 기록은 기기에만 저장하고 텔레메트리에 넣지 않는다. 진단 번들에는 기본적으로 신호 값을 가린 채 넣는다.
- 권한이 필요한 신호는 그 신호를 쓰는 규칙이 처음 켜질 때만 요청한다.
- `rules.toml`은 같은 사용자의 어떤 프로세스든 고칠 수 있다. 그래서 위험 커맨드의 승인은 파일 밖(`trust` 테이블)에 두고 인자가 바뀌면 무효로 한다. `safe` 커맨드만 쓰는 규칙은 승인 없이 실행된다. 이 위험은 같은 사용자가 `xctl`을 부를 수 있는 것과 같은 수준이다.
- 조건 언어에는 파일·네트워크·프로세스 접근이 없다. 규칙이 할 수 있는 일은 커맨드 호출뿐이며 커맨드 시스템의 권한·티어·위험도 검사를 모두 거친다.
- 창 제목과 클립보드 내용은 신호로 제공하지 않는다.

## 13. 수용 기준

- [ ] §6.4의 네 예시가 그대로 읽히고, 모의 신호로 진입·종료·실행이 기대대로 일어난다.
- [ ] 상태 규칙이 끝나면 `revert` 액션은 되돌려지고 `keep` 액션은 그대로다.
- [ ] 배터리 잔량을 20 ↔ 21로 100회 오가게 해도 "배터리 부족" 규칙의 진입은 1회다.
- [ ] 디스플레이 연결·해제를 2초 간격으로 반복하면(안정화 3초) 규칙이 실행되지 않는다.
- [ ] 서로를 유발하는 두 규칙을 만들면 한도 안에서 멈추고, 둘 다 일시 정지되며, 알림과 기록에 두 규칙의 이름이 나온다.
- [ ] 규칙이 켠 잠자기 방지를 사용자가 끄면 조건이 참인 동안 다시 켜지지 않고, 조건이 거짓 → 참으로 바뀌면 다시 켜진다.
- [ ] `privileged` 커맨드를 쓰는 규칙은 승인 전에는 실행되지 않고, 파일에서 인자를 바꾸면 다시 "승인 대기"가 된다.
- [ ] macOS에서 만든 `rules.toml`을 Linux에서 열면 `env.focus.active`를 쓰는 규칙만 이유와 함께 비활성이고, 저장 뒤에도 파일의 그 규칙이 바뀌지 않는다.
- [ ] 겹치는 두 프로필에서 유효 값과 출처가 §8.5대로 표시되고, 하나를 끄면 그 프로필의 키만 돌아간다.
- [ ] 활동 기록의 모든 실행 항목에 원인 신호와 조건 신호의 값이 있다. 실행하지 않은 경우의 사유도 남는다.
- [ ] 시뮬레이터의 가상 값과 드라이런에서는 커맨드가 한 번도 실행되지 않는다.
- [ ] `x-agent`를 재시작하면 조건이 참인 상태 규칙이 다시 적용되고, 이벤트 규칙은 `at_startup`이 없으면 실행되지 않는다.
- [ ] 잠자기에서 깨어난 뒤 `wake_settle` 안에 원래 구성으로 돌아오면 상태 규칙의 종료·재진입이 일어나지 않는다.
- [ ] 규칙 200개에서 평가 p95가 예산 안이고, 신호 변화가 없는 10분 동안 엔진의 깨어남이 0회다.
- [ ] Free에서 6번째 규칙이 켜지지 않고 한도 안내가 나온다.

## 14. 미결 사항

- **커맨드 시스템에 필요한 추가**([10-command-system.md](10-command-system.md)): (1) 규칙이 실행한 커맨드를 사용자 되돌리기 스택에서 제외, (2) 소유자 단위 되돌리기를 선언하는 방법(`UndoSupport` 변형), (3) 호출 문맥에 규칙 `priority` 전달, (4) 커맨드가 바꿀 수 있는 신호의 선언(FR-CTX-064의 순환 검사에 필요).
- **대상 그룹의 정의**: 양보와 겹침을 `<모듈>.<기능 그룹>` 접두어로 판단한다. 확장 커맨드(`ext.<확장 ID>.<동작>`)는 마지막 마디를 뺀 전체가 그룹이다([../glossary.md](../glossary.md) §5.4). 이 단위가 너무 거칠거나 가는 모듈이 있는지 각 모듈 명세에서 확인한다.
- **PAL 트레이트 공백**: USB·블루투스 연결과 오디오 출력 신호를 내는 트레이트가 08 §2.3에 없다. `Processes`의 사용 모듈에 `context`를 더해야 한다.
- **펄스형 트리거**: "잠자기에서 깨어남", "X 시작" 자체를 이벤트 규칙의 트리거로 쓸 수 있게 할지. 지금의 신호 모델(상태 값)로는 표현하지 못한다.
- **`@` 표기의 겹침**: [02-window.md](02-window.md)는 커맨드 인자에 예약 이름 `@display`를 쓴다. 조건식의 별칭 `@이름`과 문맥은 다르지만 표기가 같다. 하나로 정리한다.
- **확인 필요 항목**: `env.display.mirrored`와 디스플레이 식별 정보의 OS별 제공 범위, 집중 모드의 모드 이름, Wayland 유휴 알림, Windows 앱 식별자 형식.
- **`profiles.toml`**을 [../09-data-config.md](../09-data-config.md)의 파일 목록과 동기화 범위에 올린다. 승인과 규칙 상태는 동기화하지 않는다.
- **확장의 신호**: 확장이 신호를 내보낼 수 있게 할지. 용어집 §5.6에는 환경 신호와 모듈 신호만 있다.
- **Free 한도의 셈법**: 갤러리 템플릿과 꺼진 규칙을 어떻게 셀지는 [../14-business-licensing.md](../14-business-licensing.md)에서 확정한다. 이 명세는 "켜진 규칙 5개"로 썼다.
- **Free 범위와 대표 예시**: §6.4의 첫 예시는 메뉴바 프로필 액션(Pro) 하나를 빼면 Free에서 동작한다. 온보딩에서 이 차이를 어떻게 보일지.
- **자연어 규칙 작성 보조**(P2, [../01-product-vision.md](../01-product-vision.md) §7.3)의 진입점.

### 기반 문서 반영 결과 (2026-11-19)

위 항목 중 다음은 기반 문서에 반영해 해결했다.

- 커맨드 시스템 추가 사항: 규칙 실행의 되돌리기 스택 제외(FR-CMD-038), 소유자 단위 되돌리기(FR-CMD-039), 호출 문맥의 규칙 우선순위, 커맨드가 바꿀 수 있는 신호의 선언(FR-CMD-047)을 [10-command-system.md](10-command-system.md)에 넣었다.
- PAL 공백: USB·블루투스·오디오 출력 신호를 내는 `Peripherals` 트레이트를 추가했다([../08-platform-abstraction.md](../08-platform-abstraction.md) §2.3).
- `@` 표기의 겹침: 창 모듈의 예약 이름을 `auto`로 바꿔 `@이름`은 조건식 별칭에만 쓴다.
- `profiles.toml`: [../09-data-config.md](../09-data-config.md) §2.1의 파일 목록을 이 명세에 맞췄다.
- Free 한도의 셈법: 켜져 있는 규칙 5개로 확정했다([../14-business-licensing.md](../14-business-licensing.md) §1.3).
- 모듈 신호 등록부(§9)를 전 모듈 명세의 신호로 채웠다.
