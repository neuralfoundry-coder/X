//! 시험용 예제 확장을 컴포넌트로 만든다. x-agent-core의 시험도 이 파일을 쓴다.

use wit_component::{ComponentEncoder, StringEncoding, embed_component_metadata};
use wit_parser::Resolve;

const WIT: &str = include_str!("../../wit/x-host.wit");

/// `wit`의 `extension` 월드를 구현한다고 적어 코어 모듈을 컴포넌트로 감싼다.
pub fn encode(wat: &str, wit: &str) -> Vec<u8> {
    let mut resolve = Resolve::default();
    let pkg = resolve.push_str("x-host.wit", wit).unwrap();
    let world = resolve.select_world(&[pkg], Some("extension")).unwrap();
    let mut core = wat::parse_str(wat).unwrap();
    embed_component_metadata(&mut core, &resolve, world, StringEncoding::UTF8, false).unwrap();
    ComponentEncoder::default().module(&core).unwrap().encode().unwrap()
}

pub fn component() -> Vec<u8> {
    encode(include_str!("example.wat"), WIT)
}

/// 이 호스트에 없는 함수를 가져오는 확장.
#[allow(dead_code)]
pub fn wants_more() -> Vec<u8> {
    let wit = WIT.replace("interface log {", "interface fs { read: func(path: string) -> string; }\ninterface log {");
    let wit = wit.replace("import log;", "import log;\n  import fs;");
    let wat = include_str!("example.wat").replacen(
        "(memory (export",
        "(import \"x:host/fs@1.0.0\" \"read\" (func $read (param i32 i32 i32)))\n(memory (export",
        1,
    );
    encode(&wat, &wit)
}

/// `open` 커맨드가 다른 X 커맨드를 부르는 확장.
#[allow(dead_code)]
pub fn calling(command: &str) -> Vec<u8> {
    let wat = include_str!("example.wat")
        .replace("\"power.awake.toggle\"", &format!("\"{command}\""))
        .replace("(i32.const 96) (i32.const 18)", &format!("(i32.const 96) (i32.const {})", command.len()));
    assert!(command.len() <= 32);
    encode(&wat, WIT)
}

/// 메모리가 `n`개 더 있는 확장. `many`가 첫째와 둘째를 5 MB씩 늘린다.
#[allow(dead_code)]
pub fn memories(n: usize) -> Vec<u8> {
    let more: String = (0..n).map(|i| format!("  (memory $m{i} 1)\n")).collect();
    let wat = include_str!("example.wat")
        .replacen("  (global $top", &format!("{more}  (global $top"), 1)
        .replace("(;MORE;)", "(drop (memory.grow $m0 (i32.const 80)))");
    encode(&wat, WIT)
}
