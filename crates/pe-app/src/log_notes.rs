//! What the player is told about the entry log on this machine's disk (M3 A8 1f; `Agreement::log_notes`, app.md 4). Each
//! line is about this PC's own disk alone: another player's PC may keep more or less, and none is asked. The texts are
//! @gnosarium-ux's. An absence may be a silent player, or one who hears nothing of this PC while this PC hears them, so
//! no line says who was away; and work that can't merge may still reach a player who takes this PC's world, so none
//! says it never will.

use pe_seams::LogNote;

use crate::leave::player;

/// The line for `note`, if this player is told of it: how much an absence takes is for admins (the user's rule).
pub fn line(note: LogNote, admin: bool) -> Option<String> {
    Some(match note {
        LogNote::Growing { .. } if !admin => return None,
        LogNote::Growing { member, bytes } => format!(
            "Your game and {}'s haven't kept up with each other for a while. This PC is keeping what happened since, so \
             they can merge: {} so far.",
            player(member),
            size(bytes)
        ),
        LogNote::LetGo { member } => format!(
            "This PC is low on disk space, so it deleted what it was keeping for {}. Your games may no longer be able to \
             merge.",
            player(member)
        ),
        LogNote::OwnGoesNext => "This PC is low on disk space. Free some now, or what you did that hasn't reached any \
                                 other player can no longer merge into their game."
            .to_string(),
        LogNote::OwnLetGo => "This PC ran low on disk space, so what you did that hadn't reached any other player can \
                              no longer merge into their game."
            .to_string(),
    })
}

/// `bytes` as the system's own file listings give them (2^30 bytes to the GB).
fn size(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::MemberKey;

    #[test]
    fn only_admins_are_told_what_an_absence_takes_and_everyone_what_went() {
        let member = MemberKey([0x1a; 32]);
        let grown = LogNote::Growing { member, bytes: (21 << 30) / 10 };
        assert_eq!(line(grown, false), None);
        let told = line(grown, true).unwrap();
        assert!(told.contains(&player(member)) && told.ends_with("so they can merge: 2.1 GB so far."), "{told}");
        for admin in [false, true] {
            let gone = line(LogNote::LetGo { member }, admin).unwrap();
            assert!(gone.contains(&player(member)), "{gone}");
            let own = [LogNote::OwnGoesNext, LogNote::OwnLetGo].map(|n| line(n, admin).unwrap());
            for l in [&gone, &own[0], &own[1], &told] {
                assert!(!l.contains("  "), "{l}");
            }
        }
    }
}
