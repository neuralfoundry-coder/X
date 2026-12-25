//! 문자 기준 단축키 (`command.key_mode = "character"`, specs/10 §11).
//!
//! 훅은 물리 키(미국 배열의 자리)로 판정한다. 문자 기준이면 단축키에 적힌 문자가 지금 배열에서
//! 어느 자리에 있는지 찾아 그 자리의 물리 키로 바꾼다.

use x_pal::KeyLayout;
use x_pal::input::Key;

use Key::*;

/// (물리 키, 그 자리에서 나오는 문자). 같은 것은 적지 않는다. 각 표는 자리바꿈이다.
const DVORAK: &[(Key, Key)] = &[
    (Q, Quote),
    (W, Comma),
    (E, Period),
    (R, P),
    (T, Y),
    (Y, F),
    (U, G),
    (I, C),
    (O, R),
    (P, L),
    (LeftBracket, Slash),
    (RightBracket, Equal),
    (S, O),
    (D, E),
    (F, U),
    (G, I),
    (H, D),
    (J, H),
    (K, T),
    (L, N),
    (Semicolon, S),
    (Quote, Minus),
    (Z, Semicolon),
    (X, Q),
    (C, J),
    (V, K),
    (B, X),
    (N, B),
    (Comma, W),
    (Period, V),
    (Slash, Z),
    (Minus, LeftBracket),
    (Equal, RightBracket),
];
const COLEMAK: &[(Key, Key)] = &[
    (E, F),
    (R, P),
    (T, G),
    (Y, J),
    (U, L),
    (I, U),
    (O, Y),
    (P, Semicolon),
    (S, R),
    (D, S),
    (F, T),
    (G, D),
    (J, N),
    (K, E),
    (L, I),
    (Semicolon, O),
    (N, K),
];
const QWERTZ: &[(Key, Key)] = &[(Y, Z), (Z, Y)];
const AZERTY: &[(Key, Key)] = &[(Q, A), (A, Q), (W, Z), (Z, W), (Semicolon, M), (M, Comma), (Comma, Semicolon)];

fn table(l: KeyLayout) -> &'static [(Key, Key)] {
    match l {
        KeyLayout::Us => &[],
        KeyLayout::Dvorak => DVORAK,
        KeyLayout::Colemak => COLEMAK,
        KeyLayout::Qwertz => QWERTZ,
        KeyLayout::Azerty => AZERTY,
    }
}

/// 이 배열에서 문자 `c`를 내는 물리 키.
pub fn physical_key(l: KeyLayout, c: Key) -> Key {
    table(l).iter().find(|(_, out)| *out == c).map_or(c, |(p, _)| *p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn layouts_are_permutations() {
        for l in [KeyLayout::Us, KeyLayout::Dvorak, KeyLayout::Colemak, KeyLayout::Qwertz, KeyLayout::Azerty] {
            let from: HashSet<_> = table(l).iter().map(|(a, _)| *a).collect();
            let to: HashSet<_> = table(l).iter().map(|(_, b)| *b).collect();
            assert_eq!(from, to, "{l:?}: 두 단축키가 같은 자리로 모이면 안 된다");
            assert_eq!(from.len(), table(l).len());
        }
        assert_eq!(physical_key(KeyLayout::Dvorak, Key::S), Key::Semicolon);
        assert_eq!(physical_key(KeyLayout::Qwertz, Key::Z), Key::Y);
        assert_eq!(physical_key(KeyLayout::Dvorak, Key::Left), Key::Left);
    }
}
