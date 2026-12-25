//! 09-data-config, FR-SET-065..077.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use toml::Value;
use x_config::*;

fn defaults() -> toml::Table {
    toml::from_str(
        r#"
[settings]
language = "ko"

[window]
enabled = true
gap = 8
ratio = 0.5
ignore = []

[window.snap]
cycle = ["1/2", "2/3"]

[window.quirk]

[command]
chord_timeout_ms = 1500
"#,
    )
    .unwrap()
}

fn store(root: &std::path::Path) -> ConfigStore {
    let mut ranges = HashMap::new();
    ranges.insert("command.chord_timeout_ms".to_string(), (500.0, 5000.0));
    ConfigStore::new(Dirs::with_root(root), defaults(), "macos")
        .with_ranges(ranges)
        .with_open_prefixes(&["input.scheme"])
}

fn write(root: &std::path::Path, f: &str, s: &str) {
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(root.join("config").join(f), s).unwrap();
}

#[test]
fn precedence_and_explain() {
    let t = tempfile::tempdir().unwrap();
    write(t.path(), "config.toml", "[window]\ngap = 12\n\n[os.macos.window]\ngap = 16\n[os.windows.window]\ngap = 4\n");
    write(t.path(), "local.toml", "[window]\nratio = 0.6\n");
    let s = store(t.path());
    s.reload();
    assert_eq!(s.get("window.gap"), Some(Value::Integer(16)), "macOS 덮어쓰기가 config.toml보다 우선");
    assert_eq!(s.get("window.ratio"), Some(Value::Float(0.6)));
    assert_eq!(s.get("settings.language"), Some(Value::String("ko".into())));

    let e = s.get_explain("window.gap").unwrap();
    assert_eq!(e.source, Source::OsOverride);
    assert_eq!(e.default, Some(Value::Integer(8)));
    let srcs: Vec<_> = e.layers.iter().map(|l| l.source).collect();
    assert_eq!(srcs, vec![Source::Default, Source::File, Source::OsOverride]);
    assert_eq!(e.layers[1].line, Some(2));
    assert_eq!(e.layers[2].line, Some(5));
    assert_eq!(s.get_explain("window.ratio").unwrap().source, Source::Local);
    assert_eq!(s.get_explain("window.enabled").unwrap().source, Source::Default);

    // 세션 덮어쓰기가 최우선
    let ch = s.session_set("window.gap", Value::Integer(20)).unwrap();
    assert_eq!(ch.sections, vec!["window".to_string()]);
    assert_eq!(s.get_explain("window.gap").unwrap().source, Source::Session);
    s.session_clear("window.gap");
    assert_eq!(s.get("window.gap"), Some(Value::Integer(16)));
    assert!(s.issues().is_empty(), "{:?}", s.issues());
}

#[test]
fn local_over_config() {
    let t = tempfile::tempdir().unwrap();
    write(t.path(), "config.toml", "[window]\ngap = 12\n");
    write(t.path(), "local.toml", "[window]\ngap = 3\n");
    let s = store(t.path());
    s.reload();
    assert_eq!(s.get("window.gap"), Some(Value::Integer(3)));
    assert_eq!(s.effective("window").get("gap"), Some(&Value::Integer(3)));
}

#[test]
fn syntax_error_uses_last_good() {
    let t = tempfile::tempdir().unwrap();
    write(t.path(), "config.toml", "[window]\ngap = 12\n");
    let s = store(t.path());
    s.reload();
    write(t.path(), "config.toml", "[window]\ngap = 12\nbroken = = \n");
    let ch = s.reload();
    assert!(ch.sections.is_empty());
    assert_eq!(s.get("window.gap"), Some(Value::Integer(12)), "마지막 정상본으로 동작");
    let issue = s.issues().into_iter().find(|i| matches!(i.kind, IssueKind::Syntax { .. })).unwrap();
    assert_eq!(issue.kind, IssueKind::Syntax { used_last_good: true });
    assert_eq!(issue.line, Some(3));
    assert!(issue.file.unwrap().ends_with("config.toml"));
    // 문법 오류 파일은 고쳐 쓰지 않는다
    assert!(matches!(s.set("window.gap", "1", Target::Config), Err(ConfigError::Edit { .. })));
}

#[test]
fn type_and_range_errors_fall_back_to_default() {
    let t = tempfile::tempdir().unwrap();
    write(t.path(), "config.toml", "[window]\ngap = \"wide\"\nratio = 1\n\n[command]\nchord_timeout_ms = 99\n");
    let s = store(t.path());
    s.reload();
    assert_eq!(s.get("window.gap"), Some(Value::Integer(8)));
    assert_eq!(s.get("window.ratio"), Some(Value::Float(1.0)), "정수는 실수 자리에 받는다");
    assert_eq!(s.get("command.chord_timeout_ms"), Some(Value::Integer(1500)));
    let issues = s.issues();
    let ty = issues.iter().find(|i| i.key.as_deref() == Some("window.gap")).unwrap();
    assert_eq!(ty.kind, IssueKind::Type { expected: "integer".into(), found: "string".into() });
    assert_eq!(ty.line, Some(2));
    assert_eq!(ty.message.key, "config.issue.type");
    let rg = issues.iter().find(|i| i.key.as_deref() == Some("command.chord_timeout_ms")).unwrap();
    assert!(matches!(rg.kind, IssueKind::Range { .. }));
    assert_eq!(rg.line, Some(6));
    // 쓰기도 검증한다
    assert!(matches!(s.set("window.gap", "\"x\"", Target::Config), Err(ConfigError::Invalid { .. })));
    assert!(matches!(s.set("command.chord_timeout_ms", "10", Target::Config), Err(ConfigError::Invalid { .. })));
}

#[test]
fn unknown_key_suggestion() {
    let t = tempfile::tempdir().unwrap();
    write(
        t.path(),
        "config.toml",
        "[window]\ngpa = 3\n\n[window.quirk]\n\"com.app\" = { x = 1 }\n\n[input.scheme.dubeolsik]\na = 1\n",
    );
    let s = store(t.path());
    s.reload();
    let issues = s.issues();
    assert_eq!(issues.len(), 2, "{issues:?}");
    let w = issues.iter().find(|i| i.key.as_deref() == Some("window.gpa")).unwrap();
    assert_eq!(w.severity, Severity::Warning);
    assert_eq!(w.kind, IssueKind::UnknownKey { suggestion: Some("window.gap".into()) });
    assert_eq!(w.line, Some(2));
    // 열린 표(window.quirk: 빈 기본값, input.scheme: 등록)는 경고하지 않음. input 자체는 모르는 최상위 구획.
    assert!(issues.iter().any(|i| i.key.as_deref() == Some("input")));
    // 모르는 키는 지우지 않는다
    assert_eq!(s.get("window.gpa"), Some(Value::Integer(3)));
    assert_eq!(s.check(), issues);
}

#[test]
fn set_preserves_comments_and_is_deterministic() {
    let t = tempfile::tempdir().unwrap();
    let src =
        "# 내 설정\nschema = 1\n\n[window]\n# 간격\ngap = 8 # px\nignore = [\"a\"]\n\n[settings]\nlanguage = \"ko\"\n";
    write(t.path(), "config.toml", src);
    let s = store(t.path());
    s.reload();
    let ch = s.set("window.gap", "12", Target::Config).unwrap();
    assert_eq!(ch.sections, vec!["window".to_string()]);
    let path = t.path().join("config/config.toml");
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(after, src.replace("gap = 8 # px", "gap = 12 # px"));
    assert_eq!(s.get("window.gap"), Some(Value::Integer(12)));

    // 새 구획과 키
    s.set("window.snap.cycle", "[\"1/3\"]", Target::Config).unwrap();
    s.set("settings.language", "en", Target::Config).unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(after.contains("language = \"en\""), "{after}");
    assert!(after.contains("[window.snap]\ncycle = [\"1/3\"]"), "{after}");
    assert!(after.starts_with("# 내 설정\n"));

    // 같은 값 다시 쓰기는 파일을 바꾸지 않는다 (FR-SET-076)
    let backups = s.backups().len();
    s.set("window.gap", "12", Target::Config).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
    assert_eq!(s.backups().len(), backups);

    // 이 기기에만
    s.set("window.gap", "2", Target::Local).unwrap();
    assert_eq!(s.get_explain("window.gap").unwrap().source, Source::Local);
    assert!(std::fs::read_to_string(t.path().join("config/local.toml")).unwrap().contains("gap = 2"));

    // 초기화
    s.reset_key("window.gap", Target::Local).unwrap();
    s.reset_key("window.gap", Target::Config).unwrap();
    assert_eq!(s.get_explain("window.gap").unwrap().source, Source::Default);
    s.reset_section("settings", Target::Config).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("[settings]"));
}

#[test]
fn backup_rotation() {
    let t = tempfile::tempdir().unwrap();
    write(t.path(), "config.toml", "[window]\ngap = 0\n");
    let s = store(t.path()).with_history(HistoryPolicy { max_count: 3, max_days: 90 });
    s.reload();
    for i in 1..=6 {
        s.set("window.gap", &i.to_string(), Target::Config).unwrap();
    }
    let b = s.backups();
    assert_eq!(b.len(), 3);
    // 가장 최근 백업은 바로 이전 내용(gap = 5)
    assert_eq!(std::fs::read_to_string(&b[2].path).unwrap(), "[window]\ngap = 5\n");
    assert_eq!(b[2].file, "config.toml");
    // 기간 초과는 지운다
    let dir = t.path().join("data/config-history");
    let far_future = b[2].taken_at_ms + 91 * 86_400_000;
    assert_eq!(prune(&dir, HistoryPolicy { max_count: 0, max_days: 90 }, far_future), 3);
    assert!(list_backups(&dir).is_empty());
}

#[test]
fn keymap_and_commands_with_os_override() {
    let t = tempfile::tempdir().unwrap();
    write(
        t.path(),
        "keymap.toml",
        "schema = 1\n[bindings]\n\"window.snap.left-half\" = \"Mod+Left\"\n[os.macos.bindings]\n\"launcher.palette.toggle\" = \"Cmd+Space\"\n",
    );
    write(t.path(), "commands.toml", "[[preset]]\nname = \"awake-2h\"\n");
    let s = store(t.path());
    let ch = s.reload();
    assert!(ch.sections.contains(&KEYMAP_SECTION.to_string()));
    let km = s.keymap();
    let b = km["bindings"].as_table().unwrap();
    assert_eq!(b.len(), 2);
    assert!(km.get("os").is_none());
    assert_eq!(s.commands()["preset"].as_array().unwrap().len(), 1);
}

#[test]
fn newer_schema_is_read_only() {
    let t = tempfile::tempdir().unwrap();
    write(t.path(), "config.toml", "schema = 9\n[window]\ngap = 3\n");
    let s = store(t.path());
    s.reload();
    assert_eq!(s.get("window.gap"), Some(Value::Integer(3)));
    assert!(s.issues().iter().any(|i| matches!(i.kind, IssueKind::NewerSchema { found: 9, .. })));
    assert!(s.set("window.gap", "4", Target::Config).is_err());
}

#[test]
fn schema_json_has_types_and_ranges() {
    let t = tempfile::tempdir().unwrap();
    let s = store(t.path());
    let j = s.schema_json();
    let p = &j["properties"];
    assert_eq!(p["window"]["properties"]["gap"]["type"], "integer");
    assert_eq!(p["window"]["properties"]["gap"]["default"], 8);
    assert_eq!(p["window"]["properties"]["ratio"]["type"], "number");
    assert_eq!(p["command"]["properties"]["chord_timeout_ms"]["minimum"], 500.0);
    assert_eq!(p["window"]["properties"]["snap"]["properties"]["cycle"]["items"]["type"], "string");
}

#[test]
fn watch_reloads_and_ignores_own_writes() {
    let t = tempfile::tempdir().unwrap();
    write(t.path(), "config.toml", "[window]\ngap = 1\n");
    let s = Arc::new(store(t.path()));
    s.reload();
    let (tx, rx) = std::sync::mpsc::channel();
    let _w = s.watch(move |c| tx.send(c).unwrap()).unwrap();
    std::thread::sleep(Duration::from_millis(300));

    // 자기 쓰기는 콜백을 부르지 않는다
    s.set("window.gap", "2", Target::Config).unwrap();
    assert!(rx.recv_timeout(Duration::from_millis(1500)).is_err(), "자기 쓰기로 콜백이 불림");

    // 외부 편집
    write(t.path(), "config.toml", "[window]\ngap = 5\n[settings]\nlanguage = \"en\"\n");
    let ch = rx.recv_timeout(Duration::from_secs(5)).expect("외부 변경 알림");
    assert_eq!(ch.sections, vec!["settings".to_string(), "window".to_string()]);
    assert_eq!(s.get("window.gap"), Some(Value::Integer(5)));
}

/// FR-SET-021, 067, 068: 계기가 붙은 백업은 전체를 담고, 되돌리면 디렉터리가 바이트 단위로 같아진다.
#[test]
fn fr_set_021_068_restore_is_byte_identical() {
    let t = tempfile::tempdir().unwrap();
    let s = store(t.path());
    let dir = s.dirs().config.clone();
    let snap = |d: &std::path::Path| x_config::read_set(d).unwrap();
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    std::fs::write(dir.join("config.toml"), "# 주석\n\n[settings]\n").unwrap();
    std::fs::write(dir.join("scripts/a.sh"), "#!/bin/sh\n").unwrap();
    s.reload();
    let before = snap(&dir);

    let item = |file: &str, src: &str| x_config::plan(file, &s.file_table(file), &toml::from_str(src).unwrap());
    let mut plan = item("snippets.toml", "[[snippet]]\nname = \"인사\"\ntext = \"안녕\"\n");
    plan.extend(item("keymap.toml", "[bindings]\n\"window.snap.left-half\" = \"Ctrl+Alt+H\"\n"));
    let (_, undo) = s.apply_plan(&plan, "import").unwrap();
    assert_eq!(snap(&dir).len(), 4);
    let p = s.restore_points();
    assert_eq!((p[0].id.as_str(), p[0].reason.as_deref()), (undo.as_str(), Some("import")));
    assert!(!s.restore_diff(&undo, None).unwrap().is_empty());

    s.restore(&undo, None).unwrap();
    assert_eq!(snap(&dir), before);
    // 되돌리기 자체도 되돌릴 수 있고, 파일 하나만 고를 수도 있다.
    let redo = s.restore_points().into_iter().find(|p| p.reason.as_deref() == Some("restore")).unwrap();
    s.restore(&redo.id, Some("snippets.toml")).unwrap();
    assert!(dir.join("snippets.toml").exists() && !dir.join("keymap.toml").exists());
    assert!(s.restore("../../etc@import", None).is_err());
    assert!(s.restore(&redo.id, Some("none.toml")).is_err());
}

/// FR-SET-067: 계기 백업은 개수 한도에 걸리지 않고 기간으로만 지운다.
#[test]
fn fr_set_067_points_survive_count_limit() {
    let t = tempfile::tempdir().unwrap();
    let s = store(t.path()).with_history(HistoryPolicy { max_count: 1, max_days: 90 });
    std::fs::create_dir_all(&s.dirs().config).unwrap();
    std::fs::write(s.dirs().config.join("config.toml"), "schema = 1\n").unwrap();
    for _ in 0..3 {
        s.snapshot("reset").unwrap();
    }
    let h = s.dirs().config_history();
    prune(&h, HistoryPolicy { max_count: 1, max_days: 90 }, i64::MAX / 4);
    assert_eq!(s.restore_points().len(), 3);
    assert_eq!(x_config::prune_points(&h, 90, i64::MAX / 4), 3);
}

/// 하나라도 쓸 수 없으면 아무 파일도 바꾸지 않는다. 디렉터리 밖 이름은 거절한다.
#[test]
fn apply_plan_is_all_or_nothing() {
    let t = tempfile::tempdir().unwrap();
    let s = store(t.path());
    std::fs::create_dir_all(&s.dirs().config).unwrap();
    std::fs::write(s.dirs().config.join("keymap.toml"), "[bindings\n").unwrap();
    let src: toml::Table = toml::from_str("[bindings]\na = \"b\"\n").unwrap();
    let mut p = x_config::plan("commands.toml", &toml::Table::new(), &src);
    p.extend(x_config::plan("keymap.toml", &toml::Table::new(), &src));
    assert!(s.apply_plan(&p, "import").is_err());
    assert!(!s.dirs().config.join("commands.toml").exists());
    let out = x_config::plan("../evil.toml", &toml::Table::new(), &src);
    assert!(s.apply_plan(&out, "import").is_err());
}

/// FR-SET-078: 충돌 사본을 찾고, 고른 쪽만 남긴다.
#[test]
fn fr_set_078_conflict_copy_is_resolved() {
    let t = tempfile::tempdir().unwrap();
    let s = store(t.path());
    let d = s.dirs().config.clone();
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("keymap.toml"), "[bindings]\na = \"1\"\n").unwrap();
    std::fs::write(d.join("keymap 2.toml"), "[bindings]\na = \"2\"\n").unwrap();
    assert_eq!(s.conflict_copies(), [("keymap 2.toml".to_string(), "keymap.toml".to_string())]);
    s.resolve_conflict("keymap 2.toml", true).unwrap();
    assert!(std::fs::read_to_string(d.join("keymap.toml")).unwrap().contains("\"2\""));
    assert!(s.conflict_copies().is_empty());
}

fn layer(id: &str, set: &str) -> ProfileLayer {
    ProfileLayer { id: id.into(), name: id.to_uppercase(), set: toml::from_str(set).unwrap() }
}

#[test]
fn fr_ctx_043_045_profiles_override_files_and_are_explained() {
    let t = tempfile::tempdir().unwrap();
    write(t.path(), "config.toml", "[window]\ngap = 12\nratio = 0.4\n");
    let s = store(t.path());
    s.reload();
    let (low, high) = (layer("low", "[window]\ngap = 1\nratio = 0.1\n"), layer("high", "[window]\ngap = 2\n"));
    let ch = s.set_profiles(vec![low.clone(), high]);
    assert_eq!(ch.sections, ["window"]);
    assert_eq!((s.get("window.gap"), s.get("window.ratio")), (Some(Value::Integer(2)), Some(Value::Float(0.1))));
    let e = s.get_explain("window.gap").unwrap();
    assert_eq!(e.source, Source::Profile);
    let who: Vec<_> = e.layers.iter().filter_map(|l| l.profile.clone()).map(|p| p.1).collect();
    assert_eq!(who, ["LOW", "HIGH"]);
    // "지금만 바꾸기"가 프로필보다 앞선다.
    s.session_set("window.gap", Value::Integer(9)).unwrap();
    assert_eq!(s.get("window.gap"), Some(Value::Integer(9)));
    s.session_clear("window.gap");
    // 하나를 끄면 그 프로필의 키만 돌아간다.
    s.set_profiles(vec![low]);
    assert_eq!((s.get("window.gap"), s.get("window.ratio")), (Some(Value::Integer(1)), Some(Value::Float(0.1))));
    assert_eq!(s.set_profiles(vec![]).sections, ["window"]);
    assert_eq!(s.get("window.gap"), Some(Value::Integer(12)));
    assert!(s.set_profiles(vec![]).sections.is_empty());
}

#[test]
fn fr_ctx_046_protected_bad_and_unknown_profile_keys_are_skipped() {
    let t = tempfile::tempdir().unwrap();
    let s = store(t.path()).with_protected(&["settings"]);
    s.reload();
    s.set_profiles(vec![layer(
        "p",
        "[settings]\nlanguage = \"en\"\n[window]\ngap = \"넓게\"\nmystery = 1\nratio = 0.9\n",
    )]);
    assert_eq!(s.get("settings.language"), Some(Value::String("ko".into())));
    assert_eq!((s.get("window.gap"), s.get("window.ratio")), (Some(Value::Integer(8)), Some(Value::Float(0.9))));
    let kinds = s.issues();
    assert!(kinds.iter().any(|i| matches!(&i.kind, IssueKind::Protected { profile } if profile == "P")));
    assert!(kinds.iter().any(|i| matches!(i.kind, IssueKind::Type { .. })));
}

#[test]
fn fr_ctx_050_profile_replaces_shortcuts() {
    let t = tempfile::tempdir().unwrap();
    write(t.path(), "keymap.toml", "[bindings]\n\"a.b.c\" = \"Ctrl+A\"\n\"a.b.d\" = \"Ctrl+D\"\n");
    let s = store(t.path());
    s.reload();
    let ch = s.set_profiles(vec![layer("p", "[keymap.bindings]\n\"a.b.c\" = \"Ctrl+Z\"\n")]);
    assert_eq!(ch.sections, [KEYMAP_SECTION]);
    let b = s.keymap()["bindings"].clone();
    assert_eq!((b["a.b.c"].as_str(), b["a.b.d"].as_str()), (Some("Ctrl+Z"), Some("Ctrl+D")));
    s.set_profiles(vec![]);
    assert_eq!(s.keymap()["bindings"]["a.b.c"].as_str(), Some("Ctrl+A"));
}

#[test]
fn fr_ctx_055_broken_rules_file_keeps_the_last_good_one() {
    let t = tempfile::tempdir().unwrap();
    write(t.path(), "rules.toml", "[[rule]]\nid = \"a\"\n");
    let s = store(t.path());
    s.reload();
    assert!(s.rules().contains_key("rule"));
    write(t.path(), "rules.toml", "[[rule]\n");
    s.reload();
    assert!(s.rules().contains_key("rule"));
    assert!(s.issues().iter().any(|i| matches!(i.kind, IssueKind::Syntax { used_last_good: true })));
    write(t.path(), "rules.toml", "[[rule]]\nid = \"b\"\n");
    assert_eq!(s.reload().sections, [RULES_SECTION]);
    let ch = s.edit(ConfigFile::Rules, |d| {
        d["rule"][0]["id"] = toml_edit::value("c");
        Ok(true)
    });
    assert_eq!(ch.unwrap().sections, [RULES_SECTION]);
    assert_eq!(s.rules()["rule"][0]["id"].as_str(), Some("c"));
}

/// 설정 파일을 다른 곳(dotfiles 저장소)에 두고 링크를 걸어 쓰면 링크는 그대로 두고 그 파일을 고친다.
#[cfg(unix)]
#[test]
fn fr_set_075_writing_keeps_symbolic_links() {
    use std::os::unix::fs::symlink;
    let t = tempfile::tempdir().unwrap();
    let real = t.path().join("dotfiles");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::create_dir_all(t.path().join("config")).unwrap();
    std::fs::write(real.join("x.toml"), "[window]\ngap = 12 # 메모\n").unwrap();
    let link = t.path().join("config/config.toml");
    // 상대 경로 링크를 두 번 거친다.
    symlink("x.toml", real.join("mid.toml")).unwrap();
    symlink("../dotfiles/mid.toml", &link).unwrap();
    let s = store(t.path());
    s.reload();
    s.set("window.gap", "3", Target::Config).unwrap();
    assert!(link.symlink_metadata().unwrap().is_symlink());
    assert!(real.join("mid.toml").symlink_metadata().unwrap().is_symlink());
    let text = std::fs::read_to_string(real.join("x.toml")).unwrap();
    assert!(text.contains("gap = 3") && text.contains("# 메모"), "{text}");
    // 고리는 오류로 끝난다.
    symlink("b", t.path().join("a")).unwrap();
    symlink("a", t.path().join("b")).unwrap();
    let _ = atomic_write(&t.path().join("a"), b"x");
}

#[test]
fn fr_set_069_new_files_never_overwrite() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("sub/x.xbundle");
    assert_eq!(write_new(&p, b"1").unwrap(), p);
    let second = write_new(&p, b"2").unwrap();
    assert_eq!(second.file_name().unwrap(), "x 2.xbundle");
    assert_eq!((std::fs::read(&p).unwrap(), std::fs::read(&second).unwrap()), (b"1".to_vec(), b"2".to_vec()));
}
