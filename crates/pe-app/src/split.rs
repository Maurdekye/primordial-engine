//! The split on proof (the split-on-proof item, version A; design 34 with its 2-player delta and its section 14, and
//! the user's answers of 2026-12-14: removal on proof at every size, "2 in 3 players yes in 2 its just a split").
//!
//! - **Proof** is evidence signed by the accused that no unmodified game produces and every machine judges alike:
//!   pe-agree's `Equivocation` (two signed entries at one place of a chain) and `BrokenPromise` (an entry stamped below
//!   the author's signed next-stamp frame; pe-agree's `submit` refuses any own entry below it, so an honest member
//!   can't sign one: that guard lands first, on its own). A forged admin claim already removes its author in every
//!   fold. A bad signature is not proof: it is the sending machine's fault, never the named author's. Nothing
//!   unprovable (a fingerprint mismatch, back-dating inside the window, the rate, silence) moves anyone.
//! - **The removal** is an admin's: this machine's game signs `Remove{X, Split}` once it holds a proof against a
//!   present member X and its own member is an admin. Every machine applies it as a kick at its stamp; its reason makes
//!   every machine tell it as a split. A non-admin's game does nothing (version A's limit; every member is an admin by
//!   default).
//! - **At 3 members or more** the removal reaches everyone, X included, whose game goes to a session of its own.
//! - **At exactly 2** (this game's own present set) it is "just a split": each side carries on in its own copy. The
//!   game holding the proof (H) has pe-net close X's link with code 10 first, which also refuses every later handshake
//!   of X, and only then signs the removal, so the entry never reaches X. X's game splits in turn on the code (the
//!   mirror, below). Each side's fold then raises `Kicked{reason: Split}` for the other, and crate::news tells both the
//!   same 2-player line.
//! - **The 2-player path only when it is really two** (@engine-architect): the game holding the proof takes it only if
//!   its present set is two and no join is under way here (its inviter holds a join or builders, or a joiner another
//!   member let in is held, introduced or pending). Otherwise it takes the 3+ path: it signs, closing nothing, so no
//!   code 10 goes out. pe-agree keeps entries by their sender, not their author, so a third machine linked to both
//!   sides could otherwise carry X's `Remove{H, Split}` to H, and stamped below H's own it would take H out of H's own
//!   world, the outcome the 2-player ruling forbids, on the honest side.
//! - **The mirror, at any size** (design 34, 14.1): a game whose link to a present member H was closed with code 10,
//!   and that holds the admin grant, refuses H and signs `Remove{H, Split}` whatever its own member count, so a third
//!   member X admitted that H never heard of doesn't leave H a silent member of their copy. It is safe: H sends code 10
//!   only with no join under way there, so no third machine was linked to H, and with H's link to X closed and refused
//!   nobody else can introduce one to H. A modified H only removes itself, and an admin X could kick H by hand. Two
//!   narrow races are accepted for M2 (@engine-architect, design 34 14.4): a join under way at X only, or X's
//!   `Admit` of a joiner already in H's inbound queue when H decides, lets the joiner carry one side's removal to the
//!   other; with no agreed now either removal may sort first, so either side may be the one sent away.
//! - **If pe-net's command queue is full**, the close is dropped and the removal is still signed: at 2 players that is
//!   the 3+ outcome for X, whose own fold takes it out.
//! - **The mirror doesn't know which connection was refused** (@engine-architect's Low): pe-net's refusal doesn't say
//!   whether it closed a session link (H's close, the case meant) or a join handshake X dialled. On the 3+ path, if X's
//!   game join-dialled H after H's fold took X out but before X's own did, H's code 10 would have X sign
//!   `Remove{H, Split}`, which could sort before H's removal of X in a third member's fold. An honest game doesn't
//!   join-dial a session it is in, and a modified X could kick H by hand anyway, so it adds no power.
//! - **Limits of version A:** a game without the admin grant neither signs nor mirrors, so at 2 players the other side
//!   stays a silent member of its copy and settling there waits on it; a modified game that gets code 10 and doesn't
//!   sign leaves an honest third member with a silent member until a person kicks it (design 34, 14.1); and if H loses
//!   its admin grant between the close and the signing, its removal waits for the grant while X has already mirrored,
//!   so H keeps X as a silent member. None of these can happen while every member is an admin, the default.
//! - **The session refuses the key** at the join, for as long as it runs, when this game holds a proof against it, acted
//!   on it, or saw it split off (`Kicked{key, reason: Split}`), whoever signed it (design 34, 14.2), and only while the
//!   key is not in this game's own present set (14.3): a present member's reconnect is taken as today, and it leaves
//!   when the removal applies. Refused with code 10, a present member's honest game would mirror and remove the proof
//!   holder. The way back is a new session together. A member admitted later holds none of these and could let the key
//!   in (an accepted limit).
//! - **An undone split** (`Kicked{undone, reason: Split}`: the removal lost its effect) is acted on again while the
//!   proof is held and the member is present.
//!
//! This module only decides; crate::net's member hook carries the steps out.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::{AgreeEvent, MemberKey, RemoveReason};

use pe_net::lifecycle::Refusal;

use crate::leave::{capitalized, player};

/// What the member hook does for a decision, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Close this key's links with pe-net's `Split` code and refuse its every handshake from now on.
    Close(MemberKey),
    /// Sign `Remove{key, Split}` on this member's chain.
    Sign(MemberKey),
}

/// The proofs this machine holds and the keys its session split from.
#[derive(Debug, Default)]
pub struct Splits {
    /// Each key proven to cheat here, and the evidence for the log.
    proven: BTreeMap<MemberKey, String>,
    /// The keys acted on (steps issued): each once, until its split is undone or its steps couldn't be carried out.
    acted: BTreeSet<MemberKey>,
    /// The keys seen split off here (`Kicked{key, reason: Split}`), whoever signed it.
    seen: BTreeSet<MemberKey>,
    /// Evidence lines for the log, taken once.
    log: Vec<String>,
}

/// The 2-player notice, the same on both sides (design 34, 13.4).
pub fn split_two(other: MemberKey) -> String {
    format!("The session split. You and {} each carry on in your own copy of this world.", capitalized(player(other)))
}

/// The notice for the players who stay, at 3 or more.
pub fn split_stayers(gone: MemberKey) -> String {
    format!("The session split: {} is no longer in it.", capitalized(player(gone)))
}

/// A split that lost its effect: the member is back.
pub fn split_undone(back: MemberKey) -> String {
    format!("{} is back: the split didn't take effect.", capitalized(player(back)))
}

/// The notice for the player who is out, at 3 or more.
pub const SPLIT_OUT: &str = "Your session split: you're no longer in it. You're in a session of your own.";

/// What a player refused at the join is told.
pub const SPLIT_REFUSED: &str = "That session and yours split, so it can't take you back: one of you presses New session, and the other joins them by address.";

impl Splits {
    /// Takes this tick's events: the proofs (against any other key, once each) and the splits seen.
    pub fn events(&mut self, events: &[AgreeEvent], me: Option<MemberKey>) {
        for e in events {
            let (author, what) = match e {
                AgreeEvent::Kicked { member, undone, reason: RemoveReason::Split, .. } => {
                    if *undone {
                        self.seen.remove(member);
                        self.acted.remove(member);
                    } else {
                        self.seen.insert(*member);
                    }
                    continue;
                }
                AgreeEvent::Equivocation { author, chain, seq } => {
                    (*author, format!("a fork of chain {chain:?} at seq {seq}"))
                }
                AgreeEvent::BrokenPromise { author, chain, seq, stamp, next } => (
                    *author,
                    format!("chain {chain:?} seq {seq} stamped at {} below its announced next {}", stamp.0, next.0),
                ),
                _ => continue,
            };
            if Some(author) == me || self.proven.contains_key(&author) {
                continue;
            }
            self.log.push(format!("split: proof against {}: {what}", player(author)));
            self.proven.insert(author, what);
        }
    }

    /// The steps for the proofs held, given this member, whether it holds the admin grant, its own present set, and
    /// whether a join is under way here (module doc). Each proven present member is acted on once.
    pub fn decide(&mut self, me: MemberKey, admin: bool, members: &[MemberKey], joining: bool) -> Vec<Step> {
        if !admin || !members.contains(&me) {
            return Vec::new();
        }
        let due: Vec<MemberKey> = (self.proven.keys())
            .filter(|k| **k != me && members.contains(k) && !self.acted.contains(k))
            .copied()
            .collect();
        let mut out = Vec::new();
        for k in due {
            self.acted.insert(k);
            if members.len() == 2 && !joining {
                out.extend([Step::Close(k), Step::Sign(k)]);
            } else {
                out.push(Step::Sign(k));
            }
        }
        out
    }

    /// `peer`, a present member, closed this member's link with pe-net's `Split` code: an admin's game splits in turn,
    /// at any size and whether or not a join is under way here (module doc, the mirror).
    pub fn link_split(&mut self, peer: MemberKey, me: MemberKey, admin: bool, members: &[MemberKey]) -> Vec<Step> {
        if peer == me || !admin || !members.contains(&me) || !members.contains(&peer) || !self.acted.insert(peer) {
            return Vec::new();
        }
        self.log.push(format!("split: {} closed its link to this machine with the split code", player(peer)));
        vec![Step::Close(peer), Step::Sign(peer)]
    }

    /// Whether the session refuses `key` at the join: this game holds a proof against it, acted on it, or saw it split
    /// off (design 34, 14.2), and `key` is not in its own present set `members` (14.3: a present member's reconnect is
    /// taken as today).
    pub fn refuses(&self, key: &MemberKey, members: &[MemberKey]) -> bool {
        !members.contains(key) && (self.proven.contains_key(key) || self.acted.contains(key) || self.seen.contains(key))
    }

    /// The refusal of a join request from `key` (design 34, 6 and 14.3; @neon-reviewer's High): `None` unless the
    /// session refuses the key ([`Splits::refuses`]). A join (its hello carries a token: an invite's or an address
    /// ticket) gets code 10, so the player is told to start a new session. A session redial or mesh dial (no token) gets
    /// code 9, a removal, never code 10: on the 3+ path such a dial can arrive before pe-net holds the new member list,
    /// and code 10 would have the key's honest game, whose own fold may not have taken it out yet, mirror and remove
    /// this one.
    pub fn join_refusal(&self, key: &MemberKey, members: &[MemberKey], token: &[u8]) -> Option<Refusal> {
        if !self.refuses(key, members) {
            return None;
        }
        Some(if token.is_empty() { Refusal::removed() } else { Refusal::split() })
    }

    /// The evidence lines since the last call, for the log only.
    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::agree::{Fault, FaultKind, VoidReason};
    use pe_seams::{ChainId, CutRef, EntryRef, Frame, Hash, LineId};

    const ME: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const C: MemberKey = MemberKey([3; 32]);
    const D: MemberKey = MemberKey([4; 32]);

    fn broke(k: MemberKey) -> AgreeEvent {
        AgreeEvent::BrokenPromise {
            author: k,
            chain: ChainId(Hash([7; 32])),
            seq: 3,
            stamp: Frame(60),
            next: Frame(90),
        }
    }

    fn forked(k: MemberKey) -> AgreeEvent {
        AgreeEvent::Equivocation { author: k, chain: ChainId(Hash([8; 32])), seq: 5 }
    }

    fn kicked(k: MemberKey, undone: bool) -> AgreeEvent {
        AgreeEvent::Kicked { member: k, at: Frame(9), undone, reason: RemoveReason::Split }
    }

    #[test]
    fn an_admin_holding_a_proof_signs_the_split_once_at_every_size() {
        for members in [vec![ME, B, C], vec![ME, B, C, D]] {
            let mut s = Splits::default();
            s.events(&[broke(B)], Some(ME));
            assert_eq!(s.decide(ME, true, &members, false), vec![Step::Sign(B)], "{} members", members.len());
            assert_eq!(s.decide(ME, true, &members, false), vec![], "once");
            let out: Vec<MemberKey> = members.iter().copied().filter(|k| *k != B).collect();
            assert!(s.refuses(&B, &out) && !s.refuses(&C, &out));
        }
        // A fork is proof too, and two proofs against one key are acted on once.
        let mut s = Splits::default();
        s.events(&[forked(C), broke(C)], Some(ME));
        assert_eq!(s.decide(ME, true, &[ME, B, C], false), vec![Step::Sign(C)]);
    }

    #[test]
    fn at_two_members_the_link_closes_before_the_split_is_signed() {
        let mut s = Splits::default();
        s.events(&[broke(B)], Some(ME));
        assert_eq!(s.decide(ME, true, &[ME, B], false), vec![Step::Close(B), Step::Sign(B)]);
    }

    /// (@engine-architect's edge) A join under way here: the game holding the proof takes the 3+ path, signing and
    /// closing nothing, so no code 10 goes out.
    #[test]
    fn with_a_join_under_way_the_proof_holder_closes_nothing() {
        let mut s = Splits::default();
        s.events(&[broke(B)], Some(ME));
        assert_eq!(s.decide(ME, true, &[ME, B], true), vec![Step::Sign(B)]);
    }

    #[test]
    fn a_non_admin_holding_a_proof_does_nothing_until_it_is_an_admin_but_refuses_the_key() {
        let mut s = Splits::default();
        s.events(&[broke(B)], Some(ME));
        assert_eq!(s.decide(ME, false, &[ME, B, C], false), vec![]);
        assert!(s.refuses(&B, &[ME, C]), "it holds the proof: refused at the join once out (14.2)");
        assert!(!s.refuses(&B, &[ME, B, C]), "a present member's reconnect is taken as today (14.3)");
        assert_eq!(s.decide(ME, true, &[ME, B, C], false), vec![Step::Sign(B)]);
    }

    #[test]
    fn no_proof_against_this_machine_s_own_member_or_a_key_already_out() {
        let mut s = Splits::default();
        s.events(&[broke(ME)], Some(ME));
        assert_eq!(s.decide(ME, true, &[ME, B], false), vec![]);
        s.events(&[broke(D)], Some(ME));
        assert_eq!(s.decide(ME, true, &[ME, B, C], false), vec![], "D isn't present");
        assert!(s.refuses(&D, &[ME, B, C]), "but refused at the join");
        assert!(s.take_log().iter().all(|l| !l.contains(&player(ME))), "no evidence line about this machine");
    }

    /// What the design calls unprovable, as pe-agree raises it, moves nobody; a bad signature is the sending
    /// machine's fault, never the named author's.
    #[test]
    fn unprovable_events_move_nobody() {
        let mut s = Splits::default();
        let at = Frame(7);
        let entry = EntryRef(Hash([5; 32]));
        let cut = CutRef { line: LineId::origin(), height: 0, frame: at };
        let refused = |kind| AgreeEvent::Refused { entry, author: B, kind };
        let fault = |kind| AgreeEvent::Fault(Fault { from: C, author: Some(B), kind, detail: String::new() });
        s.events(
            &[
                AgreeEvent::Kicked { member: B, at, undone: false, reason: RemoveReason::Admin },
                AgreeEvent::Left { member: C, at, undone: false },
                AgreeEvent::Unconfirmed { since: at },
                refused(FaultKind::BadSignature),
                fault(FaultKind::BadSignature),
                refused(FaultKind::Equivocation),
                refused(FaultKind::RateExceeded),
                refused(FaultKind::Malformed),
                refused(FaultKind::StampAhead),
                AgreeEvent::Voided { entry, author: B, reason: VoidReason::BackStamped, cut },
            ],
            Some(ME),
        );
        assert_eq!(s.decide(ME, true, &[ME, B, C], false), vec![]);
        assert!(!s.refuses(&B, &[ME, C]) && s.take_log().is_empty());
    }

    /// The mirror (design 34, 14.1): on a code 10 from a present member, an admin's game splits in turn, once, at any
    /// size and with a join under way; never without the admin grant or for a key not present.
    #[test]
    fn the_other_side_splits_in_turn_on_the_code_at_any_size() {
        for members in [vec![ME, B], vec![ME, B, C]] {
            let mut s = Splits::default();
            assert_eq!(s.link_split(B, ME, true, &members), vec![Step::Close(B), Step::Sign(B)], "{members:?}");
            assert!(s.refuses(&B, &[ME]));
            assert_eq!(s.link_split(B, ME, true, &members), vec![], "once");
        }
        let mut s = Splits::default();
        assert_eq!(s.link_split(B, ME, false, &[ME, B]), vec![], "no admin grant");
        assert_eq!(s.link_split(D, ME, true, &[ME, B, C]), vec![], "not present");
    }

    /// (Design 34, 14.2) A key seen split off is refused at the join by a game that never acted on it; an undone split
    /// is acted on again while the proof is held and the member is present.
    #[test]
    fn a_split_seen_is_refused_and_an_undone_one_is_acted_on_again() {
        let mut s = Splits::default();
        s.events(&[kicked(B, false)], Some(ME));
        assert!(s.refuses(&B, &[ME, C]), "seen split off, never acted on here");
        assert!(!s.refuses(&B, &[ME, B, C]), "but taken back while still present (an undone split)");
        let mut s = Splits::default();
        s.events(&[broke(B)], Some(ME));
        assert_eq!(s.decide(ME, true, &[ME, B, C], false), vec![Step::Sign(B)]);
        s.events(&[kicked(B, false)], Some(ME));
        assert_eq!(s.decide(ME, true, &[ME, B, C], false), vec![]);
        s.events(&[kicked(B, true)], Some(ME));
        assert_eq!(s.decide(ME, true, &[ME, B, C], false), vec![Step::Sign(B)], "acted on again");
    }

    /// (@neon-reviewer's High) A join from a refused key gets code 10; a session redial or mesh dial (no token) gets
    /// code 9, never code 10, which would have the key's honest game mirror; a key not refused, or present, gets none.
    #[test]
    fn only_a_join_is_refused_with_the_split_code() {
        let mut s = Splits::default();
        s.events(&[kicked(B, false)], Some(ME));
        assert_eq!(s.join_refusal(&B, &[ME, C], b"ticket"), Some(Refusal::split()));
        assert_eq!(s.join_refusal(&B, &[ME, C], b""), Some(Refusal::removed()));
        assert_eq!(s.join_refusal(&B, &[ME, B, C], b"ticket"), None, "present");
        assert_eq!(s.join_refusal(&D, &[ME, C], b"ticket"), None, "not refused");
    }

    #[test]
    fn the_notices_name_nobody_as_having_done_anything() {
        for line in [split_two(B), split_stayers(B), split_undone(B), SPLIT_OUT.to_string(), SPLIT_REFUSED.to_string()]
        {
            let l = line.to_lowercase();
            for word in ["cheat", "liar", "caught", "proof", "fault", "ban", "removed", "admin"] {
                assert!(!l.contains(word), "{line:?} says {word:?}");
            }
            assert!(l.contains("split"), "{line:?}");
        }
    }
}
