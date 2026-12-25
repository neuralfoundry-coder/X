//! 조건 표현식 (specs/09 §6.3): 읽기, 타입 검사, 다시 쓰기, 경계값 추출.
//!
//! 산술도 함수도 없다. 값은 신호 스냅숏만으로 정해진다. 평가는 [`crate::eval`]에 있다.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use x_core::bus::Bounds;
use x_core::signal::{SignalSpec, SignalType};
use x_i18n::LocalizedText;

use crate::catalog;
use crate::value::Value;

pub const MAX_NODES: usize = 64;
pub const MAX_DEPTH: usize = 8;

/// 식의 오류. 위치는 글자 단위(0부터)다.
#[derive(Clone, Debug, PartialEq)]
pub struct ExprError {
    pub pos: usize,
    pub text: LocalizedText,
}

type Res<T> = Result<T, ExprError>;

fn err<T>(pos: usize, key: &str) -> Res<T> {
    Err(ExprError { pos, text: LocalizedText::new(format!("context.expr.{key}")) })
}

fn err_with<T>(pos: usize, key: &str, args: &[(&str, String)]) -> Res<T> {
    let text = args.iter().fold(LocalizedText::new(format!("context.expr.{key}")), |t, (k, v)| t.arg(*k, v));
    Err(ExprError { pos, text })
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Or(Vec<Expr>),
    And(Vec<Expr>),
    Not(Box<Expr>),
    Test(Test),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Test {
    pub left: Operand,
    pub op: Op,
    /// 식 안에서의 순번. 히스테리시스 상태의 열쇠다.
    pub index: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// 비교 없이 값만 쓴 불리언.
    Truthy,
    Cmp(CmpOp, Operand),
    In {
        negated: bool,
        items: Vec<Operand>,
    },
    Range {
        negated: bool,
        from: Literal,
        to: Literal,
    },
    Contains(Operand),
    Matches(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    pub fn text(self) -> &'static str {
        match self {
            CmpOp::Eq => "==",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
    }
    pub fn is_ordering(self) -> bool {
        !matches!(self, CmpOp::Eq | CmpOp::Ne)
    }
}

/// 값과 적힌 모양. 다시 쓸 때 `80%`가 `80`이 되지 않게 한다.
#[derive(Clone, Debug, PartialEq)]
pub struct Literal {
    pub value: Value,
    pub text: String,
}

impl Literal {
    pub fn of(value: Value) -> Self {
        let text = match &value {
            Value::Str(s) => quote(s),
            Value::Float(f) if f.fract() == 0.0 => format!("{f:.1}"),
            v => v.to_string(),
        };
        Self { value, text }
    }
}

/// 따옴표를 고른다. 이스케이프가 없으므로 두 따옴표를 모두 가진 문자열은 적을 수 없다.
pub fn quote(s: &str) -> String {
    if s.contains('\'') { format!("\"{s}\"") } else { format!("'{s}'") }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Operand {
    Signal {
        id: String,
        default: Option<Literal>,
        pos: usize,
    },
    /// `value`는 타입 검사 때 채운다.
    Alias {
        name: String,
        value: Option<Value>,
        pos: usize,
    },
    Lit {
        lit: Literal,
        pos: usize,
    },
}

impl Operand {
    fn pos(&self) -> usize {
        match self {
            Operand::Signal { pos, .. } | Operand::Alias { pos, .. } | Operand::Lit { pos, .. } => *pos,
        }
    }
    /// 신호가 아니면 그 값.
    pub fn constant(&self) -> Option<&Value> {
        match self {
            Operand::Lit { lit, .. } => Some(&lit.value),
            Operand::Alias { value, .. } => value.as_ref(),
            Operand::Signal { .. } => None,
        }
    }
}

// ───────────────────────────── 낱말 ─────────────────────────────

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Signal(String),
    Alias(String),
    Lit(Literal),
    Cmp(CmpOp),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    DotDot,
    Default,
}

fn is_ident(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn lex(src: &str) -> Res<Vec<(Tok, usize)>> {
    let c: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let word = |mut j: usize, dots: bool| {
        while j < c.len()
            && (c[j].is_ascii_alphanumeric()
                || c[j] == '-'
                || c[j] == '_'
                || (dots && c[j] == '.' && c.get(j + 1).is_some_and(|n| n.is_ascii_alphanumeric())))
        {
            j += 1;
        }
        j
    };
    while i < c.len() {
        let start = i;
        let next = c.get(i + 1).copied();
        let (tok, len) = match c[i] {
            w if w.is_whitespace() => {
                i += 1;
                continue;
            }
            '(' => (Tok::LParen, 1),
            ')' => (Tok::RParen, 1),
            '[' => (Tok::LBracket, 1),
            ']' => (Tok::RBracket, 1),
            ',' => (Tok::Comma, 1),
            '.' if next == Some('.') => (Tok::DotDot, 2),
            '?' if next == Some('?') => (Tok::Default, 2),
            '=' if next == Some('=') => (Tok::Cmp(CmpOp::Eq), 2),
            '!' if next == Some('=') => (Tok::Cmp(CmpOp::Ne), 2),
            '<' if next == Some('=') => (Tok::Cmp(CmpOp::Le), 2),
            '>' if next == Some('=') => (Tok::Cmp(CmpOp::Ge), 2),
            '<' => (Tok::Cmp(CmpOp::Lt), 1),
            '>' => (Tok::Cmp(CmpOp::Gt), 1),
            q @ ('\'' | '"') => {
                let Some(end) = c[i + 1..].iter().position(|x| *x == q) else { return err(i, "unclosed_string") };
                let s: String = c[i + 1..i + 1 + end].iter().collect();
                let text = format!("{q}{s}{q}");
                (Tok::Lit(Literal { value: Value::Str(s), text }), end + 2)
            }
            '@' => {
                let j = word(i + 1, false);
                let name: String = c[i + 1..j].iter().collect();
                if !is_ident(&name) {
                    return err(i, "bad_alias");
                }
                (Tok::Alias(name), j - i)
            }
            d if d.is_ascii_digit() || (d == '-' && next.is_some_and(|n| n.is_ascii_digit())) => {
                let (lit, len) = number(&c[i..], i)?;
                (Tok::Lit(lit), len)
            }
            a if a.is_ascii_alphabetic() => {
                let j = word(i, true);
                let s: String = c[i..j].iter().collect();
                if s.contains('.') {
                    let parts: Vec<_> = s.split('.').collect();
                    if parts.len() != 3 || !parts.iter().all(|p| is_ident(p)) {
                        return err_with(i, "bad_signal", &[("id", s)]);
                    }
                    (Tok::Signal(s), j - i)
                } else {
                    let tok = match s.as_str() {
                        "true" | "false" => Tok::Lit(Literal { value: Value::Bool(s == "true"), text: s }),
                        _ => Tok::Word(s),
                    };
                    (tok, j - i)
                }
            }
            other => return err_with(i, "unexpected", &[("what", other.to_string())]),
        };
        out.push((tok, start));
        i += len;
    }
    Ok(out)
}

/// 정수, 실수, 비율, 기간, 시각.
fn number(c: &[char], pos: usize) -> Res<(Literal, usize)> {
    let digits = |mut j: usize| {
        while c.get(j).is_some_and(char::is_ascii_digit) {
            j += 1;
        }
        j
    };
    let mut j = digits(usize::from(c[0] == '-'));
    let text = |j: usize| c[..j].iter().collect::<String>();
    let bad = |j: usize| err_with(pos, "bad_number", &[("text", c[..j.min(c.len())].iter().collect())]);
    if c.get(j) == Some(&':') {
        let end = digits(j + 1);
        let t = text(end);
        let (h, m) = t.split_once(':').unwrap_or_default();
        return match (h.parse::<u16>(), m.parse::<u16>()) {
            (Ok(h), Ok(m)) if h < 24 && m < 60 && m.to_string().len() <= 2 && end - j == 3 => {
                Ok((Literal { value: Value::Time(h * 60 + m), text: t }, end))
            }
            _ => bad(end),
        };
    }
    let mut float = false;
    if c.get(j) == Some(&'.') && c.get(j + 1).is_some_and(char::is_ascii_digit) {
        float = true;
        j = digits(j + 1);
    }
    let body = text(j);
    let value = if float {
        match body.parse::<f64>() {
            Ok(f) if f.is_finite() => Value::Float(f),
            _ => return bad(j),
        }
    } else {
        match body.parse::<i64>() {
            Ok(i) => Value::Int(i),
            Err(_) => return bad(j),
        }
    };
    let (value, end) = match c.get(j) {
        Some('%') => (value, j + 1),
        Some(u @ ('s' | 'm' | 'h')) => {
            let mult = match u {
                's' => 1,
                'm' => 60,
                _ => 3600,
            };
            match value {
                Value::Int(n) if n >= 0 => match n.checked_mul(mult) {
                    Some(s) => (Value::Duration(s), j + 1),
                    None => return bad(j + 1),
                },
                _ => return bad(j + 1),
            }
        }
        _ => (value, j),
    };
    if c.get(end).is_some_and(|x| x.is_ascii_alphanumeric()) {
        return bad(end + 1);
    }
    Ok((Literal { value, text: text(end) }, end))
}

// ───────────────────────────── 구문 ─────────────────────────────

struct Parser {
    toks: Vec<(Tok, usize)>,
    i: usize,
    end: usize,
    nodes: usize,
    tests: usize,
}

/// 식 하나를 읽는다. 타입은 [`Expr::check`]가 본다.
pub fn parse(src: &str) -> Res<Expr> {
    let toks = lex(src)?;
    let mut p = Parser { toks, i: 0, end: src.chars().count(), nodes: 0, tests: 0 };
    if p.toks.is_empty() {
        return err(0, "empty");
    }
    let e = p.or(1)?;
    match p.peek() {
        None => Ok(e),
        Some(_) => err(p.pos(), "trailing"),
    }
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i).map(|t| &t.0)
    }
    fn pos(&self) -> usize {
        self.toks.get(self.i).map_or(self.end, |t| t.1)
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.i).map(|t| t.0.clone());
        self.i += 1;
        t
    }
    fn eat(&mut self, t: &Tok) -> bool {
        let hit = self.peek() == Some(t);
        self.i += usize::from(hit);
        hit
    }
    fn eat_word(&mut self, w: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Word(x)) if x == w);
        self.i += usize::from(hit);
        hit
    }
    fn node(&mut self) -> Res<()> {
        self.nodes += 1;
        if self.nodes > MAX_NODES { err(self.pos(), "too_long") } else { Ok(()) }
    }

    fn or(&mut self, depth: usize) -> Res<Expr> {
        self.chain(depth, "or")
    }

    fn chain(&mut self, depth: usize, word: &str) -> Res<Expr> {
        if depth > MAX_DEPTH {
            return err(self.pos(), "too_deep");
        }
        let one = |p: &mut Self| if word == "or" { p.chain(depth, "and") } else { p.unary(depth) };
        let mut items = vec![one(self)?];
        while self.eat_word(word) {
            items.push(one(self)?);
        }
        if items.len() == 1 {
            return Ok(items.remove(0));
        }
        self.node()?;
        Ok(if word == "or" { Expr::Or(items) } else { Expr::And(items) })
    }

    fn unary(&mut self, depth: usize) -> Res<Expr> {
        if self.eat_word("not") {
            self.node()?;
            return Ok(Expr::Not(Box::new(self.atom(depth)?)));
        }
        self.atom(depth)
    }

    fn atom(&mut self, depth: usize) -> Res<Expr> {
        if self.eat(&Tok::LParen) {
            let e = self.or(depth + 1)?;
            if !self.eat(&Tok::RParen) {
                return err(self.pos(), "missing_paren");
            }
            return Ok(e);
        }
        self.test()
    }

    fn test(&mut self) -> Res<Expr> {
        let left = self.operand()?;
        let at = self.pos();
        let op = match self.peek().cloned() {
            Some(Tok::Cmp(op)) => {
                self.i += 1;
                Op::Cmp(op, self.operand()?)
            }
            Some(Tok::Word(w)) if w == "not" || w == "in" => {
                self.i += 1;
                let negated = w == "not";
                if negated && !self.eat_word("in") {
                    return err(at, "expected_in");
                }
                self.membership(negated)?
            }
            Some(Tok::Word(w)) if w == "contains" => {
                self.i += 1;
                Op::Contains(self.operand()?)
            }
            Some(Tok::Word(w)) if w == "matches" => {
                self.i += 1;
                let at = self.pos();
                match self.next() {
                    Some(Tok::Lit(Literal { value: Value::Str(s), .. })) => {
                        self.node()?;
                        Op::Matches(s)
                    }
                    _ => return err(at, "expected_string"),
                }
            }
            _ => Op::Truthy,
        };
        let index = self.tests;
        self.tests += 1;
        Ok(Expr::Test(Test { left, op, index }))
    }

    fn membership(&mut self, negated: bool) -> Res<Op> {
        if self.eat(&Tok::LBracket) {
            let mut items = vec![self.operand()?];
            while self.eat(&Tok::Comma) {
                items.push(self.operand()?);
            }
            if !self.eat(&Tok::RBracket) {
                return err(self.pos(), "missing_bracket");
            }
            return Ok(Op::In { negated, items });
        }
        let from = self.literal()?;
        if !self.eat(&Tok::DotDot) {
            return err(self.pos(), "expected_range");
        }
        let to = self.literal()?;
        Ok(Op::Range { negated, from, to })
    }

    fn literal(&mut self) -> Res<Literal> {
        self.node()?;
        let at = self.pos();
        match self.next() {
            Some(Tok::Lit(l)) => Ok(l),
            _ => err(at, "expected_literal"),
        }
    }

    fn operand(&mut self) -> Res<Operand> {
        self.node()?;
        let pos = self.pos();
        match self.next() {
            Some(Tok::Signal(id)) => {
                let default = if self.eat(&Tok::Default) { Some(self.literal()?) } else { None };
                Ok(Operand::Signal { id, default, pos })
            }
            Some(Tok::Alias(name)) => Ok(Operand::Alias { name, value: None, pos }),
            Some(Tok::Lit(lit)) => Ok(Operand::Lit { lit, pos }),
            Some(Tok::Word(w)) => err_with(pos, "unexpected", &[("what", w)]),
            _ => err(pos, "expected_value"),
        }
    }
}

// ───────────────────────────── 타입 검사 ─────────────────────────────

/// 비교할 수 있는 갈래.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Bool,
    Num,
    Str,
    Set,
    Duration,
    Time,
}

impl Kind {
    fn of(v: &Value) -> Kind {
        match v {
            Value::Bool(_) => Kind::Bool,
            Value::Int(_) | Value::Float(_) => Kind::Num,
            Value::Str(_) => Kind::Str,
            Value::Set(_) => Kind::Set,
            Value::Duration(_) => Kind::Duration,
            Value::Time(_) => Kind::Time,
        }
    }
    fn of_type(t: SignalType) -> Kind {
        match t {
            SignalType::Bool => Kind::Bool,
            SignalType::Int | SignalType::Float => Kind::Num,
            SignalType::Str | SignalType::Enum(_) => Kind::Str,
            SignalType::Set => Kind::Set,
            SignalType::Duration => Kind::Duration,
            SignalType::Time => Kind::Time,
        }
    }
    fn id(self) -> &'static str {
        match self {
            Kind::Bool => "bool",
            Kind::Num => "number",
            Kind::Str => "string",
            Kind::Set => "set",
            Kind::Duration => "duration",
            Kind::Time => "time",
        }
    }
    fn ordered(self) -> bool {
        matches!(self, Kind::Num | Kind::Duration | Kind::Time)
    }
}

struct Typed {
    kind: Kind,
    allowed: &'static [&'static str],
    spec: Option<&'static SignalSpec>,
}

/// 별칭 이름 → 이 OS의 값. 이 OS에 값이 없으면 `None`.
pub type Aliases = BTreeMap<String, Option<Value>>;

fn typed(o: &mut Operand, aliases: &Aliases) -> Res<Typed> {
    match o {
        Operand::Signal { id, default, pos } => {
            let Some(spec) = catalog::find(id) else {
                return err_with(*pos, "unknown_signal", &[("id", id.clone())]);
            };
            let kind = Kind::of_type(spec.ty);
            if let Some(d) = default
                && Kind::of(&d.value) != kind
            {
                return err_with(
                    *pos,
                    "type_mismatch",
                    &[("left", kind.id().into()), ("right", Kind::of(&d.value).id().into())],
                );
            }
            let allowed = if let SignalType::Enum(v) = spec.ty { v } else { &[] };
            Ok(Typed { kind, allowed, spec: Some(spec) })
        }
        Operand::Alias { name, value, pos } => match aliases.get(name) {
            None => err_with(*pos, "unknown_alias", &[("name", name.clone())]),
            Some(None) => err_with(*pos, "alias_no_value", &[("name", name.clone())]),
            Some(Some(v)) => {
                *value = Some(v.clone());
                Ok(Typed { kind: Kind::of(v), allowed: &[], spec: None })
            }
        },
        Operand::Lit { lit, .. } => Ok(Typed { kind: Kind::of(&lit.value), allowed: &[], spec: None }),
    }
}

/// 열거 신호와 비교하는 문자열이 허용 값인지. 오타를 저장할 때 잡는다.
fn check_enum(allowed: &[&str], other: &Operand) -> Res<()> {
    match other.constant() {
        Some(Value::Str(s)) if !allowed.is_empty() && !allowed.contains(&s.as_str()) => {
            err_with(other.pos(), "bad_enum", &[("value", s.clone()), ("allowed", allowed.join(", "))])
        }
        _ => Ok(()),
    }
}

impl Expr {
    /// 타입을 검사하고 별칭 값을 채운다 (FR-CTX-022).
    pub fn check(&mut self, aliases: &Aliases) -> Res<()> {
        match self {
            Expr::Or(v) | Expr::And(v) => v.iter_mut().try_for_each(|e| e.check(aliases)),
            Expr::Not(e) => e.check(aliases),
            Expr::Test(t) => t.check(aliases),
        }
    }

    pub fn tests(&self) -> Vec<&Test> {
        fn walk<'a>(e: &'a Expr, out: &mut Vec<&'a Test>) {
            match e {
                Expr::Or(v) | Expr::And(v) => v.iter().for_each(|e| walk(e, out)),
                Expr::Not(e) => walk(e, out),
                Expr::Test(t) => out.push(t),
            }
        }
        let mut out = Vec::new();
        walk(self, &mut out);
        out
    }

    /// 참조하는 신호.
    pub fn signals(&self) -> BTreeSet<String> {
        self.refs().into_iter().map(|(id, _)| id).collect()
    }

    /// 값이 꼭 있어야 하는 신호. `??`가 붙은 것은 빠진다 (FR-CTX-032).
    pub fn required_signals(&self) -> BTreeSet<String> {
        self.refs().into_iter().filter(|(_, has_default)| !has_default).map(|(id, _)| id).collect()
    }

    fn refs(&self) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        let mut push = |o: &Operand| {
            if let Operand::Signal { id, default, .. } = o {
                out.push((id.clone(), default.is_some()));
            }
        };
        for t in self.tests() {
            push(&t.left);
            match &t.op {
                Op::Cmp(_, o) | Op::Contains(o) => push(o),
                Op::In { items, .. } => items.iter().for_each(&mut push),
                _ => {}
            }
        }
        out
    }

    /// 신호마다 결과가 달라질 수 있는 경계값 (FR-CTX-005). `hyst`는 신호의 여유 폭.
    pub fn boundaries(&self, hyst: &dyn Fn(&str) -> f64) -> BTreeMap<String, Bounds> {
        let mut out: BTreeMap<String, Bounds> = BTreeMap::new();
        let mut add = |id: &str, b: Bounds| match out.get_mut(id) {
            Some(x) => x.merge(b),
            None => {
                out.insert(id.to_string(), b);
            }
        };
        for t in self.tests() {
            let others: Vec<&Operand> = match &t.op {
                Op::Cmp(_, o) | Op::Contains(o) => vec![o],
                Op::In { items, .. } => items.iter().collect(),
                _ => vec![],
            };
            if let Operand::Signal { id, .. } = &t.left {
                let h = hyst(id);
                let at = match &t.op {
                    Op::Cmp(op, o) => o.constant().and_then(Value::num).map(|n| match op {
                        CmpOp::Lt | CmpOp::Le => vec![n, n + h],
                        CmpOp::Gt | CmpOp::Ge => vec![n - h, n],
                        _ => vec![n],
                    }),
                    Op::In { items, .. } => items.iter().map(|o| o.constant().and_then(Value::num)).collect(),
                    Op::Range { from, to, .. } => {
                        let (a, b) = (from.value.num(), to.value.num());
                        a.zip(b).map(|(a, b)| vec![a - h, a, a + h, b - h, b, b + h])
                    }
                    _ => None,
                };
                add(
                    id,
                    at.map_or(Bounds::All, |mut v| {
                        v.sort_by(f64::total_cmp);
                        v.dedup();
                        Bounds::At(v)
                    }),
                );
            }
            for o in others {
                if let Operand::Signal { id, .. } = o {
                    // `20 >= env.battery.percent`처럼 뒤집어 적은 비교도 왼쪽이 상수면 경계가 하나다.
                    let b = match (&t.op, t.left.constant().and_then(Value::num)) {
                        (Op::Cmp(..), Some(n)) => {
                            let h = hyst(id);
                            Bounds::At(if h > 0.0 { vec![n - h, n, n + h] } else { vec![n] })
                        }
                        _ => Bounds::All,
                    };
                    add(id, b);
                }
            }
        }
        out
    }
}

impl Test {
    fn check(&mut self, aliases: &Aliases) -> Res<()> {
        let at = self.left.pos();
        let l = typed(&mut self.left, aliases)?;
        let same = |r: &Typed, pos: usize| {
            if r.kind == l.kind {
                Ok(())
            } else {
                err_with(pos, "type_mismatch", &[("left", l.kind.id().into()), ("right", r.kind.id().into())])
            }
        };
        // 시각과 유휴 시간은 정해진 경계와만 비교할 수 있다. 아니면 매 순간 깨어나야 한다.
        let fixed = |other: &Operand, l: &Typed, r: &Typed| {
            let flowing = |t: &Typed| t.spec.is_some_and(|s| catalog::is_continuous(s.id));
            if (flowing(l) && other.constant().is_none()) || (flowing(r) && l.spec.is_some()) {
                return err(other.pos(), "needs_constant");
            }
            Ok(())
        };
        match &mut self.op {
            Op::Truthy => {
                if l.kind != Kind::Bool {
                    return err_with(at, "not_bool", &[("type", l.kind.id().into())]);
                }
            }
            Op::Cmp(op, right) => {
                let r = typed(right, aliases)?;
                same(&r, right.pos())?;
                if op.is_ordering() && !l.kind.ordered() {
                    return err_with(at, "not_ordered", &[("type", l.kind.id().into())]);
                }
                if l.kind == Kind::Set {
                    return err(at, "set_needs_contains");
                }
                check_enum(l.allowed, right)?;
                check_enum(r.allowed, &self.left)?;
                fixed(right, &l, &r)?;
            }
            Op::In { items, .. } => {
                if l.kind == Kind::Set {
                    return err(at, "set_needs_contains");
                }
                for o in items {
                    let r = typed(o, aliases)?;
                    same(&r, o.pos())?;
                    // `?? ''`로 기본값을 준 열거는 그 값도 목록에 적을 수 있다.
                    if !matches!((&self.left, o.constant()),
                        (Operand::Signal { default: Some(d), .. }, Some(v)) if d.value == *v)
                    {
                        check_enum(l.allowed, o)?;
                    }
                    fixed(o, &l, &r)?;
                }
            }
            Op::Range { from, to, .. } => {
                for lit in [&*from, &*to] {
                    let k = Kind::of(&lit.value);
                    if k != l.kind {
                        return err_with(
                            at,
                            "type_mismatch",
                            &[("left", l.kind.id().into()), ("right", k.id().into())],
                        );
                    }
                }
                if !l.kind.ordered() {
                    return err_with(at, "not_ordered", &[("type", l.kind.id().into())]);
                }
                if l.kind != Kind::Time && from.value.num() > to.value.num() {
                    return err(at, "empty_range");
                }
            }
            Op::Contains(right) => {
                let r = typed(right, aliases)?;
                if l.kind != Kind::Set {
                    return err_with(at, "not_set", &[("type", l.kind.id().into())]);
                }
                if r.kind != Kind::Str {
                    return err_with(
                        right.pos(),
                        "type_mismatch",
                        &[("left", "string".into()), ("right", r.kind.id().into())],
                    );
                }
            }
            Op::Matches(_) => {
                if l.kind != Kind::Str {
                    return err_with(at, "not_string", &[("type", l.kind.id().into())]);
                }
            }
        }
        Ok(())
    }
}

// ───────────────────────────── 다시 쓰기 ─────────────────────────────

impl fmt::Display for Operand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Operand::Signal { id, default: None, .. } => write!(f, "{id}"),
            Operand::Signal { id, default: Some(d), .. } => write!(f, "{id} ?? {}", d.text),
            Operand::Alias { name, .. } => write!(f, "@{name}"),
            Operand::Lit { lit, .. } => write!(f, "{}", lit.text),
        }
    }
}

impl fmt::Display for Test {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.left)?;
        let not = |n: &bool| if *n { " not" } else { "" };
        match &self.op {
            Op::Truthy => Ok(()),
            Op::Cmp(op, o) => write!(f, " {} {o}", op.text()),
            Op::In { negated, items } => {
                let items: Vec<_> = items.iter().map(ToString::to_string).collect();
                write!(f, "{} in [{}]", not(negated), items.join(", "))
            }
            Op::Range { negated, from, to } => write!(f, "{} in {}..{}", not(negated), from.text, to.text),
            Op::Contains(o) => write!(f, " contains {o}"),
            Op::Matches(s) => write!(f, " matches {}", quote(s)),
        }
    }
}

impl fmt::Display for Expr {
    /// 정규형. 다시 읽으면 같은 식이다.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let join = |f: &mut fmt::Formatter<'_>, items: &[Expr], word: &str, wrap_or: bool| {
            for (i, e) in items.iter().enumerate() {
                if i > 0 {
                    write!(f, " {word} ")?;
                }
                match e {
                    Expr::Or(_) => write!(f, "({e})")?,
                    Expr::And(_) if wrap_or => write!(f, "({e})")?,
                    _ => write!(f, "{e}")?,
                }
            }
            Ok(())
        };
        match self {
            Expr::Or(v) => join(f, v, "or", false),
            Expr::And(v) => join(f, v, "and", true),
            Expr::Not(e) => match &**e {
                Expr::Test(t) => write!(f, "not {t}"),
                e => write!(f, "not ({e})"),
            },
            Expr::Test(t) => write!(f, "{t}"),
        }
    }
}
