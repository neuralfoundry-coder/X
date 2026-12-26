//! 밖에서 들어온 설정의 미리보기와 병합 (FR-SET-017, 070), 동기화의 3방향 병합 (FR-SET-082).
//!
//! 두 가지 모두 파일을 "주소 → 값"으로 편다. 표의 배열은 항목 ID로 짝을 지어 순서가 달라도 맞춘다.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use crate::fileset::valid_name;
use crate::issue::ConfigError;
use crate::store::{ConfigChange, ConfigStore, to_edit_value};

/// 파일 안의 자리.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Seg {
    Key(String),
    /// 표 배열에서 이 ID를 가진 항목.
    Item(String),
}

pub type Addr = Vec<Seg>;

/// 배열 항목의 이름표. 앞에 있는 것을 먼저 쓴다.
const ID_KEYS: [&str; 4] = ["id", "name", "keyword", "app"];

fn item_id(v: &Value) -> Option<String> {
    let t = v.as_table()?;
    ID_KEYS.iter().find_map(|k| t.get(*k)?.as_str().map(|s| format!("{k}={s}")))
}

/// 모든 항목이 표이고 겹치지 않는 ID를 가지면 항목별로 본다.
fn items(v: &Value) -> Option<Vec<(String, &Value)>> {
    let a = v.as_array().filter(|a| !a.is_empty())?;
    let ids: Vec<_> = a.iter().map(|x| item_id(x).map(|i| (i, x))).collect::<Option<_>>()?;
    let uniq: std::collections::HashSet<_> = ids.iter().map(|(i, _)| i).collect();
    (uniq.len() == ids.len()).then_some(ids)
}

/// 표를 잎으로 편다. 빈 표는 없는 것과 같다. ID가 있는 배열 항목은 통째로 한 잎이다.
pub fn leaves(t: &Table) -> BTreeMap<Addr, Value> {
    fn walk(at: &mut Addr, v: &Value, out: &mut BTreeMap<Addr, Value>) {
        match v {
            Value::Table(t) => {
                for (k, v) in t {
                    at.push(Seg::Key(k.clone()));
                    walk(at, v, out);
                    at.pop();
                }
            }
            _ => match items(v) {
                Some(xs) => {
                    for (id, x) in xs {
                        at.push(Seg::Item(id));
                        out.insert(at.clone(), x.clone());
                        at.pop();
                    }
                }
                None => {
                    out.insert(at.clone(), v.clone());
                }
            },
        }
    }
    let mut out = BTreeMap::new();
    for (k, v) in t {
        walk(&mut vec![Seg::Key(k.clone())], v, &mut out);
    }
    out
}

pub fn show(addr: &[Seg]) -> String {
    let mut s = String::new();
    for x in addr {
        match x {
            Seg::Key(k) if s.is_empty() => s = k.clone(),
            Seg::Key(k) => s = format!("{s}.{k}"),
            Seg::Item(i) => s = format!("{s}[{}]", i.split_once('=').map(|x| x.1).unwrap_or(i)),
        }
    }
    s
}

/// 미리보기 한 줄.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanItem {
    pub file: String,
    pub addr: Addr,
    pub value: Value,
    /// 덮어쓸 지금 값. 없으면 새로 더하는 항목이다.
    pub current: Option<Value>,
}

impl PlanItem {
    pub fn label(&self) -> String {
        show(&self.addr)
    }
}

/// 들어온 표에서 지금과 다른 것만 고른다. `schema`는 건너뛴다.
pub fn plan(file: &str, current: &Table, incoming: &Table) -> Vec<PlanItem> {
    let now = leaves(current);
    leaves(incoming)
        .into_iter()
        .filter(|(a, v)| a[0] != Seg::Key("schema".into()) && now.get(a) != Some(v))
        .map(|(addr, value)| PlanItem { file: file.into(), current: now.get(&addr).cloned(), addr, value })
        .collect()
}

/// 자리 하나를 고친다. `None`이면 지운다. 주석과 순서는 그대로 둔다.
fn put(doc: &mut toml_edit::DocumentMut, addr: &[Seg], v: Option<&Value>) -> Result<bool, String> {
    use toml_edit::{Array, ArrayOfTables, Item, Table as ETable, TableLike, Value as EValue};
    let (keys, item): (Vec<&String>, Option<&String>) = {
        let item = match addr.last() {
            Some(Seg::Item(i)) => Some(i),
            _ => None,
        };
        let ks = addr.iter().filter_map(|s| if let Seg::Key(k) = s { Some(k) } else { None }).collect();
        (ks, item)
    };
    let (last, parents) = keys.split_last().ok_or("empty")?;
    let mut cur: &mut dyn TableLike = doc.as_table_mut();
    for p in parents {
        if cur.get(p).is_none() {
            if v.is_none() {
                return Ok(false);
            }
            let mut t = ETable::new();
            t.set_implicit(true);
            // 인라인 표 안에는 인라인으로 넣어야 한다. toml_edit이 표를 받아 바꿔 준다.
            cur.insert(p, Item::Table(t));
        }
        cur = cur.get_mut(p).and_then(|i| i.as_table_like_mut()).ok_or_else(|| format!("{p} is not a table"))?;
    }
    let Some(id) = item else {
        return Ok(match v {
            None => cur.remove(last).is_some(),
            Some(v) => {
                let new = to_edit_value(v)?;
                match cur.get_mut(last) {
                    Some(Item::Value(old)) => {
                        let decor = old.decor().clone();
                        *old = new;
                        *old.decor_mut() = decor;
                    }
                    Some(o) => *o = Item::Value(new),
                    None => {
                        cur.insert(last, Item::Value(new));
                    }
                }
                true
            }
        });
    };
    let same = |t: &dyn TableLike| {
        ID_KEYS.iter().find_map(|k| t.get(k)?.as_str().map(|s| format!("{k}={s}"))).as_deref() == Some(id.as_str())
    };
    let table = match v {
        Some(v) => {
            let s = toml::to_string(v).map_err(|e| e.to_string())?;
            let d: toml_edit::DocumentMut = s.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
            Some(d.into_table())
        }
        None => None,
    };
    if cur.get(last).is_none_or(|i| i.as_array().is_some_and(Array::is_empty)) {
        if table.is_none() {
            return Ok(false);
        }
        cur.insert(last, Item::ArrayOfTables(ArrayOfTables::new()));
    }
    match cur.get_mut(last) {
        Some(Item::ArrayOfTables(a)) => {
            let at = a.iter().position(|t| same(t));
            match (at, table) {
                (Some(i), Some(t)) => {
                    let decor = a.get(i).map(|o| o.decor().clone());
                    let slot = a.get_mut(i).ok_or("index")?;
                    *slot = t;
                    if let Some(d) = decor {
                        *slot.decor_mut() = d;
                    }
                }
                (None, Some(t)) => {
                    a.push(t);
                }
                (Some(i), None) => {
                    a.remove(i);
                }
                (None, None) => return Ok(false),
            }
            if a.is_empty() {
                cur.remove(last);
            }
        }
        Some(Item::Value(EValue::Array(a))) => {
            let at = a.iter().position(|v| v.as_inline_table().is_some_and(|t| same(t)));
            match (at, table) {
                (Some(i), Some(t)) => {
                    a.replace(i, t.into_inline_table());
                }
                (None, Some(t)) => a.push(t.into_inline_table()),
                (Some(i), None) => {
                    a.remove(i);
                }
                (None, None) => return Ok(false),
            }
        }
        _ => return Err(format!("{last} is not a list")),
    }
    Ok(true)
}

/// 고친 내용을 원문에 적용한다.
pub fn patch(src: &str, edits: &[(Addr, Option<Value>)]) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = src.parse().map_err(|e: toml_edit::TomlError| e.message().to_string())?;
    for (a, v) in edits {
        put(&mut doc, a, v.as_ref())?;
    }
    Ok(doc.to_string())
}

/// 같은 자리를 양쪽이 다르게 바꾼 기록.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MergeConflict {
    pub file: String,
    pub addr: Addr,
    pub kept: Option<Value>,
    pub lost: Option<Value>,
}

/// 3방향 병합. `theirs_newer`이면 겹친 자리는 상대 값이 이긴다. 결과는 내 원문을 고친 것이라 주석이 남는다.
pub fn merge3(
    file: &str,
    base: &str,
    mine: &str,
    theirs: &str,
    theirs_newer: bool,
) -> Result<(String, Vec<MergeConflict>), String> {
    let parse = |s: &str| toml::from_str::<Table>(s).map(|t| leaves(&t)).map_err(|e| e.message().to_string());
    let (b, m, t) = (parse(base)?, parse(mine)?, parse(theirs)?);
    let (mut edits, mut conflicts) = (Vec::new(), Vec::new());
    let all: std::collections::BTreeSet<&Addr> = b.keys().chain(m.keys()).chain(t.keys()).collect();
    for a in all {
        let (vb, vm, vt) = (b.get(a), m.get(a), t.get(a));
        if vm == vt || vt == vb {
            continue;
        }
        if vm == vb {
            edits.push((a.clone(), vt.cloned()));
            continue;
        }
        let (kept, lost) = if theirs_newer { (vt, vm) } else { (vm, vt) };
        if theirs_newer {
            edits.push((a.clone(), vt.cloned()));
        }
        conflicts.push(MergeConflict { file: file.into(), addr: a.clone(), kept: kept.cloned(), lost: lost.cloned() });
    }
    // 지우기를 먼저 해야 "값 → 표" 같은 모양 바꿈이 부모를 막지 않는다.
    edits.sort_by_key(|(_, v)| v.is_some());
    Ok((patch(mine, &edits)?, conflicts))
}

impl ConfigStore {
    /// 파일 하나의 지금 내용(표). 없거나 읽을 수 없으면 빈 표.
    pub fn file_table(&self, name: &str) -> Table {
        std::fs::read_to_string(self.dirs().config.join(name))
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// 고른 항목을 파일에 합친다. 먼저 `reason`으로 전체를 보관하고 그 ID를 준다.
    /// 한 파일이라도 고칠 수 없으면 아무것도 쓰지 않는다.
    pub fn apply_plan(&self, items: &[PlanItem], reason: &str) -> Result<(ConfigChange, String), ConfigError> {
        let mut by_file: BTreeMap<&str, Vec<(Addr, Option<Value>)>> = BTreeMap::new();
        for i in items {
            by_file.entry(&i.file).or_default().push((i.addr.clone(), Some(i.value.clone())));
        }
        let mut out = crate::fileset::FileSet::new();
        for (f, edits) in by_file {
            let path = self.dirs().config.join(f);
            let err = |reason: String| ConfigError::Edit { file: path.clone(), reason };
            if !valid_name(f) {
                return Err(err("invalid name".into()));
            }
            if f == "config.toml" {
                self.check_items(&edits)?;
            }
            let src = match std::fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => "schema = 1\n".into(),
                Err(e) => return Err(e.into()),
            };
            out.insert(f.into(), patch(&src, &edits).map_err(err)?.into_bytes());
        }
        let undo = self.snapshot(reason)?;
        self.write_set(&out, false, |_| true)?;
        Ok((self.reload(), undo))
    }

    /// 스키마에 맞지 않는 값은 파일에 쓰지 않는다 (FR-SET-059).
    fn check_items(&self, edits: &[(Addr, Option<Value>)]) -> Result<(), ConfigError> {
        for (a, v) in edits {
            // `[os.*]`와 표 배열은 읽을 때 검증한다.
            let plain = a[0] != Seg::Key("os".into()) && a.iter().all(|s| matches!(s, Seg::Key(_)));
            if let (true, Some(v)) = (plain, v) {
                self.check_value(&show(a), v)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Table {
        toml::from_str(s).unwrap()
    }

    #[test]
    fn fr_set_070_plan_marks_overwrites() {
        let p = plan(
            "config.toml",
            &t("schema = 1\n[window]\ngap = 8\nsnap = true\n"),
            &t("schema = 1\n[window]\ngap = 4\nsnap = true\nouter = 2\n"),
        );
        let v: Vec<_> = p.iter().map(|i| (i.label(), i.current.is_some())).collect();
        assert_eq!(v, [("window.gap".into(), true), ("window.outer".into(), false)]);
    }

    #[test]
    fn fr_set_082_merge_by_key_and_item() {
        let base = "# 내 설정\n[a]\nx = 1 # 하나\ny = 1\n[[rule]]\nid = \"r1\"\non = true\n";
        let mine =
            "# 내 설정\n[a]\nx = 2 # 하나\ny = 1\n[[rule]]\nid = \"r1\"\non = true\n[[rule]]\nid = \"r2\"\non = true\n";
        let theirs = "[[rule]]\nid = \"r3\"\non = false\n[[rule]]\nid = \"r1\"\non = false\n[a]\nx = 1\ny = 5\n";
        let (out, c) = merge3("rules.toml", base, mine, theirs, true).unwrap();
        assert!(c.is_empty(), "{c:?}");
        assert!(out.starts_with("# 내 설정") && out.contains("x = 2 # 하나"), "주석을 지킨다: {out}");
        let v = t(&out);
        assert_eq!(v["a"]["y"].as_integer(), Some(5));
        let ids: Vec<_> = v["rule"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["r1", "r2", "r3"]);
        assert_eq!(v["rule"][0]["on"].as_bool(), Some(false));
    }

    #[test]
    fn fr_set_082_same_key_keeps_loser() {
        let (out, c) = merge3("config.toml", "[a]\nx = 1\n", "[a]\nx = 2\n", "[a]\nx = 3\n", true).unwrap();
        assert_eq!(t(&out)["a"]["x"].as_integer(), Some(3));
        assert_eq!((c[0].kept.clone(), c[0].lost.clone()), (Some(3.into()), Some(2.into())));
        let (out, c) = merge3("config.toml", "[a]\nx = 1\n", "[a]\nx = 2\n", "", false).unwrap();
        assert_eq!(t(&out)["a"]["x"].as_integer(), Some(2));
        assert_eq!((c[0].kept.clone(), c[0].lost.clone()), (Some(2.into()), None));
    }

    fn doc() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        (
            proptest::collection::btree_map("[a-d]", 0i64..4, 0..4),
            proptest::collection::btree_map("[a-d]", 0i64..4, 0..4),
            proptest::collection::btree_map("r[1-4]", 0i64..4, 0..4),
        )
            .prop_map(|(a, b, r)| {
                let mut s = String::new();
                for (n, t) in [("p", a), ("q", b)] {
                    if !t.is_empty() {
                        s += &format!("[{n}]\n");
                        t.iter().for_each(|(k, v)| s += &format!("{k} = {v}\n"));
                    }
                }
                r.iter().for_each(|(k, v)| s += &format!("[[rule]]\nid = \"{k}\"\nv = {v}\n"));
                s
            })
    }

    proptest::proptest! {
        /// 두 기기가 서로 합치면 같은 설정이 된다. 한쪽만 바꿨으면 그쪽이 그대로 남는다.
        #[test]
        fn merge_converges(base in doc(), a in doc(), b in doc()) {
            let ab = merge3("f", &base, &a, &b, true).unwrap().0;
            let ba = merge3("f", &base, &b, &a, false).unwrap().0;
            proptest::prop_assert_eq!(leaves(&t(&ab)), leaves(&t(&ba)));
            let one = merge3("f", &base, &base, &b, false).unwrap();
            proptest::prop_assert!(one.1.is_empty());
            proptest::prop_assert_eq!(leaves(&t(&one.0)), leaves(&t(&b)));
        }
        #[test]
        fn plan_then_patch_matches(a in doc(), b in doc()) {
            let p = plan("f", &t(&a), &t(&b));
            let edits: Vec<_> = p.into_iter().map(|i| (i.addr, Some(i.value))).collect();
            let out = leaves(&t(&patch(&a, &edits).unwrap()));
            for (k, v) in leaves(&t(&b)) {
                proptest::prop_assert_eq!(out.get(&k), Some(&v));
            }
        }
    }
}
