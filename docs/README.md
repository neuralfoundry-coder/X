# X 설계 문서

X(코드명)는 데스크톱 필수 유틸리티 여덟 종류를 하나로 합친 올인원 유틸리티다. 런처, 창 관리, 메뉴바 정리, 압축, 시스템 모니터링, 전원 관리, 마우스·스크롤 제어, 화면 캡처를 한 앱에서 제공하고 macOS, Windows, Linux를 지원한다.

이 디렉터리는 **설계 문서 전체**다. 코드는 없다. 개발은 이 문서를 바탕으로 따로 진행한다.

| 항목 | 내용 |
|---|---|
| 작성 기준일 | 2026-11-19 |
| 상태 | 설계 완료, 개발 착수 전. 일부 결정 대기([17](17-risks-open-issues.md) §2) |
| 플랫폼 사실 | 2026-11-19 조사 기준. 미검증 항목은 `(확인 필요)`로 표시 |
| 수치 | 성능·일정·규모의 숫자는 모두 설계 목표 또는 추정이다. 측정 결과가 아니다 |

## 핵심 결정 요약

| 결정 | 내용 | 문서 |
|---|---|---|
| 구조 | Rust 공통 코어 + OS별 네이티브 UI (macOS SwiftUI/AppKit, Windows WinUI 3, Linux GTK4) | [ADR-001](adr/ADR-001-rust-core.md), [ADR-002](adr/ADR-002-native-ui.md) |
| 프로세스 | 코어와 UI는 한 프로세스. 특권 작업, 신뢰할 수 없는 입력, 서드파티 확장만 분리 | [ADR-003](adr/ADR-003-process-model.md) |
| 통합의 핵심 | 모든 기능은 커맨드. 모든 모듈이 같은 신호와 규칙으로 움직이는 컨텍스트 엔진 | [specs/10](specs/10-command-system.md), [specs/09](specs/09-context-engine.md) |
| 성능 원칙 | 끈 기능은 비용이 없다. 원조 앱보다 느리면 실패 | [12](12-performance-reliability.md) |
| 안전 원칙 | X가 죽어도 입력·충전·메뉴바가 정상이어야 한다 | [07](07-architecture.md) §6.1, §10 |
| 확장 | WASM 컴포넌트, 능력 기반 권한 | [ADR-005](adr/ADR-005-extension-runtime.md) |
| 수익 모델 | 무료 코어 + 유료 Pro. 무료 앱이 무료로 주던 것은 무료 | [14](14-business-licensing.md) |
| 출시 순서 | macOS → Windows → Linux | [16](16-roadmap.md) |
| 배포 | 앱 스토어 밖 직접 배포 | [ADR-008](adr/ADR-008-distribution.md) |
| OS 제약 | 기능별로 OS마다 지원 등급(A/B/C/X)을 매겨 정직하게 표시 | [08](08-platform-abstraction.md) §3 |

## 먼저 알아야 할 세 가지

1. **OS가 막는 기능이 있다.** 웹 조사에 따르면 macOS 27은 메뉴바 항목 제어와 SMC 충전 제어의 기존 방법을 막았다(신뢰도 중간, 일부는 역공학 기반 보고이며 직접 검증하지 않았다). 접근성 권한 체계도 바뀌는 중이다(신뢰도 높음). Wayland는 창 제어를 컴포지터별로만 허용한다. Windows는 충전 상한과 온도 센서에 공용 API가 없다. 이 제약은 [08](08-platform-abstraction.md)에 사실별 신뢰도와 함께 등급으로 정리했고 숨기지 않는 것을 원칙으로 삼았다. 메뉴바와 충전에 관한 결정([ADR-011](adr/ADR-011-private-api-policy.md), [ADR-012](adr/ADR-012-charge-control.md))은 스파이크 SP-02, SP-03으로 전제를 확인해야 한다.
2. **구현 전에 스파이크 12개가 필요하다.** 지원 등급과 일부 설계는 직접 실험해야 확정된다([08](08-platform-abstraction.md) §7).
3. **제품 책임자의 결정이 필요한 항목이 12개 있다.** 이름, 소스 공개 범위, 최소 지원 OS, 가격 등([17](17-risks-open-issues.md) §2).

## 문서 목록

### 기획

| 문서 | 내용 |
|---|---|
| [01-product-vision.md](01-product-vision.md) | 풀려는 문제, 비전, 타깃 사용자, 제품 원칙, 차별점, 범위, 이름 후보, 성공 지표 |
| [02-competitive-analysis.md](02-competitive-analysis.md) | 흡수 대상 21개 앱 분석, 기능 흡수 매트릭스, 통합 경쟁자, 배운 실패 |
| [03-prd.md](03-prd.md) | 기능 묶음별 요구사항 요약, 비기능 요구사항 색인, 릴리스 범위, 가정 |

### UX·UI

| 문서 | 내용 |
|---|---|
| [04-ux-principles.md](04-ux-principles.md) | UX 원칙, 표면, 정보 구조, 팔레트 상호작용, 피드백 규칙, 사용자 여정, 접근성, 다국어 |
| [05-design-system.md](05-design-system.md) | 디자인 토큰, OS별 적응, 컴포넌트 명세, 동작, 문구 규칙 |
| [06-wireframes.md](06-wireframes.md) | 팔레트, X 패널, 오버레이, 설정 창, 온보딩, 압축 탐색 창, 안전 모드의 와이어프레임 |

### 기술 설계

| 문서 | 내용 |
|---|---|
| [07-architecture.md](07-architecture.md) | 전체 구조, 프로세스 모델, 코어 구성, 모듈 런타임, 공유 서비스, FFI, IPC, 장애 대응 |
| [08-platform-abstraction.md](08-platform-abstraction.md) | PAL 구조와 트레이트, **기능 × OS 실현 가능성 매트릭스**, OS별 구현 노트, 호환 표, 스파이크 목록 |
| [09-data-config.md](09-data-config.md) | 디렉터리, 설정 파일, 값의 우선순위, 데이터 저장소, 동기화, 가져오기·내보내기 |
| [10-extension-sdk.md](10-extension-sdk.md) | 확장 패키지, 권한, 호스트 API, 실행 모델, 개발 도구, 스토어 |
| [11-security-privacy.md](11-security-privacy.md) | 위협 모델, 특권 헬퍼, 샌드박스, 데이터 취급, 프라이버시, 업데이트 보안, 공급망 |
| [12-performance-reliability.md](12-performance-reliability.md) | 성능 예산, 원조 앱 대비 검증, 측정 체계, 안정성 목표와 장치 |
| [adr/](adr/README.md) | 아키텍처 결정 기록 13건 |

### 모듈 명세

모든 명세는 [specs/00-template.md](specs/00-template.md)의 구조를 따른다: 목적, 흡수하는 장점, 시나리오, 요구사항, 커맨드, 설정, 화면, 설계, 컨텍스트 연동, 성능 예산, 엣지 케이스, 보안, 수용 기준, 미결 사항.

| 문서 | 모듈 | 흡수 대상 |
|---|---|---|
| [specs/01-launcher.md](specs/01-launcher.md) | 런처 | Raycast, Alfred |
| [specs/02-window.md](specs/02-window.md) | 창 관리 | Rectangle, Magnet, Loop |
| [specs/03-menubar.md](specs/03-menubar.md) | 메뉴바·트레이 | Ice, Hidden Bar, Bartender |
| [specs/04-archive.md](specs/04-archive.md) | 압축 | Keka, The Unarchiver, 반디집 |
| [specs/05-monitor.md](specs/05-monitor.md) | 모니터 | Stats, iStat Menus, RunCat |
| [specs/06-power.md](specs/06-power.md) | 전원 | AlDente, Amphetamine, Jolt of Caffeine |
| [specs/07-input.md](specs/07-input.md) | 입력 | LinearMouse, Mos |
| [specs/08-capture.md](specs/08-capture.md) | 캡처 | Xnip, Monosnap |
| [specs/09-context-engine.md](specs/09-context-engine.md) | 컨텍스트 엔진 (자동화) | 신규 |
| [specs/10-command-system.md](specs/10-command-system.md) | 커맨드 시스템 | 신규 |
| [specs/11-settings-onboarding.md](specs/11-settings-onboarding.md) | 설정과 온보딩 | 신규 |

### 납품·운영

| 문서 | 내용 |
|---|---|
| [13-build-release.md](13-build-release.md) | 저장소 구조, 빌드, CI, OS별 패키징과 서명, 릴리스 채널, 업데이트 |
| [14-business-licensing.md](14-business-licensing.md) | Free/Pro 구분(원본), 가격 구조안, 라이선스 운영, 클린룸 정책, 서드파티 라이선스 |
| [15-qa-strategy.md](15-qa-strategy.md) | 테스트 계층, 조합, 위험 영역별 필수 테스트, 릴리스 기준 |
| [16-roadmap.md](16-roadmap.md) | 마일스톤, 종료 기준, 모듈 × OS 진행표, 조직과 스쿼드 |
| [17-risks-open-issues.md](17-risks-open-issues.md) | 리스크 레지스터, 결정 필요 항목, 미검증 사실, 열린 문제 |
| [18-dev-handoff.md](18-dev-handoff.md) | 개발 착수 가이드: 읽는 순서, 절대 규칙, 처음 여섯 주, 문서 유지 규칙 |
| [glossary.md](glossary.md) | 용어집과 표기 규약 |

## 읽는 순서

| 목적 | 순서 |
|---|---|
| 전체를 빠르게 파악 | 이 문서 → [01](01-product-vision.md) → [07](07-architecture.md) §1–3 → [08](08-platform-abstraction.md) §3 → [16](16-roadmap.md) §2 → [17](17-risks-open-issues.md) §1–2 |
| 결정을 내려야 하는 사람 | [17](17-risks-open-issues.md) §2–3 → 각 항목의 ADR → [14](14-business-licensing.md) → [16](16-roadmap.md) |
| 개발을 시작하는 사람 | [18](18-dev-handoff.md)의 역할별 순서 |
| 특정 기능이 궁금한 사람 | [03](03-prd.md) §3에서 묶음을 찾아 해당 명세로 |

## 문서 간 관계

```mermaid
flowchart TB
    V["01 제품 비전"] --> C["02 경쟁 분석"]
    V --> P["03 PRD"]
    C --> P
    P --> S["specs/ 모듈 명세"]
    V --> UX["04 UX 원칙"]
    UX --> DS["05 디자인 시스템"]
    UX --> WF["06 와이어프레임"]
    A["07 아키텍처"] --> S
    PAL["08 플랫폼 추상화"] --> S
    A --> PAL
    A --> D["09 데이터·설정"]
    A --> E["10 확장 SDK"]
    A --> SEC["11 보안·프라이버시"]
    A --> PR["12 성능·안정성"]
    ADR["adr/ 결정 기록"] -.-> A
    ADR -.-> PAL
    S --> QA["15 QA 전략"]
    PR --> QA
    SEC --> QA
    A --> B["13 빌드·배포"]
    C --> BL["14 사업·라이선스"]
    S --> R["16 로드맵"]
    PAL --> R
    R --> RK["17 리스크·미결"]
    R --> H["18 개발 착수"]
    G["glossary 용어집"] -.-> S
```

## 원본 규칙

같은 정보가 여러 문서에 나오면 아래가 원본이고 나머지는 요약이다. 어긋나면 원본을 따른다.

| 정보 | 원본 |
|---|---|
| 용어, 표기 | [glossary.md](glossary.md) |
| 요구사항 (ID 단위) | 각 모듈 명세 §4 |
| OS 지원 등급 | [08](08-platform-abstraction.md) §3 |
| Free/Pro 구분 | [14](14-business-licensing.md) §1.2 |
| 기본 단축키 | [specs/10](specs/10-command-system.md) §6 |
| 모듈 신호 등록부 | [specs/09](specs/09-context-engine.md) §9 (값의 정의는 각 모듈 명세 §9) |
| 성능 예산 (전체) | [12](12-performance-reliability.md) §2 (모듈별은 각 명세 §10) |
| PAL 트레이트 | [08](08-platform-abstraction.md) §2.3 |
| 설정 파일 구조 | [09](09-data-config.md) (모듈별 키는 각 명세 §6) |
| 아키텍처 결정 | [adr/](adr/README.md) |
| 미결 사항 | [17](17-risks-open-issues.md) (모듈 고유는 각 명세 §14) |
