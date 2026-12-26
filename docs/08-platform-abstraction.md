# 08. 플랫폼 추상화 계층과 실현 가능성 매트릭스

X의 기능 대부분은 OS가 허락하는 범위 안에서만 가능하다. 이 문서는 (1) 코어가 OS 기능을 쓰는 통로인 PAL의 구조, (2) 기능별로 각 OS에서 어디까지 가능한지, (3) 그 근거가 되는 플랫폼 사실을 모은다.

지원 등급 `A`/`B`/`C`/`X`의 뜻은 [glossary.md](glossary.md) §5.3에 있다.

> **조사 시점**: 플랫폼 사실은 2026년 11월 19일 기준이다. 항목마다 신뢰도를 `[높음]`, `[중간]`, `[낮음]`으로 적었다. `[중간]` 이하는 구현 착수 전에 스파이크로 직접 확인한다. OS는 계속 바뀌므로 이 문서는 플랫폼 스쿼드가 릴리스마다 갱신한다.

## 1. 지원 대상

| OS | 최소 지원 | 개발 기준 | 비고 |
|---|---|---|---|
| macOS | 26 (Tahoe), Apple silicon | 27 (Golden Gate) | macOS 27은 Apple silicon 전용이다 `[높음]`. Intel Mac은 지원하지 않는다. |
| Windows | Windows 11 23H2, x64·ARM64 | Windows 11 최신 | Windows 10은 지원 종료되어 제외한다. |
| Linux | 아래 표 | — | 데스크톱 환경별로 지원 수준이 다르다. |

Linux 데스크톱 환경별 지원 수준:

| 수준 | 환경 | 뜻 |
|---|---|---|
| 1급 | GNOME 48 이상 (Wayland), KDE Plasma 6 (Wayland), X11 + EWMH 호환 창 관리자 | 릴리스마다 전체 테스트. 동반 구성 요소(§5.3) 제공. |
| 2급 | Hyprland, Sway, niri, COSMIC | 핵심 흐름만 테스트. 일부 기능은 사용자가 컴포지터 설정을 직접 해야 한다. |
| 미지원 | 그 외 | 동작할 수 있으나 보증하지 않는다. |

배포판은 Ubuntu LTS, Fedora 최신, Debian 안정판, Arch를 기준으로 테스트한다.

## 2. PAL 구조

### 2.1 원칙

1. **기능 모듈은 PAL 트레이트만 안다.** OS API를 직접 부르지 않는다.
2. **능력은 실행 중에 묻는다.** 같은 OS라도 버전, 하드웨어, 컴포지터, 권한 상태에 따라 가능한 일이 다르다. 모든 PAL 서비스는 `capabilities()`로 현재 무엇이 가능한지와 불가능한 이유를 보고한다. 커맨드의 사용 가능 여부(지원 등급 `C`의 조건 충족)는 이 값에서 나온다.
3. **불가능은 오류가 아닌 값이다.** 지원하지 않는 기능은 `Unsupported { reason, remedy }`를 돌려준다. `reason`은 사용자에게 보여줄 설명, `remedy`는 가능한 해결 방법(권한 허용, 동반 구성 요소 설치 등)이다.
4. **가장 좁은 공통분모로 깎지 않는다.** 한 OS에서만 되는 기능도 트레이트에 넣고 능력 값으로 구분한다.
5. **위험한 백엔드는 격리하고 끌 수 있게 한다.** 비공개 API나 문서화되지 않은 동작에 기대는 백엔드는 OS 버전별 호환 표(§6)의 통제를 받는다.

### 2.2 능력 보고

```rust
pub enum Capability<T = ()> {
    Available(T),
    /// 권한, 설치, 설정으로 해결할 수 있다.
    Blocked { reason: LocalizedText, remedy: Remedy },
    /// 이 환경에서는 방법이 없다.
    Unsupported { reason: LocalizedText },
}

pub enum Remedy {
    GrantPermission(Permission),      // 예: 접근성 권한
    InstallCompanion(Companion),      // 예: GNOME Shell 확장, 특권 헬퍼
    ChangeSystemSetting(SettingLink), // 예: 컴포지터 단축키 설정
    UpgradeOs { min: OsVersion },
    Manual(LocalizedText),            // 안내문
}
```

설정 화면은 이 값을 그대로 써서 "왜 안 되는지, 어떻게 하면 되는지"를 보여준다.

### 2.3 트레이트 목록

| 트레이트 | 하는 일 | 주 사용 모듈 | 구현 위치 |
|---|---|---|---|
| `InputHub` | 전역 키·마우스·스크롤 이벤트 관찰, 차단, 변환, 합성 | command, input, window | Rust |
| `Hotkeys` | 포털 등 OS가 중개하는 단축키 등록(InputHub를 쓸 수 없는 환경용) | command | Rust |
| `Devices` | 입력 장치 목록, 연결·해제 알림, 장치별 속성 | input | Rust |
| `PointerSettings` | 포인터 속도·가속 설정 | input | Rust |
| `Windows` | 창 목록, 활성 창, 이동·크기 변경, 변화 관찰, 포인터 아래 UI 요소의 경계 조회 | window, launcher, capture, context | Rust |
| `Displays` | 디스플레이 목록, 작업 영역, 구성 변경 알림 | window, capture, context | Rust |
| `Workspaces` | 가상 데스크톱 조회·이동 | window | Rust |
| `MenuBarItems` | 다른 앱의 메뉴바·트레이 항목 조회(제목, 이미지), 숨김, 재배치, 클릭 대행, 모양 변경, 원상 복구 | menubar | Rust (+macOS는 셸 보조) |
| `StatusItems` | X 자신의 메뉴바·트레이 항목 | monitor, power, 코어 | 셸 |
| `Overlay` | 투명 전체 화면 레이어 | window, capture, command | 셸 |
| `Hud` / `Notifications` | 짧은 피드백, 시스템 알림 | 전부 | 셸 |
| `PowerAssertions` | 시스템·디스플레이 잠자기 방지 | power | Rust |
| `Battery` | 배터리 상태와 건강 정보 | power, monitor, context | Rust |
| `ChargeControl` | 충전 상한 등 충전 동작 제어 | power | Rust (헬퍼 경유) |
| `Sensors` | CPU, 메모리, 디스크, 네트워크, GPU, 온도, 팬 | monitor | Rust (일부 헬퍼 경유) |
| `Processes` | 프로세스 목록과 자원 사용량, 종료 요청 | monitor, launcher, context | Rust |
| `ScreenCapture` | 정지 화면, 영상 스트림, 시스템 오디오 | capture | macOS는 셸, 그 외 Rust |
| `Ocr` | 이미지에서 글자 인식 | capture | macOS·Windows는 셸, Linux는 워커 |
| `MediaInput` | 마이크와 웹캠 입력 | capture | macOS는 셸, 그 외 Rust |
| `Apps` | 설치된 앱 색인(언어별 표시 이름 포함), 실행, 아이콘 | launcher | Rust |
| `InputSource` | 현재 입력 소스(자판), 입력기 조합 상태 | launcher, command | 셸 |
| `FileSearch` | OS 파일 색인 질의 | launcher | Rust |
| `Clipboard` | 읽기, 쓰기, 변경 감시 | launcher, capture | Rust |
| `TextInjection` | 활성 앱에 붙여넣기·입력 | launcher | Rust |
| `FileManager` | 컨텍스트 메뉴 등록, 선택 항목 조회, 위치 표시, 휴지통으로 이동, 다운로드 출처 표식(격리 속성, Mark-of-the-Web) 읽기·쓰기 | archive, launcher | 셸 + 확장 번들 |
| `Network` | 연결 상태, Wi-Fi 이름 | context | Rust |
| `SystemState` | 유휴 시간, 덮개, 잠금, 집중 모드, 전원 연결 | context, power | Rust |
| `Peripherals` | USB·블루투스 장치의 연결과 해제, 오디오 출력 장치 변경 | context | Rust |
| `SystemActions` | 잠금, 잠자기, 음량, 휴지통 비우기 등 | launcher | Rust |
| `Permissions` | OS 권한 상태 조회와 요청 | settings | 셸 |
| `Secrets` | 비밀 값 저장 | 코어 | Rust |
| `Autostart` | 로그인 시 실행 등록 | settings | 셸 |

## 3. 기능 × OS 실현 가능성 매트릭스

Linux 열에서 `/`는 `X11 / Wayland`를 뜻한다. Wayland의 `C`는 대부분 "컴포지터에 따라 다름"이며 세부는 §5.3에 있다.

### 3.1 런처 (`launcher`)

| 기능 | macOS | Windows | Linux | 메모 |
|---|---|---|---|---|
| 앱 검색·실행 | A | A | A | |
| 파일 검색 | A | A | B | macOS Spotlight, Windows Search 색인을 질의한다. Linux는 자체 색인을 기본으로 하고 Tracker·Baloo가 있으면 함께 쓴다. |
| 팔레트 창 (전면 표시, 즉시 포커스) | A | A | A / B | GNOME Wayland는 layer-shell이 없어 일반 창으로 띄우며 위치 지정과 포커스 획득에 제약이 있다. |
| 클립보드 히스토리 | A | A | A / C | Wayland에서 백그라운드 감시는 데이터 제어 프로토콜이 필요하다. GNOME은 동반 확장으로 해결한다 `[중간]`. |
| 활성 앱에 붙여넣기 | A | A | A / B | Wayland는 포털의 원격 데스크톱 인터페이스 또는 uinput을 쓴다. |
| 스니펫 자동 확장 (입력 감지) | A | A | A / C | Wayland는 evdev 읽기 권한이 필요하다. |
| 선택 항목 가져오기 (범용 액션) | B | B | C | 표준 API가 없다. 접근성 API와 복사 단축키 합성으로 구현한다. |
| 시스템 동작 (잠금, 잠자기 등) | A | A | A | |

### 3.2 창 관리 (`window`)

| 기능 | macOS | Windows | Linux | 메모 |
|---|---|---|---|---|
| 다른 앱 창 이동·크기 변경 | A | A | A / C | macOS는 접근성 권한 필요(§5.1의 권한 변경 참고). Windows는 관리자 권한 창에 `uiAccess`가 필요하다. Wayland는 범용 프로토콜이 없다. |
| 드래그 스냅 (가장자리 감지 + 미리보기) | A | A | A / C | |
| 방사형 메뉴 | A | A | A / C | 오버레이와 전역 포인터 추적이 필요하다. |
| 디스플레이 간 이동 | A | A | A / C | |
| 창 간격, 사용자 정의 구역 | A | A | A / C | |
| 가상 데스크톱 간 창 이동 | X | B | A / C | macOS는 공개 API가 없다. Windows는 공개 인터페이스가 제한적이다. |
| 작업공간 저장·복원 (앱 실행 + 배치) | B | A | A / C | macOS는 Space 지정을 복원하지 못한다. |
| 크기 변경을 거부하는 창 처리 | B | B | B | 앱이 최소 크기를 강제하면 가능한 범위로 맞추고 알린다. |

### 3.3 메뉴바·트레이 (`menubar`)

| 기능 | macOS 26 | macOS 27 | Windows | Linux | 메모 |
|---|---|---|---|---|---|
| X 자신의 항목을 하나로 통합 | A | A | A | B | GNOME은 트레이 자체가 없어 AppIndicator 확장이 필요하다. |
| 다른 앱 항목 숨김·표시 | B | C | C | X | macOS 27은 비공개 API 의존. Windows는 문서화되지 않은 레지스트리 값. Linux는 패널이 데스크톱 환경 소유다. |
| 항목 재배치 | B | C | X | X | |
| 숨긴 항목을 보조 바에 표시 | B | C | X | X | |
| 항목 검색·클릭 대행 | B | C | X | X | |
| 메뉴바 꾸미기 (색, 모양) | B | C | X | X | |
| OS 기본 기능 연동 | A | A | A | B | macOS "메뉴바 허용" 설정, Windows 트레이 넘침 설정을 여는 바로가기와 안내. |

Linux에서 이 모듈은 "X 자신의 항목 통합"만 제공하며, 다른 앱의 트레이 항목은 데스크톱 환경 설정을 안내한다.

### 3.4 압축 (`archive`)

| 기능 | macOS | Windows | Linux | 메모 |
|---|---|---|---|---|
| 압축·해제, 내부 탐색 | A | A | A | 코어에서 처리하므로 OS 차이가 없다. |
| 파일명 인코딩 자동 감지 | A | A | A | |
| 파일 관리자 컨텍스트 메뉴 | A | A | B | Windows 11 새 메뉴는 패키지 ID가 필요하다. Linux는 파일 관리자마다 따로 만든다. |
| 압축 파일 미리보기 통합 | A | B | X | macOS Quick Look 확장, Windows 미리보기 처리기. |
| 기본 앱 연결 | A | A | A | |
| 끌어다 놓기 압축 | A | A | B | |

### 3.5 모니터 (`monitor`)

| 기능 | macOS | Windows | Linux | 메모 |
|---|---|---|---|---|
| CPU, 메모리, 디스크, 네트워크 | A | A | A | |
| 프로세스별 사용량 | A | A | A | |
| GPU 사용량 | A | A | B | Linux는 제조사별 인터페이스가 다르다. |
| 온도 | B | C | A | macOS는 문서화되지 않은 센서 인터페이스. Windows는 공식 API가 없어 커널 드라이버(PawnIO)가 필요하다. Linux는 hwmon. |
| 팬 속도 읽기 | B | C | A | 위와 같음. |
| 팬 속도 제어 | X | X | C | 1.0 범위에서 제외한다. |
| 전력 소비(W) | B | C | B | |
| 메뉴바·트레이 위젯 (숫자, 그래프) | A | B | B | Windows·Linux 트레이는 고정 크기 아이콘이라 위젯을 아이콘으로 그려 넣는다. 폭이 넓은 표시는 불가능하다. |
| 부하 연동 애니메이션 아이콘 | A | A | B | |

### 3.6 전원 (`power`)

| 기능 | macOS 26 | macOS 27 | Windows | Linux | 메모 |
|---|---|---|---|---|---|
| 잠자기 방지 (시스템·디스플레이) | A | A | A | A | |
| 덮개를 닫아도 깨어 있기 | B | B | B | A | macOS는 헬퍼로 전원 관리 설정을 바꾼다. Windows는 전원 구성의 덮개 동작을 바꾼다. |
| 배터리 상태·건강 정보 | A | A | A | A | |
| 충전 상한 80–100% | B | B | C | C | macOS는 OS 기본 충전 상한 기능을 통해 설정한다(26.4 이상). |
| 충전 상한 80% 미만 | C | C | C | C | macOS는 문서화되지 않은 설정 경로에 의존한다. |
| 충전 시작 임계값 | X | X | C | C | |
| 전원 연결 상태에서 방전 | C | C | X | C | macOS는 상한을 낮추면 OS가 방전한다. SMC는 쓰지 않는다([ADR-012](adr/ADR-012-charge-control.md) 개정 2). |
| 열 보호 (고온 시 충전 중단) | C | C | X | C | 충전 상한을 일시적으로 낮추는 방식으로만 가능하다. |
| 보정 모드 | X | X | X | C | 방전이 가능한 환경에서만 성립한다. |

Windows의 `C`는 제조사별 인터페이스가 있는 기종만 해당한다. Linux의 `C`는 커널 드라이버가 임계값 파일을 제공하는 기종만 해당한다.

### 3.7 입력 (`input`)

| 기능 | macOS | Windows | Linux | 메모 |
|---|---|---|---|---|
| 스크롤 방향 반전 (전체) | A | A | A / B | Wayland는 `x-inputd` 또는 데스크톱 환경의 설정을 통해 바꾼다. |
| 스크롤 방향 반전 (장치별) | A | B | A / B | Windows의 저수준 훅은 장치를 식별하지 못해 Raw Input과 대조한다. Wayland는 `x-inputd` 권한이 있어야 한다. |
| 부드러운 스크롤 | A | B | B / C | 앱이 고해상도 스크롤을 받는 방식이 달라 결과가 고르지 않다. Wayland는 uinput 권한이 필요하다. |
| 포인터 속도·가속 (전체) | A | A | A | |
| 포인터 속도·가속 (장치별) | A | X | A / B | Wayland는 컴포지터 설정을 통해 바꾼다. |
| 버튼 매핑 | A | A | A / C | |
| 수식키 + 스크롤 동작 | A | A | A / C | |
| 앱별 프로필 | A | A | A / C | Wayland는 활성 앱을 알 수 있는 컴포지터에서만. |

### 3.8 캡처 (`capture`)

| 기능 | macOS | Windows | Linux | 메모 |
|---|---|---|---|---|
| 영역·창·화면 스크린샷 | A | A | A / B | Wayland는 포털을 거치며 동의 창이 뜰 수 있다. |
| 창 캡처 (그림자, 투명 배경) | A | B | B | |
| 화면 녹화 | A | A | A / B | |
| 시스템 오디오 녹음 | A | A | A | |
| 마이크·웹캠 합성 | A | A | A | |
| 스크롤 캡처 | B | B | B / C | 시스템 API가 없다. 프레임을 이어 붙인다. |
| OCR | A | A | B | macOS Vision, Windows OCR 엔진. Linux는 내장 엔진을 워커에서 돌린다. |
| 캡처를 화면에 고정 | A | A | A / B | |
| 주석 편집기 | A | A | A | 셸이 그린다. |
| 색상 추출, 화면 자 | A | A | A / B | |

### 3.9 컨텍스트 엔진 (`context`) 신호

| 신호 | macOS | Windows | Linux | 메모 |
|---|---|---|---|---|
| 전원 연결, 배터리 잔량 | A | A | A | |
| 디스플레이 구성 | A | A | A | |
| 덮개 상태 | A | A | A | |
| 활성 앱·창 | A | A | A / C | |
| 실행 중인 앱 | A | A | A | |
| 유휴 시간 | A | A | A / B | |
| 화면 잠금 | A | A | A | |
| Wi-Fi 이름 | B | B | A | macOS와 Windows는 위치 권한이 필요하다. |
| 네트워크 연결 종류 | A | A | A | |
| USB·블루투스 장치 연결 | A | A | A | |
| 오디오 출력 장치 | A | A | A | |
| 시간, 요일 | A | A | A | |
| OS 집중 모드 | B | B | X | |
| 전체 화면 앱 여부 | A | A | A / C | |

### 3.10 커맨드와 설정

| 기능 | macOS | Windows | Linux | 메모 |
|---|---|---|---|---|
| 전역 단축키 | A | A | A / B | Wayland는 포털(GNOME 48+, KDE, Hyprland). 포털이 없는 Sway·COSMIC은 컴포지터 설정에 직접 묶는다. |
| 로그인 시 자동 시작 | A | A | A | |
| 기존 앱 설정 가져오기 | A | X | X | 1.0 기준. 흡수 대상이 macOS 앱이다. Raycast Windows판과 PowerToys의 설정 가져오기는 P2이며, 추가되면 Windows 등급을 올린다. |
| 설정 동기화 | A | A | A | |

## 4. 권한 요약

| 권한 | 필요한 기능 | macOS | Windows | Linux |
|---|---|---|---|---|
| 다른 앱 창 제어 | 창 관리, 범용 액션, 메뉴바 | 접근성 (TCC) | 없음. 관리자 창은 `uiAccess` | X11 없음 / Wayland 동반 구성 요소 |
| 전역 입력 관찰·변환 | 단축키, 입력 모듈, 스니펫 | 입력 모니터링 + 접근성 | 없음 | X11 없음 / Wayland `input` 그룹 또는 udev 규칙 |
| 화면 내용 읽기 | 캡처, 메뉴바 항목 이미지 | 화면 기록 (TCC) | 없음. 테두리 없는 캡처는 동의 | 포털 동의 |
| 관리자 권한 | 충전 제어, 일부 센서, 덮개 닫힘 모드 | 헬퍼 설치 승인 | 서비스 설치 시 UAC | polkit |
| 위치 | Wi-Fi 이름 신호 | 위치 서비스 | 위치 | 없음 |
| 마이크, 카메라 | 녹화 시 음성·웹캠 합성 | 마이크, 카메라 (TCC) | 마이크, 카메라 개인정보 설정 | 포털 또는 PipeWire 접근 |
| 파일 접근 | 압축, 파일 검색 | 폴더별 동의 (필요 시 전체 디스크 접근) | 없음 | 없음 |

권한은 기능별로 필요한 시점에 요청하며, 이유를 먼저 설명한다. 흐름은 [specs/11-settings-onboarding.md](specs/11-settings-onboarding.md).

## 5. OS별 구현 노트

### 5.1 macOS

**권한 체계의 변화 (가장 큰 위험)**

- macOS 27.3 베타가 접근성 권한을 둘로 나눴다: 보조 기술용 "접근성"과, 다른 앱을 제어하는 앱용 "시스템 및 앱 보호 무시". 후자는 대상 앱별 허용, "매번 묻기", 제어 중 메뉴바 표시를 지원한다 `[높음]`.
- 기존 허용은 유지되고 "알려진 앱"은 예외지만, 새 앱은 기존 방식의 온보딩을 유지하려면 자격(entitlement)이 필요할 수 있다. 자격 키 이름은 아직 공개되지 않았다 `[높음]`.
- 창 관리자, 런처, 이벤트 탭이 어느 쪽으로 분류되는지는 확인하지 못했다 `(확인 필요)`.
- **대응**: Apple 개발자 지원에 자격을 조기 신청한다. 온보딩은 "대상 앱별 허용" 모델에서도 성립하도록 설계한다(창 관리가 특정 앱에서만 동작하는 상태를 정상 상태로 표현). M0에서 27.3 정식판으로 스파이크를 수행한다.
- 화면 기록 권한의 주기적 재확인은 macOS 15에서 도입됐다. 26·27에서도 같은 주기인지는 확인하지 못했다 `(확인 필요)`.
- macOS 27부터 앱이 TCC 데이터베이스를 직접 읽을 수 없다 `[중간]`. 권한 상태는 공식 조회 API로만 확인한다.

**창 제어**

- `AXUIElement`로 창 위치·크기를 읽고 쓴다. 변화 관찰은 `AXObserver`와 `NSWorkspace` 알림.
- 일부 앱은 접근성 구현이 부실해 느리거나 틀린 값을 준다. 앱별 보정 표를 둔다.
- Space 간 창 이동은 공개 API가 없다.

**전역 입력**

- `CGEventTap`을 세션 수준에 건다. 콜백이 느리면 OS가 탭을 끊으므로 [07-architecture.md](07-architecture.md) §6.1의 규칙을 지킨다.
- 보안 입력 중에는 이벤트가 오지 않는다.

**메뉴바**

- macOS 26: 상태 항목 창의 소유가 Control Center로 옮겨졌다. 항목 식별은 접근성 트리(`AXExtrasMenuBar`)를 따라가는 방식이 쓰인다 `[중간]`.
- macOS 27: 메뉴바 전체가 하나의 창(`MenuBarAgent`)으로 그려져 항목별 창이 없다 `[중간]`. 현재 동작하는 앱은 비공개 API(SkyLight 계열, 비공식 레이아웃 API)를 쓴다 `[중간]`.
- OS 기본 기능: 26은 앱별 "메뉴바 허용" 토글 `[높음]`, 27은 넘침 `«` 버튼 `[중간]`.
- **결정**: macOS 27 백엔드는 `C` 등급으로 제공한다. 비공개 API 사용은 [ADR-011](adr/ADR-011-private-api-policy.md)의 정책을 따른다. 공증과 향후 OS 변경으로 막힐 가능성을 전제로, 이 모듈이 꺼져도 다른 기능에 영향이 없게 만든다.

**충전 제어**

- macOS 26.4 이상의 Apple silicon은 시스템 설정에서 충전 상한을 80–100%(5% 단위)로 정할 수 있고 단축어 액션이 있다 `[높음]`.
- macOS 27 베타 4 이후 기존 SMC 충전 키(`CH0B`/`CH0C`/`CHTE`, `CH0I`/`CH0J`)는 쓸 수 없다. 펌웨어 한계 키는 root로도 거부된다. 어댑터 차단 키(`CHIE`)만 남았다는 보고가 있다 `[중간, 역공학 기반]`. 같은 펌웨어가 15.8·26.7 보안 업데이트에도 들어갔다는 보고가 있다 `[낮음]`.
- 현재 동작하는 오픈소스 도구는 시스템 충전 관리 에이전트의 목표 설정값을 root로 직접 써서 10–99%를 설정한다. 상한 전용이고, Apple의 주기적 완충 동작(약 21일)은 여전히 적용된다 `[높음]`. 이 경로는 문서화되지 않았다.
- **결정**: `ChargeControl`의 macOS 구현은 OS 충전 상한을 조정하는 방식이 1순위다. 80% 미만은 `C` 등급의 선택 기능으로 두고 설정 화면에 "Apple이 지원하지 않는 방식"임을 밝힌다. SMC 직접 쓰기 백엔드는 만들지 않는다.

**화면 캡처**

- 구형 `CGWindowListCreateImage`는 macOS 15 SDK에서 폐기됐고 27에서는 권한 없이 쓸 수 없다 `[높음]`. ScreenCaptureKit(`SCScreenshotManager`, `SCStream`)만 쓴다.
- 시스템 선택기(`SCContentSharingPicker`)를 쓰면 권한 마찰이 줄어든다 `[높음]`. 빠른 영역 캡처에는 화면 기록 권한이 필요하다.
- 스크롤 캡처용 시스템 API는 없다.

**특권 헬퍼**

- `SMJobBless`는 폐기됐다. `SMAppService.daemon`을 쓴다 `[높음]`.
- XPC 연결 시 `setCodeSigningRequirement`(13 이상) 또는 `XPCPeerRequirement`(26 이상)로 상대를 검증한다 `[높음]`.
- `SMAppService` 데몬은 예전 방식보다 파일·HID 접근이 제한된다는 보고가 있다 `[중간]`. 센서 읽기에 영향이 있는지 스파이크로 확인한다.

**배포**

- 접근성 API와 이벤트 합성을 쓰는 앱은 Mac App Store 샌드박스에서 사실상 통과하지 못한다 `[중간]`. 개발자 ID 서명 + 공증으로 직접 배포한다([ADR-008](adr/ADR-008-distribution.md)).

### 5.2 Windows

**창 제어**

- `SetWindowPos`, `SetWinEventHook`으로 이동과 관찰. 보이지 않는 테두리는 DWM 확장 프레임 경계로 보정한다.
- 일반 권한 프로세스는 관리자 권한 창을 움직일 수 없다(UIPI). 매니페스트에 `uiAccess=true`를 선언하면 가능하지만 코드 서명이 필수이고 `Program Files` 같은 보안 위치에 설치해야 한다 `[높음]`. X는 이 조건을 충족하도록 설치한다.

**전역 입력**

- 저수준 훅(`WH_KEYBOARD_LL`, `WH_MOUSE_LL`). 훅 처리 시간 상한은 최대 1000 ms로 제한되며, 초과하면 **통지 없이 훅이 제거된다** `[높음]`. 감시 스레드가 주기적으로 훅 생존을 확인하고 재설치한다.
- 저수준 훅은 이벤트가 어느 장치에서 왔는지 알려주지 않는다. 장치별 설정은 Raw Input과 시간 대조로 추정하며 `B` 등급이다.

**트레이**

- 다른 앱의 트레이 아이콘을 제어하는 공식 API는 없다. 문서화되지 않은 레지스트리 값(`NotifyIconSettings`의 `IsPromoted`)만 있다 `[중간]`.

**충전·센서**

- 제조사 중립적인 충전 상한 API는 없다 `[중간]`. 지원 기종은 제조사별 어댑터로 추가한다(1.0은 주요 제조사 일부).
- CPU 온도와 팬 속도를 읽는 공식 사용자 모드 API는 없다. 널리 쓰이던 WinRing0 드라이버는 2025년 3월부터 Defender가 취약 드라이버로 차단한다 `[높음]`. 대체재로 PawnIO가 쓰인다 `[높음]`.
- **결정**: 온도·팬은 `C` 등급. PawnIO가 설치돼 있으면 쓰고, 없으면 설치를 안내한다. X가 커널 드라이버를 직접 배포하지 않는다.

**캡처·OCR**

- Windows.Graphics.Capture를 쓴다. 테두리 없는 캡처(`IsBorderRequired`)는 Windows 11에서 사용자 동의와 매니페스트 권한이 필요하다 `[높음]`.
- OCR은 `Windows.Media.Ocr`을 기본으로 쓴다. 새 AI 기반 인식기는 NPU가 있는 기기에서만 동작하므로 있으면 우선 사용한다 `[높음]`.

**패키징과 서명**

- Windows 11의 새 컨텍스트 메뉴에 들어가려면 `IExplorerCommand` 구현과 패키지 ID가 필요하다. 설치형 앱은 희소 패키지(sparse package)로 ID를 얻는다 `[높음]`.
- Windows App SDK 2.x(현재 2.7.0)를 쓴다. 비패키지 배포가 안정 채널에서 지원된다 `[높음]`.
- 서명: Azure Artifact Signing은 조직의 경우 미국·캐나다·EU·영국만, 개인은 미국·캐나다만 가입할 수 있다 `[높음]`. **한국 법인이면 OV 인증서(HSM 필요) 또는 Microsoft Store 배포를 택해야 한다.** 어느 방식도 SmartScreen 평판을 즉시 주지 않는다 `[높음]`.

### 5.3 Linux

**디스플레이 서버별 백엔드**

| 기능 | X11 | GNOME (Wayland) | KDE (Wayland) | Sway·wlroots | Hyprland | COSMIC |
|---|---|---|---|---|---|---|
| 창 이동·크기 변경 | EWMH | 동반 Shell 확장 | KWin 스크립트 + D-Bus | sway IPC | Hyprland IPC | 미지원 |
| 창 목록·활성 창 | EWMH | 동반 Shell 확장 | KWin 스크립트 | foreign-toplevel | foreign-toplevel | foreign-toplevel-list |
| 오버레이 | 일반 창 | 동반 Shell 확장 | layer-shell | layer-shell | layer-shell | layer-shell |
| 전역 단축키 | 키 그랩 | 포털 (48+) | 포털 | 컴포지터 설정 | 포털 | 컴포지터 설정 |
| 스크린샷·녹화 | X11 직접 | 포털 | 포털 | 포털 | 포털 | 포털 |
| 클립보드 감시 | X11 직접 | 동반 Shell 확장 | 데이터 제어 프로토콜 | 데이터 제어 프로토콜 | 데이터 제어 프로토콜 | 데이터 제어 프로토콜 |
| 트레이 | 트레이 프로토콜 | AppIndicator 확장 필요 | SNI | SNI (바에 따라) | SNI (바에 따라) | SNI |

근거:

- Wayland에는 다른 앱의 창을 움직이는 범용 프로토콜이 없다. `wlr-foreign-toplevel-management`는 최대화·최소화·활성화·닫기만 제공하고 위치·크기는 못 바꾼다 `[높음]`.
- layer-shell은 KWin, COSMIC, Sway, Hyprland, niri가 지원하고 Mutter(GNOME)는 지원하지 않는다 `[높음]`.
- 포털 GlobalShortcuts는 GNOME 48 이상, KDE, Hyprland가 지원하고 wlr 백엔드와 COSMIC은 지원하지 않는다 `[높음]`.
- GNOME은 여전히 트레이(StatusNotifierItem) 호스트가 내장돼 있지 않다 `[중간]`.
- 2급 환경인 niri는 표에 열이 없다. 자체 IPC를 쓰며 창 제어 범위는 확인하지 못했다 `(확인 필요)`. Sway·wlroots 열에 준해 취급하되 스파이크로 확정한다.
- 컴포지터별 IPC 경로(GNOME Shell 확장, KWin 스크립트, sway IPC, Hyprland IPC)와 데이터 제어 프로토콜의 지원 범위는 이번 조사에서 재확인하지 못했다 `(확인 필요)`.

**동반 구성 요소**

| 구성 요소 | 대상 | 하는 일 |
|---|---|---|
| X Bridge (GNOME Shell 확장) | GNOME | 창 제어, 창 목록, 오버레이, 클립보드 감시를 D-Bus로 `x-agent`에 제공 |
| X Bridge (KWin 스크립트) | KDE | 창 제어, 창 이벤트 |
| udev 규칙 + 그룹 | 전체 | `/dev/input/*` 읽기와 `/dev/uinput` 쓰기 권한 |
| polkit 정책 + 시스템 서비스 | 전체 | `x-helper` |

GNOME Shell 확장은 GNOME 버전마다 호환성을 다시 맞춰야 한다. Linux 스쿼드의 고정 유지 비용이다.

**입력**

- Wayland에서 입력 변환은 evdev 장치를 그랩하고 uinput 가상 장치로 다시 내보내는 방식이다. `/dev/input/*` 읽기와 `/dev/uinput` 쓰기 권한이 필요하며 보통 udev 규칙으로 준다 `[높음]`.
- X11 세션에서는 X 서버 확장(XInput2, XTest)으로 권한 없이 변환할 수 있다. 다만 고해상도 스크롤 품질은 evdev 경로가 낫다. `x-inputd`를 쓸 수 있는 환경(네이티브 패키지 설치)이면 X11에서도 `x-inputd`를 쓰고, 아니면 X 서버 확장으로 내려간다.
- libinput 1.30부터 Lua 플러그인으로 이벤트를 수정할 수 있으나 컴포지터가 플러그인 로딩을 켜야 한다. 범용 경로로 쓸 수 없다 `[높음]`.
- 이 방식은 `x-agent`가 멈추면 입력이 끊길 위험이 macOS·Windows보다 크다(그랩 중인 장치의 이벤트가 전달되지 않는다). 변환 프로세스를 `x-agent`와 분리된 최소 프로세스(`x-inputd`)로 두고, 감시 타이머가 만료되면 그랩을 스스로 푼다([specs/07-input.md](specs/07-input.md)).

**충전 제어**

- 커널이 `charge_control_end_threshold` 파일을 제공하는 기종에서만 가능하다.
- UPower 1.90.5 이상은 `ChargeThresholdSupported` 등 속성과 `EnableChargeThreshold` 메서드를 제공한다. 임계값 자체는 읽기 전용이고 켜고 끄기만 된다 `[높음]`. GNOME 48은 설정에 "배터리 건강 보존"(80%)을 노출한다 `[높음]`.
- **결정**: UPower 인터페이스가 있으면 그것을 쓰고(켜기/끄기), 임의의 상한 값은 헬퍼가 sysfs에 직접 쓴다. 재부팅 후 펌웨어가 값을 초기화하는 기종이 있으므로 시작 시 다시 적용한다.

**패키징**

- Flatpak은 `/dev/uinput` 접근에 `--device=all`이 필요하고 udev 규칙이나 헬퍼를 설치할 수 없다 `[높음]`. 입력 변환과 충전 제어가 필요한 X는 네이티브 패키지(deb, rpm, AUR)를 기본으로 한다. 기능이 제한된 Flatpak 판은 P2로 둔다.

## 6. OS 버전 호환 표와 원격 비활성 스위치

비공개 API나 문서화되지 않은 동작에 기대는 백엔드는 OS 업데이트 한 번으로 깨질 수 있다. 깨진 채 동작하면 사용자 시스템에 해를 줄 수 있으므로(예: 메뉴바 항목이 사라진 채 복구 안 됨) 다음 장치를 둔다.

1. **호환 표**: 위험 백엔드마다 "검증된 OS 빌드 범위"를 갖는다. 범위 밖의 OS에서는 백엔드가 스스로 꺼지고 "이 OS 버전에서 아직 검증되지 않았습니다"를 표시한다. 사용자가 위험을 감수하고 강제로 켤 수 있다.
2. **원격 갱신**: 호환 표는 서명된 작은 파일로 앱 업데이트와 별개로 배포한다. 새 OS 버전 검증이 끝나면 앱 업데이트 없이 범위를 넓히고, 문제가 발견되면 좁힌다. 이 파일은 기능을 **끄거나 켜는 범위**만 바꿀 수 있고 코드를 바꾸지 못한다.
3. **베타 OS 상시 검증**: 플랫폼 스쿼드는 각 OS의 베타를 받아 호환 표의 대상 백엔드를 매 베타마다 시험한다.
4. **앱별 보정 표**: 창 관리와 입력 변환의 앱별 보정 표(접근성 구현이 부실한 앱, 부드러운 스크롤 예외 앱)도 같은 서명·배포 경로로 갱신한다. 보정 표는 "앱 식별자 → 미리 정의된 보정 종류"의 대응만 담는다. 새 보정 종류를 추가하려면 앱 업데이트가 필요하다.

대상 백엔드(1.0 기준):

| 백엔드 | 이유 |
|---|---|
| macOS 메뉴바 항목 제어 | 비공개 API |
| macOS 80% 미만 충전 상한 | 문서화되지 않은 설정 경로 |
| macOS 온도·팬 센서 | 문서화되지 않은 센서 인터페이스 |
| Windows 트레이 항목 제어 | 문서화되지 않은 레지스트리 |
| Windows 제조사별 충전 어댑터 | 제조사 도구 갱신에 따라 변동 |
| GNOME Shell 확장 | Shell 버전별 호환 |

## 7. 플랫폼 스파이크 목록

M0(기반 단계)에서 구현 전에 직접 검증해야 하는 항목이다. 결과에 따라 지원 등급과 설계를 조정한다.

| 번호 | 스파이크 | 결정할 것 |
|---|---|---|
| SP-01 | macOS 27.3의 권한 분리에서 창 제어·이벤트 탭의 분류와 온보딩 흐름 | 권한 온보딩 설계, 자격 신청 여부 |
| SP-02 | macOS 27 메뉴바 항목 조회·숨김의 가능한 방법과 공증 통과 여부 | 메뉴바 모듈의 macOS 27 등급 |
| SP-03 | macOS 충전 상한을 프로그램으로 설정하는 경로(단축어 액션, 설정 쓰기)와 안정성 | `ChargeControl` macOS 구현 방식 |
| SP-04 | `SMAppService` 데몬에서 센서 읽기 가능 범위 | 온도·팬 등급 |
| SP-05 | UniFFI C# 바인딩으로 뷰 모델 스트림과 콜백 인터페이스 구현, 성능 측정 | Windows FFI 방식 확정 |
| SP-06 | Windows 저수준 훅 + Raw Input 대조로 장치 식별 정확도 | 장치별 스크롤 설정 등급 |
| SP-07 | Windows `uiAccess` + 희소 패키지 + 설치 프로그램 조합 | 설치 구조 |
| SP-08 | GNOME Shell 확장으로 창 제어·오버레이·클립보드 제공, 심사 정책 | GNOME 1급 지원 가능 여부 |
| SP-09 | Wayland evdev 그랩 + uinput 재주입의 지연과 실패 시 복구 | 입력 모듈 Linux 설계 |
| SP-10 | 세 OS에서 팔레트 창 표시 지연(단축키 → 첫 프레임) | 성능 예산의 현실성 |
| SP-11 | 스크롤 캡처 이어 붙이기 정확도 | 스크롤 캡처 등급 |
| SP-12 | EGG 형식 해제 모듈의 라이선스 확인 | EGG 지원 여부 |
