//! The log's line for whoever's actions this machine has waited for (1067: a newcomer waited for one player's for 82 s, and nothing said for which).

use std::collections::BTreeMap;
use std::time::Duration;

use pe_seams::statement::LateActions;
use pe_seams::{HostTime, MemberKey};

/// Who is that far behind the present is named.
pub const AFTER_S: u64 = 10;
/// Something else is missing: said again, no sooner than this.
const CHANGED: Duration = Duration::from_secs(5);
/// Nothing changed: said again after this.
const AGAIN: Duration = Duration::from_secs(30);

/// Who was named last, when, and with what missing.
#[derive(Default)]
pub struct Told {
    last: BTreeMap<MemberKey, (HostTime, String)>,
}

impl Told {
    /// The lines due now, of all who are late.
    pub fn lines(&mut self, late: &[LateActions], now: HostTime) -> Vec<String> {
        // Whoever is just about that late comes and goes, and is no news each time.
        self.last.retain(|m, (at, _)| now < at.plus(AGAIN) || late.iter().any(|l| l.who == *m));
        let mut out = Vec::new();
        for l in late {
            let due = self
                .last
                .get(&l.who)
                .is_none_or(|(at, missing)| now >= at.plus(if *missing == l.missing { AGAIN } else { CHANGED }));
            if due {
                self.last.insert(l.who, (now, l.missing.clone()));
                let who = crate::leave::player(l.who);
                out.push(format!(
                    "regions: waits for actions of {who}, here up to {}: missing {}; {}",
                    l.upto.0, l.missing, l.rest
                ));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::Frame;

    /// Said at once, again after 30 s, and after 5 s if something else is missing by then. Being up to date in between changes nothing of that.
    #[test]
    fn somebody_late_is_named_again_only_after_a_while() {
        let late = |missing: &str| {
            let who = MemberKey([7; 32]);
            vec![LateActions { who, upto: Frame(5), missing: missing.into(), rest: String::new() }]
        };
        let at = |s: u64| HostTime(0).plus(Duration::from_secs(s));
        let mut told = Told::default();
        let mut said = |l: &[LateActions], s: u64| told.lines(l, at(s)).len();
        assert_eq!(
            [(0, "a"), (1, "a"), (2, "b"), (5, "b"), (6, "b"), (34, "b"), (35, "b")].map(|(s, m)| said(&late(m), s)),
            [1, 0, 0, 1, 0, 0, 1]
        );
        assert_eq!([said(&[], 36), said(&late("b"), 37), said(&[], 38), said(&late("b"), 65)], [0, 0, 0, 1]);
    }
}
