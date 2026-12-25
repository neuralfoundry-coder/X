# 10. 확장 SDK 설계

서드파티가 X에 커맨드와 화면을 추가하는 방법을 정한다. 런타임 선택의 근거는 [ADR-005](adr/ADR-005-extension-runtime.md)에 있다.

## 1. 목표

| 목표 | 뜻 |
|---|---|
| 안전 | 확장은 선언하고 허용받은 것만 할 수 있다. X가 가진 OS 권한을 물려받지 않는다. |
| 가벼움 | 쓰지 않는 확장은 메모리를 쓰지 않는다. 상주 런타임이 없다. |
| 세 OS 동일 | 확장 하나가 macOS, Windows, Linux에서 그대로 돈다. |
| 네이티브 화면 | 확장의 화면도 각 OS의 네이티브 위젯으로 그려진다. |
| 쉬운 개발 | TypeScript로 10분 안에 첫 커맨드를 띄울 수 있다. |

### 1.1 지금 구현된 범위

이 문서는 전체 설계다. 현재 버전은 아래만 되고, 나머지는 요청하면 "아직 지원하지 않는 요청"으로 알린다.

| 항목 | 현재 |
|---|---|
| 설치 | 데이터 폴더의 `extensions/<폴더>/`에 `extension.toml`과 `component.wasm`을 직접 둔다. `.xext`, 서명, 스토어, 업데이트는 없다. 서명이 없으므로 개발 모드(`settings.extensions.developer_mode`, 기본 꺼짐)를 켜야 돈다. |
| 종류 | 커맨드(`view`, `no-view`), 검색 소스(매니페스트의 `search = true`) |
| 화면 | 목록, 상세(본문은 서식 없는 글) |
| 능력 | `storage`, `commands`, `signals`. 네트워크·클립보드·비밀·파일·환경 설정은 없다. |
| 부를 수 없는 커맨드 | `privileged`, 숨은 커맨드, `settings.*`·`command.*`·`context.*`·사용자 커맨드·다른 확장(자기 권한을 넓힐 수 있다), `launcher.clipboard.*` |
| 호스트 API | [`crates/x-exthost/wit/x-host.wit`](../crates/x-exthost/wit/x-host.wit)가 원본이다. WASI는 연결하지 않으므로 WASI를 가져오는 컴포넌트는 이유와 함께 거절한다. |
| 실행 | wasmtime의 Pulley 해석기. 실행 가능한 메모리를 만들지 않아 샌드박스 예외와 자격이 필요 없다. 대신 기계어로 바꿔 돌리는 것보다 느리다. 컴파일 결과를 저장하지 않으므로 호스트가 새로 뜰 때마다 다시 컴파일한다. 큰 JavaScript 컴포넌트가 시작 예산(§6)에 드는지는 재지 않았다. |
| 동의 | 켤 때 매니페스트와 컴포넌트의 해시, 폴더 이름을 적어 둔다. 하나라도 달라지면 꺼진 채로 두고 다시 묻는다. 개발하면서 다시 빌드해도 마찬가지다. 저장소는 폴더에 묶이므로 같은 ID의 다른 폴더가 물려받지 않는다. |
| 한도 | 호출 하나에 계산 2초(X의 답을 기다린 시간 제외), 전체 60초(사용자의 확인을 기다린 시간과 허락받은 커맨드가 도는 시간 제외), X에 하는 부탁 1,000번. 인스턴스당 메모리와 표를 더해 64 MB, 컴포넌트 32 MB, 저장 값 하나 1 MB, 커맨드 인자 256 KB, 목록 500줄. 컴파일에 드는 메모리는 컴포넌트 크기로만 묶는다. |
| 도구 | `xctl ext`와 SDK는 없다. |

## 2. 확장이 할 수 있는 일

| 종류 | 설명 | 우선순위 |
|---|---|---|
| 커맨드 | 팔레트에 커맨드를 추가한다. 화면 없이 실행하거나 목록·상세·폼 화면을 띄운다. | P0 |
| 검색 소스 | 팔레트의 통합 검색 결과에 항목을 공급한다. | P1 |
| 범용 액션 | 선택한 텍스트나 파일에 대한 액션을 추가한다. | P1 |
| 업로드 대상 | 캡처 모듈의 업로드 대상을 추가한다. | P1 |
| 패널 타일 | X 패널에 타일을 추가한다. | P2 |
| 신호 공급 | 컨텍스트 엔진에 신호를 추가한다(예: 캘린더의 회의 중 여부). | P2 |

확장이 **할 수 없는 일**: 전역 입력 훅, 다른 앱 창의 직접 제어, 화면 캡처, 특권 작업, 압축 형식 추가. 이런 기능이 필요하면 해당 X 커맨드를 호출한다(허용받은 경우).

## 3. 패키지

확장은 `.xext` 파일 하나다(압축 묶음).

```
my-extension.xext
├── extension.toml      매니페스트
├── component.wasm      WASM 컴포넌트
├── assets/             아이콘, 이미지
└── locales/            번역 (ko.toml, en.toml, …)
```

### 3.1 매니페스트

```toml
id = "dev.example.github"          # 역방향 도메인, 전역 고유
name = "GitHub"
version = "1.2.0"
api = "1"                          # 호스트 API 주 버전
search = true                      # 통합 검색에 후보를 낸다 (팔레트의 검색어를 받는다)
authors = ["Example Dev"]
license = "MIT"
description = "저장소, 이슈, 풀 리퀘스트를 검색합니다."

[[commands]]
id = "search-repos"                # 전체 ID는 ext.dev.example.github.search-repos
title = "저장소 검색"
mode = "view"                      # view | no-view
keywords = ["gh", "repo"]

[[commands]]
id = "create-issue"
title = "이슈 만들기"
mode = "view"

[permissions]
network = ["api.github.com"]       # 허용할 호스트
clipboard = "write"                # none | read | write | read-write
secrets = true                     # 확장 전용 비밀 저장
storage = "10MB"                   # 확장 전용 저장소 한도
commands = []                      # 호출할 X 커맨드 ID 목록
signals = []                       # 읽을 신호 ID 목록
fs = []                            # 사용자에게 요청할 폴더 접근 종류

[[preferences]]
key = "token"
type = "secret"
title = "개인 액세스 토큰"
required = true
```

## 4. 권한

### 4.1 능력 목록

| 능력 | 내용 | 기본 |
|---|---|---|
| `network` | 나열한 호스트에만 HTTPS 요청 | 없음 |
| `clipboard` | 읽기, 쓰기 | 없음 |
| `storage` | 확장 전용 키–값 저장소 | 1 MB |
| `secrets` | 확장 전용 비밀 저장 | 없음 |
| `fs` | 사용자가 고른 폴더·파일에 한한 접근 | 없음 |
| `commands` | 나열한 X 커맨드 호출 | 없음 |
| `signals` | 나열한 신호 읽기 | 없음 |
| `selection` | 선택한 텍스트·파일 받기 (범용 액션) | 없음 |
| `notifications` | 알림 표시 | 허용 |
| `open` | URL·파일을 기본 앱으로 열기 | 허용 (열기 전 대상 표시) |

### 4.2 규칙

- 설치할 때 요청 권한을 보여주고 동의를 받는다. 민감한 권한(`clipboard` 읽기, `fs`)은 처음 쓸 때 다시 묻는다.
- `commands` 중 `confirm` 등급, 기존 파일을 다루거나 내용을 밖으로 보낼 수 있는 커맨드, 경로나 주소를 넘기는 호출은 **매번** 넘기는 인자를 보여 주고 묻는다. 허용은 그 한 번에만 통한다. 거절하면 같은 호출에서는 다시 묻지 않고, 화면의 이벤트로 한 부탁은 60초 동안 묻지 않고 거절한다.
- 업데이트로 권한이 **늘어나면** 자동 업데이트를 멈추고 다시 동의를 받는다.
- 확장이 X 커맨드를 호출할 때는 [specs/10-command-system.md](specs/10-command-system.md)의 위험도 규칙이 그대로 적용된다. `privileged` 커맨드는 확장이 호출할 수 없다.
- 클립보드 **히스토리**는 어떤 확장도 읽을 수 없다. 현재 클립보드 값만 읽는다.
- 사용자는 설정 창에서 확장별 권한을 보고 개별로 철회할 수 있다.

## 5. 호스트 API

WIT로 정의하고 주 버전을 붙인다. 아래는 형태를 보이기 위한 발췌다.

```wit
package x:host@1.0.0;

interface ui {
  variant view {
    list(list-view),
    detail(detail-view),
    form(form-view),
    grid(grid-view),
  }
  /// 현재 화면을 바꾼다. 호스트가 이전 화면과 비교해 바뀐 부분만 다시 그린다.
  render: func(v: view);
  show-hud: func(message: string);
  close: func();
}

interface http {
  record request { method: string, url: string, headers: list<tuple<string, string>>, body: option<list<u8>> }
  record response { status: u16, headers: list<tuple<string, string>>, body: list<u8> }
  fetch: func(req: request) -> result<response, string>;
}

interface storage {
  get: func(key: string) -> option<list<u8>>;
  set: func(key: string, value: list<u8>) -> result<_, string>;
  remove: func(key: string);
}

world extension {
  import ui;
  import http;
  import storage;
  import clipboard;
  import secrets;
  import commands;
  import signals;
  import log;

  /// 사용자가 커맨드를 실행했다.
  export run: func(command-id: string, args: list<tuple<string, string>>);
  /// 사용자가 화면에서 무언가를 했다 (검색어 입력, 항목 선택, 액션 실행, 폼 제출).
  export on-event: func(event: ui-event);
}
```

### 5.1 화면 모델

확장은 화면을 **데이터로 기술**한다. 픽셀을 그리지 않는다.

| 화면 | 구성 |
|---|---|
| 목록 | 검색창, 구획, 항목(아이콘, 제목, 부제, 보조 정보), 항목별 액션, 선택 항목의 상세 옆 창 |
| 상세 | 제한된 마크다운 본문, 메타데이터 표, 액션 |
| 폼 | 입력란(텍스트, 암호, 선택, 체크, 날짜, 파일), 검증 메시지, 제출 액션 |
| 격자 | 이미지 위주 항목 |

- 셸이 이 기술을 네이티브 위젯으로 그린다. 확장 화면은 내장 화면과 같은 모양과 키보드 조작을 갖는다.
- 확장이 `render`를 다시 부르면 호스트가 차이를 계산해 바뀐 부분만 갱신한다.
- 임의 HTML, 웹뷰, 사용자 정의 그리기는 지원하지 않는다. 일관성과 성능을 위한 의도된 제약이다.

## 6. 실행 모델

| 항목 | 설계 |
|---|---|
| 프로세스 | 모든 확장은 `x-exthost` 하나에서 돈다. 확장마다 별도 인스턴스와 메모리를 갖는다. |
| 시작 | 커맨드가 호출될 때 인스턴스를 만든다. 컴파일된 모듈은 캐시한다. |
| 종료 | 화면이 닫히면 인스턴스를 내린다. 60초 동안 아무 확장도 돌지 않으면 `x-exthost`가 종료한다. |
| 메모리 한도 | 인스턴스당 메모리와 표의 합계 64 MB. 넘으면 종료한다. |
| CPU 한도 | 이벤트 처리 한 번에 실행 시간 상한을 둔다. 넘으면 중단하고 사용자에게 알린다. 이벤트는 확장마다 따로 처리해 한 확장이 늦어도 다른 확장은 돈다. |
| 네트워크 | 호스트 API의 `http`만. 소켓 직접 접근 없음. 요청 수와 크기 제한. |
| 백그라운드 | 기본은 없다. 주기 갱신이 필요한 확장은 매니페스트에 간격을 선언하고(최소 5분), 호스트가 그 시점에 인스턴스를 띄워 짧게 실행한다. |
| 크래시 | 인스턴스의 트랩은 그 확장만 끝낸다. `x-exthost`가 죽어도 `x-agent`는 영향이 없다. |

**시작 시간 예산**: 커맨드 호출부터 첫 화면까지 p95 150 ms. JavaScript 컴포넌트는 엔진 초기화가 길어 빌드 시 초기화 상태를 미리 찍어 두는 방식을 SDK가 기본으로 적용한다.

## 7. 개발 경험

### 7.1 도구

```
xctl ext new my-extension --lang ts    # 템플릿 생성 (ts | rust | python | go)
xctl ext dev                           # 개발 모드: 빌드, 사이드로드, 저장 시 다시 로드
xctl ext test                          # 호스트 API를 흉내 낸 단위 테스트 실행
xctl ext build                         # .xext 생성
xctl ext lint                          # 매니페스트, 권한, 번역 누락 검사
xctl ext publish                       # 스토어 제출
```

### 7.2 언어 지원

| 언어 | 수준 | 비고 |
|---|---|---|
| TypeScript / JavaScript | 1급 | 가장 많은 개발자가 쓸 것으로 본다. 화면 기술을 위한 간결한 도우미 라이브러리 제공. |
| Rust | 1급 | 가장 작고 빠르다. |
| Python | 2급 | 컴포넌트 크기가 크다. |
| Go | 2급 | 도구 성숙도를 지켜본다. |

### 7.3 개발 모드

- 설정에서 개발 모드를 켜면 서명되지 않은 확장을 사이드로드할 수 있다. 개발 모드 확장은 팔레트에 표식이 붙는다.
- 로그 창에서 확장의 로그, 호스트 API 호출, 소요 시간을 본다.
- 화면 기술의 오류는 위치와 함께 개발 모드 화면에 직접 보여준다.

### 7.4 Raycast 확장 개발자를 위한 안내

Raycast 확장(React + Node)은 그대로 돌지 않는다. 대신:

- 개념 대응표(List, Detail, Form, Action, 환경 설정, 저장소)를 문서로 제공한다. 화면 모델을 의도적으로 비슷하게 잡았다.
- TypeScript 도우미 라이브러리는 선언형 화면 기술을 함수 호출로 쓸 수 있게 한다. React 런타임은 포함하지 않는다.
- Node 내장 모듈(`fs`, `child_process`)에 기대는 확장은 호스트 API로 다시 써야 한다. 하위 프로세스 실행은 확장에서 불가능하며 스크립트 커맨드로 안내한다.

## 8. 스토어

| 항목 | 설계 |
|---|---|
| 저장소 | 공개 색인(확장 목록, 버전, 해시, 서명)과 파일 배포 서버 |
| 제출 | 소스 저장소 주소와 빌드 결과물을 함께 낸다. 스토어가 소스에서 다시 빌드해 결과물과 일치하는지 확인한다. |
| 자동 검사 | 매니페스트 검증, 권한과 실제 임포트의 일치, 알려진 악성 패턴, 크기와 시작 시간 측정 |
| 사람 검토 | 첫 제출, 그리고 민감 권한이 추가된 업데이트 |
| 서명 | 개발자 키로 서명하고 스토어가 덧서명한다. 클라이언트는 둘 다 검증한다. |
| 업데이트 | 자동. 권한이 늘어나면 멈춘다(§4.2). |
| 철회 | 서명된 철회 목록. 악성으로 확인된 확장은 실행을 막고 사용자에게 알린다. |
| 신고 | 확장 화면에서 바로 신고할 수 있다. |
| 유료 확장 | P2. 1.0에서는 무료만. |

스토어 밖 설치(파일로 받은 `.xext`)는 가능하되 경고를 띄우고 권한을 더 눈에 띄게 보여준다.

## 9. 버전 정책

- 호스트 API는 유의적 버전을 따른다. 주 버전이 같으면 하위 호환을 지킨다.
- X는 최신 주 버전과 그 직전 주 버전을 함께 지원한다.
- API 폐기는 최소 두 번의 마이너 릴리스 전에 개발자 도구에서 경고한다.
- 새 OS 기능에 대한 API는 능력 조회와 함께 추가한다. 확장은 현재 환경에서 무엇이 되는지 물어볼 수 있다.

## 10. 초기 생태계 계획

출시 시점에 확장이 없으면 런처로 선택받지 못한다. 1.0 전에 다음을 직접 만든다. 이름은 연동 대상을 가리키며 제휴를 뜻하지 않는다.

| 분류 | 연동 대상 |
|---|---|
| 개발 | GitHub, GitLab, Jira, Linear, Docker, 패키지 관리자 검색(Homebrew, winget, apt) |
| 협업 | Slack 상태, Notion, 캘린더 |
| 보안 | 1Password, Bitwarden |
| 미디어 | 음악 재생 제어 |
| 도구 | 번역, 시간대 변환, 색상 도구, 문자 수 세기, 해시·인코딩, UUID |
| 한국어권 | 사전, 맞춤법 검사, 도로명 주소 검색, 환율 |

직접 만든 확장은 모두 공개 저장소에 두어 예제 겸 템플릿으로 쓴다. 목표 수량과 일정은 [16-roadmap.md](16-roadmap.md).

## 11. 스크립트 커맨드와의 관계

| | 스크립트 커맨드 | 확장 |
|---|---|---|
| 대상 | 자기 컴퓨터에서 쓸 자동화 | 남에게 배포할 기능 |
| 실행 | 사용자 권한의 하위 프로세스 | 샌드박스 |
| 화면 | 텍스트 출력 | 목록, 상세, 폼 |
| 배포 | 파일 복사 | 스토어 |
| 신뢰 | 사용자가 내용을 보고 직접 신뢰 | 권한 선언 + 검토 + 서명 |

스크립트 커맨드의 명세는 [specs/10-command-system.md](specs/10-command-system.md) §4.6.
