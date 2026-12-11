//! `kick <short key>`: a console verb for test harnesses (S1 on M2; @coordinator-opus's ruling, option (a), on
//! @shader-lang's ask). It writes the same `Remove{key, Admin}` an admin's kick writes, through the same path as the
//! inviter's entries (this member's chain, a `Protocol` entry at the frame's stamp), so it is stamped and judged like any
//! other entry and gives no new authority: a member that isn't an admin is refused, and every member judges the
//! `Remove` by the author's role at its place, as any kick.
//!
//! It is **not** the player-facing kick. That stays in governance, with its physical artifact (VERISIMILITUDE). Like
//! `fault` it is armed by a runtime flag, `--arm-kick`, and refused without it; never a cargo feature, so the shipped
//! build meets the feature policy.
//!
//! The console thread only records the ask ([`on_command`]); the simulation thread takes it at its next frame
//! ([`take_asked`]), checks that this member is an admin and names one present member by the key's prefix, and writes
//! the entry (`Sim::harness_kick`). Its answer goes to the console from there.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static ARMED: AtomicBool = AtomicBool::new(false);
static ASKED: Mutex<Option<String>> = Mutex::new(None);

/// `--arm-kick`: the console's `kick` is accepted from now on.
pub fn arm() {
    ARMED.store(true, Ordering::SeqCst);
}

/// Whether `--arm-kick` armed the verb.
pub fn armed() -> bool {
    ARMED.load(Ordering::SeqCst)
}

/// The console's `kick` with its arguments (after the word): records the ask for the simulation thread.
pub fn on_command(args: &str) -> Result<String, String> {
    let short = parse(armed(), args)?;
    *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(short.clone());
    Ok(format!("kick: asked for {short}; the session writes it at its next frame"))
}

/// The key prefix `kick` names (lower-case hex), or the refusal: refused unless `armed`; empty or non-hex is a usage
/// error. Pure, so its row touches neither the armed flag nor the ask that every Sim's tick reads.
fn parse(armed: bool, args: &str) -> Result<String, String> {
    if !armed {
        return Err("`kick` is refused: this machine wasn't started with --arm-kick".into());
    }
    let short = args.trim().to_ascii_lowercase();
    if short.is_empty() || !short.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("usage: kick <short key> (hex, as the players' names show it)".into());
    }
    Ok(short)
}

/// The ask the console recorded, taken once.
pub fn take_asked() -> Option<String> {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refused unarmed; a non-hex or empty argument is a usage error; an armed prefix is read in lower case.
    #[test]
    fn kick_is_refused_unarmed_and_reads_a_hex_prefix_armed() {
        assert!(parse(false, " 1a2b").unwrap_err().contains("--arm-kick"));
        assert!(parse(true, " ").unwrap_err().starts_with("usage"));
        assert!(parse(true, " zz").unwrap_err().starts_with("usage"));
        assert_eq!(parse(true, " 1A2B").as_deref(), Ok("1a2b"));
    }
}
