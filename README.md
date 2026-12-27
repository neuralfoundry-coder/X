# X [![Sponsor](https://img.shields.io/badge/Sponsor-%E2%9D%A4-db61a2?logo=githubsponsors&logoColor=white)](https://github.com/sponsors/neuralfoundry-coder)

One menu bar app instead of eight: launcher, window management, system monitor, battery and keep-awake, scroll control, screen capture, archives and automation. Native macOS app with a Rust core.

메뉴바 앱 하나로 여덟 가지 일을 합니다: 런처, 창 관리, 시스템 모니터, 배터리·잠자기 방지, 스크롤 제어, 화면 캡처, 압축, 자동화.

<p align="center"><img src="docs/images/hero.png" width="900" alt="X settings and the menu bar dashboard: keep awake, window alignment, battery, CPU, memory, disk, network, GPU, temperature, fan and power"></p>
<p align="center">
<img src="docs/images/launcher.png" width="446" alt="Launcher: typing half lists window commands with their shortcuts">
<img src="docs/images/power.png" width="446" alt="Power settings: charge limit, limits below 80%, overheating protection">
</p>

## Install · 설치

Download the DMG from [Releases](https://github.com/neuralfoundry-coder/X/releases/latest), open it and drag **X** to Applications. The app is signed and notarized.

[Releases](https://github.com/neuralfoundry-coder/X/releases/latest)에서 DMG를 받아 열고 **X**를 응용 프로그램으로 끌어 놓으세요.

**Requires** macOS 26 or later on Apple silicon. Tested on macOS 27.2 (M4 Max). Windows and Linux code is in this repository but has no released build.

## What it does

| | |
|---|---|
| **Launcher** | Apps, files, calculator, units, clipboard history, snippets, web search. Understands Korean initials and wrong-keyboard typing. |
| **Windows** | Halves, thirds, sixths, drag snapping, saved layouts, and aligning every window of an app (or all apps) at once. |
| **Battery** | Charge limit from 50 to 100%, discharge while plugged in, heat protection, energy mode, apps using significant energy, keep awake. |
| **Monitor** | CPU, GPU, memory, disk, network, temperature, fans and power, with history and alerts. Find large or old files on any volume and move them to the Trash. |
| **Input** | Reverse the mouse wheel but not the trackpad, smooth scrolling, button remapping. |
| **Capture** | Area, window and screen capture, recording, annotation, pinning, text recognition. |
| **Archives** | Compress and extract from the Finder context menu. |
| **Automation** | Rules and profiles that react to power, network, displays, apps and time. |

Some features need permissions (Accessibility, Input Monitoring, Screen Recording). Each is asked for only when you turn the feature on. X has no server and collects nothing.

### Shortcuts

`⌥Space` launcher · `⌃⌥←→↑↓` halves · `⌃⌥UIJK` quarters · `⌃⌥DFG` thirds · `⌃⌥↩` maximize · `⌃⇧P/H/V/F` align the front app · `⌃⇧⌘P/H/V` align all apps · `⌃⇧Z` restore · `⌃⇧1–5` capture. All of them can be changed in Settings.

### About charging

X never writes to the SMC and never controls charging current or temperature cut-offs; those stay with your Mac. It only sets the level at which macOS stops charging. Limits below 80% use a setting Apple does not expose, through a small helper you approve in System Settings, and may stop working after a macOS update. Details: [ADR-012](docs/adr/ADR-012-charge-control.md).

## Build

```sh
cargo xtask build-macos && cargo xtask bundle   # dist/X.app
cargo test --workspace
```

Needs the Rust version in `rust-toolchain.toml` and Xcode 26 or later. Signing uses `X_SIGN_IDENTITY`. Design documents (Korean) are in [docs](docs/README.md).

## Terms of use · 이용약관

X changes how your battery, input and windows behave. **You use it at your own risk and are responsible for the results.** X asks you to accept the [Terms of Use](TERMS.md) on first launch and starts nothing until you do.

X는 배터리, 입력, 창의 동작을 바꿉니다. **사용으로 생기는 모든 결과와 책임은 사용자에게 있습니다.** 처음 실행할 때 [이용약관](TERMS.ko.md)에 동의해야 하며, 그 전에는 아무 기능도 시작하지 않습니다.

## License · 라이선스

[PolyForm Noncommercial 1.0.0](LICENSE). **Free for personal and other noncommercial use. Commercial use is not permitted.** Third-party components keep their own licenses, listed inside the app.

개인적·비상업적 용도로는 무료입니다. **상업적 이용은 허용하지 않습니다.** 서드파티 구성 요소는 각자의 라이선스를 따르며 앱 안에 고지되어 있습니다.

X is an independent project and is not affiliated with X Corp. or with any of the apps named in the documents.
