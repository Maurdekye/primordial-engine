//! `kick <short key>`: a console verb for test harnesses (S1 on M2; @coordinator-opus's ruling, option (a), on
//! @shader-lang's ask). It writes the same `Remove{key, Admin}` an admin's kick writes, through the same path as the
//! inviter's entries (this member's chain, a `Protocol` entry at the frame's stamp), so it is stamped and judged like any
//! other entry and gives no new authority: a member that isn't an admin is refused, and every member judges the
//! `Remove` by the author's role at its place, as any kick.
//!
//! Beside it, armed by the same flag, `role <short key> admin|guest|out|in` writes an admin's decision about a player
//! (`SetStanding`: their role, or that they're kept out until the domain closes, or no longer) and
//! `row <1 to 4> admin|guest` changes who comes in as what (`SetMatrix`; the rows as pe-seams' `Row` has them).
//!
//! It is **not** the player-facing kick. That stays in governance, with its physical artifact (VERISIMILITUDE). Like
//! `fault` it is armed by a runtime flag, `--arm-kick`, and refused without it; never a cargo feature, so the shipped
//! build meets the feature policy.
//!
//! The console thread only records the ask ([`on_command`]); the simulation thread takes it at its next frame
//! ([`take_asked`]), checks that this member is an admin and names one present member by the key's prefix, and writes
//! the entry (`Sim::harness_ask`). Its answer goes to the console from there.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use pe_seams::{ADMIN_ROLE, GUEST_ROLE, Held, RoleId, Row};

static ARMED: AtomicBool = AtomicBool::new(false);
static ASKED: Mutex<Option<Ask>> = Mutex::new(None);

/// What the console asked the simulation thread for. A player by the start of their key, in lower-case hex.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Kick(String),
    /// Their role from now on.
    Role(String, Held),
    /// They are kept out, or let in again.
    KeepOut(String, bool),
    /// Who comes in by this row gets this role.
    Row(Row, RoleId),
}

/// `--arm-kick`: the console's `kick` is accepted from now on.
pub fn arm() {
    ARMED.store(true, Ordering::SeqCst);
}

/// Whether `--arm-kick` armed the verb.
pub fn armed() -> bool {
    ARMED.load(Ordering::SeqCst)
}

/// The console's `kick`, `role` or `row` with its arguments (after the word): records the ask for the simulation thread.
pub fn on_command(word: &str, args: &str) -> Result<String, String> {
    let ask = parse(armed(), word, args)?;
    let said = format!("{word}: asked for{args}; the session writes it at its next frame");
    *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(ask);
    Ok(said)
}

/// What the words ask for, or the refusal: refused unless `armed`; anything else than the usage says is a usage error.
/// Pure, so its row touches neither the armed flag nor the ask that every Sim's tick reads.
fn parse(armed: bool, word: &str, args: &str) -> Result<Ask, String> {
    if !armed {
        return Err(format!("`{word}` is refused: this machine wasn't started with --arm-kick"));
    }
    let hex = |s: &str| {
        let short = s.to_ascii_lowercase();
        (!short.is_empty() && short.chars().all(|c| c.is_ascii_hexdigit())).then_some(short)
    };
    let ask = match (word, &args.split_whitespace().collect::<Vec<_>>()[..]) {
        ("kick", [who]) => hex(who).map(Ask::Kick),
        ("role", [who, "admin"]) => hex(who).map(|k| Ask::Role(k, Held::ADMIN)),
        ("role", [who, "guest"]) => hex(who).map(|k| Ask::Role(k, Held::GUEST)),
        ("role", [who, out @ ("out" | "in")]) => hex(who).map(|k| Ask::KeepOut(k, *out == "out")),
        ("row", [n, role @ ("admin" | "guest")]) => {
            let row = n.parse::<u8>().ok().and_then(|n| Row::from_byte(n.checked_sub(1)?));
            row.map(|r| Ask::Row(r, if *role == "admin" { ADMIN_ROLE } else { GUEST_ROLE }))
        }
        _ => None,
    };
    ask.ok_or_else(|| {
        let usage = match word {
            "role" => "role <short key> admin|guest|out|in",
            "row" => "row <1 to 4> admin|guest",
            _ => "kick <short key>",
        };
        format!("usage: {usage} (the key in hex, as the players' names show it)")
    })
}

/// The ask the console recorded, taken once.
pub fn take_asked() -> Option<Ask> {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refused unarmed; anything but the usage is a usage error; an armed prefix is read in lower case.
    #[test]
    fn the_verbs_are_refused_unarmed_and_read_as_their_usage_says_armed() {
        for word in ["kick", "role", "row"] {
            assert!(parse(false, word, " 1a2b").unwrap_err().contains("--arm-kick"));
            assert!(parse(true, word, " ").unwrap_err().starts_with(&format!("usage: {word}")));
            assert!(parse(true, word, " zz admin").unwrap_err().starts_with("usage"));
        }
        let key = || "1a2b".to_owned();
        assert_eq!(parse(true, "kick", " 1A2B"), Ok(Ask::Kick(key())));
        assert!(parse(true, "kick", " 1A2B out").is_err());
        assert_eq!(parse(true, "role", " 1A2B admin"), Ok(Ask::Role(key(), Held::ADMIN)));
        assert_eq!(parse(true, "role", " 1A2B guest"), Ok(Ask::Role(key(), Held::GUEST)));
        assert_eq!(parse(true, "role", " 1A2B out"), Ok(Ask::KeepOut(key(), true)));
        assert_eq!(parse(true, "role", " 1A2B in"), Ok(Ask::KeepOut(key(), false)));
        assert_eq!(parse(true, "row", " 4 guest"), Ok(Ask::Row(Row::Stranger, GUEST_ROLE)));
        assert_eq!(parse(true, "row", " 1 admin"), Ok(Ask::Row(Row::ConfidantOfAdmin, ADMIN_ROLE)));
        for bad in [" 0 admin", " 5 admin", " 1 out"] {
            assert!(parse(true, "row", bad).is_err(), "{bad}");
        }
    }
}
