//! 설정 JSON Schema를 출력한다. `cargo xtask schema`가 부른다.

fn main() {
    println!("{:#}", x_agent_core::config_schema());
}
