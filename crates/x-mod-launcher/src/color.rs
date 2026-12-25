//! 색상 값 텍스트 (FR-LAU-083): `#RGB`, `#RRGGBB`, `#RRGGBBAA`, `rgb()`, `rgba()`, `hsl()`, `hsla()`.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    /// 0–1
    pub a: f64,
}

/// 글 전체가 색상 값일 때만.
pub fn parse(s: &str) -> Option<Color> {
    let s = s.trim();
    if s.len() > 64 {
        return None;
    }
    if let Some(h) = s.strip_prefix('#') {
        if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let long: String = match h.len() {
            3 | 4 => h.chars().flat_map(|c| [c, c]).collect(),
            6 | 8 => h.to_string(),
            _ => return None,
        };
        let v = |i: usize| u8::from_str_radix(&long[i..i + 2], 16).ok();
        let a = if long.len() == 8 { v(6)? as f64 / 255.0 } else { 1.0 };
        return Some(Color { r: v(0)?, g: v(2)?, b: v(4)?, a });
    }
    let low = s.to_ascii_lowercase();
    let (name, args) = low.strip_suffix(')')?.split_once('(')?;
    let hsl = match name.trim() {
        "rgb" | "rgba" => false,
        "hsl" | "hsla" => true,
        _ => return None,
    };
    let parts: Vec<&str> =
        args.split(|c: char| c == ',' || c == '/' || c.is_whitespace()).filter(|p| !p.is_empty()).collect();
    if !(3..=4).contains(&parts.len()) {
        return None;
    }
    let num = |t: &str, percent_of: f64| -> Option<f64> {
        let v: f64 = match t.strip_suffix('%') {
            Some(p) => p.parse::<f64>().ok()? / 100.0 * percent_of,
            None => t.parse().ok()?,
        };
        v.is_finite().then_some(v)
    };
    let a = parts.get(3).map_or(Some(1.0), |t| num(t, 1.0))?;
    if !(0.0..=1.0).contains(&a) {
        return None;
    }
    if hsl {
        let h: f64 = parts[0].trim_end_matches("deg").parse().ok().filter(|h: &f64| h.is_finite())?;
        // 채도와 밝기는 백분율이다.
        let pct = |t: &str| t.strip_suffix('%')?.parse::<f64>().ok().filter(|v| (0.0..=100.0).contains(v));
        let (r, g, b) = hsl_to_rgb(h, pct(parts[1])? / 100.0, pct(parts[2])? / 100.0);
        return Some(Color { r, g, b, a });
    }
    let c = |t: &str| num(t, 255.0).filter(|v| (0.0..=255.0).contains(v)).map(|v| v.round() as u8);
    Some(Color { r: c(parts[0])?, g: c(parts[1])?, b: c(parts[2])?, a })
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let a = s * l.min(1.0 - l);
    let f = |n: f64| {
        let k = (n + h.rem_euclid(360.0) / 30.0) % 12.0;
        ((l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)) * 255.0).round() as u8
    };
    (f(0.0), f(8.0), f(4.0))
}

impl Color {
    pub fn hex(&self) -> String {
        let base = format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b);
        if self.a < 1.0 { format!("{base}{:02X}", (self.a * 255.0).round() as u8) } else { base }
    }

    fn alpha(&self) -> String {
        format!("{}", (self.a * 100.0).round() / 100.0)
    }

    pub fn rgb(&self) -> String {
        if self.a < 1.0 {
            format!("rgba({}, {}, {}, {})", self.r, self.g, self.b, self.alpha())
        } else {
            format!("rgb({}, {}, {})", self.r, self.g, self.b)
        }
    }

    pub fn hsl(&self) -> String {
        let (r, g, b) = (self.r as f64 / 255.0, self.g as f64 / 255.0, self.b as f64 / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let (l, d) = ((max + min) / 2.0, max - min);
        let s = if d == 0.0 { 0.0 } else { d / (1.0 - (2.0 * l - 1.0).abs()) };
        let h = if d == 0.0 {
            0.0
        } else if max == r {
            60.0 * ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            60.0 * ((b - r) / d + 2.0)
        } else {
            60.0 * ((r - g) / d + 4.0)
        };
        let n = |v: f64| format!("{}", (v * 10.0).round() / 10.0);
        let body = format!("{}, {}%, {}%", n(h), n(s * 100.0), n(l * 100.0));
        if self.a < 1.0 { format!("hsla({body}, {})", self.alpha()) } else { format!("hsl({body})") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notations_fr_lau_083() {
        let c = parse("#3366cc").unwrap();
        assert_eq!((c.hex().as_str(), c.rgb().as_str()), ("#3366CC", "rgb(51, 102, 204)"));
        assert_eq!(c.hsl(), "hsl(220, 60%, 50%)");
        for same in ["rgb(51,102,204)", "RGB(51 102 204)", "rgb(20%, 40%, 80%)", "hsl(220, 60%, 50%)", " #3366CC\n"] {
            assert_eq!(parse(same), Some(c), "{same}");
        }
        assert_eq!(parse("#fff").unwrap().hex(), "#FFFFFF");
        assert_eq!(parse("rgba(0,0,0,0.5)").unwrap().hex(), "#00000080");
        assert_eq!(parse("hsl(-120deg 100% 50% / 50%)").unwrap().rgb(), "rgba(0, 0, 255, 0.5)");
        for no in
            ["#12", "#12345", "#ggg", "rgb(1,2)", "rgb(300,0,0)", "hsl(0,1,1)", "color: #fff", "rgb(1,2,3", "#가나"]
        {
            assert_eq!(parse(no), None, "{no}");
        }
    }

    proptest::proptest! {
        #[test]
        fn round_trips_fr_lau_083(r: u8, g: u8, b: u8) {
            let c = Color { r, g, b, a: 1.0 };
            proptest::prop_assert_eq!(parse(&c.hex()), Some(c));
            proptest::prop_assert_eq!(parse(&c.rgb()), Some(c));
            // hsl은 소수 첫째 자리로 적으므로 한 단계 안에서 같다.
            let h = parse(&c.hsl()).unwrap();
            let near = |x: u8, y: u8| x.abs_diff(y) <= 1;
            proptest::prop_assert!(near(h.r, r) && near(h.g, g) && near(h.b, b));
        }

        #[test]
        fn never_panics_fr_lau_083(s in ".{0,40}") {
            let _ = parse(&s);
        }
    }
}
