# X 설계 문서

X의 설계와 요구사항을 모은 곳이다. 앱 소개와 설치 방법은 [저장소 첫 화면](../README.md)에 있다.

- 플랫폼에 관한 사실은 2026년 11월에 조사했고 일부는 `(확인 필요)`로 남아 있다. 성능·규모의 숫자는 설계 목표이며 측정 결과가 아니다.
- 구현 상태는 [추적표](traceability.toml)가 원본이다. 요구사항마다 상태와 시험, 실기 확인 여부를 적는다.
- 명세의 Free/Pro 열은 효력이 없다. 모든 기능이 열려 있다([ADR-014](adr/ADR-014-no-paid-tier.md)).
- 번호만 적힌 01–03, 14, 16–18과 ADR-010은 공개하지 않은 기획 문서다.

## 문서 목록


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
| [adr/](adr/README.md) | 아키텍처 결정 기록 |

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
| [15-qa-strategy.md](15-qa-strategy.md) | 테스트 계층, 조합, 위험 영역별 필수 테스트, 릴리스 기준 |
| [glossary.md](glossary.md) | 용어집과 표기 규약 |
