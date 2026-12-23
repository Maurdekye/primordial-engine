//! One line of text being typed, with its caret: what every text field of the menu edits, whichever keyboard types (the
//! window's, or the in-game one, pe-render's `keyboard`).

use pe_render::menu::Typed;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextField {
    text: String,
    /// The caret stands before this character.
    caret: usize,
    /// The most characters it takes.
    most: usize,
}

impl TextField {
    pub fn new(most: usize) -> TextField {
        TextField { most, ..Default::default() }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    /// Another text in its place, cut at the most it takes, the caret after it.
    pub fn set(&mut self, text: &str) {
        self.text = text.chars().take(self.most).collect();
        self.caret = self.text.chars().count();
    }

    /// Where character `at` begins in the text's bytes.
    fn byte(&self, at: usize) -> usize {
        self.text.char_indices().nth(at).map_or(self.text.len(), |(i, _)| i)
    }

    /// An editing key: whether it changed the text. Enter, Escape and Paste are its owner's to answer.
    pub fn key(&mut self, k: &Typed) -> bool {
        let long = self.text.chars().count();
        match k {
            Typed::Char(c) if long < self.most => {
                let at = self.byte(self.caret);
                self.text.insert(at, *c);
                self.caret += 1;
                return true;
            }
            Typed::Backspace if self.caret > 0 => {
                self.caret -= 1;
                let at = self.byte(self.caret);
                self.text.remove(at);
                return true;
            }
            Typed::Clear if long > 0 => {
                self.set("");
                return true;
            }
            Typed::Left => self.caret = self.caret.saturating_sub(1),
            Typed::Right => self.caret = (self.caret + 1).min(long),
            Typed::Caret(at) => self.caret = (*at).min(long),
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keys go in and out where the caret stands, by whole characters, and never past the most it takes.
    #[test]
    fn it_edits_at_the_caret_by_whole_characters() {
        let mut f = TextField::new(5);
        for c in "käfé".chars() {
            assert!(f.key(&Typed::Char(c)));
        }
        assert_eq!((f.text(), f.caret()), ("käfé", 4));
        assert!(!f.key(&Typed::Left), "a move changes no text");
        f.key(&Typed::Left);
        assert!(f.key(&Typed::Backspace));
        assert_eq!((f.text(), f.caret()), ("kfé", 1));
        f.key(&Typed::Char('я'));
        assert_eq!((f.text(), f.caret()), ("kяfé", 2));
        f.key(&Typed::Caret(99));
        assert_eq!(f.caret(), 4);
        assert!(f.key(&Typed::Char('!')) && !f.key(&Typed::Char('?')), "full");
        f.key(&Typed::Caret(0));
        assert!(!f.key(&Typed::Backspace) && !f.key(&Typed::Left));
        assert_eq!((f.text(), f.caret()), ("kяfé!", 0));
        assert!(f.key(&Typed::Clear) && !f.key(&Typed::Clear));
        f.set("longer than five");
        assert_eq!((f.text(), f.caret()), ("longe", 5));
    }
}
