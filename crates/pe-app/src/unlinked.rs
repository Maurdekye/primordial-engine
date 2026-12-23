//! Who here may lose touch with the others if this player leaves now, so that the menu asks before it
//! (@ticket:primordial-engine/a-player-back-from-a-long-dropout-never-settles-a; @coordinator-opus, @engine-architect).
//!
//! The last player who knows everybody holds the others together while somebody comes back from a dropout. The sign of it is
//! that player's own report that their world lacks a part (`pe_diverge::Holds::reporters`), which starts about a second
//! after the return. It can end before that player and somebody who came in meanwhile have a link: then nobody is asked.
//!
//! It only informs. A second press of the same button always leaves, and nothing here waits for anybody.

use std::collections::BTreeSet;

use pe_seams::MemberKey;

/// The `reporters` among those `present`, other than `me`, in the keys' order.
pub fn who(reporters: &BTreeSet<MemberKey>, present: &[MemberKey], me: Option<MemberKey>) -> Vec<MemberKey> {
    reporters.iter().copied().filter(|k| Some(*k) != me && present.contains(k)).collect()
}

/// The log's line when `who` has changed, to count from how often the question would come up.
pub fn news(who: &[MemberKey]) -> String {
    if who.is_empty() {
        return "leaving: everybody is connected".into();
    }
    let names: Vec<String> = who.iter().map(|k| crate::leave::player(*k)).collect();
    format!("leaving would ask first: {} (reports a part missing)", names.join(", "))
}

/// What the menu says of `who`, each named by key, before the player leaves; `None` for nobody.
pub fn warning(who: &[MemberKey]) -> Option<String> {
    let name = |k: &MemberKey| crate::leave::player(*k);
    let (names, are, they) = match who {
        [] => return None,
        [a] => (name(a), "isn't", name(a)),
        [a, b] => (format!("{} and {}", name(a), name(b)), "aren't", "they".into()),
        [a, b, ..] => (format!("{}, {} and others", name(a), name(b)), "aren't", "they".into()),
    };
    let first = crate::leave::capitalized(names);
    Some(format!(
        "{first} {are} fully connected yet. If you leave now, {they} may lose touch with others or miss some of what happened."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const C: MemberKey = MemberKey([2; 32]);
    const X: MemberKey = MemberKey([3; 32]);

    /// Neither this player nor somebody who has left is named.
    #[test]
    fn only_others_who_are_here_are_named() {
        assert_eq!(who(&[ME, C, X].into(), &[ME, C], Some(ME)), [C]);
    }

    /// One sentence, with at most two names.
    #[test]
    fn the_warning_names_two_at_most() {
        let [c, x] = [C, X].map(crate::leave::player);
        let first = |s: String| crate::leave::capitalized(s);
        assert_eq!(warning(&[]), None);
        let one = format!("{} isn't fully connected yet. If you leave now, {c} may lose", first(c.clone()));
        assert!(warning(&[C]).unwrap().starts_with(&one), "{:?}", warning(&[C]));
        assert!(warning(&[C, X]).unwrap().starts_with(&first(format!("{c} and {x} aren't fully connected"))));
        let many = warning(&[C, X, ME]).unwrap();
        assert!(many.starts_with(&first(format!("{c}, {x} and others aren't fully connected"))), "{many}");
    }
}
