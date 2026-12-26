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

mod licenses;
mod schema;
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
        "schema" => schema::run(&root(), args.iter().any(|a| a == "--check")),
        "licenses" => licenses(&args),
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
                "사용법: cargo xtask <tokens|check-deps|licenses|trace|schema|bindings|build-macos|bundle|sign|notarize|install|dist>"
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
    let public = [
        "x-pal",
        "x-pal-fake",
        "x-pal-macos",
        "x-pal-windows",
        "x-pal-linux",
        "x-pal-sandbox",
        "x-pal-helper",
        "x-helper",
        "x-ipc",
        "x-inputd",
    ];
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
        // 압축 파일의 바이트를 해석하는 코드는 작업 프로세스에만 링크한다 (ADR-003, FR-ARC-070).
        // Quick Look 확장은 App Sandbox 안의 다른 프로세스라 예외다 (FR-ARC-083). 그 크레이트는 확장만 링크한다.
        if !["x-worker", "x-ffi-preview"].contains(&name) && deps.contains(&"x-archive") {
            errors.push(format!("{name} → x-archive: 압축 해석은 격리된 프로세스에서만 한다 (ADR-003)"));
        }
        // 서드파티 코드는 확장 호스트에서만 실행한다 (ADR-005).
        let engine = |d: &&str| *d == "x-exthost" || d.starts_with("wasmtime");
        if !["x-exthost", "x-exthost-bin"].contains(&name) && deps.iter().any(engine) {
            errors.push(format!("{name}: 확장 실행 엔진은 x-exthost 프로세스만 링크한다 (ADR-005)"));
        }
        if deps.contains(&"x-ffi-preview") {
            errors.push(format!("{name} → x-ffi-preview: Quick Look 확장만 링크한다 (ADR-003)"));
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
    if let Some(t) = team() {
        c.env("X_TEAM_ID", t);
    }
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
    run(release_build(&["xctl", "x-worker", "x-exthost-bin", "x-ffi-preview", ROOT_HELPER]).current_dir(&r))?;
    run(swift_build().env("X_RUST_LIB_DIR", target_dir().join("release")))?;
    Ok(())
}

fn app_path() -> PathBuf {
    root().join(format!("dist/{APP_NAME}.app"))
}

/// 앱 번들 안, 본체 옆에 두는 실행 파일. 에이전트는 자기 옆에서 `x-worker`와 `x-exthost`를 찾는다.
const HELPERS: [&str; 4] = ["xctl", "x-worker", "x-exthost", ROOT_HELPER];
/// 특권 헬퍼 (11 §4). 서명 식별자와 launchd 이름은 `dev.x.helper`다.
const ROOT_HELPER: &str = "x-helper";
const ROOT_HELPER_ID: &str = "dev.x.helper";

/// 두 번 눌러 열 수 있는 압축 형식: 확장자, 시스템에 없을 수 있어 선언하는 형식 이름.
/// `x-mod-archive`의 `ASSOCIATIONS`와 같아야 한다 (아래 시험이 확인한다).
const ARCHIVE_TYPES: [(&str, Option<&str>); 17] = [
    ("zip", None),
    ("7z", Some("org.7-zip.7-zip-archive")),
    ("rar", Some("com.rarlab.rar-archive")),
    ("alz", Some("com.estsoft.alz-archive")),
    ("tar", None),
    ("gz", None),
    ("tgz", None),
    ("bz2", None),
    ("tbz", None),
    ("xz", Some("org.tukaani.xz-archive")),
    ("txz", Some("org.tukaani.tar-xz-archive")),
    ("zst", Some("org.facebook.zstandard-archive")),
    ("lz4", Some("org.lz4.lz4-archive")),
    ("lzh", Some("public.archive.lha")),
    ("cab", Some("com.microsoft.cab-archive")),
    ("cpio", None),
    ("arj", Some("com.arj.arj-archive")),
];

/// Finder의 서비스 메뉴 (FR-ARC-080): 셀렉터 이름, [한국어, 영어] 제목, 압축 파일용인가.
/// 셀렉터는 셸의 `ArchiveServices`에 있다.
const SERVICES: [(&str, [&str; 2], bool); 6] = [
    ("archiveSmart", ["X: 알아서 풀기", "X: Smart Extract"], true),
    ("archiveHere", ["X: 여기에 풀기", "X: Extract Here"], true),
    ("archiveTo", ["X: 다음 위치에 풀기…", "X: Extract To…"], true),
    ("archiveBrowse", ["X: 내용 보기", "X: Browse Archive"], true),
    ("archiveQuick", ["X: 바로 압축", "X: Quick Compress"], false),
    ("archiveCustom", ["X: 압축 옵션…", "X: Compress with Options…"], false),
];

/// Info.plist의 문서 형식과 서비스. 기본 앱은 바꾸지 않는다(`Alternate`). 연결은 사용자가 고른다 (FR-ARC-081).
fn archive_plist() -> String {
    let exts: String = ARCHIVE_TYPES.iter().map(|(e, _)| format!("<string>{e}</string>")).collect();
    let types: String = ARCHIVE_TYPES
        .iter()
        .filter_map(|(e, t)| t.map(|t| (e, t)))
        .map(|(e, t)| {
            format!(
                "    <dict><key>UTTypeIdentifier</key><string>{t}</string>\
                 <key>UTTypeConformsTo</key><array><string>public.data</string><string>public.archive</string></array>\
                 <key>UTTypeTagSpecification</key><dict><key>public.filename-extension</key>\
                 <array><string>{e}</string></array></dict></dict>\n"
            )
        })
        .collect();
    let services: String = SERVICES
        .iter()
        .map(|(selector, titles, archive)| {
            let accepts = if *archive { "public.archive" } else { "public.item" };
            format!(
                "    <dict><key>NSMenuItem</key><dict><key>default</key><string>{}</string></dict>\
                 <key>NSMessage</key><string>{selector}</string><key>NSPortName</key><string>{APP_NAME}</string>\
                 <key>NSRequiredContext</key><dict/>\
                 <key>NSSendFileTypes</key><array><string>{accepts}</string></array></dict>\n",
                titles[1]
            )
        })
        .collect();
    format!(
        "  <key>CFBundleDocumentTypes</key>\n  <array><dict>\n    <key>CFBundleTypeName</key><string>Archive</string>\n    \
         <key>CFBundleTypeRole</key><string>Viewer</string>\n    <key>LSHandlerRank</key><string>Alternate</string>\n    \
         <key>CFBundleTypeExtensions</key><array>{exts}</array>\n  </dict></array>\n  \
         <key>UTImportedTypeDeclarations</key>\n  <array>\n{types}  </array>\n  <key>NSServices</key>\n  <array>\n{services}  </array>\n"
    )
}

/// 앱에 넣는 확장 (`Contents/PlugIns`).
struct Extension {
    /// SwiftPM 산출물의 이름이자 번들 이름. 권한은 `apps/macos/<이름>.entitlements`.
    name: &'static str,
    id: &'static str,
    point: &'static str,
    /// Swift의 `@objc(이름)`.
    class: &'static str,
}

const PREVIEW: Extension =
    Extension { name: "XPreview", id: "preview", point: "com.apple.quicklook.preview", class: "XPreviewController" };
const FINDER: Extension =
    Extension { name: "XFinder", id: "finder", point: "com.apple.FinderSync", class: "XFinderSync" };
const EXTENSIONS: [Extension; 2] = [PREVIEW, FINDER];

/// 시스템이 선언해 둔 압축 형식. 나머지는 `ARCHIVE_TYPES`가 선언한다.
const SYSTEM_TYPES: [&str; 8] = [
    "public.zip-archive",
    "public.tar-archive",
    "org.gnu.gnu-zip-archive",
    "org.gnu.gnu-zip-tar-archive",
    "public.bzip2-archive",
    "public.tar-bzip2-archive",
    "public.cpio-archive",
    "com.microsoft.cab",
];

fn extension_plist(e: &Extension) -> String {
    let version = env!("CARGO_PKG_VERSION");
    let strings = |v: &mut dyn Iterator<Item = &str>| v.map(|s| format!("<string>{s}</string>")).collect::<String>();
    let (attributes, extra) = if e.id == PREVIEW.id {
        let types = strings(&mut SYSTEM_TYPES.into_iter().chain(ARCHIVE_TYPES.iter().filter_map(|(_, t)| *t)));
        let a = format!(
            "<key>QLSupportedContentTypes</key><array>{types}</array><key>QLSupportsSearchableItems</key><false/>"
        );
        (a, String::new())
    } else {
        let types = strings(&mut ARCHIVE_TYPES.iter().map(|(e, _)| *e));
        let menu: String = SERVICES
            .iter()
            .map(|(_, [ko, en], archive)| {
                format!("<dict><key>ko</key><string>{ko}</string><key>en</key><string>{en}</string><key>archive</key><{archive}/></dict>")
            })
            .collect();
        let x = format!("  <key>XArchiveTypes</key><array>{types}</array>\n  <key>XMenu</key><array>{menu}</array>\n");
        (String::new(), x)
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>{BUNDLE_ID}.{id}</string>
  <key>CFBundleName</key><string>{name}</string>
  <key>CFBundleDisplayName</key><string>{APP_NAME}</string>
  <key>CFBundleExecutable</key><string>{name}</string>
  <key>CFBundlePackageType</key><string>XPC!</string>
  <key>CFBundleShortVersionString</key><string>{version}</string>
  <key>CFBundleVersion</key><string>{version}</string>
  <key>CFBundleDevelopmentRegion</key><string>ko</string>
  <key>CFBundleLocalizations</key><array><string>ko</string><string>en</string></array>
  <key>LSMinimumSystemVersion</key><string>{MACOS_MIN}</string>
  <key>LSUIElement</key><true/>
  <key>NSExtension</key>
  <dict>
    <key>NSExtensionAttributes</key><dict>{attributes}</dict>
    <key>NSExtensionPointIdentifier</key><string>{point}</string>
    <key>NSExtensionPrincipalClass</key><string>{class}</string>
  </dict>
{extra}</dict>
</plist>
"#,
        id = e.id,
        name = e.name,
        point = e.point,
        class = e.class,
    )
}

/// SwiftPM이 만든 실행 파일을 `.appex`로 묶는다. Xcode 없이도 같은 구조가 된다.
/// 실행 파일을 번들로 옮기고 디버그 정보를 뺀다. 거기에는 빌드한 사람의 사용자 이름이 든 경로가 있다.
/// 원본은 빌드 폴더에 그대로 남아 크래시 기록을 풀 때 쓴다.
fn copy_stripped(from: &Path, to: &Path) -> Result<()> {
    fs::copy(from, to)?;
    // 앱 번들은 macOS에서만 만든다. 다른 OS에서는 구조만 시험한다.
    if cfg!(target_os = "macos") {
        run(Command::new("strip").arg("-S").arg(to))?;
    }
    Ok(())
}

fn bundle_extension(e: &Extension, swift_bin: &Path, plugins: &Path) -> Result<PathBuf> {
    let appex = plugins.join(format!("{}.appex", e.name));
    let macos = appex.join("Contents/MacOS");
    fs::create_dir_all(&macos)?;
    copy_stripped(&swift_bin.join(e.name), &macos.join(e.name))?;
    fs::write(appex.join("Contents/Info.plist"), extension_plist(e))?;
    Ok(appex)
}

/// 고지 파일 이름. 에이전트의 `settings.notices.show`가 같은 이름을 찾는다.
const NOTICES: &str = "THIRD-PARTY-NOTICES.txt";
const MACOS_TARGET: &str = "aarch64-apple-darwin";

/// `--check`면 정책만 대조하고, 아니면 고지문도 만든다. 대상 OS는 `--target`, 쓸 파일은 `--out`.
fn licenses(args: &[String]) -> Result<()> {
    licenses::check(&cargo(), &root())?;
    if args.iter().any(|a| a == "--check") {
        return Ok(());
    }
    let after = |name: &str| args.iter().skip_while(|a| *a != name).nth(1);
    let target = after("--target").map_or(MACOS_TARGET, String::as_str);
    let (text, without) = licenses::notices(&cargo(), &root(), target)?;
    match after("--out") {
        Some(p) => fs::write(p, text)?,
        None => println!("{text}"),
    }
    eprintln!("라이선스 전문이 크레이트에 없는 것 {}개: {}", without.len(), without.join(", "));
    Ok(())
}

fn bundle() -> Result<()> {
    let app = app_path();
    let _ = fs::remove_dir_all(&app);
    let macos = app.join("Contents/MacOS");
    let res = app.join("Contents/Resources");
    let agents = app.join("Contents/Library/LaunchAgents");
    let daemons = app.join("Contents/Library/LaunchDaemons");
    fs::create_dir_all(&macos)?;
    fs::create_dir_all(&res)?;
    fs::create_dir_all(&agents)?;
    fs::create_dir_all(&daemons)?;
    let swift_bin = output(swift_build().arg("--show-bin-path"))?;
    let swift_bin = PathBuf::from(swift_bin.trim());
    copy_stripped(&swift_bin.join("XShell"), &macos.join(APP_NAME))?;
    for helper in HELPERS {
        copy_stripped(&target_dir().join("release").join(helper), &macos.join(helper))?;
    }
    for e in &EXTENSIONS {
        bundle_extension(e, &swift_bin, &app.join("Contents/PlugIns"))?;
    }
    let version = env!("CARGO_PKG_VERSION");
    let archive = archive_plist();
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>
  <key>CFBundleName</key><string>{APP_NAME}</string>
  <key>CFBundleDisplayName</key><string>{APP_NAME}</string>
  <key>CFBundleExecutable</key><string>{APP_NAME}</string>
  <key>CFBundleIconFile</key><string>X</string>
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
{archive}</dict>
</plist>
"#
    );
    fs::write(app.join("Contents/Info.plist"), plist)?;
    licenses::check(&cargo(), &root())?;
    fs::write(res.join(NOTICES), licenses::notices(&cargo(), &root(), MACOS_TARGET)?.0)?;
    // 서비스 메뉴의 제목은 앱 언어를 따른다.
    for (lang, column) in [("ko", 0), ("en", 1)] {
        let dir = res.join(format!("{lang}.lproj"));
        fs::create_dir_all(&dir)?;
        let lines: String =
            SERVICES.iter().map(|(_, titles, _)| format!("\"{}\" = \"{}\";\n", titles[1], titles[column])).collect();
        fs::write(dir.join("ServicesMenu.strings"), lines)?;
    }
    fs::copy(root().join("design/icons/X.icns"), res.join("X.icns"))?;
    let agent = agent_plist();
    fs::write(agents.join(format!("{BUNDLE_ID}.plist")), agent)?;
    fs::write(daemons.join(format!("{ROOT_HELPER_ID}.plist")), daemon_plist())?;
    fs::write(app.join("Contents/PkgInfo"), "APPL????")?;
    eprintln!("번들: {}", app.display());
    Ok(())
}

/// 크래시 재시작용 LaunchAgent (07 §3.3: launchd KeepAlive). SMAppService.agent로 등록한다.
/// `KeepAlive`는 `RunAtLoad`를 암시하므로 `AfterInitialDemand`가 있어야 로그인할 때 저절로 켜지지 않는다.
/// 로그인 시 실행은 사용자가 끌 수 있는 `SMAppService.mainApp`이 맡는다 (FR-SET-007).
fn agent_plist() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{BUNDLE_ID}</string>
  <key>BundleProgram</key><string>Contents/MacOS/{APP_NAME}</string>
  <key>AssociatedBundleIdentifiers</key><array><string>{BUNDLE_ID}</string></array>
  <key>RunAtLoad</key><false/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/><key>AfterInitialDemand</key><true/></dict>
  <key>ProcessType</key><string>Interactive</string>
  <key>ThrottleInterval</key><integer>1</integer>
</dict>
</plist>
"#
    )
}

/// 특권 헬퍼의 LaunchDaemon. 요청이 올 때, 부팅할 때, 한 시간마다(임대 점검) 잠깐 뜬다 (11 §4.1 규칙 7).
fn daemon_plist() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{ROOT_HELPER_ID}</string>
  <key>BundleProgram</key><string>Contents/MacOS/{ROOT_HELPER}</string>
  <key>AssociatedBundleIdentifiers</key><array><string>{BUNDLE_ID}</string></array>
  <key>MachServices</key><dict><key>{ROOT_HELPER_ID}</key><true/></dict>
  <key>RunAtLoad</key><true/>
  <key>StartInterval</key><integer>3600</integer>
  <key>ProcessType</key><string>Background</string>
</dict>
</plist>
"#
    )
}

/// 서명 인증서의 이름. 저장소에 적지 않고 환경 변수나 키체인에서 찾는다.
fn identity() -> Result<String> {
    if let Ok(v) = std::env::var("X_SIGN_IDENTITY") {
        return Ok(v);
    }
    let list = output(Command::new("security").args(["find-identity", "-v", "-p", "codesigning"]))?;
    let name = list.lines().filter_map(|l| l.split('"').nth(1)).find(|n| n.starts_with("Developer ID Application"));
    name.map(String::from).context("Developer ID Application 인증서가 없다. X_SIGN_IDENTITY로 정할 수 있다")
}

/// 인증서 이름 끝의 괄호에 있는 팀 ID. 헬퍼와 앱이 서로를 확인하는 데 쓴다.
fn team() -> Option<String> {
    std::env::var("X_TEAM_ID").ok().or_else(|| {
        let id = identity().ok()?;
        Some(id.rsplit_once('(')?.1.trim_end_matches(')').to_string())
    })
}

fn sign() -> Result<()> {
    let r = root();
    let app = app_path();
    let ent = r.join("apps/macos/X.entitlements");
    let id = identity()?;
    for helper in HELPERS {
        // 식별자를 정해 두지 않으면 파일 이름이 된다. X와 헬퍼는 서로의 식별자를 확인한다.
        let name = if helper == ROOT_HELPER { ROOT_HELPER_ID } else { helper };
        run(Command::new("codesign")
            .args(["--force", "--options", "runtime", "--timestamp", "--identifier", name, "--sign", &id])
            .arg(app.join("Contents/MacOS").join(helper)))?;
    }
    // 안쪽부터 서명한다. 확장은 App Sandbox가 없으면 시스템이 띄우지 않는다.
    for e in &EXTENSIONS {
        run(Command::new("codesign")
            .args(["--force", "--options", "runtime", "--timestamp", "--entitlements"])
            .arg(r.join(format!("apps/macos/{}.entitlements", e.name)))
            .args(["--sign", &id])
            .arg(app.join(format!("Contents/PlugIns/{}.appex", e.name))))?;
    }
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
        let team = team().context("X_TEAM_ID가 필요하다")?;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 선언한 문서 형식과 서비스가 모듈·셸과 맞고, plist로 읽힌다.
    /// 로그인할 때 켜는 것은 사용자가 끌 수 있는 로그인 항목뿐이고, LaunchAgent는 크래시만 되살린다.
    #[test]
    fn fr_set_007_launch_agent_does_not_start_at_login() {
        let p = agent_plist();
        assert!(p.contains("<key>RunAtLoad</key><false/>"));
        assert!(p.contains("<key>SuccessfulExit</key><false/><key>AfterInitialDemand</key><true/>"));
    }

    #[test]
    fn fr_arc_080_081_document_types_and_services() {
        let module = fs::read_to_string(root().join("crates/x-mod-archive/src/commands.rs")).unwrap();
        let list = module.split("pub const ASSOCIATIONS").nth(1).unwrap();
        let list = &list[list.find("= [").unwrap()..list.find("];").unwrap()];
        let mine: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
        assert_eq!(mine, ARCHIVE_TYPES.map(|(e, _)| e));

        let shell = fs::read_to_string(root().join("apps/macos/Sources/XShell/ArchiveFiles.swift")).unwrap();
        for (selector, ..) in SERVICES {
            assert!(shell.contains(&format!("func {selector}(")), "{selector}");
        }

        let plist = format!("<plist version=\"1.0\"><dict>{}</dict></plist>", archive_plist());
        if cfg!(target_os = "macos") {
            use std::io::Write;
            let mut p = Command::new("plutil");
            p.args(["-convert", "json", "-o", "-", "-"]);
            let mut c = p.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
            c.stdin.take().unwrap().write_all(plist.as_bytes()).unwrap();
            let v: Value = serde_json::from_slice(&c.wait_with_output().unwrap().stdout).unwrap();
            assert_eq!(v["NSServices"].as_array().unwrap().len(), SERVICES.len());
            assert_eq!(v["CFBundleDocumentTypes"][0]["LSHandlerRank"], "Alternate");
            assert_eq!(v["CFBundleDocumentTypes"][0]["CFBundleTypeExtensions"].as_array().unwrap().len(), 17);
        }
    }

    /// 확장 번들의 구조와 Info.plist, 권한. 실제 등록과 실행은 서명한 앱을 설치해야 확인된다.
    #[test]
    fn fr_arc_080_083_extension_bundles_are_well_formed() {
        let t = std::env::temp_dir().join(format!("x-appex-{}", std::process::id()));
        fs::create_dir_all(&t).unwrap();
        for e in &EXTENSIONS {
            fs::write(t.join(e.name), b"binary").unwrap();
            let appex = bundle_extension(e, &t, &t.join("PlugIns")).unwrap();
            assert!(appex.join("Contents/MacOS").join(e.name).exists());
            let src = root().join("apps/macos");
            let swift: String = fs::read_dir(src.join("Sources").join(e.name))
                .unwrap()
                .map(|f| fs::read_to_string(f.unwrap().path()).unwrap())
                .collect();
            assert!(swift.contains(&format!("@objc({})", e.class)));
            if !cfg!(target_os = "macos") {
                continue;
            }
            let json = |p: &Path| -> Value {
                let o = Command::new("plutil").args(["-convert", "json", "-o", "-"]).arg(p).output().unwrap();
                serde_json::from_slice(&o.stdout).unwrap()
            };
            let v = json(&appex.join("Contents/Info.plist"));
            assert_eq!(v["CFBundlePackageType"], "XPC!");
            assert!(v["CFBundleIdentifier"].as_str().unwrap().starts_with(&format!("{BUNDLE_ID}.")));
            assert_eq!(v["NSExtension"]["NSExtensionPointIdentifier"], e.point);
            assert_eq!(json(&src.join(format!("{}.entitlements", e.name)))["com.apple.security.app-sandbox"], true);
            if e.id == FINDER.id {
                assert_eq!(v["XMenu"].as_array().unwrap().len(), SERVICES.len());
                assert_eq!(v["XArchiveTypes"].as_array().unwrap().len(), ARCHIVE_TYPES.len());
            } else {
                let types = &v["NSExtension"]["NSExtensionAttributes"]["QLSupportedContentTypes"];
                assert!(types.as_array().unwrap().iter().any(|t| t == "public.zip-archive"));
            }
        }
        fs::remove_dir_all(&t).unwrap();
    }
}
