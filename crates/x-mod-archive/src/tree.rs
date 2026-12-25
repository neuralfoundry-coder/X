//! 탐색 창의 목록: 트리, 정렬, 검색 (FR-ARC-030, 031).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use x_ipc::archive::{EntryInfo, EntryKind, Reason};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Column {
    #[default]
    Name,
    Size,
    Packed,
    Modified,
    Encrypted,
}

impl Column {
    pub const ALL: [Column; 5] = [Self::Name, Self::Size, Self::Packed, Self::Modified, Self::Encrypted];
    pub fn id(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Size => "size",
            Self::Packed => "packed",
            Self::Modified => "modified",
            Self::Encrypted => "encrypted",
        }
    }
    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == s)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Node {
    pub path: String,
    pub name: String,
    /// 정렬과 검색에 쓰는 소문자 이름.
    key: String,
    pub dir: bool,
    pub symlink: bool,
    /// 폴더는 아래의 합이다.
    pub size: u64,
    pub packed: u64,
    pub mtime: Option<i64>,
    pub encrypted: bool,
    pub rejected: Option<Reason>,
    /// 워커의 항목 번호. 항목 없이 경로에만 나온 폴더는 없다.
    pub index: Option<u32>,
    children: Vec<usize>,
}

#[derive(Debug, Default)]
pub struct Tree {
    pub nodes: Vec<Node>,
    by_path: HashMap<String, usize>,
    pub expanded: HashSet<usize>,
    pub sort: Column,
    pub descending: bool,
    pub search: String,
    /// 보이는 행: (노드, 깊이)
    pub rows: Vec<(usize, u32)>,
}

const ROOT: usize = 0;

impl Tree {
    pub fn new(entries: &[EntryInfo]) -> Self {
        let mut t = Self { nodes: vec![Node { dir: true, ..Node::default() }], ..Self::default() };
        for e in entries {
            // 거부될 항목의 이름은 경로로 해석하지 않고 그대로 맨 위에 보인다.
            let at = if e.rejected.is_some() { t.add(ROOT, &e.path, &e.path) } else { t.locate(&e.path) };
            let n = &mut t.nodes[at];
            n.dir |= e.kind == EntryKind::Dir;
            n.symlink = e.kind == EntryKind::Symlink;
            n.size = e.size.unwrap_or(0);
            n.packed = e.packed.unwrap_or(0);
            n.mtime = e.mtime;
            n.encrypted = e.encrypted;
            n.rejected = e.rejected;
            n.index = Some(e.index);
        }
        t.sum(ROOT);
        t.refresh();
        t
    }

    fn add(&mut self, parent: usize, path: &str, name: &str) -> usize {
        let i = self.nodes.len();
        self.nodes.push(Node { path: path.into(), name: name.into(), key: name.to_lowercase(), ..Node::default() });
        self.nodes[parent].children.push(i);
        self.by_path.entry(path.into()).or_insert(i);
        i
    }

    /// 경로의 노드를 찾고, 중간 폴더가 없으면 만든다.
    fn locate(&mut self, path: &str) -> usize {
        if let Some(i) = self.by_path.get(path) {
            return *i;
        }
        let mut at = ROOT;
        let mut end = 0;
        for part in path.split('/') {
            end += part.len();
            let p = &path[..end];
            self.nodes[at].dir = true;
            at = match self.by_path.get(p) {
                Some(i) => *i,
                None => self.add(at, p, part),
            };
            end += 1;
        }
        at
    }

    fn sum(&mut self, at: usize) {
        // 깊은 경로에서도 스택이 넘치지 않게 뒤에서부터 더한다: 자식은 언제나 부모보다 뒤에 있다.
        for i in (at + 1..self.nodes.len()).rev() {
            if self.nodes[i].dir {
                let (s, p) = self.nodes[i].children.iter().fold((0u64, 0u64), |a, c| {
                    (a.0.saturating_add(self.nodes[*c].size), a.1.saturating_add(self.nodes[*c].packed))
                });
                (self.nodes[i].size, self.nodes[i].packed) = (s, p);
            }
        }
    }

    fn compare(&self, a: usize, b: usize) -> Ordering {
        let (x, y) = (&self.nodes[a], &self.nodes[b]);
        let by = match self.sort {
            Column::Name => Ordering::Equal,
            Column::Size => x.size.cmp(&y.size),
            Column::Packed => x.packed.cmp(&y.packed),
            Column::Modified => x.mtime.cmp(&y.mtime),
            Column::Encrypted => x.encrypted.cmp(&y.encrypted),
        };
        let by = if self.sort == Column::Name {
            // 폴더를 먼저 놓는다. 방향을 바꿔도 폴더는 위에 있다.
            let names = x.key.cmp(&y.key);
            return y.dir.cmp(&x.dir).then(if self.descending { names.reverse() } else { names });
        } else {
            by
        };
        (if self.descending { by.reverse() } else { by }).then_with(|| x.key.cmp(&y.key))
    }

    /// 보이는 행을 다시 만든다.
    pub fn refresh(&mut self) {
        let mut rows = Vec::new();
        let q = self.search.trim().to_lowercase();
        if q.is_empty() {
            let mut todo = vec![(ROOT, 0u32)];
            while let Some((i, depth)) = todo.pop() {
                if i != ROOT {
                    rows.push((i, depth - 1));
                    if !self.expanded.contains(&i) {
                        continue;
                    }
                }
                let mut c = self.nodes[i].children.clone();
                c.sort_by(|a, b| self.compare(*b, *a));
                todo.extend(c.into_iter().map(|c| (c, depth + 1)));
            }
        } else {
            let mut hit: Vec<usize> = (1..self.nodes.len()).filter(|i| self.nodes[*i].key.contains(&q)).collect();
            hit.sort_by(|a, b| self.compare(*a, *b));
            rows.extend(hit.into_iter().map(|i| (i, 0)));
        }
        self.rows = rows;
    }

    pub fn toggle(&mut self, path: &str) {
        if let Some(i) = self.find(path)
            && self.nodes[i].dir
        {
            if !self.expanded.remove(&i) {
                self.expanded.insert(i);
            }
            self.refresh();
        }
    }

    pub fn sort_by(&mut self, c: Column) {
        self.descending = self.sort == c && !self.descending;
        self.sort = c;
        self.refresh();
    }

    pub fn find(&self, path: &str) -> Option<usize> {
        self.by_path.get(path).copied()
    }

    /// 고른 항목들(폴더는 하위 전체)의 크기와, 그중 가장 뒤의 항목 번호.
    pub fn selection(&self, paths: &[String]) -> (u64, u32) {
        let mut last = 0;
        let mut size = 0u64;
        let mut todo: Vec<usize> = Vec::new();
        for i in paths.iter().filter_map(|p| self.find(p)) {
            size = size.saturating_add(self.nodes[i].size);
            todo.push(i);
        }
        while let Some(i) = todo.pop() {
            last = last.max(self.nodes[i].index.unwrap_or(0));
            todo.extend(&self.nodes[i].children);
        }
        (size, last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(index: u32, path: &str, size: u64) -> EntryInfo {
        let dir = path.ends_with('/');
        EntryInfo {
            index,
            path: path.trim_end_matches('/').into(),
            kind: if dir { EntryKind::Dir } else { EntryKind::File },
            size: Some(size),
            packed: Some(size / 2),
            mtime: Some(index as i64),
            encrypted: false,
            rejected: None,
        }
    }

    fn shown(t: &Tree) -> Vec<(String, u32)> {
        t.rows.iter().map(|(i, d)| (t.nodes[*i].path.clone(), *d)).collect()
    }

    #[test]
    fn fr_arc_030_tree_folders_and_sorting() {
        let mut bad = e(9, "../evil", 1);
        bad.rejected = Some(Reason::PathTraversal);
        let mut t = Tree::new(&[e(0, "b.txt", 10), e(1, "d/s/x.txt", 30), e(2, "d/", 0), e(3, "A.txt", 5), bad]);
        assert_eq!(shown(&t), [("d".into(), 0), ("../evil".into(), 0), ("A.txt".into(), 0), ("b.txt".into(), 0)]);
        let d = t.find("d").unwrap();
        assert_eq!((t.nodes[d].size, t.nodes[d].packed, t.nodes[d].index), (30, 15, Some(2)));
        t.toggle("d");
        t.toggle("d/s");
        assert_eq!(shown(&t)[..3], [("d".into(), 0), ("d/s".into(), 1), ("d/s/x.txt".into(), 2)]);
        t.toggle("d");
        t.sort_by(Column::Size);
        assert_eq!(shown(&t)[0].0, "../evil");
        t.sort_by(Column::Size);
        assert_eq!(shown(&t)[0].0, "d");
        assert_eq!(t.selection(&["d".into()]), (30, 2));
    }

    #[test]
    fn fr_arc_031_search_is_a_flat_list() {
        let mut t = Tree::new(&[e(0, "가/보고서.PDF", 1), e(1, "나/다/보고서 2.pdf", 2), e(2, "나/사진.png", 3)]);
        t.search = "보고서".into();
        t.refresh();
        assert_eq!(shown(&t), [("나/다/보고서 2.pdf".into(), 0), ("가/보고서.PDF".into(), 0)]);
        t.search = "pdf".into();
        t.refresh();
        assert_eq!(t.rows.len(), 2);
    }

    #[test]
    fn deep_paths_do_not_overflow_the_stack() {
        let p = vec!["a"; 20_000].join("/");
        let t = Tree::new(&[e(0, &p, 7)]);
        assert_eq!(t.nodes[1].size, 7);
    }
}
