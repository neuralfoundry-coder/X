//! 계산기 (FR-LAU-100–103, 109). 결정적 파서이며 네트워크를 쓰지 않는다.
//!
//! - 산술: `+ - * / ^ %`, 괄호, 소수, 기본 함수(`sqrt` `sin` `cos` `tan` `ln` `log` `abs` `round`)와 상수(`pi` `e`)
//! - 단위 변환: 길이, 무게, 온도, 넓이(평), 부피, 데이터 크기, 시간, 속도
//! - 날짜: `오늘+3일`, `today + 3 days`, `2026-12-25까지`, `12월 25일까지`, `next friday`
//! - 한국어 수: `3만 5천`, `1.5억 / 12` (FR-LAU-105)
//! - 통화: 꺼져 있으면 안내 행만, 켜져 있으면 받아 둔 환율표로 계산한다 (FR-LAU-103). 여기서는 요청하지 않는다.
//!
//! 계산은 십진수([`Num`])로 한다. 28자리를 넘거나 삼각 함수처럼 십진으로 떨어지지 않는 것만 f64로 넘어간다.

use chrono::{Datelike, Days, Months, NaiveDate, Weekday};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::{Decimal, MathematicalOps, RoundingStrategy};

use crate::rates::{RateTable, STALE_SECS};

#[derive(Clone, Debug, PartialEq)]
pub enum CalcOutcome {
    /// 수 또는 단위 값. `display`는 화면용(천 단위 구분), `copy`는 복사용.
    Value { display: String, copy: String, expr: String },
    /// 날짜 결과. `until`은 오늘부터 남은 날(음수면 지남), `diff`는 두 날짜의 간격.
    Date { date: Option<NaiveDate>, until: Option<i64>, diff: Option<i64>, expr: String },
    /// 통화 변환이 꺼져 있음 (안내 행).
    CurrencyDisabled,
    /// 환율 변환 결과. `as_of`는 환율 기준 시각(유닉스 초), `stale`은 받은 지 24시간이 넘었는가.
    Currency { display: String, copy: String, expr: String, as_of: i64, stale: bool },
    /// 켜져 있지만 환율표가 없다 (§11).
    CurrencyUnavailable,
}

/// 환율 변환 상태.
#[derive(Clone, Copy, Debug)]
pub enum Currency<'a> {
    Off,
    On { table: Option<&'a RateTable>, now: i64 },
}

/// 십진수. 넘치거나 무리수가 되면 f64로 바뀐다.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Num {
    Dec(Decimal),
    F(f64),
}

impl Num {
    fn f(self) -> f64 {
        match self {
            Num::Dec(d) => d.to_f64().unwrap_or(f64::NAN),
            Num::F(f) => f,
        }
    }
    fn from_f64(v: f64) -> Self {
        Decimal::from_f64(v).map_or(Num::F(v), Num::Dec)
    }
    fn parse(t: &str) -> Option<Self> {
        let d = if t.contains('e') { Decimal::from_scientific(t).ok() } else { t.parse().ok() };
        match d {
            Some(d) => Some(Num::Dec(d)),
            // f64 해석기는 "1.2.3" 같은 틀린 수를 거른다.
            None => t.parse::<f64>().ok().map(Num::F),
        }
    }
    fn op(self, o: Num, dec: fn(Decimal, Decimal) -> Option<Decimal>, flt: fn(f64, f64) -> f64) -> Num {
        if let (Num::Dec(a), Num::Dec(b)) = (self, o)
            && let Some(r) = dec(a, b)
        {
            return Num::Dec(r);
        }
        Num::F(flt(self.f(), o.f()))
    }
    fn add(self, o: Num) -> Num {
        self.op(o, Decimal::checked_add, |a, b| a + b)
    }
    fn sub(self, o: Num) -> Num {
        self.op(o, Decimal::checked_sub, |a, b| a - b)
    }
    fn mul(self, o: Num) -> Num {
        self.op(o, Decimal::checked_mul, |a, b| a * b)
    }
    /// 0으로 나누면 유한하지 않은 값이 되고, 결과로 내지 않는다.
    fn div(self, o: Num) -> Num {
        self.op(o, Decimal::checked_div, |a, b| a / b)
    }
    fn neg(self) -> Num {
        match self {
            Num::Dec(d) => Num::Dec(-d),
            Num::F(f) => Num::F(-f),
        }
    }
    /// 정수 지수는 곱셈으로 정확히 계산한다.
    fn pow(self, e: Num) -> Num {
        if let (Num::Dec(b), Num::Dec(x)) = (self, e)
            && x.fract().is_zero()
            && let Some(n) = x.to_i64().filter(|n| n.unsigned_abs() <= 1024)
        {
            let mut acc = Some(Decimal::ONE);
            for _ in 0..n.unsigned_abs() {
                acc = acc.and_then(|a| a.checked_mul(b));
            }
            if n < 0 {
                acc = acc.and_then(|a| Decimal::ONE.checked_div(a));
            }
            // 아주 작은 값이 0으로 잘리면 f64로 넘긴다.
            if let Some(a) = acc.filter(|a| !a.is_zero() || b.is_zero()) {
                return Num::Dec(a);
            }
        }
        Num::F(self.f().powf(e.f()))
    }
    fn func(self, name: &str) -> Option<Num> {
        let dec: Option<Decimal> = match (name, self) {
            ("sqrt", Num::Dec(d)) => d.sqrt(),
            ("abs", Num::Dec(d)) => Some(d.abs()),
            ("round", Num::Dec(d)) => Some(d.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero)),
            ("floor", Num::Dec(d)) => Some(d.floor()),
            ("ceil", Num::Dec(d)) => Some(d.ceil()),
            _ => None,
        };
        if let Some(d) = dec {
            return Some(Num::Dec(d));
        }
        let func: fn(f64) -> f64 = match name {
            "sqrt" => f64::sqrt,
            "sin" => f64::sin,
            "cos" => f64::cos,
            "tan" => f64::tan,
            "ln" => f64::ln,
            "log" => f64::log10,
            "abs" => f64::abs,
            "round" => f64::round,
            "floor" => f64::floor,
            "ceil" => f64::ceil,
            _ => return None,
        };
        Some(Num::F(func(self.f())))
    }
    fn is_finite(self) -> bool {
        self.f().is_finite()
    }
}

pub fn evaluate(query: &str, today: NaiveDate, decimals: u32, currency: Currency<'_>) -> Option<CalcOutcome> {
    let q = query.trim();
    if q.is_empty() || q.chars().count() > 200 {
        return None;
    }
    let lower = q.to_lowercase();
    if let Some(d) = eval_date(&lower, today) {
        return Some(d);
    }
    match currency {
        Currency::Off if looks_like_currency(&lower) => return Some(CalcOutcome::CurrencyDisabled),
        Currency::Off => {}
        Currency::On { table, now } => {
            if let Some((amount, from, to)) = parse_currency(&lower, table) {
                return Some(convert_currency(amount, &from, &to, table, now, decimals));
            }
        }
    }
    if let Some(v) = eval_units(&lower, decimals) {
        return Some(v);
    }
    let (src, korean) = korean_numbers(&normalize_ops(&lower));
    let (v, is_expr) = parse_expr_full(&src)?;
    if !is_expr && !korean {
        return None;
    }
    let copy = fmt_num(v, decimals, false)?;
    Some(CalcOutcome::Value { display: fmt_num(v, decimals, true)?, copy, expr: q.to_string() })
}

// ───────────────────────────── 산술 ─────────────────────────────

fn normalize_ops(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '×' | 'x' if i > 0 && i + 1 < chars.len() && is_num_ctx(chars[i - 1]) && is_num_ctx(chars[i + 1]) => {
                out.push('*')
            }
            '×' => out.push('*'),
            '÷' => out.push('/'),
            '−' | '–' => out.push('-'),
            // 천 단위 구분 쉼표
            ',' if i > 0 && i + 1 < chars.len() && chars[i - 1].is_ascii_digit() && chars[i + 1].is_ascii_digit() => {}
            _ => out.push(c),
        }
    }
    out.replace("**", "^")
}

/// 한국어 수 표현을 아라비아 숫자로 바꾼다 (FR-LAU-105). 두 번째 값은 숫자가 섞인 표현을 바꿨는가이다.
/// 한글로만 쓴 수("이백")는 보통 낱말과 겹치므로 식 안에 있을 때만 결과가 된다.
fn korean_numbers(s: &str) -> (String, bool) {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut mixed = false;
    let mut i = 0;
    while i < chars.len() {
        let boundary = i == 0 || !(x_hangul::is_syllable(chars[i - 1]) || chars[i - 1].is_ascii_alphanumeric());
        if boundary && let Some((v, len, digits)) = korean_run(&chars[i..]) {
            out.push_str(&v.normalize().to_string());
            mixed |= digits;
            i += len;
        } else if chars[i].is_ascii_digit() || chars[i] == '.' {
            // 한 숫자 묶음을 중간부터 다시 보지 않는다.
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                out.push(chars[i]);
                i += 1;
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    (out, mixed)
}

/// 맨 앞에서 시작하는 한국어 수: (값, 길이, 아라비아 숫자가 있었는가). 만·천 같은 단위가 하나는 있어야 한다.
fn korean_run(c: &[char]) -> Option<(Decimal, usize, bool)> {
    let digit = |c: char| "영일이삼사오육칠팔구".chars().position(|d| d == c).map(Decimal::from);
    let small = |c: char| match c {
        '십' => Some(10u64),
        '백' => Some(100),
        '천' => Some(1000),
        _ => None,
    };
    let big = |c: char| match c {
        '만' => Some(10_000u64),
        '억' => Some(100_000_000),
        '조' => Some(1_000_000_000_000),
        '경' => Some(10_000_000_000_000_000),
        _ => None,
    };
    let (mut total, mut section, mut cur) = (Decimal::ZERO, Decimal::ZERO, None::<Decimal>);
    let (mut last_big, mut last_small) = (u64::MAX, u64::MAX);
    let (mut units, mut ascii) = (0, false);
    let (mut i, mut end) = (0, 0);
    while i < c.len() {
        if c[i] == ' ' && units > 0 && cur.is_none() {
            i += 1;
            continue;
        }
        if c[i].is_ascii_digit() && cur.is_none() {
            let start = i;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            let v: Decimal = c[start..i].iter().collect::<String>().parse().ok()?;
            // 앞 단위보다 작은 수만 이어 붙인다 ("3만 5000" = 35000).
            let limit = if last_small != u64::MAX { last_small } else { last_big };
            if limit != u64::MAX && v >= Decimal::from(limit) {
                break;
            }
            cur = Some(v);
            ascii = true;
        } else if let (Some(v), None) = (digit(c[i]), cur) {
            cur = Some(v);
            i += 1;
        } else if let Some(u) = small(c[i]).filter(|u| *u < last_small) {
            section = section.checked_add(cur.take().unwrap_or(Decimal::ONE).checked_mul(u.into())?)?;
            last_small = u;
            units += 1;
            i += 1;
        } else if let Some(u) = big(c[i]).filter(|u| *u < last_big) {
            let head = section + cur.take().unwrap_or(Decimal::ZERO);
            let head = if head.is_zero() && section.is_zero() { Decimal::ONE } else { head };
            total = total.checked_add(head.checked_mul(u.into())?)?;
            section = Decimal::ZERO;
            last_big = u;
            last_small = u64::MAX;
            units += 1;
            i += 1;
        } else {
            break;
        }
        end = i;
    }
    if units == 0 {
        return None;
    }
    Some((total + section + cur.unwrap_or(Decimal::ZERO), end, ascii))
}

fn is_num_ctx(c: char) -> bool {
    c.is_ascii_digit() || c == ' ' || c == ')' || c == '('
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(Num),
    Op(char),
    LParen,
    RParen,
    Ident(String),
}

fn tokenize(s: &str) -> Option<Vec<Tok>> {
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() || (c == '.' && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            // 지수 표기 1e3
            if i + 1 < chars.len()
                && chars[i] == 'e'
                && (chars[i + 1].is_ascii_digit()
                    || ((chars[i + 1] == '-' || chars[i + 1] == '+')
                        && chars.get(i + 2).is_some_and(|d| d.is_ascii_digit())))
            {
                i += 2;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let t: String = chars[start..i].iter().collect();
            out.push(Tok::Num(Num::parse(&t)?));
        } else if "+-*/^%".contains(c) {
            out.push(Tok::Op(c));
            i += 1;
        } else if c == '(' {
            out.push(Tok::LParen);
            i += 1;
        } else if c == ')' {
            out.push(Tok::RParen);
            i += 1;
        } else if c.is_ascii_alphabetic() || c == 'π' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == 'π') {
                i += 1;
            }
            out.push(Tok::Ident(chars[start..i].iter().collect()));
        } else {
            return None;
        }
    }
    Some(out)
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    /// 이항 연산자·함수·퍼센트가 하나라도 있었는가 (그냥 숫자는 계산 결과로 보이지 않는다).
    ops: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        self.pos += 1;
        t
    }

    /// (값, 퍼센트 리터럴인가)
    fn expr(&mut self) -> Option<(Num, bool)> {
        let (mut acc, mut pct) = self.term()?;
        while let Some(Tok::Op(op @ ('+' | '-'))) = self.peek().cloned() {
            self.pos += 1;
            self.ops += 1;
            let (rhs, rpct) = self.term()?;
            // a ± b% = a × (1 ± b/100)
            let rhs = if rpct && !pct { acc.mul(rhs) } else { rhs };
            acc = if op == '+' { acc.add(rhs) } else { acc.sub(rhs) };
            pct = false;
        }
        Some((acc, pct))
    }

    fn term(&mut self) -> Option<(Num, bool)> {
        let (mut acc, mut pct) = self.unary()?;
        while let Some(Tok::Op(op @ ('*' | '/'))) = self.peek().cloned() {
            self.pos += 1;
            self.ops += 1;
            let (rhs, _) = self.unary()?;
            acc = if op == '*' { acc.mul(rhs) } else { acc.div(rhs) };
            pct = false;
        }
        Some((acc, pct))
    }

    fn unary(&mut self) -> Option<(Num, bool)> {
        match self.peek() {
            Some(Tok::Op('-')) => {
                self.pos += 1;
                let (v, p) = self.unary()?;
                Some((v.neg(), p))
            }
            Some(Tok::Op('+')) => {
                self.pos += 1;
                self.unary()
            }
            _ => self.power(),
        }
    }

    fn power(&mut self) -> Option<(Num, bool)> {
        let (base, pct) = self.postfix()?;
        if let Some(Tok::Op('^')) = self.peek() {
            self.pos += 1;
            self.ops += 1;
            let (exp, _) = self.unary()?;
            return Some((base.pow(exp), false));
        }
        Some((base, pct))
    }

    fn postfix(&mut self) -> Option<(Num, bool)> {
        let v = self.primary()?;
        if let Some(Tok::Op('%')) = self.peek() {
            self.pos += 1;
            self.ops += 1;
            return Some((v.div(Num::Dec(Decimal::ONE_HUNDRED)), true));
        }
        Some((v, false))
    }

    fn primary(&mut self) -> Option<Num> {
        match self.next()? {
            Tok::Num(n) => Some(n),
            Tok::LParen => {
                let (v, _) = self.expr()?;
                (self.next()? == Tok::RParen).then_some(v)
            }
            Tok::Ident(name) => match name.as_str() {
                "pi" | "π" => Some(Num::Dec(Decimal::PI)),
                "e" => Some(Num::Dec(Decimal::E)),
                f => {
                    if self.next()? != Tok::LParen {
                        return None;
                    }
                    let (v, _) = self.expr()?;
                    if self.next()? != Tok::RParen {
                        return None;
                    }
                    self.ops += 1;
                    v.func(f)
                }
            },
            _ => None,
        }
    }
}

/// 전체가 수식으로 해석될 때만 (값, 연산이 있었는가).
fn parse_expr_full(s: &str) -> Option<(Num, bool)> {
    let toks = tokenize(s)?;
    if toks.is_empty() {
        return None;
    }
    let mut p = Parser { toks, pos: 0, ops: 0 };
    let (v, _) = p.expr()?;
    if p.pos != p.toks.len() || !v.is_finite() {
        return None;
    }
    Some((v, p.ops > 0))
}

/// 수 하나 또는 수식의 값 (단위 앞부분).
fn parse_value(s: &str) -> Option<Num> {
    parse_expr_full(&korean_numbers(&normalize_ops(s.trim())).0).map(|(v, _)| v)
}

/// 반올림하고 끝의 0을 지운다. `group`이면 천 단위 쉼표.
pub fn fmt_num(v: Num, decimals: u32, group: bool) -> Option<String> {
    let f = v.f();
    if !f.is_finite() {
        return None;
    }
    let decimals = decimals.min(12);
    let mut s = match v {
        Num::Dec(d) => d.round_dp_with_strategy(decimals, RoundingStrategy::MidpointAwayFromZero).to_string(),
        Num::F(f) if f.abs() >= 1e21 => return Some(format!("{f:e}")),
        Num::F(f) => format!("{f:.0$}", decimals as usize),
    };
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" {
        s = "0".into();
    }
    if !group {
        return Some(s);
    }
    let (sign, rest) = s.strip_prefix('-').map(|r| ("-", r)).unwrap_or(("", s.as_str()));
    let (int, frac) = rest.split_once('.').map(|(a, b)| (a, Some(b))).unwrap_or((rest, None));
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    Some(match frac {
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    })
}

// ───────────────────────────── 단위 ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dim {
    Length,
    Mass,
    Temp,
    Area,
    Volume,
    Data,
    Time,
    Speed,
}

struct Unit {
    names: &'static [&'static str],
    symbol: &'static str,
    dim: Dim,
    /// 기준 단위로의 배율 (온도는 아래 별도 처리).
    factor: f64,
}

const UNITS: &[Unit] = &[
    // 길이 (m)
    Unit { names: &["mm", "밀리미터"], symbol: "mm", dim: Dim::Length, factor: 0.001 },
    Unit { names: &["cm", "센티미터", "센티"], symbol: "cm", dim: Dim::Length, factor: 0.01 },
    Unit { names: &["m", "meter", "meters", "미터"], symbol: "m", dim: Dim::Length, factor: 1.0 },
    Unit { names: &["km", "kilometer", "kilometers", "킬로미터"], symbol: "km", dim: Dim::Length, factor: 1000.0 },
    Unit { names: &["in", "inch", "inches", "인치"], symbol: "in", dim: Dim::Length, factor: 0.0254 },
    Unit { names: &["ft", "feet", "foot", "피트"], symbol: "ft", dim: Dim::Length, factor: 0.3048 },
    Unit { names: &["yd", "yard", "yards", "야드"], symbol: "yd", dim: Dim::Length, factor: 0.9144 },
    Unit { names: &["mi", "mile", "miles", "마일"], symbol: "mi", dim: Dim::Length, factor: 1609.344 },
    // 무게 (kg)
    Unit { names: &["mg", "밀리그램"], symbol: "mg", dim: Dim::Mass, factor: 1e-6 },
    Unit { names: &["g", "gram", "grams", "그램"], symbol: "g", dim: Dim::Mass, factor: 0.001 },
    Unit {
        names: &["kg", "kilogram", "kilograms", "킬로그램", "킬로"], symbol: "kg", dim: Dim::Mass, factor: 1.0
    },
    Unit { names: &["t", "ton", "tons", "톤"], symbol: "t", dim: Dim::Mass, factor: 1000.0 },
    Unit { names: &["lb", "lbs", "pound", "pounds", "파운드"], symbol: "lb", dim: Dim::Mass, factor: 0.453_592_37 },
    Unit { names: &["oz", "ounce", "ounces", "온스"], symbol: "oz", dim: Dim::Mass, factor: 0.028_349_523_125 },
    Unit { names: &["근"], symbol: "근", dim: Dim::Mass, factor: 0.6 },
    Unit { names: &["돈"], symbol: "돈", dim: Dim::Mass, factor: 0.003_75 },
    // 온도 (factor 미사용)
    Unit { names: &["c", "°c", "℃", "celsius", "섭씨"], symbol: "°C", dim: Dim::Temp, factor: 0.0 },
    Unit { names: &["f", "°f", "℉", "fahrenheit", "화씨"], symbol: "°F", dim: Dim::Temp, factor: 1.0 },
    Unit { names: &["k", "kelvin", "켈빈"], symbol: "K", dim: Dim::Temp, factor: 2.0 },
    // 넓이 (㎡)
    Unit { names: &["m2", "㎡", "m²", "sqm", "제곱미터"], symbol: "㎡", dim: Dim::Area, factor: 1.0 },
    Unit { names: &["cm2", "㎠", "cm²"], symbol: "㎠", dim: Dim::Area, factor: 1e-4 },
    Unit { names: &["km2", "㎢", "km²"], symbol: "㎢", dim: Dim::Area, factor: 1e6 },
    Unit { names: &["ft2", "ft²", "sqft"], symbol: "ft²", dim: Dim::Area, factor: 0.092_903_04 },
    Unit { names: &["평", "py", "pyeong"], symbol: "평", dim: Dim::Area, factor: 3.305_785 },
    Unit { names: &["acre", "acres", "에이커"], symbol: "acre", dim: Dim::Area, factor: 4_046.856_422_4 },
    Unit { names: &["ha", "hectare", "hectares", "헥타르"], symbol: "ha", dim: Dim::Area, factor: 10_000.0 },
    // 부피 (L)
    Unit { names: &["ml", "㎖", "밀리리터"], symbol: "mL", dim: Dim::Volume, factor: 0.001 },
    Unit { names: &["l", "liter", "liters", "litre", "리터"], symbol: "L", dim: Dim::Volume, factor: 1.0 },
    Unit { names: &["m3", "㎥", "m³"], symbol: "㎥", dim: Dim::Volume, factor: 1000.0 },
    Unit { names: &["gal", "gallon", "gallons", "갤런"], symbol: "gal", dim: Dim::Volume, factor: 3.785_411_784 },
    // 데이터 (byte)
    Unit { names: &["b", "byte", "bytes", "바이트"], symbol: "B", dim: Dim::Data, factor: 1.0 },
    Unit { names: &["kb", "킬로바이트"], symbol: "KB", dim: Dim::Data, factor: 1e3 },
    Unit { names: &["mb", "메가바이트", "메가"], symbol: "MB", dim: Dim::Data, factor: 1e6 },
    Unit { names: &["gb", "기가바이트", "기가"], symbol: "GB", dim: Dim::Data, factor: 1e9 },
    Unit { names: &["tb", "테라바이트", "테라"], symbol: "TB", dim: Dim::Data, factor: 1e12 },
    Unit { names: &["pb"], symbol: "PB", dim: Dim::Data, factor: 1e15 },
    Unit { names: &["kib"], symbol: "KiB", dim: Dim::Data, factor: 1024.0 },
    Unit { names: &["mib"], symbol: "MiB", dim: Dim::Data, factor: 1_048_576.0 },
    Unit { names: &["gib"], symbol: "GiB", dim: Dim::Data, factor: 1_073_741_824.0 },
    Unit { names: &["tib"], symbol: "TiB", dim: Dim::Data, factor: 1_099_511_627_776.0 },
    // 시간 (s)
    Unit { names: &["ms", "밀리초"], symbol: "ms", dim: Dim::Time, factor: 0.001 },
    Unit { names: &["s", "sec", "secs", "second", "seconds", "초"], symbol: "s", dim: Dim::Time, factor: 1.0 },
    Unit { names: &["min", "mins", "minute", "minutes", "분"], symbol: "min", dim: Dim::Time, factor: 60.0 },
    Unit { names: &["h", "hr", "hrs", "hour", "hours", "시간"], symbol: "h", dim: Dim::Time, factor: 3600.0 },
    Unit { names: &["day", "days"], symbol: "day", dim: Dim::Time, factor: 86_400.0 },
    Unit { names: &["week", "weeks"], symbol: "week", dim: Dim::Time, factor: 604_800.0 },
    // 속도 (m/s)
    Unit { names: &["m/s", "mps"], symbol: "m/s", dim: Dim::Speed, factor: 1.0 },
    Unit {
        names: &["km/h", "kmh", "kph", "킬로미터매시"], symbol: "km/h", dim: Dim::Speed, factor: 1000.0 / 3600.0
    },
    Unit { names: &["mph"], symbol: "mph", dim: Dim::Speed, factor: 0.447_04 },
    Unit { names: &["knot", "knots", "kn", "노트"], symbol: "kn", dim: Dim::Speed, factor: 1852.0 / 3600.0 },
];

fn find_unit(name: &str) -> Option<&'static Unit> {
    let n = name.trim();
    UNITS.iter().find(|u| u.names.contains(&n))
}

/// 문자열 끝의 단위와 그 앞부분. 가장 긴 이름을 먼저 본다.
fn split_unit_suffix(s: &str) -> Option<(&str, &'static Unit)> {
    let s = s.trim();
    let mut best: Option<(&str, &'static Unit, usize)> = None;
    for u in UNITS {
        for name in u.names {
            if s.len() > name.len() && s.ends_with(name) && best.is_none_or(|b| name.len() > b.2) {
                let head = &s[..s.len() - name.len()];
                // 단어 중간에서 자르지 않는다 ("10 days" 의 "s" 등)
                let ascii_name = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
                if ascii_name && head.chars().last().is_some_and(|c| c.is_ascii_alphabetic()) {
                    continue;
                }
                best = Some((head, u, name.len()));
            }
        }
    }
    best.map(|(h, u, _)| (h, u))
}

fn to_base(v: Num, u: &Unit) -> Num {
    let n = Num::from_f64;
    if u.dim == Dim::Temp {
        match u.factor as i32 {
            0 => v,
            1 => v.sub(n(32.0)).mul(n(5.0)).div(n(9.0)),
            _ => v.sub(n(273.15)),
        }
    } else {
        v.mul(n(u.factor))
    }
}

fn from_base(v: Num, u: &Unit) -> Num {
    let n = Num::from_f64;
    if u.dim == Dim::Temp {
        match u.factor as i32 {
            0 => v,
            1 => v.mul(n(9.0)).div(n(5.0)).add(n(32.0)),
            _ => v.add(n(273.15)),
        }
    } else {
        v.div(n(u.factor))
    }
}

/// 대상 단위가 없을 때의 기본 변환 ("32평" → ㎡).
fn default_target(u: &Unit) -> Option<&'static Unit> {
    let t = match u.symbol {
        "평" => "m2",
        "㎡" => "평",
        "mi" => "km",
        "km" => "mi",
        "°F" => "c",
        "°C" => "f",
        "lb" => "kg",
        "kg" => "lb",
        "in" => "cm",
        "ft" => "m",
        "근" => "g",
        "돈" => "g",
        "oz" => "g",
        "gal" => "l",
        "mph" => "km/h",
        "acre" => "평",
        _ => return None,
    };
    find_unit(t)
}

const CONVERT_WORDS: &[&str] = &[" to ", " in ", " into ", "->", "→", "=>", " 를 ", " 을 ", " 은 ", " 는 ", " 에서 "];

fn eval_units(s: &str, decimals: u32) -> Option<CalcOutcome> {
    // 1) 명시적 연결어
    let mut parts: Option<(&str, &str)> = None;
    for w in CONVERT_WORDS {
        if let Some((a, b)) = s.split_once(w) {
            parts = Some((a, b));
            break;
        }
    }
    // 2) "5 마일 km": 마지막 토큰이 단위이고 앞부분이 단위로 끝남
    if parts.is_none()
        && let Some((a, b)) = s.rsplit_once(' ')
        && find_unit(b).is_some()
        && split_unit_suffix(a).is_some_and(|(h, _)| parse_value(h).is_some())
    {
        parts = Some((a, b));
    }
    let (lhs, target) = match parts {
        Some((a, b)) => {
            let b = b.trim().trim_end_matches(['로', '으']).trim();
            (a, Some(find_unit(b)?))
        }
        None => (s, None),
    };
    let (head, from) = split_unit_suffix(lhs)?;
    let v = parse_value(head)?;
    let to = match target {
        Some(t) => t,
        None => default_target(from)?,
    };
    if from.dim != to.dim {
        return None;
    }
    let out = from_base(to_base(v, from), to);
    // 변환 결과는 1 이상이면 소수 둘째 자리까지 ("32평" → "105.79 ㎡")
    let places = if out.f().abs() >= 1.0 { decimals.min(2) } else { decimals };
    let display = format!("{} {}", fmt_num(out, places, true)?, to.symbol);
    let copy = fmt_num(out, places, false)?;
    let expr = format!("{} {}", fmt_num(v, decimals, true)?, from.symbol);
    Some(CalcOutcome::Value { display, copy, expr })
}

const CURRENCIES: &[&str] =
    &["usd", "krw", "eur", "jpy", "cny", "gbp", "달러", "원", "엔", "유로", "위안", "파운드화", "$", "€", "¥", "₩"];

fn looks_like_currency(s: &str) -> bool {
    let t = s.trim();
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    has_digit
        && CURRENCIES.iter().any(|c| {
            let c = *c;
            t.ends_with(c) && parse_value(&t[..t.len() - c.len()]).is_some()
                || t.starts_with(c) && parse_value(&t[c.len()..]).is_some()
                || t.split_whitespace().any(|w| w == c) && t.split_whitespace().count() <= 4
        })
}

/// 통화 이름 → ISO 코드. 세 글자 코드는 환율표에 있으면 그대로 받는다.
fn currency_code(name: &str, table: Option<&RateTable>) -> Option<String> {
    let n = name.trim();
    let code = match n {
        "$" | "달러" | "불" | "dollar" | "dollars" => "USD",
        "₩" | "원" | "won" => "KRW",
        "€" | "유로" | "euro" | "euros" => "EUR",
        "¥" | "엔" | "엔화" | "yen" => "JPY",
        "위안" | "위안화" | "yuan" => "CNY",
        "£" | "파운드화" => "GBP",
        _ => {
            let up = n.to_ascii_uppercase();
            let known = ["USD", "KRW", "EUR", "JPY", "CNY", "GBP"].contains(&up.as_str());
            let listed = table.is_some_and(|t| t.has(&up));
            return (up.len() == 3 && up.is_ascii() && (known || listed)).then_some(up);
        }
    };
    Some(code.to_string())
}

/// 금액과 통화 하나: `100달러`, `$100`, `3만원`, `100 usd`.
fn parse_money(s: &str, table: Option<&RateTable>) -> Option<(Num, String)> {
    let s = s.trim();
    let cut = |c: char| c.is_ascii_digit() || c == ')' || "십백천만억조경".contains(c);
    // 뒤에 붙은 통화
    if let Some((i, c)) = s.char_indices().rev().find(|(_, c)| cut(*c)) {
        let at = i + c.len_utf8();
        if let (Some(v), Some(code)) = (parse_value(&s[..at]), currency_code(&s[at..], table)) {
            return Some((v, code));
        }
    }
    // 앞에 붙은 기호
    let at = s.char_indices().find(|(_, c)| c.is_ascii_digit() || *c == '(').map(|(i, _)| i)?;
    Some((parse_value(&s[at..])?, currency_code(&s[..at], table)?))
}

/// (금액, 원래 통화, 바꿀 통화). 바꿀 통화가 없으면 원화, 원화면 달러로 바꾼다.
fn parse_currency(s: &str, table: Option<&RateTable>) -> Option<(Num, String, String)> {
    for w in CONVERT_WORDS {
        if let Some((a, b)) = s.split_once(w) {
            let b = b.trim().trim_end_matches("으로").trim_end_matches('로');
            if let (Some((v, from)), Some(to)) = (parse_money(a, table), currency_code(b, table)) {
                return Some((v, from, to));
            }
        }
    }
    if let Some((a, b)) = s.rsplit_once(' ') {
        let b = b.trim_end_matches("으로").trim_end_matches('로');
        if let (Some((v, from)), Some(to)) = (parse_money(a, table), currency_code(b, table)) {
            return Some((v, from, to));
        }
    }
    let (v, from) = parse_money(s, table)?;
    let to = if from == "KRW" { "USD" } else { "KRW" };
    Some((v, from, to.to_string()))
}

fn convert_currency(
    v: Num,
    from: &str,
    to: &str,
    table: Option<&RateTable>,
    now: i64,
    decimals: u32,
) -> CalcOutcome {
    let done = || {
        let t = table?;
        let out = v.div(Num::Dec(t.rate(from)?)).mul(Num::Dec(t.rate(to)?));
        let places = decimals.min(2);
        Some(CalcOutcome::Currency {
            display: format!("{} {to}", fmt_num(out, places, true)?),
            copy: fmt_num(out, places, false)?,
            expr: format!("{} {from}", fmt_num(v, decimals, true)?),
            as_of: t.as_of,
            stale: now - t.fetched_at > STALE_SECS,
        })
    };
    done().unwrap_or(CalcOutcome::CurrencyUnavailable)
}

// ───────────────────────────── 날짜 ─────────────────────────────

fn weekday_from(s: &str) -> Option<Weekday> {
    Some(match s {
        "monday" | "mon" | "월요일" => Weekday::Mon,
        "tuesday" | "tue" | "화요일" => Weekday::Tue,
        "wednesday" | "wed" | "수요일" => Weekday::Wed,
        "thursday" | "thu" | "목요일" => Weekday::Thu,
        "friday" | "fri" | "금요일" => Weekday::Fri,
        "saturday" | "sat" | "토요일" => Weekday::Sat,
        "sunday" | "sun" | "일요일" => Weekday::Sun,
        _ => return None,
    })
}

fn next_weekday(today: NaiveDate, wd: Weekday) -> NaiveDate {
    let cur = today.weekday().num_days_from_monday() as i64;
    let target = wd.num_days_from_monday() as i64;
    let mut delta = (target - cur).rem_euclid(7);
    if delta == 0 {
        delta = 7;
    }
    today + chrono::Duration::days(delta)
}

/// 날짜 하나 (기준 표현).
fn parse_base_date(s: &str, today: NaiveDate) -> Option<NaiveDate> {
    let s = s.trim();
    match s {
        "오늘" | "today" | "now" | "지금" => return Some(today),
        "내일" | "tomorrow" => return today.checked_add_days(Days::new(1)),
        "모레" => return today.checked_add_days(Days::new(2)),
        "어제" | "yesterday" => return today.checked_sub_days(Days::new(1)),
        _ => {}
    }
    for p in ["next ", "다음 주 ", "다음주 ", "다음 "] {
        if let Some(r) = s.strip_prefix(p)
            && let Some(wd) = weekday_from(r.trim())
        {
            return Some(next_weekday(today, wd));
        }
    }
    if let Some(wd) = weekday_from(s) {
        return Some(next_weekday(today, wd));
    }
    // 2026-12-25, 2026.12.25, 2026/12/25
    for sep in ['-', '.', '/'] {
        let parts: Vec<&str> = s.split(sep).map(str::trim).collect();
        if parts.len() == 3 && parts[0].len() == 4 && parts.iter().all(|p| p.chars().all(|c| c.is_ascii_digit())) {
            return NaiveDate::from_ymd_opt(parts[0].parse().ok()?, parts[1].parse().ok()?, parts[2].parse().ok()?);
        }
    }
    // 12월 25일 (지났으면 내년)
    if let Some((m, rest)) = s.split_once('월') {
        let d = rest.trim().trim_end_matches('일').trim();
        let (m, d): (u32, u32) = (m.trim().parse().ok()?, d.parse().ok()?);
        let this = NaiveDate::from_ymd_opt(today.year(), m, d)?;
        return if this < today { NaiveDate::from_ymd_opt(today.year() + 1, m, d) } else { Some(this) };
    }
    None
}

/// `+ 3일`, `- 2 weeks` 같은 오프셋.
fn apply_offset(date: NaiveDate, sign: i64, amount: &str) -> Option<NaiveDate> {
    let a = amount.trim();
    let digits: String = a.chars().take_while(|c| c.is_ascii_digit()).collect();
    let n: u32 = digits.parse().ok()?;
    let unit = a[digits.len()..].trim();
    let (days, months): (i64, i64) = match unit {
        "일" | "d" | "day" | "days" => (n as i64, 0),
        "주" | "w" | "week" | "weeks" | "주일" => (7 * n as i64, 0),
        "개월" | "달" | "month" | "months" | "mo" => (0, n as i64),
        "년" | "y" | "year" | "years" => (0, 12 * n as i64),
        _ => return None,
    };
    if months != 0 {
        let m = Months::new(months as u32);
        return if sign > 0 { date.checked_add_months(m) } else { date.checked_sub_months(m) };
    }
    date.checked_add_signed(chrono::Duration::days(sign * days))
}

fn eval_date(s: &str, today: NaiveDate) -> Option<CalcOutcome> {
    let mut t = s.trim().to_string();
    let mut until = false;
    for sfx in ["까지 며칠", "까지", "until"] {
        if let Some(r) = t.strip_suffix(sfx) {
            t = r.trim().to_string();
            until = true;
        }
    }
    for pfx in ["until ", "days until ", "d-day "] {
        if let Some(r) = t.strip_prefix(pfx) {
            t = r.trim().to_string();
            until = true;
        }
    }
    // 연산자 위치로 나눈다. 날짜 안의 '-'(2026-12-25)는 공백 없는 숫자 사이이므로 건너뛴다.
    let chars: Vec<char> = t.chars().collect();
    let mut cut: Option<(usize, char)> = None;
    for (i, &c) in chars.iter().enumerate() {
        if c == '+' || c == '-' {
            let prev = i.checked_sub(1).map(|j| chars[j]);
            let next = chars.get(i + 1).copied();
            let inside_date = prev.is_some_and(|p| p.is_ascii_digit()) && next.is_some_and(|n| n.is_ascii_digit());
            if !inside_date {
                cut = Some((i, c));
                break;
            }
        }
    }
    let (base_s, rest) = match cut {
        Some((i, _)) => (chars[..i].iter().collect::<String>(), Some(chars[i..].iter().collect::<String>())),
        None => (t.clone(), None),
    };
    let base = parse_base_date(&base_s, today)?;
    let mut date = base;
    let mut diff = None;
    if let Some(rest) = rest.as_deref().and_then(|r| r.strip_prefix('-'))
        && let Some(other) = parse_base_date(rest, today)
    {
        // 두 날짜의 간격
        diff = Some((base - other).num_days());
    } else if let Some(rest) = rest {
        // 연속 오프셋: "+ 3일 - 1주"
        let mut buf = String::new();
        let mut sign = 0i64;
        let mut items: Vec<(i64, String)> = Vec::new();
        for c in rest.chars() {
            if c == '+' || c == '-' {
                if sign != 0 {
                    items.push((sign, std::mem::take(&mut buf)));
                }
                sign = if c == '+' { 1 } else { -1 };
            } else {
                buf.push(c);
            }
        }
        items.push((sign, buf));
        for (sg, amt) in items {
            date = apply_offset(date, sg, &amt)?;
        }
    }
    let until = until.then(|| (date - today).num_days());
    Some(CalcOutcome::Date { date: diff.is_none().then_some(date), until, diff, expr: s.trim().to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 19).unwrap()
    }

    fn val(q: &str) -> String {
        match evaluate(q, today(), 6, Currency::Off) {
            Some(CalcOutcome::Value { display, .. }) => display,
            other => panic!("{q}: {other:?}"),
        }
    }

    #[test]
    fn arithmetic_fr_lau_100() {
        assert_eq!(val("1+2*3"), "7");
        assert_eq!(val("2^10"), "1,024");
        assert_eq!(val("0.1 + 0.2"), "0.3");
        assert_eq!(val("(1+2)*3"), "9");
        assert_eq!(val("10/4"), "2.5");
        assert_eq!(val("-2^2"), "-4");
        assert_eq!(val("200 + 10%"), "220");
        assert_eq!(val("50%"), "0.5");
        assert_eq!(val("sqrt(16)"), "4");
        assert_eq!(val("3 × 4"), "12");
        assert!(evaluate("42", today(), 6, Currency::Off).is_none());
        assert!(evaluate("1/0", today(), 6, Currency::Off).is_none());
        assert!(evaluate("hello", today(), 6, Currency::Off).is_none());
        assert!(evaluate("1+", today(), 6, Currency::Off).is_none());
    }

    #[test]
    fn units_fr_lau_101() {
        assert_eq!(val("10평"), "33.06 ㎡");
        assert_eq!(val("32평"), "105.79 ㎡");
        assert_eq!(val("100f to c"), "37.78 °C");
        assert_eq!(val("0 c to f"), "32 °F");
        assert_eq!(val("5 마일 km"), "8.05 km");
        assert_eq!(val("1 gib in mb"), "1,073.74 MB");
        assert_eq!(val("2 kg to lb"), "4.41 lb");
        assert_eq!(val("1 km to m"), "1,000 m");
        assert!(evaluate("5 kg to km", today(), 6, Currency::Off).is_none());
    }

    #[test]
    fn dates_fr_lau_102() {
        match evaluate("오늘+3일", today(), 6, Currency::Off) {
            Some(CalcOutcome::Date { date, .. }) => assert_eq!(date, NaiveDate::from_ymd_opt(2026, 11, 22)),
            o => panic!("{o:?}"),
        }
        match evaluate("today + 3 days", today(), 6, Currency::Off) {
            Some(CalcOutcome::Date { date, .. }) => assert_eq!(date, NaiveDate::from_ymd_opt(2026, 11, 22)),
            o => panic!("{o:?}"),
        }
        match evaluate("2026-12-25까지", today(), 6, Currency::Off) {
            Some(CalcOutcome::Date { until, .. }) => assert_eq!(until, Some(36)),
            o => panic!("{o:?}"),
        }
        match evaluate("12월 25일까지", today(), 6, Currency::Off) {
            Some(CalcOutcome::Date { until, .. }) => assert_eq!(until, Some(36)),
            o => panic!("{o:?}"),
        }
        match evaluate("next friday", today(), 6, Currency::Off) {
            Some(CalcOutcome::Date { date, .. }) => assert_eq!(date, NaiveDate::from_ymd_opt(2026, 11, 20)),
            o => panic!("{o:?}"),
        }
        match evaluate("2026-12-25 - 2026-11-19", today(), 6, Currency::Off) {
            Some(CalcOutcome::Date { diff, .. }) => assert_eq!(diff, Some(36)),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn currency_off_fr_lau_103() {
        assert_eq!(evaluate("100 usd", today(), 6, Currency::Off), Some(CalcOutcome::CurrencyDisabled));
        assert_eq!(evaluate("100달러", today(), 6, Currency::Off), Some(CalcOutcome::CurrencyDisabled));
    }

    /// 십진 연산: 이진 부동소수점에서 어긋나는 식이 정확히 나온다. 큰 수와 거듭제곱도 자릿수를 잃지 않는다.
    #[test]
    fn decimal_is_exact_fr_lau_100() {
        let copy = |q: &str| match evaluate(q, today(), 12, Currency::Off) {
            Some(CalcOutcome::Value { copy, .. }) => copy,
            o => panic!("{q}: {o:?}"),
        };
        assert_eq!(copy("0.1 + 0.2"), "0.3");
        assert_eq!(copy("0.1 * 3 - 0.3"), "0");
        assert_eq!(copy("1.005 * 1000"), "1005");
        assert_eq!(copy("4.35 * 100"), "435");
        assert_eq!(copy("9007199254740993 + 0"), "9007199254740993");
        assert_eq!(copy("2^64"), "18446744073709551616");
        assert_eq!(copy("10 / 3 * 3"), "10");
        assert_eq!(copy("2^-1"), "0.5");
        assert_eq!(copy("sqrt(2)^2"), "2");
        assert_eq!(copy("sin(0)"), "0");
        // 십진 범위를 넘으면 f64로 이어서 계산한다.
        assert!(copy("2^200").contains('e'));
        assert!(evaluate("0^-1", today(), 6, Currency::Off).is_none());
        assert!(evaluate("sqrt(-1)", today(), 6, Currency::Off).is_none());
        assert!(evaluate("1.2.3 + 1", today(), 6, Currency::Off).is_none());
    }

    #[test]
    fn korean_numbers_fr_lau_105() {
        for (q, want) in [
            ("3만 5천", "35,000"),
            ("3만5천", "35,000"),
            ("3만 5000", "35,000"),
            ("1.5억 / 12", "12,500,000"),
            ("3천만 + 1", "30,000,001"),
            ("2조 3억 4만", "2,000,300,040,000"),
            ("1만 * 2", "20,000"),
            ("삼백이십 + 5", "325"),
            ("이만 / 2", "10,000"),
            ("1천5백 - 500", "1,000"),
        ] {
            assert_eq!(val(q), want, "{q}");
        }
        assert_eq!(val("3천평"), "9,917.36 ㎡");
        // 보통 낱말은 수가 되지 않는다.
        for q in ["만", "백", "이백", "만일", "천 원", "조경", "5만 3만"] {
            assert!(!matches!(evaluate(q, today(), 6, Currency::Off), Some(CalcOutcome::Value { .. })), "{q}");
        }
    }

    #[test]
    fn currency_on_uses_table_fr_lau_103() {
        let table = RateTable::parse(
            br#"{"base":"EUR","date":"2026-11-18","rates":{"USD":1.1,"KRW":1650,"JPY":165,"DKK":7.5}}"#,
            1_000,
        )
        .unwrap();
        let on = |now| Currency::On { table: Some(&table), now };
        let get = |q: &str, now| match evaluate(q, today(), 6, on(now)) {
            Some(CalcOutcome::Currency { display, stale, .. }) => (display, stale),
            o => panic!("{q}: {o:?}"),
        };
        assert_eq!(get("100 usd", 1_000), ("150,000 KRW".into(), false));
        assert_eq!(get("100달러", 1_000).0, "150,000 KRW");
        assert_eq!(get("$100 to eur", 1_000).0, "90.91 EUR");
        assert_eq!(get("3만원", 1_000).0, "20 USD");
        assert_eq!(get("3만원 엔으로", 1_000).0, "3,000 JPY");
        assert_eq!(get("15 dkk eur", 1_000).0, "2 EUR");
        assert!(get("100 usd", 1_000 + STALE_SECS + 1).1, "24시간이 지나면 오래됨");
        let none = Currency::On { table: None, now: 0 };
        assert_eq!(evaluate("100 usd", today(), 6, none), Some(CalcOutcome::CurrencyUnavailable));
        // 환율이 켜져 있어도 단위와 산술은 그대로다.
        assert!(matches!(evaluate("32평", today(), 6, on(0)), Some(CalcOutcome::Value { .. })));
        assert!(matches!(evaluate("1+1", today(), 6, on(0)), Some(CalcOutcome::Value { .. })));
    }

    proptest::proptest! {
        /// 어떤 입력에도 패닉하지 않는다.
        #[test]
        fn never_panics_fr_lau_100(q in "[0-9+*/^%().,a-z 만천억원평$-]{0,40}") {
            let _ = evaluate(&q, today(), 6, Currency::Off);
            let _ = evaluate(&q, today(), 6, Currency::On { table: None, now: 0 });
        }

        /// 소수 덧셈은 정수로 한 계산과 같다.
        #[test]
        fn decimal_addition_matches_integers_fr_lau_100(a in 0i64..1_000_000_000, b in 0i64..1_000_000_000) {
            let f = |n: i64| format!("{}.{:03}", n / 1000, n % 1000);
            let r = evaluate(&format!("{} + {}", f(a), f(b)), today(), 6, Currency::Off);
            let want = f(a + b);
            let want = want.trim_end_matches('0').trim_end_matches('.').to_string();
            let ok = matches!(r, Some(CalcOutcome::Value { copy, .. }) if copy == want);
            proptest::prop_assert!(ok);
        }

        /// 한국어 수는 값이 보존된다.
        #[test]
        fn korean_round_trip_fr_lau_105(man in 1u64..10_000, rest in 1u64..10_000) {
            let r = evaluate(&format!("{man}만 {rest} + 0"), today(), 6, Currency::Off);
            let want = (man * 10_000 + rest).to_string();
            let ok = matches!(r, Some(CalcOutcome::Value { copy, .. }) if copy == want);
            proptest::prop_assert!(ok);
        }
    }
}
