//! 기본값과 범위로 JSON Schema를 만든다 (09 §2.3). 편집기 자동 완성·검증용.

use serde_json::{Map, Value as Json, json};
use toml::Value;

use crate::tree::join;
use crate::validate::Schema;

pub(crate) fn schema_json(schema: &Schema) -> Json {
    let mut root = object_schema(&schema.defaults, "", schema);
    if let Json::Object(m) = &mut root {
        m.insert("$schema".into(), json!("https://json-schema.org/draft/2020-12/schema"));
        m.insert("title".into(), json!(format!("{} config.toml", x_i18n::PRODUCT_NAME)));
        for path in &schema.open {
            insert_open(m, path);
        }
        if let Some(Json::Object(props)) = m.get_mut("properties") {
            props.insert("schema".into(), json!({ "type": "integer", "minimum": 1 }));
            let os_override = json!({ "type": "object", "description": "OS-specific overrides (09 §2.4)" });
            props.insert(
                "os".into(),
                json!({
                    "type": "object",
                    "properties": { "macos": os_override, "windows": os_override, "linux": os_override },
                }),
            );
        }
    }
    root
}

/// 기본값이 없는 열린 키(사용자가 이름을 짓는 표와 목록)도 스키마에 보이게 한다.
fn insert_open(root: &mut Map<String, Json>, path: &str) {
    let mut at = root;
    for k in path.split('.') {
        let Some(props) = at.entry("properties").or_insert_with(|| json!({})).as_object_mut() else { return };
        let Some(next) = props.entry(k).or_insert_with(|| json!({ "additionalProperties": true })).as_object_mut()
        else {
            return;
        };
        at = next;
    }
}

fn object_schema(t: &toml::Table, path: &str, schema: &Schema) -> Json {
    let mut props = Map::new();
    for (k, v) in t {
        props.insert(k.clone(), value_schema(v, &join(path, k), schema));
    }
    // 모르는 키는 경고만 하므로 막지 않는다 (09 §4).
    json!({ "type": "object", "properties": props, "additionalProperties": true })
}

fn value_schema(v: &Value, path: &str, schema: &Schema) -> Json {
    if schema.is_open(path) {
        return json!({ "type": "object", "additionalProperties": true });
    }
    let mut s = match v {
        Value::Table(t) => return object_schema(t, path, schema),
        Value::String(_) | Value::Datetime(_) => json!({ "type": "string" }),
        Value::Integer(_) => json!({ "type": "integer" }),
        Value::Float(_) => json!({ "type": "number" }),
        Value::Boolean(_) => json!({ "type": "boolean" }),
        Value::Array(a) => match a.first() {
            Some(first) => json!({ "type": "array", "items": value_schema(first, &format!("{path}[]"), schema) }),
            None => json!({ "type": "array" }),
        },
    };
    if let Json::Object(m) = &mut s {
        if let Ok(d) = serde_json::to_value(v) {
            m.insert("default".into(), d);
        }
        if let Some(&(min, max)) = schema.ranges.get(path) {
            m.insert("minimum".into(), json!(min));
            m.insert("maximum".into(), json!(max));
        }
        if let Some(c) = schema.choices.get(path) {
            m.insert("enum".into(), json!(c));
        }
    }
    s
}
