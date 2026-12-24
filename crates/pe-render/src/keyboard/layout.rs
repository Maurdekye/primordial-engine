//! The in-game keyboard's letters: each language's rows, the symbols, what a held key offers, and where every key lies.

/// The languages the keyboard has rows for: every letter here is in the embedded font.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Language {
    #[default]
    English,
    German,
    French,
    Spanish,
    Russian,
    Greek,
}

impl Language {
    pub const ALL: [Language; 6] =
        [Language::English, Language::German, Language::French, Language::Spanish, Language::Russian, Language::Greek];

    /// What its key says, and what the settings store keeps.
    pub fn code(self) -> &'static str {
        match self {
            Language::English => "EN",
            Language::German => "DE",
            Language::French => "FR",
            Language::Spanish => "ES",
            Language::Russian => "RU",
            Language::Greek => "EL",
        }
    }

    pub fn from_code(code: &str) -> Option<Language> {
        Language::ALL.into_iter().find(|l| l.code() == code)
    }

    /// The one after it, round.
    pub fn next(self) -> Language {
        let at = Language::ALL.iter().position(|l| *l == self).unwrap_or(0);
        Language::ALL[(at + 1) % Language::ALL.len()]
    }

    fn rows(self) -> [&'static str; 3] {
        match self {
            Language::English => ["qwertyuiop", "asdfghjkl", "zxcvbnm"],
            Language::German => ["qwertzuiopü", "asdfghjklöä", "yxcvbnmß"],
            Language::French => ["azertyuiop", "qsdfghjklm", "wxcvbn'"],
            Language::Spanish => ["qwertyuiop", "asdfghjklñ", "zxcvbnm"],
            Language::Russian => ["йцукенгшщзхъ", "фывапролджэ", "ячсмитьбю"],
            Language::Greek => ["ςερτυθιοπ", "ασδφγηξκλ", "ζχψωβνμ"],
        }
    }
}

const SYMBOLS: [&str; 3] = ["1234567890", "@#%&-+()/:", "*\"'_=;!?"];

/// What holding `c` offers beside it, in the order they appear.
pub fn alternatives(c: char) -> &'static str {
    match c {
        'a' => "áàâäãåæ",
        'c' => "çčć",
        'd' => "ðď",
        'e' => "éèêëěę",
        'g' => "ğ",
        'i' => "íìîïı",
        'l' => "ł",
        'n' => "ñňń",
        'o' => "óòôöõøœ",
        'r' => "ř",
        's' => "ßšśş",
        't' => "þť",
        'u' => "úùûüů",
        'y' => "ýÿ",
        'z' => "žźż",
        'е' => "ё",
        'α' => "ά",
        'ε' => "έ",
        'η' => "ή",
        'ι' => "ίϊΐ",
        'ο' => "ό",
        'υ' => "ύϋΰ",
        'ω' => "ώ",
        '(' => "[{<",
        ')' => "]}>",
        '/' => "\\|",
        '-' => "–—~",
        '\'' => "‘’`",
        '"' => "“”„«»",
        '=' => "≠≈",
        '+' => "±×÷",
        '%' => "°",
        '1' => "¹",
        '2' => "²",
        '3' => "³",
        '?' => "¿",
        '!' => "¡",
        '*' => "•",
        '$' => "€£¥",
        '.' => "…,:",
        ',' => ";",
        _ => "",
    }
}

/// `c` as Shift writes it: itself where its capital isn't one letter (`ß`).
pub fn capital(c: char) -> char {
    let mut up = c.to_uppercase();
    match (up.next(), up.next()) {
        (Some(u), None) => u,
        _ => c,
    }
}

/// What a key does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Char(char),
    Shift,
    Backspace,
    /// Between the letters and the symbols.
    Symbols,
    Language,
    Space,
    Paste,
    Enter,
    Left,
    Right,
    Clear,
    /// The text itself: a press moves the caret there.
    Text,
}

/// A key and its rectangle on the board, in metres from its centre at scale 1: left, bottom, right, top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub key: Key,
    pub rect: [f64; 4],
}

impl Placed {
    pub fn holds(&self, at: [f64; 2]) -> bool {
        let [l, b, r, t] = self.rect;
        (l..=r).contains(&at[0]) && (b..=t).contains(&at[1])
    }

    pub fn centre(&self) -> [f64; 2] {
        let [l, b, r, t] = self.rect;
        [(l + r) / 2.0, (b + t) / 2.0]
    }
}

/// The board, and the strip along its top where the text shows.
pub const WIDTH: f64 = 0.63;
pub const HEIGHT: f64 = 0.304;
pub const STRIP: f64 = 0.056;
/// A row's height, the widest key, and the gap between keys.
const ROW: f64 = 0.058;
const PITCH: f64 = 0.056;
const GAP: f64 = 0.006;
const MARGIN: f64 = 0.012;
/// The wide keys at the ends of the last two rows.
const END: f64 = 0.078;

/// Where the text itself shows, between the field's name and the caret's keys.
pub const TEXT: [f64; 4] = [-0.205, HEIGHT / 2.0 - STRIP, 0.145, HEIGHT / 2.0];

/// Every key of `language`'s letters, or of the symbols.
pub fn place(language: Language, symbols: bool) -> Vec<Placed> {
    let mut out = vec![Placed { key: Key::Text, rect: TEXT }];
    let (top, right) = (HEIGHT / 2.0, WIDTH / 2.0 - MARGIN);
    let mut across = right;
    for (key, w) in [(Key::Clear, 0.068), (Key::Right, 0.044), (Key::Left, 0.044)] {
        out.push(Placed { key, rect: [across - w + GAP / 2.0, top - STRIP + GAP, across - GAP / 2.0, top - GAP] });
        across -= w;
    }
    let row = |i: usize| {
        let t = top - STRIP - i as f64 * ROW;
        (t - ROW + GAP / 2.0 - 0.002, t - GAP / 2.0 - 0.002)
    };
    let rows = if symbols { SYMBOLS } else { language.rows() };
    for (i, letters) in rows.iter().enumerate() {
        let n = letters.chars().count() as f64;
        let room = 2.0 * right - if i == 2 { 2.0 * END } else { 0.0 };
        let pitch = PITCH.min(room / n);
        let (b, t) = row(i);
        for (j, c) in letters.chars().enumerate() {
            let x = (j as f64 - (n - 1.0) / 2.0) * pitch;
            out.push(Placed { key: Key::Char(c), rect: [x - (pitch - GAP) / 2.0, b, x + (pitch - GAP) / 2.0, t] });
        }
        if i == 2 {
            // Beside the letters, and never past the board's edge.
            let inner = n / 2.0 * pitch;
            let outer = (inner + END).min(right);
            // The symbols have no capitals.
            let left = if symbols { Key::Char('$') } else { Key::Shift };
            out.push(Placed { key: left, rect: [-outer, b, -inner - GAP / 2.0, t] });
            out.push(Placed { key: Key::Backspace, rect: [inner + GAP / 2.0, b, outer, t] });
        }
    }
    let (b, t) = row(3);
    let mut from = -right;
    // Mirrored about the middle.
    let widths = [END, 0.064, 0.05, 2.0 * right - 2.0 * (END + 0.064 + 0.05), 0.05, 0.064, END];
    let keys = [Key::Symbols, Key::Language, Key::Char(','), Key::Space, Key::Char('.'), Key::Paste, Key::Enter];
    for (key, w) in keys.into_iter().zip(widths) {
        out.push(Placed { key, rect: [from + GAP / 2.0, b, from + w - GAP / 2.0, t] });
        from += w;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ab_glyph::Font;

    /// No key lies off the board or over another, and the whole is mirrored about the middle but for its letters.
    #[test]
    fn every_language_s_keys_fit_the_board_and_none_overlap() {
        for l in Language::ALL {
            for symbols in [false, true] {
                let keys = place(l, symbols);
                for (i, a) in keys.iter().enumerate() {
                    let [x0, y0, x1, y1] = a.rect;
                    assert!(x0 < x1 && y0 < y1, "{l:?} {a:?}");
                    assert!(x0 >= -WIDTH / 2.0 && x1 <= WIDTH / 2.0, "{l:?} {a:?}");
                    assert!(y0 >= -HEIGHT / 2.0 && y1 <= HEIGHT / 2.0, "{l:?} {a:?}");
                    assert!(x1 - x0 >= 0.036, "{l:?}: too narrow to point at: {a:?}");
                    for b in &keys[i + 1..] {
                        let apart = x1 <= b.rect[0] || b.rect[2] <= x0 || y1 <= b.rect[1] || b.rect[3] <= y0;
                        assert!(apart, "{l:?}: {a:?} over {b:?}");
                    }
                }
            }
        }
    }

    /// Whatever a key writes can be drawn, capitals and held letters too.
    #[test]
    fn the_font_has_every_letter() {
        let has = |c: char| crate::labels::font().glyph_id(c).0 != 0;
        for l in Language::ALL {
            for symbols in [false, true] {
                for p in place(l, symbols) {
                    let Key::Char(c) = p.key else { continue };
                    for c in std::iter::once(c).chain(alternatives(c).chars()) {
                        assert!(has(c) && has(capital(c)), "{l:?}: {c:?}");
                    }
                }
            }
            assert_eq!(Language::from_code(l.code()), Some(l));
        }
        assert!(['←', '→', '⌫', '⇧'].into_iter().all(has));
        assert_eq!((capital('é'), capital('ß'), capital('7')), ('É', 'ß', '7'));
    }

    /// An address can be typed without leaving the symbols, and so can every sign in it from one page.
    #[test]
    fn an_address_s_signs_are_on_the_symbols() {
        let keys = place(Language::English, true);
        for c in "0123456789.:-".chars() {
            assert!(keys.iter().any(|p| p.key == Key::Char(c)), "{c:?}");
        }
    }
}
