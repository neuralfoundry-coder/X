//! 빌드 조율 진입점 (13 §2.1). `cargo xtask <명령>`.
//!
//! - `tokens`       디자인 토큰 → Swift / CSS / XAML
//! - `check-deps`   의존 규칙 검사 (07 §4.2, 13 §1.2)
//! - `trace`        요구사항 추적표 집계. `--check`면 명세·테스트와 대조 (15 §11)
//! - `bindings`     x-ffi 빌드 + UniFFI Swift 바인딩 생성
//! - `build-macos`  tokens + bindings + Swift 셸 빌드 (+ xctl)
//! - `bundle`       dist/X.app 조립
//! - `sign`         Developer ID 서명 (하드닝 런타임)
//! - `notarize`     공증 + 스테이플 (X_NOTARY_PROFILE 키체인 프로필)
//! - `install`      /Applications에 설치
//! - `dist`         build-macos → bundle → sign → notarize

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod trace;

use anyhow::{Context, Result, bail};
use serde_json::Value;

const APP_NAME: &str = "X";
const BUNDLE_ID: &str = "dev.x.agent";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn cargo() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let p = format!("{home}/.cargo/bin/cargo");
    if Path::new(&p).exists() { p } else { "cargo".into() }
}

fn run(cmd: &mut Command) -> Result<()> {
    eprintln!("$ {cmd:?}");
    let st = cmd.status().with_context(|| format!("실행 실패: {cmd:?}"))?;
    if !st.success() {
        bail!("명령 실패 ({st}): {cmd:?}");
    }
    Ok(())
}

fn output(cmd: &mut Command) -> Result<String> {
    let o = cmd.output()?;
    if !o.status.success() {
        bail!("명령 실패: {cmd:?}\n{}", String::from_utf8_lossy(&o.stderr));
    }
    Ok(String::from_utf8(o.stdout)?)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    match cmd {
        "tokens" => tokens(),
        "check-deps" => check_deps(),
        "trace" => trace::run(&root(), args.iter().any(|a| a == "--check")),
        "bindings" => bindings(),
        "build-macos" => build_macos(),
        "bundle" => bundle(),
        "sign" => sign(),
        "notarize" => notarize(),
        "install" => install(),
        "dist" => {
            build_macos()?;
            bundle()?;
            sign()?;
            notarize()
        }
        _ => {
            eprintln!(
                "사용법: cargo xtask <tokens|check-deps|trace|bindings|build-macos|bundle|sign|notarize|install|dist>"
            );
            Ok(())
        }
    }
}

// ───────────────────────────── 토큰 ─────────────────────────────

fn flatten(prefix: &str, v: &Value, out: &mut Vec<(String, Value)>) {
    match v {
        Value::Object(m) => {
            for (k, v) in m {
                if k.starts_with('$') {
                    continue;
                }
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                // 색 값 객체 (light/dark/contrast)는 펴지 않는다.
                let leaf = v.get("light").is_some() || (v.get("size").is_some() && v.get("weight").is_some());
                if leaf {
                    out.push((key, v.clone()));
                } else {
                    flatten(&key, v, out);
                }
            }
        }
        _ => out.push((prefix.to_string(), v.clone())),
    }
}

fn ident(key: &str) -> String {
    let mut s = String::new();
    let mut up = false;
    for c in key.chars() {
        if c == '.' || c == '_' || c == '-' {
            up = true;
        } else if up {
            s.extend(c.to_uppercase());
            up = false;
        } else {
            s.push(c);
        }
    }
    if s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        s.insert(0, '_');
    }
    s
}

fn hex_rgba(h: &str) -> (f64, f64, f64, f64) {
    let h = h.trim_start_matches('#');
    let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0) as f64 / 255.0;
    (p(0), p(2), p(4), if h.len() >= 8 { p(6) } else { 1.0 })
}

fn tokens() -> Result<()> {
    let dir = root().join("design/tokens");
    let mut all = Vec::new();
    let mut files: Vec<_> = fs::read_dir(&dir)?.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    files.sort();
    for f in files {
        if f.extension().is_some_and(|e| e == "json") {
            let v: Value = serde_json::from_str(&fs::read_to_string(&f)?)?;
            flatten("", &v, &mut all);
        }
    }
    // Swift
    let mut swift = String::from(
        "// 생성된 파일. design/tokens/*.json에서 `cargo xtask tokens`로 만든다. 직접 고치지 않는다.\nimport AppKit\n\nenum Tokens {\n",
    );
    let mut css = String::from("/* 생성된 파일 (cargo xtask tokens) */\n:root {\n");
    let mut xaml = String::from(
        "<!-- 생성된 파일 (cargo xtask tokens) -->\n<ResourceDictionary xmlns=\"http://schemas.microsoft.com/winfx/2006/xaml/presentation\" xmlns:x=\"http://schemas.microsoft.com/winfx/2006/xaml\">\n",
    );
    for (k, v) in &all {
        let id = ident(k);
        let cssname = k.replace('.', "-");
        if let Some(light) = v.get("light").and_then(Value::as_str) {
            let dark = v.get("dark").and_then(Value::as_str).unwrap_or(light);
            let (r, g, b, a) = hex_rgba(light);
            let (r2, g2, b2, a2) = hex_rgba(dark);
            swift.push_str(&format!(
                "    static let {id} = NSColor(name: \"{k}\") {{ ap in ap.bestMatch(from: [.darkAqua, .vibrantDark]) != nil ? NSColor(srgbRed: {r2:.4}, green: {g2:.4}, blue: {b2:.4}, alpha: {a2:.4}) : NSColor(srgbRed: {r:.4}, green: {g:.4}, blue: {b:.4}, alpha: {a:.4}) }}\n"
            ));
            css.push_str(&format!("  --x-{cssname}: {light};\n  --x-{cssname}-dark: {dark};\n"));
            // XAML은 투명도가 앞에 온다 (#AARRGGBB).
            for (key, (r, g, b, a)) in [(k.clone(), hex_rgba(light)), (format!("{k}.dark"), hex_rgba(dark))] {
                let h = [a, r, g, b].map(|c| format!("{:02X}", (c * 255.0).round() as u8)).concat();
                xaml.push_str(&format!("  <Color x:Key=\"{key}\">#{h}</Color>\n"));
            }
        } else if let (Some(size), Some(weight)) =
            (v.get("size").and_then(Value::as_f64), v.get("weight").and_then(Value::as_str))
        {
            let w = match weight {
                "semibold" => ".semibold",
                "medium" => ".medium",
                "bold" => ".bold",
                _ => ".regular",
            };
            swift.push_str(&format!("    static let {id} = NSFont.systemFont(ofSize: {size:.1}, weight: {w})\n"));
            swift.push_str(&format!("    static let {id}Size: CGFloat = {size:.1}\n"));
            css.push_str(&format!("  --x-{cssname}-size: {size}px;\n"));
            xaml.push_str(&format!("  <x:Double x:Key=\"{k}.size\">{size}</x:Double>\n"));
        } else if let Some(n) = v.as_f64() {
            swift.push_str(&format!("    static let {id}: CGFloat = {n:.2}\n"));
            css.push_str(&format!("  --x-{cssname}: {n}px;\n"));
            xaml.push_str(&format!("  <x:Double x:Key=\"{k}\">{n}</x:Double>\n"));
        }
    }
    swift.push_str("}\n");
    css.push_str("}\n");
    xaml.push_str("</ResourceDictionary>\n");
    let sdir = root().join("apps/macos/Sources/XShell/Generated");
    fs::create_dir_all(&sdir)?;
    fs::write(sdir.join("Tokens.swift"), swift)?;
    let gdir = root().join("design/generated");
    fs::create_dir_all(&gdir)?;
    fs::write(gdir.join("tokens.css"), css)?;
    fs::write(gdir.join("Tokens.xaml"), xaml)?;
    eprintln!("토큰 {}개 생성", all.len());
    Ok(())
}

// ───────────────────────────── 의존 규칙 ─────────────────────────────

fn check_deps() -> Result<()> {
    let meta: Value = serde_json::from_str(&output(
        Command::new(cargo()).args(["metadata", "--format-version", "1", "--no-deps"]).current_dir(root()),
    )?)?;
    let mut errors = Vec::new();
    let pal_impls = ["x-pal-macos", "x-pal-windows", "x-pal-linux"];
    let public = ["x-pal", "x-pal-fake", "x-pal-macos", "x-pal-windows", "x-pal-linux", "x-ipc"];
    for p in meta["packages"].as_array().into_iter().flatten() {
        let name = p["name"].as_str().unwrap_or("");
        let deps: Vec<&str> = p["dependencies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d["kind"].is_null())
            .filter_map(|d| d["name"].as_str())
            .collect();
        if name.starts_with("x-mod-") {
            for d in &deps {
                if pal_impls.contains(d) {
                    errors.push(format!("{name} → {d}: 기능 모듈은 PAL 구현을 참조할 수 없다 (07 §4.2)"));
                }
                if d.starts_with("x-mod-") {
                    errors.push(format!("{name} → {d}: 기능 모듈끼리 참조할 수 없다 (18 §4 규칙 2)"));
                }
                if *d == "x-agent-core" || *d == "x-ffi" {
                    errors.push(format!("{name} → {d}: 기능 모듈은 조립 크레이트를 참조할 수 없다"));
                }
            }
        }
        if public.contains(&name) {
            for d in &deps {
                if d.starts_with("x-") && !public.contains(d) && *d != "x-i18n" {
                    errors.push(format!("{name} → {d}: 공개 대상 크레이트가 비공개 크레이트에 의존한다 (13 §1.2)"));
                }
            }
        }
    }
    // 시험용 서명 키와 모의 서버는 제품 바이너리에 들어가면 안 된다 (ADR-009, NFR-SEC-005).
    for product in ["x-ffi", "xctl"] {
        let tree = output(
            Command::new(cargo()).args(["tree", "-p", product, "-e", "normal,build,features"]).current_dir(root()),
        )?;
        for f in ["test-key", "mock-server"] {
            if tree.contains(&format!("feature \"{f}\"")) {
                errors.push(format!("{product}: 시험용 기능 `{f}`가 켜져 있다"));
            }
        }
    }
    if errors.is_empty() {
        eprintln!("의존 규칙: 통과");
        Ok(())
    } else {
        for e in &errors {
            eprintln!("✗ {e}");
        }
        bail!("의존 규칙 위반 {}건", errors.len())
    }
}

// ───────────────────────────── macOS 빌드 ─────────────────────────────

fn target_dir() -> PathBuf {
    std::env::var("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|_| root().join("target"))
}

fn bindings() -> Result<()> {
    let r = root();
    run(release_build(&["x-ffi", "uniffi-bindgen"]).current_dir(&r))?;
    let rel = target_dir().join("release");
    let out = r.join("target/uniffi-swift");
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out)?;
    run(Command::new(rel.join("uniffi-bindgen"))
        .args(["generate", "--library"])
        .arg(rel.join("libx_ffi.dylib"))
        .args(["--language", "swift", "--out-dir"])
        .arg(&out)
        .current_dir(&r))?;
    let swift_dir = r.join("apps/macos/Sources/XShell/Generated");
    let c_dir = r.join("apps/macos/Sources/XCoreFFI/include");
    fs::create_dir_all(&swift_dir)?;
    fs::create_dir_all(&c_dir)?;
    for e in fs::read_dir(&out)? {
        let p = e?.path();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if name.ends_with(".swift") {
            fs::copy(&p, swift_dir.join(&name))?;
        } else if name.ends_with(".h") {
            fs::copy(&p, c_dir.join(&name))?;
        } else if name.ends_with(".modulemap") {
            fs::copy(&p, c_dir.join("module.modulemap"))?;
        }
    }
    // SwiftPM C 타깃에는 소스 파일이 하나 있어야 한다.
    let shim = r.join("apps/macos/Sources/XCoreFFI/shim.c");
    if !shim.exists() {
        fs::write(shim, "// SwiftPM C 타깃용 빈 파일\n")?;
    }
    Ok(())
}

/// 최소 지원 macOS (ADR-013). `apps/macos/Package.swift`의 `platforms`와 같아야 한다.
const MACOS_MIN: &str = "26.0";

/// 릴리스 빌드. C 의존성(sqlite 등)도 최소 지원 버전에 맞춰 컴파일한다.
fn release_build(packages: &[&str]) -> Command {
    let mut c = Command::new(cargo());
    c.args(["build", "--release"]).env("MACOSX_DEPLOYMENT_TARGET", MACOS_MIN);
    for p in packages {
        c.args(["-p", p]);
    }
    c
}

/// `swift build` 공통 인자. `X_SWIFT_SCRATCH`가 있으면 산출물을 그곳에 둔다(기본값은 `apps/macos/.build`).
fn swift_build() -> Command {
    let mut c = Command::new("swift");
    c.args(["build", "-c", "release", "--package-path"]).arg(root().join("apps/macos"));
    if let Some(dir) = std::env::var_os("X_SWIFT_SCRATCH") {
        c.arg("--scratch-path").arg(dir);
    }
    c
}

fn build_macos() -> Result<()> {
    tokens()?;
    bindings()?;
    let r = root();
    run(release_build(&["xctl"]).current_dir(&r))?;
    run(swift_build().env("X_RUST_LIB_DIR", target_dir().join("release")))?;
    Ok(())
}

fn app_path() -> PathBuf {
    root().join(format!("dist/{APP_NAME}.app"))
}

fn bundle() -> Result<()> {
    let app = app_path();
    let _ = fs::remove_dir_all(&app);
    let macos = app.join("Contents/MacOS");
    let res = app.join("Contents/Resources");
    let agents = app.join("Contents/Library/LaunchAgents");
    fs::create_dir_all(&macos)?;
    fs::create_dir_all(&res)?;
    fs::create_dir_all(&agents)?;
    let swift_bin = output(swift_build().arg("--show-bin-path"))?;
    let swift_bin = PathBuf::from(swift_bin.trim());
    fs::copy(swift_bin.join("XShell"), macos.join(APP_NAME))?;
    fs::copy(target_dir().join("release/xctl"), macos.join("xctl"))?;
    let version = env!("CARGO_PKG_VERSION");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>
  <key>CFBundleName</key><string>{APP_NAME}</string>
  <key>CFBundleDisplayName</key><string>{APP_NAME}</string>
  <key>CFBundleExecutable</key><string>{APP_NAME}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>{version}</string>
  <key>CFBundleVersion</key><string>{version}</string>
  <key>CFBundleDevelopmentRegion</key><string>ko</string>
  <key>CFBundleLocalizations</key><array><string>ko</string><string>en</string></array>
  <key>LSMinimumSystemVersion</key><string>{MACOS_MIN}</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSAppleEventsUsageDescription</key><string>잠자기, 재시작, 휴지통 비우기 같은 시스템 동작을 실행합니다.</string>
  <key>NSMicrophoneUsageDescription</key><string>화면 녹화에 마이크 소리를 함께 담습니다.</string>
  <key>NSCameraUsageDescription</key><string>화면 녹화에 웹캠 화면을 겹쳐 담습니다.</string>
  <key>NSLocationUsageDescription</key><string>Wi-Fi 이름을 조건으로 쓰는 자동화 규칙에만 씁니다. 위치는 읽거나 저장하지 않습니다.</string>
  <key>NSLocationWhenInUseUsageDescription</key><string>Wi-Fi 이름을 조건으로 쓰는 자동화 규칙에만 씁니다. 위치는 읽거나 저장하지 않습니다.</string>
  <key>CFBundleURLTypes</key>
  <array><dict>
    <key>CFBundleURLName</key><string>{BUNDLE_ID}.url</string>
    <key>CFBundleURLSchemes</key><array><string>x</string></array>
  </dict></array>
</dict>
</plist>
"#
    );
    fs::write(app.join("Contents/Info.plist"), plist)?;
    // 크래시 재시작용 LaunchAgent (07 §3.3: launchd KeepAlive). SMAppService.agent로 등록한다.
    let agent = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{BUNDLE_ID}</string>
  <key>BundleProgram</key><string>Contents/MacOS/{APP_NAME}</string>
  <key>AssociatedBundleIdentifiers</key><array><string>{BUNDLE_ID}</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ProcessType</key><string>Interactive</string>
  <key>ThrottleInterval</key><integer>1</integer>
</dict>
</plist>
"#
    );
    fs::write(agents.join(format!("{BUNDLE_ID}.plist")), agent)?;
    fs::write(app.join("Contents/PkgInfo"), "APPL????")?;
    eprintln!("번들: {}", app.display());
    Ok(())
}

fn identity() -> String {
    std::env::var("X_SIGN_IDENTITY").unwrap_or_else(|_| "Developer ID Application: Example (TEAMID0000)".into())
}

fn sign() -> Result<()> {
    let r = root();
    let app = app_path();
    let ent = r.join("apps/macos/X.entitlements");
    let id = identity();
    run(Command::new("codesign")
        .args(["--force", "--options", "runtime", "--timestamp", "--sign", &id])
        .arg(app.join("Contents/MacOS/xctl")))?;
    run(Command::new("codesign")
        .args(["--force", "--options", "runtime", "--timestamp", "--entitlements"])
        .arg(&ent)
        .args(["--sign", &id])
        .arg(&app))?;
    run(Command::new("codesign").args(["--verify", "--deep", "--strict", "--verbose=2"]).arg(&app))?;
    Ok(())
}

fn notarize() -> Result<()> {
    let app = app_path();
    let zip = root().join(format!("dist/{APP_NAME}.zip"));
    let _ = fs::remove_file(&zip);
    run(Command::new("ditto").args(["-c", "-k", "--keepParent"]).arg(&app).arg(&zip))?;
    let mut c = Command::new("xcrun");
    c.args(["notarytool", "submit"]).arg(&zip).arg("--wait");
    if let Ok(profile) = std::env::var("X_NOTARY_PROFILE") {
        c.args(["--keychain-profile", &profile]);
    } else if let (Ok(key), Ok(kid), Ok(iss)) = (
        std::env::var("APP_STORE_CONNECT_KEY_PATH"),
        std::env::var("APP_STORE_CONNECT_API_KEY_ID"),
        std::env::var("APP_STORE_CONNECT_ISSUER_ID"),
    ) {
        // App Store Connect API 키 (우선)
        c.args(["--key", &key, "--key-id", &kid, "--issuer", &iss]);
    } else {
        // 환경 변수의 Apple ID와 앱 전용 암호. 값은 출력하지 않는다.
        let id = std::env::var("APPLE_ID").context("APPLE_ID 또는 X_NOTARY_PROFILE이 필요하다")?;
        let pw = std::env::var("APPLE_ID_PW").context("APPLE_ID_PW가 필요하다")?;
        let team = std::env::var("X_TEAM_ID").unwrap_or_else(|_| "TEAMID0000".into());
        c.args(["--apple-id", &id, "--password", &pw, "--team-id", &team]);
    }
    eprintln!("$ xcrun notarytool submit {} --wait (자격 증명 생략)", zip.display());
    let st = c.status()?;
    if !st.success() {
        bail!("공증 제출 실패");
    }
    run(Command::new("xcrun").args(["stapler", "staple"]).arg(&app))?;
    run(Command::new("spctl").args(["--assess", "--type", "execute", "--verbose"]).arg(&app))?;
    Ok(())
}

fn install() -> Result<()> {
    let app = app_path();
    let dest = PathBuf::from(format!("/Applications/{APP_NAME}.app"));
    let _ = Command::new("pkill").args(["-x", APP_NAME]).status();
    if dest.exists() {
        fs::remove_dir_all(&dest).context("기존 앱 제거 실패")?;
    }
    run(Command::new("ditto").arg(&app).arg(&dest))?;
    eprintln!("설치: {}", dest.display());
    Ok(())
}
