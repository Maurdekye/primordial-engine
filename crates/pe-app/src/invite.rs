//! (The Private item) Invite and Remove from the Sessions page (a recent player's row, an invited row) and the console:
//! the ask is recorded here, and the present session's simulation thread takes it at its next frame and writes the
//! world input (`Input::Invite` / `Input::Uninvite`) on this member's own chain, as any input. The world applies it
//! only from an admin (pe-world's `invite_input`), so the ask gives no authority of its own; a refused one changes
//! nothing, and the invited list on the page shows what the world holds.

use std::collections::VecDeque;
use std::sync::Mutex;

use pe_seams::MemberKey;

/// The most asks waiting at once; an older one goes first (a page pressed faster than frames run).
const MAX_WAITING: usize = 16;

static ASKED: Mutex<VecDeque<(MemberKey, bool)>> = Mutex::new(VecDeque::new());

/// Ask to put `key` on the present domain's invited list (`on`), or take it off.
pub fn ask(key: MemberKey, on: bool) {
    let mut q = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() >= MAX_WAITING {
        q.pop_front();
    }
    q.push_back((key, on));
}

/// (The console's `invite <key>` / `uninvite <key>`) The one key of `known` (the invited list, the recent players)
/// whose hex starts with `prefix` (at least 4 hex digits, any case), or why not: none, or more than one.
pub fn pick(prefix: &str, known: &[MemberKey]) -> Result<MemberKey, String> {
    let p = prefix.trim().to_ascii_lowercase();
    if p.len() < 4 || !p.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("name the player by at least 4 hex digits of their key, as \"player 1a2b\" shows it".into());
    }
    let hex = |k: &MemberKey| k.0.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut hits: Vec<MemberKey> = known.iter().filter(|k| hex(k).starts_with(&p)).copied().collect();
    hits.sort();
    hits.dedup();
    match hits.as_slice() {
        [k] => Ok(*k),
        [] => Err(format!("no player you know has a key starting {p} (the invited list and recent players)")),
        _ => Err(format!("{} players' keys start {p}: give more digits", hits.len())),
    }
}

/// The asks waiting, in order, taken.
pub fn take() -> Vec<(MemberKey, bool)> {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefix_names_one_known_key_or_is_refused() {
        let (a, b) = (MemberKey([0x1a; 32]), MemberKey([0x1b; 32]));
        assert_eq!(pick("1A1A", &[a, b]), Ok(a));
        assert!(pick("1a", &[a, b]).is_err(), "too short");
        assert!(pick("ffff", &[a, b]).is_err(), "nobody");
        let c = MemberKey([
            0x1a, 0x1a, 0x1a, 0x1a, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9,
        ]);
        assert!(pick("1a1a", &[a, c]).is_err_and(|e| e.contains("2 players")), "two");
        assert_eq!(pick("1a1a1a1a1a", &[a, c, a]), Ok(a));
    }
}
