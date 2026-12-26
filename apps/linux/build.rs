//! 디자인 토큰(`design/tokens/*.json`) → Rust 상수와 GTK CSS 변수. `cargo xtask tokens`를 먼저 돌리지 않아도 된다.

use std::fmt::Write;
use std::path::Path;

use serde_json::Value;

fn hex(v: &str) -> [f64; 4] {
    let n = |i: usize| u8::from_str_radix(v.get(i..i + 2).unwrap_or("FF"), 16).unwrap_or(255);
    [n(1), n(3), n(5), n(7)].map(|c| f64::from(c) / 255.0)
}

fn walk(path: &str, v: &Value, rs: &mut String, css: &mut [String; 2]) {
    let name = path.to_uppercase().replace(['.', '-'], "_");
    let var = path.replace('.', "-");
    if let Some(light) = v.get("light").and_then(Value::as_str) {
        let dark = v["dark"].as_str().unwrap_or(light);
        writeln!(rs, "pub const {name}: Color = [{:?}, {:?}];", hex(light), hex(dark)).unwrap();
        writeln!(css[0], "  --x-{var}: {light};").unwrap();
        writeln!(css[1], "  --x-{var}: {dark};").unwrap();
    } else if let Some(n) = v.as_f64() {
        writeln!(rs, "pub const {name}: f64 = {n:?};").unwrap();
        css.iter_mut().for_each(|c| writeln!(c, "  --x-{var}: {n}px;").unwrap());
    } else if let Some(o) = v.as_object() {
        for (k, v) in o.iter().filter(|(k, _)| *k != "$comment") {
            walk(&if path.is_empty() { k.clone() } else { format!("{path}.{k}") }, v, rs, css);
        }
    }
}

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../design/tokens");
    println!("cargo::rerun-if-changed={}", dir.display());
    let mut rs = String::from("/// `[밝게, 어둡게]`, 각각 RGBA.\npub type Color = [[f64; 4]; 2];\n");
    let mut css = [String::new(), String::new()];
    for f in ["base", "color", "component"] {
        let text = std::fs::read_to_string(dir.join(f).with_extension("json")).expect("디자인 토큰");
        walk("", &serde_json::from_str(&text).expect("디자인 토큰 JSON"), &mut rs, &mut css);
    }
    writeln!(rs, "pub const CSS: [&str; 2] = [{:?}, {:?}];", css[0], css[1]).unwrap();
    let out = std::env::var_os("OUT_DIR").expect("OUT_DIR");
    std::fs::write(Path::new(&out).join("tokens.rs"), rs).expect("tokens.rs");
}
