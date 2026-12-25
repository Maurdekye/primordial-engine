//! (Regions, step 4) What a player reads once two sides that were apart are one again: whose work is here now, and how much of their own
//! doesn't count any more since the other side was there too. Only where a place they are in has changed by it. While it was being worked
//! out, an admin's card or [`crate::their_world`] said the rest.

use pe_seams::MemberKey;

use crate::joining::names;

/// A return that has just come in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct News {
    /// This player's side was the smaller one: it is their work that came in with the others'.
    pub own: bool,
    /// Whose work came in here.
    pub who: Vec<MemberKey>,
    /// How many of this player's actions don't count any more.
    pub lost: usize,
}

/// The line. `said`: the player has read already that it is merged, since they saw the others' world meanwhile.
pub fn line(n: &News, said: bool) -> Option<String> {
    let lost = match n.lost {
        0 => None,
        1 => Some("1 thing you did while apart didn't count.".to_owned()),
        n => Some(format!("{n} things you did while apart didn't count.")),
    };
    let here = (!said).then(|| {
        let whose = if n.own {
            "you".to_owned()
        } else {
            names(&n.who.iter().map(|k| crate::leave::player(*k)).collect::<Vec<_>>())
        };
        format!("What {whose} did while apart is here now. Things may jump.")
    });
    let all: Vec<String> = here.into_iter().chain(lost).collect();
    (!all.is_empty()).then(|| all.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whoever came back reads of their own work, the others of theirs by name. What doesn't count is said to whom it belongs, also if they
    /// have read the rest already.
    #[test]
    fn each_reads_whose_work_came_in_and_what_of_their_own_didn_t_count() {
        let news = |own, who: &[u8], lost| News { own, who: who.iter().map(|n| MemberKey([*n; 32])).collect(), lost };
        assert_eq!(
            line(&news(true, &[1], 0), false).unwrap(),
            "What you did while apart is here now. Things may jump."
        );
        let theirs = line(&news(false, &[1, 2], 3), false).unwrap();
        let [a, b] = [1, 2].map(|n| crate::leave::player(MemberKey([n; 32])));
        let want = format!(
            "What {a} and {b} did while apart is here now. Things may jump. 3 things you did while apart didn't count."
        );
        assert_eq!(theirs, want);
        assert_eq!(line(&news(true, &[1], 1), true).unwrap(), "1 thing you did while apart didn't count.");
        assert_eq!(line(&news(true, &[1], 0), true), None);
    }
}
