//! Joining (app.md 4; M2 F5 on the F6 switch, api-eng/f5-live-plan.md): A opens the world alone
//! ([`crate::net::Endpoint::open_alone`]) and plays. B joins later: A stamps B's `Admit` at its present s, and B is a
//! member from s in every fold that applies it (admit first, then import: @coordinator-opus's ruling 2026-12-09).
//! B then takes the world from the member furthest forward, at a signed frame about 10 s back (crate::image), and
//! re-runs it to the present.
//!
//! - **pe-app's messages** ([`AppMsg`]) ride the Protocol lane under [`TAG`]:
//!   - `JoinScript` and `JoinScripts`, A to B, once B is welcomed: every script version the world holds (active, or a
//!     pending commit not voided), each with its source archive and its agreed module, then their count;
//!   - `JoinBuilding`, B to A, while B builds them, and `JoinCantBuild`, B to A, if one doesn't build here;
//!   - `JoinReady`, B to A, once B's checks on the welcome passed, its clock is ready and it built every script;
//!   - `JoinAdmitted`, A to B: the `Admit` is in A's chain, stamped at s. A hint only: B is joined when its own fold
//!     applies an `Admit` of it (@world-chunks);
//!   - `JoinSign`, A to B, and `JoinSigned`, B to A, only where B's player is a member already and A may not let their
//!     new game back in on its own right: the signature that lets anybody do it (agreement.md 8, `Return`);
//!   - `JoinImported`, B to A, once B's imported world matched its donor's signed root;
//!   - `JoinCancelled`, B to A, when B's player quits before B's import (@engine-architect's ruling 2026-12-10): B
//!     can't sign a `Leave` before it has the world, so A ends the join at once rather than at `T_join`. If it
//!     admitted B, it writes B's removal as a departure (`Remove { B, Departed }`, which the fold and the world
//!     apply as B's leave), not a kick: B's player simply quit (@engine-architect). Lost (the link drops first),
//!     `T_join` or the link's loss ends it as before, with a kick.
//!
//!   pe-agree's wire messages start with a one-byte tag from 1 up, far below the tag's first byte, so neither can be
//!   read as the other. The simulation thread offers each Protocol message to the hook first
//!   ([`crate::sim::NetHook::claim`]), so agreement never sees pe-app's.
//! - **The inviter** ([`Inviter`]) runs its joins side by side, on the simulation thread through
//!   [`crate::net::MemberHook`] (batch joins, the user's ask of 2026-12-09): joiners that arrive together build together
//!   (at most [`MAX_ADDRESS_BUILDERS`] by address, [`MAX_SOURCE_BUILDERS`] per source address, and the invite's) and are
//!   admitted on consecutive frames once ready. "Together" is each inviter's own ready joiners, so it needs no shared
//!   now. Each join's steps ([`Step`]):
//!   1. the reply a person pastes;
//!   2. B's hello and the welcome, then the world's scripts;
//!   3. `JoinReady`, once B built them (no limit while B says it is building);
//!   4. the `Admit`, written by the simulation thread, then `JoinAdmitted`;
//!   5. B's `JoinImported`;
//!   6. B in this member's present set: joined.
//!
//!   Each step starts `T_join` ([`T_JOIN`]) again, and so does each `JoinBuilding` before the joiner's first ready:
//!   a slow build takes however long it takes (the user's ruling), and A plays on meanwhile. The join fails when a step takes longer, or at once when
//!   B's link closes or B can't build a script ([`couldnt_build`]): every member must build every script (logic.md
//!   6.2b), so a joiner that can't is refused before its `Admit` (@coordinator-opus's ruling). Before the `Admit` a failure costs nothing: A closes B's link, and another reply may come. After
//!   it A stamps a kick of B (`Remove`, reason Admin), so a joiner that never finished leaves everyone's present set;
//!   a kick isn't a ban, and B may join again (@coordinator-opus's ruling 2026-12-09, condition 2). By then only B's silence says
//!   that it failed, and only while nobody else is silent: A may be cut off ([`Inviter::another_silent`]). If A is gone, any
//!   present admin's client kicks it a margin later (@engine-architect's addition; [`Inviter::backup_tick`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use pe_net::lifecycle::{CloseCode, REMOVED, Refusal};
use pe_net_crypto::identity::{Invite, Pin, Reply};
use pe_seams::{
    Admit, Agreement, BackRequest, Frame, GovOp, Hash, HostTime, LineId, MemberKey, Relation, RemoveReason, Signature,
    Signer, SubmitError,
};
use pe_world::components::Who;

use crate::leave::{capitalized, player};
use crate::world::DEV_MEMBER;

/// The backup kick's margin past `T_join` ([`Inviter::backup_tick`]): at least one signature interval (120 frames,
/// 2 s at 60 Hz) plus a link's delay, so a joiner that caught up has had its first frame signature reach this member
/// (@coordinator-opus's ruling 2026-12-09). [I]; the row measures it.
pub const BACKUP_MARGIN: Duration = Duration::from_secs(5);

/// How long nothing is heard of somebody who then counts as silent ([`Inviter::another_silent`]): everybody announces their heads
/// each 250 ms. Far below `T_join`, so a cut is noticed long before a joiner's own silence counts.
const SILENT: Duration = Duration::from_secs(5);

/// How long an admitted joiner whose link closed may go unheard. Well above [`SILENT`]: in a cut its last word can come a moment
/// before the others', and they have to count as silent by then.
const LINK_GONE: Duration = Duration::from_secs(10);

/// Whether `last` is less than `within` ago.
fn just(last: HostTime, now: HostTime, within: Duration) -> bool {
    u128::try_from(now.0.saturating_sub(last.0)).unwrap_or(0) < within.as_nanos()
}

/// Whose frame signatures are held here, with the newest frame of each that was compared: they had caught up by then. Those of an
/// earlier membership are among them for a while. A pair that isn't in step doesn't say how far it was compared: it counts for
/// any frame, since nobody is to be taken out who may be playing.
pub fn signed_here(agree: &dyn Agreement) -> BTreeMap<MemberKey, Frame> {
    use pe_seams::PairState::{CatchingUp, Desynced, InStep, Unknown};
    let mut out = BTreeMap::new();
    for p in agree.pair_states() {
        let newest = match p.state {
            Unknown => None,
            InStep { at } => Some(at),
            CatchingUp { last_in_step } => last_in_step,
            Desynced { .. } => Some(Frame(u64::MAX)),
        };
        for k in [p.a, p.b] {
            if let Some(f) = newest {
                let had = out.entry(k).or_insert(f);
                *had = f.max(*had);
            }
        }
    }
    out
}

/// How long a join may take one step (app.md 4): its steps past `JoinReady` are the `Admit`, `JoinImported` and the
/// joiner's key in the present set, so the fetch and the catch-up each get a whole `T_join`.
pub const T_JOIN: Duration = Duration::from_secs(30);

/// How long the inviter holds a join request it hasn't decided, from a key that may be the next reply's. pe-net closes
/// such a connection at `T_welcome` (10 s, code 8), which the joiner waits through, and the inviter's own dial carries
/// the join then. A held request older than that only welcomes a closed connection, which does nothing.
const HELD: Duration = Duration::from_secs(30);

/// Why a hello is refused once the invite has expired (@engine-architect's L1 on e7dff1eb).
pub const INVITE_EXPIRED: &str = "the invite has expired: ask for a new one";

/// Why a join is refused when the joiner couldn't build one of the world's scripts, as the inviter's console says it
/// (app.md 4): `label` names the script as builds.rs's lines do.
pub fn couldnt_build(label: &str) -> String {
    format!("their machine couldn't build script {label}")
}

/// Why a join is refused once a member its welcome named has left: its clock samples them, and the card as it is now
/// can pass, so a joiner by address joins again (session.rs dials again; an invite's own friend gets [`USE_AGAIN`]).
/// The words are what a joiner by address reads as a reason to dial again.
pub const PLAYERS_CHANGED: &str = "the players changed since the invite was made (a player there left)";

/// Why a friend building by invite is refused when a member its welcome named has left: not a use of theirs, so the
/// invite stays live and unbound, and they use it again (@coordinator-opus's ruling (U), 2026-11-29). Any failure of the
/// friend's own spends it.
pub const USE_AGAIN: &str = "a player left just then: use the same invite again";

/// Why a joiner is refused while the member it joins through is leaving ([`Inviter::leaving`]): any other member can let
/// it in.
pub const LEAVING: &str = "the player you're joining through is leaving: join through another";

/// Why a joiner is refused while the member it joins through plays on in a version of its own ([`Inviter::is_apart`]).
pub const APART: &str = "the player you're joining through couldn't build a script there and plays on in their own version: join through another";

/// How long a returning player's word that lets their new game back in counts ([`BackRequest::until`]), from when it is
/// given: enough for the member that asked to write the `Return` with it, at its next frame as a rule. If it runs out, nobody
/// asks again: the join ends at `T_join`, and the game dials anew.
pub const WORD_COUNTS: Duration = Duration::from_secs(30);

/// A returning player's word, at their new game: whether it was given in this join.
#[derive(Default)]
pub struct Word {
    given: bool,
}

impl Word {
    /// The answer to [`AppMsg::JoinSign`] by `asked`, over the frame it names: signed by this player's `id`, for the new game
    /// `tag`. Once in a join, since a member that keeps to the rules asks once, and never for a frame past the present, nor
    /// while that isn't known: with a second word, whoever holds it could end the new game it was to let in.
    pub fn give(
        &mut self,
        id: &dyn Signer,
        (line, tag, asked): (LineId, [u8; 4], MemberKey),
        since: Frame,
        present: Option<Frame>,
        rate_hz: u32,
    ) -> Option<AppMsg> {
        let present = present.filter(|p| since <= *p && !self.given)?;
        let until = Frame(present.0.saturating_add(WORD_COUNTS.as_secs() * u64::from(rate_hz)));
        let q = BackRequest { line, tag, asked, since, until, sig: Signature([0; 64]) };
        self.given = true;
        Some(AppMsg::JoinSigned { until, sig: id.sign(&q.signed_bytes(&id.key())) })
    }
}

/// How many `T_join`s in all an `Admit` may wait for its key's departure to reach the world
/// ([`Inviter::awaits_departure`]) before the join fails.
const DEPARTURE_WAIT: u64 = 4;

/// Where an opener's session publishes its current invite ([`Inviter::with_invite_slot`]): one per process, kept
/// across sessions like the replies' slot.
pub type InviteNow = Arc<std::sync::Mutex<Option<Published>>>;

/// The opener's current invite, and why no friend can use it now, if none can: the menu's "Invite a friend" says that
/// instead of copying it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub invite: Invite,
    /// [`crate::address::FULL`] once the session holds MAX_PLAYERS, or [`INVITE_IN_USE`] while a friend's join holds it.
    pub unavailable: Option<&'static str>,
    /// The session's pin now: its current epoch and members, as its status card carries it. The invite's own pin is
    /// the session's as it was at the invite's last rotation (domain browser M2: the manager tells a domain it is in
    /// already by this).
    pub pin_now: Option<Pin>,
}

/// Why the opener's current invite can't be passed on while a player's join holds it: it binds to that player, and a
/// fresh one replaces it once they are in, or once their join fails.
pub const INVITE_IN_USE: &str = "a player is joining with your invite: a new one comes once they're in";

/// Why a hello with this session's invite is refused once another player has taken it (joins at n >= 3, the
/// coordinator's ruling 11-28 after @fable-reviewer): an invite binds to the first key that uses it.
pub const INVITE_TAKEN: &str = "another player is using this invite: ask for a new one";

/// Why a hello with this session's invite is refused once the player it bound to is a member.
pub const INVITE_USED: &str = "this invite has been used: ask for a new one";

/// What a player is told whose join finds its key still a member's: it left moments ago and its `Leave` isn't there yet.
/// A game that closed without leaving comes back in its old one's place instead ([`Inviter::on_return_request`]).
pub const STILL_COUNTED: &str = "That session still counts you as a player. Wait a few seconds and join again.";

/// Why the join of a member's game that was let back in, but hadn't finished, ends when the player starts the game again.
pub const STARTED_AGAIN: &str = "you started the game again: join again";

/// Why, as the member it dialled says it to its own player ([`couldnt_join`]).
pub const BACK_AFTER_DROP: &str = "this session still counts them as a player";

/// Why a joiner by address is refused when [`MAX_ADDRESS_BUILDERS`] joiners by address are building already, or
/// [`MAX_SOURCE_BUILDERS`] from its address are: nobody is evicted for it (@coordinator-opus's ruling). It asks again by
/// itself (session.rs `dial_again_by_address`).
pub const BUSY: &str = "busy: other players are joining; try again later";

/// Why a `JoinReady` from a key that isn't building here is refused: never the start of a join.
pub const NOT_JOINING: &str = "this session holds no join of yours";

/// Whom this member may let in, by its rights in the agreed table (guest rights). An `Admit` without the right for it does
/// nothing, or takes its author out for a forger, so an honest game never writes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LetsIn {
    /// An admin.
    Anyone,
    /// [`pe_seams::ROLE_ADMIT`] alone: its own player's friends, while the domain is open to friends or to anyone. The
    /// table can't tell who is a friend, so this game keeps to it by itself.
    Friends,
    Nobody,
}

impl LetsIn {
    pub fn by_rights(rights: u32) -> LetsIn {
        match rights {
            r if r & pe_seams::ROLE_ADMIN != 0 => LetsIn::Anyone,
            r if r & pe_seams::ROLE_ADMIT != 0 => LetsIn::Friends,
            _ => LetsIn::Nobody,
        }
    }
}

/// What a player is told by a member that may not let them in though an admin would: one on the domain's invited list, or
/// anybody while the domain is open to anyone. Else they hear [`crate::address::NOT_NOW`], as from a closed domain.
/// Nobody who is kept out hears it, and nobody while the domain is closed: an admin wouldn't let them in either.
pub const NOT_ADMIN: &str = "only an admin can let you in here: join through an admin";

/// Why this member's own player can let nobody in, said to them: at their invite, and at a reply code they paste.
pub const ADMINS_LET_IN: &str = "only an admin of this domain can let players in";

/// Why nobody can let in the player whose reply code this member's player pastes: an admin keeps them out.
pub const KEPT_OUT: &str = "an admin keeps this player out";

/// Why this member's player, who may let in friends alone, can't let in the player whose reply code they paste.
pub const FRIENDS_ALONE: &str =
    "you can let in players from your friends list only, and only while this domain is open to friends or to anyone";

/// Why a member's invite can't be used while its admin grant isn't known yet: a joiner until its imported world says
/// (M2 F5 on the switch; @neon-reviewer's L1 on piece A).
pub const NOT_YET: &str = "this player is still joining: their invite works once they have the world";

/// How many joiners by address may build at once: every place a session with one member has left, so a full house that
/// arrives together is let in together (@coordinator-opus's ruling, 2026-12-21, in place of 4). An invite's joiner sits
/// outside the cap.
pub const MAX_ADDRESS_BUILDERS: usize = crate::address::MAX_PLAYERS - 1;

/// How many of them may come from one source ([`source_of`]): friends in one house share one (the same ruling, in place
/// of 1). It bounds those getting ready, not those let in: a joiner that says it is ready makes room for the next, so one
/// source may fill a session, but never holds more than three of the places the others get ready in. Each place frees
/// after a step longer than `T_join`.
pub const MAX_SOURCE_BUILDERS: usize = 3;

/// Tests only: an inviter whose key is here takes this many builders by address, for [`MAX_ADDRESS_BUILDERS`], so a row
/// meets the cap with two joiners.
#[cfg(test)]
pub(crate) static FEW_BUILDERS: std::sync::Mutex<Vec<(MemberKey, usize)>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn max_address_builders(me: MemberKey) -> usize {
    let few = FEW_BUILDERS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|f| f.0 == me).map(|f| f.1);
    few.unwrap_or(MAX_ADDRESS_BUILDERS)
}

#[cfg(not(test))]
fn max_address_builders(_me: MemberKey) -> usize {
    MAX_ADDRESS_BUILDERS
}

/// The source a joiner by address is counted under: an IPv4 address, or an IPv6 address's /64,
/// since one host usually holds a whole /64 (@shader-reviewer's L1). A v4-mapped v6 address counts as its v4.
pub fn source_of(ip: std::net::IpAddr) -> std::net::IpAddr {
    match ip {
        std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => std::net::IpAddr::V4(v4),
            None => std::net::IpAddr::V6(std::net::Ipv6Addr::from(u128::from(v6) & !((1u128 << 64) - 1))),
        },
        v4 => v4,
    }
}

/// The tag pe-app's own Protocol-lane messages start with (module doc).
pub const TAG: &[u8] = b"pe.app/";

const K_READY: u8 = 1;
const K_IMPORTED: u8 = 3;
const K_SCRIPT: u8 = 4;
const K_SCRIPTS: u8 = 5;
const K_BUILDING: u8 = 6;
const K_CANT_BUILD: u8 = 7;
/// 2 was `JoinStart` and 9 `JoinWaiting`, both gone with the epochs (M2 F5 on the switch); 8 was `JoinBusy`, gone with
/// batch joins.
const K_ADMITTED: u8 = 10;
const K_CANCELLED: u8 = 11;
const K_SIGN: u8 = 12;
const K_SIGNED: u8 = 13;
const K_UNMERGED: u8 = 14;
const K_WANTS_ACTS: u8 = 15;
const K_ACTS: u8 = 16;
/// So many of them are named at the most: whether there is any is what counts.
const MOST_UNMERGED: usize = 16;

/// One script version a joiner builds before it is admitted (app.md 4): its version V (the archive's hash), the
/// module the session agreed on for it, how the consoles name it, and its source archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinScript {
    pub v: Hash,
    pub module: Hash,
    pub label: String,
    pub archive: Arc<[u8]>,
}

/// pe-app's messages on the Protocol lane (module doc).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppMsg {
    /// B to A: the welcome passed B's checks and B's clock is ready (transport.md 5.4).
    JoinReady,
    /// A to B: B's `Admit` is in A's chain, stamped at `stamp` (module doc). B sends nothing stamped below it. `back`: it
    /// is a `Return`, B's key being a member's whose other game closed (M3 A8, 1i).
    JoinAdmitted { stamp: Frame, back: bool },
    /// A to B: B's player is a member here since `since`, and A may not let their new game back in without their own
    /// signature ([`pe_seams::BackRequest`]).
    JoinSign { since: Frame },
    /// B to A: that signature, over the session's line, B's session tag, A, the frame A named and the last frame it counts at.
    JoinSigned { until: Frame, sig: Signature },
    /// B to A: B's imported world matched its donor's signed root.
    JoinImported,
    /// A to B: one of the world's scripts, to build before `JoinReady`.
    JoinScript(JoinScript),
    /// A to B: the `JoinScript`s of this batch are sent, this many.
    JoinScripts(u32),
    /// B to A: B is building the scripts, `done` of `total` built.
    JoinBuilding { done: u32, total: u32 },
    /// B to A: B couldn't build script `label`, for `reason` (the failure's kind; its detail, which can name local
    /// paths, stays on B).
    JoinCantBuild { label: String, reason: String },
    /// B to A: B's player quit before B's import (module doc): A ends the join now, with a kick if B is admitted.
    JoinCancelled,
    /// Between any two, on each new link: what the sender has of this domain that was never put together with the others' world ([`crate::home::kept`]). Whoever has nothing is waited for no longer.
    Unmerged(Vec<crate::home::kept::Unmerged>),
    /// An admin's log for a merge later lacks these numbers of a chain ([`crate::home::far`]).
    WantsActs(crate::home::far::Ask),
    /// The answer, on [`Lane::Bulk`]: it takes only what the line has to spare.
    Acts(crate::home::far::Answer),
}

/// How long a joiner by address refused as [`BUSY`] waits before it dials again, each time
/// (`session::dial_again_by_address`).
pub const BUSY_BACKOFF: [Duration; 4] =
    [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4), Duration::from_secs(8)];

impl AppMsg {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = TAG.to_vec();
        match self {
            AppMsg::JoinReady => b.push(K_READY),
            AppMsg::JoinAdmitted { stamp, back } => {
                b.push(K_ADMITTED);
                b.extend_from_slice(&stamp.0.to_le_bytes());
                b.push(u8::from(*back));
            }
            AppMsg::JoinSign { since } => {
                b.push(K_SIGN);
                b.extend_from_slice(&since.0.to_le_bytes());
            }
            AppMsg::JoinSigned { until, sig } => {
                b.push(K_SIGNED);
                b.extend_from_slice(&until.0.to_le_bytes());
                b.extend_from_slice(&sig.0);
            }
            AppMsg::JoinImported => b.push(K_IMPORTED),
            AppMsg::JoinScript(s) => {
                b.push(K_SCRIPT);
                b.extend_from_slice(&s.v.0);
                b.extend_from_slice(&s.module.0);
                push_str(&mut b, &s.label);
                b.extend_from_slice(&s.archive);
            }
            AppMsg::JoinScripts(n) => {
                b.push(K_SCRIPTS);
                b.extend_from_slice(&n.to_le_bytes());
            }
            AppMsg::JoinBuilding { done, total } => {
                b.push(K_BUILDING);
                b.extend_from_slice(&done.to_le_bytes());
                b.extend_from_slice(&total.to_le_bytes());
            }
            AppMsg::JoinCantBuild { label, reason } => {
                b.push(K_CANT_BUILD);
                push_str(&mut b, label);
                b.extend_from_slice(reason.as_bytes());
            }
            AppMsg::JoinCancelled => b.push(K_CANCELLED),
            AppMsg::Unmerged(all) => {
                b.push(K_UNMERGED);
                for u in all.iter().take(MOST_UNMERGED) {
                    b.extend_from_slice(&u.line.0.0);
                    b.extend_from_slice(&u.parted.0.to_le_bytes());
                    b.push(u8::from(u.version.is_some()));
                    b.extend_from_slice(&u.version.unwrap_or_default());
                }
            }
            AppMsg::WantsActs(a) => {
                b.push(K_WANTS_ACTS);
                b.extend_from_slice(&a.author.0);
                b.extend_from_slice(&a.chain.0.0);
                [a.nr, a.from, a.to, a.first.0, a.last.0].iter().for_each(|n| b.extend_from_slice(&n.to_le_bytes()));
            }
            AppMsg::Acts(a) => {
                b.push(K_ACTS);
                b.extend_from_slice(&a.nr.to_le_bytes());
                b.extend_from_slice(&a.upto.0.to_le_bytes());
                b.push(u8::from(a.whole));
                b.extend_from_slice(&a.piece);
            }
        }
        b
    }

    /// `None` if `bytes` aren't pe-app's (no [`TAG`]); `Some(None)` if they carry the tag but are no message this
    /// build knows.
    pub fn decode(bytes: &[u8]) -> Option<Option<AppMsg>> {
        let rest = bytes.strip_prefix(TAG)?;
        Some(match rest.split_first() {
            Some((&K_READY, [])) => Some(AppMsg::JoinReady),
            Some((&K_ADMITTED, [n @ .., back @ (0 | 1)])) => {
                let stamp = <[u8; 8]>::try_from(n).ok().map(|n| Frame(u64::from_le_bytes(n)));
                stamp.map(|stamp| AppMsg::JoinAdmitted { stamp, back: *back == 1 })
            }
            Some((&K_SIGN, n)) => {
                <[u8; 8]>::try_from(n).ok().map(|n| AppMsg::JoinSign { since: Frame(u64::from_le_bytes(n)) })
            }
            Some((&K_SIGNED, rest)) if rest.len() == 72 => Some(AppMsg::JoinSigned {
                until: Frame(u64::from_le_bytes(rest[..8].try_into().ok()?)),
                sig: Signature(rest[8..].try_into().ok()?),
            }),
            Some((&K_IMPORTED, [])) => Some(AppMsg::JoinImported),
            Some((&K_CANCELLED, [])) => Some(AppMsg::JoinCancelled),
            Some((&K_UNMERGED, rest)) => {
                let (all, more) = rest.as_chunks::<57>();
                let one = |b: &[u8; 57]| {
                    let version = <[u8; 16]>::try_from(&b[41..]).ok()?;
                    Some(crate::home::kept::Unmerged {
                        line: pe_seams::LineId(Hash(b[..32].try_into().ok()?)),
                        parted: Frame(u64::from_le_bytes(b[32..40].try_into().ok()?)),
                        version: (b[40] != 0).then_some(version),
                    })
                };
                let all = all.iter().map(one).collect::<Option<Vec<_>>>();
                all.filter(|all| more.is_empty() && all.len() <= MOST_UNMERGED).map(AppMsg::Unmerged)
            }
            Some((&K_WANTS_ACTS, rest)) if rest.len() == 104 => {
                let n = |i: usize| rest[64 + 8 * i..][..8].try_into().map_or(0, u64::from_le_bytes);
                Some(AppMsg::WantsActs(crate::home::far::Ask {
                    nr: n(0),
                    author: MemberKey(rest[..32].try_into().ok()?),
                    chain: pe_seams::ChainId(Hash(rest[32..64].try_into().ok()?)),
                    from: n(1),
                    to: n(2),
                    first: Frame(n(3)),
                    last: Frame(n(4)),
                }))
            }
            Some((&K_ACTS, rest)) => rest.split_first_chunk::<17>().map(|(head, piece)| {
                AppMsg::Acts(crate::home::far::Answer {
                    nr: u64::from_le_bytes(head[..8].try_into().expect("8 of 17")),
                    upto: Frame(u64::from_le_bytes(head[8..16].try_into().expect("8 of 17"))),
                    whole: head[16] != 0,
                    piece: piece.to_vec(),
                })
            }),
            Some((&K_SCRIPT, rest)) => decode_script(rest),
            Some((&K_SCRIPTS, n)) => <[u8; 4]>::try_from(n).ok().map(|n| AppMsg::JoinScripts(u32::from_le_bytes(n))),
            Some((&K_BUILDING, n)) if n.len() == 8 => Some(AppMsg::JoinBuilding {
                done: u32::from_le_bytes(n[..4].try_into().ok()?),
                total: u32::from_le_bytes(n[4..].try_into().ok()?),
            }),
            Some((&K_CANT_BUILD, rest)) => {
                let (label, rest) = take_str(rest)?;
                Some(AppMsg::JoinCantBuild { label, reason: String::from_utf8(rest.to_vec()).ok()? })
            }
            _ => None,
        })
    }
}

/// A label of at most 255 bytes, its length first (cut at a character boundary).
fn push_str(b: &mut Vec<u8>, s: &str) {
    let mut end = s.len().min(255);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    b.push(end as u8);
    b.extend_from_slice(&s.as_bytes()[..end]);
}

fn take_str(b: &[u8]) -> Option<(String, &[u8])> {
    let (&n, rest) = b.split_first()?;
    let (s, rest) = rest.split_at_checked(usize::from(n))?;
    Some((String::from_utf8(s.to_vec()).ok()?, rest))
}

fn decode_script(b: &[u8]) -> Option<AppMsg> {
    let (v, b) = b.split_at_checked(32)?;
    let (module, b) = b.split_at_checked(32)?;
    let (label, archive) = take_str(b)?;
    Some(AppMsg::JoinScript(JoinScript {
        v: Hash(v.try_into().ok()?),
        module: Hash(module.try_into().ok()?),
        label,
        archive: archive.into(),
    }))
}

/// A joiner that hasn't caught up here, by its `Admit` ([`Inviter::watched`]).
#[derive(Clone, Copy, Debug)]
struct Watched {
    /// Its stamp.
    at: Frame,
    /// When this member first held it.
    held: HostTime,
    /// The admin who wrote it; `None` for somebody who is none.
    by: Option<MemberKey>,
    /// Whether it was a `Return` (M3 A8, 1i).
    back: bool,
    /// From when on the joiner's silence counts.
    from: HostTime,
}

/// What the inviter reads of agreement once a tick ([`Inviter::tick`]).
#[derive(Clone, Debug, Default)]
pub(crate) struct AgreeAt {
    /// The present set (F6's `present()`).
    pub(crate) members: Vec<MemberKey>,
    pub(crate) epoch: u64,
    /// (A2) When this member last took a message signed by each member and each joiner of its (`Agreement::last_heard`).
    pub(crate) heard: BTreeMap<MemberKey, HostTime>,
    /// Up to which frame each has caught up ([`signed_here`]).
    pub(crate) signed: BTreeMap<MemberKey, Frame>,
    /// (M3 A8, 1i) What agreement knows of each returning member's membership (`Agreement::membership_of`).
    pub(crate) back: BTreeMap<MemberKey, pe_seams::KnownMembership>,
    /// Whether this member may let each of them back in on its own right (`None`), or only with their own request, and
    /// the frame that one is to name ([`pe_seams::BackRequest`]).
    pub(crate) asks: BTreeMap<MemberKey, Option<Frame>>,
}

/// A member's other game, dialling after its old one closed without a leave.
#[derive(Clone, Copy, Debug)]
pub struct NewGame {
    /// How its membership is open now.
    pub opened: Option<pe_seams::Opening>,
    /// The new game's session tag.
    pub tag: [u8; 4],
}

/// (M3 A8, 1i) A returning member's join.
#[derive(Clone, Copy, Debug)]
struct Back {
    /// How its membership was open when this join began: once that is no longer so (it left, was kicked, or another
    /// member let it back in), the join fails before anything is written.
    opened: Option<pe_seams::Opening>,
    /// Its new game's session tag, by its hello.
    tag: [u8; 4],
    /// The frame its request is to name, once asked for; and the request, its signature checked.
    asked: Option<Frame>,
    request: Option<BackRequest>,
}

/// A join's steps at the inviter, in order (module doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    /// The reply was taken and pe-net dials the joiner: its hello is awaited.
    Dialing,
    /// Welcomed at the transport: the world's scripts go to it, and its `JoinReady` is awaited once it built them.
    Welcomed,
    /// Ready: the simulation thread is to write the `Admit` ([`Inviter::take_entry`]).
    Ready,
    /// The `Admit` is in this member's chain and `JoinAdmitted` went out: the joiner's import is awaited.
    Admitted,
    /// The joiner's import matched: its key in this member's present set is awaited.
    Imported,
}

/// What the inviter asks of the network; [`crate::net::MemberHook`] turns each into a pe-net command.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Dial the joiner this reply names.
    TakeReply(Reply),
    /// Welcome this key at the transport, naming the current epoch's members.
    Welcome(MemberKey),
    /// Close this key's connection, saying why.
    Refuse(MemberKey, Refusal),
    /// One of pe-app's messages to this key, on the Protocol lane.
    Send(MemberKey, AppMsg),
    /// The clock's members: every member but this machine (transport.md 5.3).
    ClockMembers(Vec<MemberKey>),
}

/// The inviter's counts, for tests and diagnostics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JoinStats {
    /// Joins started by a hello carrying this invite's id (invite-only, the user's ruling).
    pub by_invite: u64,
    /// Joins by address started (a live ticket from a visible address), and those refused (M2).
    pub by_address: u64,
    pub by_address_refused: u64,
    /// Replies taken, and replies refused (another invite's, expired, a member's, or a join already in flight).
    pub replies: u64,
    pub replies_refused: u64,
    /// Joins welcomed at the transport, admitted (the `Admit` written), joined (its import matched and its key is in
    /// the present set) and failed, and the kicks written for joiners that didn't finish.
    pub welcomed: u64,
    pub admitted: u64,
    pub joined: u64,
    pub failed: u64,
    pub kicked: u64,
    /// The departures written for admitted joiners that cancelled ([`AppMsg::JoinCancelled`]).
    pub departed: u64,
}

/// A join: one past its `JoinReady`, or a joiner still building.
#[derive(Clone, Debug)]
struct Join {
    key: MemberKey,
    /// Its key has been among the members (its `Admit` final): a key that then leaves them can't finish the join.
    was_member: bool,
    step: Step,
    /// When it last took a step: `T_join` runs from here.
    since: HostTime,
    /// The frame its `Admit` was stamped at, once written.
    stamp: Option<Frame>,
    /// When that was.
    admitted: Option<HostTime>,
    /// Until when somebody else was silent here since ([`Inviter::another_silent`]): its own silence counts from then on.
    clear: Option<HostTime>,
    /// Its link closed since its `Admit`, with nobody else silent, and hasn't come up again.
    down: bool,
    /// It wasn't heard for `T_join` since its `Admit`, and its removal waits for somebody else who is silent. That is all that
    /// waits then: neither script commits nor this member's own `Leave` do, however long it takes.
    quiet: bool,
    failed: bool,
    /// The script versions sent to the joiner to build ([`Inviter::offer_scripts`]); `None` until the first batch.
    sent: Option<BTreeSet<Hash>>,
    /// How many scripts the last batch sent held: a `JoinBuilding` counts only for a batch of at least one, and only
    /// with its count, so a joiner with nothing to build can't hold the join (@shader-reviewer's M1).
    batch: u32,
    /// The joiner counts among this machine's clock members (from its first `JoinReady`).
    clocked: bool,
    /// The console said the joiner is building the scripts.
    building_told: bool,
    /// The members its latest welcome named. Before its `Admit` the join fails once one of them, by name, has left
    /// ([`Inviter::left`]): its clock samples them. Players let in since don't matter to it (batch joins).
    named: Vec<MemberKey>,
    /// Its place among the ready joiners ([`Inviter::take_entry`]): set at each `JoinReady`, the earliest goes first.
    ready: u64,
    /// The source its hello came from, for a join by address ([`source_of`], [`MAX_SOURCE_BUILDERS`]); `None` by invite.
    source: Option<std::net::IpAddr>,
    by_address: bool,
    /// When its `Admit` first waited for its key's departure to reach the world ([`Inviter::awaits_departure`]), and
    /// whether it waits now: the joiners ready beside it go first then.
    awaiting_since: Option<HostTime>,
    awaiting: bool,
    /// Its link came up here (pe-net's `LinkUp`). Only such a link's close fails the join ([`Inviter::on_link_down`]):
    /// a dial pe-net closed before it came up isn't the joiner's link.
    up: bool,
    /// (M3 A8, 1i) A member's, whose old game closed: its new game comes in by a `Return` in place of an `Admit`.
    back: Option<Back>,
}

impl Join {
    fn new(key: MemberKey, named: &[MemberKey], now: HostTime) -> Join {
        Join {
            key,
            step: Step::Dialing,
            since: now,
            stamp: None,
            admitted: None,
            clear: None,
            down: false,
            quiet: false,
            failed: false,
            sent: None,
            batch: 0,
            clocked: false,
            building_told: false,
            named: named.to_vec(),
            ready: 0,
            was_member: false,
            source: None,
            by_address: false,
            awaiting_since: None,
            awaiting: false,
            up: false,
            back: None,
        }
    }
}

/// The inviter's side of joins (module doc): its invite, the replies a person pastes, and the joins in flight.
pub struct Inviter {
    me: MemberKey,
    /// The session's line: the invite's pin hashes the members under it.
    line: LineId,
    invite: Invite,
    replies: Receiver<Reply>,
    /// How long a join step may take before the join fails, ns. Shared ([`Inviter::t_join_handle`]), so a test can run
    /// its setup under the product's `T_join` and shorten it once its cut is final.
    t_join: Arc<AtomicU64>,
    /// The joins past their `JoinReady`, by key: as many at once as the session has places (batch joins,
    /// @ticket:primordial-engine/batch-joiners-admit-everyone-who-arrives-togethe). Each runs its own steps; one that
    /// fails or waits touches no other.
    joins: BTreeMap<MemberKey, Join>,
    /// How many `JoinReady`s made a join ready so far ([`Join::ready`]).
    readied: u64,
    /// The joiners still building, by key: welcomed, sent the world's scripts, not ready yet.
    builders: BTreeMap<MemberKey, Join>,
    /// Join requests not decided yet, from keys that may be the next reply's, with when each came.
    held: BTreeMap<MemberKey, HostTime>,
    /// The key the invite is bound to: the first that used it (the coordinator's ruling 11-28). Until its `Admit` is
    /// final only that key may use it again; then it is [`Inviter::invite_used`].
    invite_bound: Option<MemberKey>,
    /// The ids of this session's invites already used (their player is a member), refused with [`INVITE_USED`]. In
    /// memory with the invite, per session: an id is honoured only while this inviter, which holds the set covering
    /// it, runs (app.md 4). A restart in place that restored invites would persist the set with them.
    spent: std::collections::BTreeSet<[u8; 8]>,
    /// How long each invite lasts: the first one's life, given to each fresh one.
    invite_life: u64,
    /// Where the session's current invite is published: the menu's "Invite a friend" and the console read it.
    invite_now: Option<InviteNow>,
    /// The epoch and members of the latest tick, and their pin ([`Published::pin_now`]), hashed again only on a change.
    /// Kept every tick whatever this member's grant: the manager tells the domains it is in by it, admin or not.
    pin_seen: Option<(u64, Vec<MemberKey>, Pin)>,
    /// The epoch as last ticked, for an invite's pin.
    epoch: u64,
    /// The joiner whose `Admit` was handed out, and the frame it was stamped at, until [`Inviter::entry_written`] says
    /// what became of it.
    admit_out: Option<(MemberKey, Frame)>,
    /// This member asked to leave ([`Inviter::leaving`]): it takes no joiner and writes no `Admit` any more.
    leaving: bool,
    /// Nor while it plays on in a version of its own ([`Inviter::is_apart`]).
    apart: bool,
    /// Joiners admitted here that didn't finish: a removal of each is to be stamped (module doc), a kick
    /// ([`RemoveReason::Admin`]), or a departure ([`RemoveReason::Departed`]) for a joiner that cancelled.
    kicks: Vec<(MemberKey, RemoveReason)>,
    /// The removal handed out, until [`Inviter::entry_written`] says what became of it.
    kick_out: Option<(MemberKey, RemoveReason)>,
    /// Joiners another member admitted, watched for the backup kick ([`Inviter::backup_tick`]).
    watched: BTreeMap<MemberKey, Watched>,
    /// (M3 A8, 1i) Each returning member's last announced next stamp, as of the tick: its `Return` waits until its stamp
    /// is at or above it ([`pe_seams::KnownMembership::next`]).
    back_next: BTreeMap<MemberKey, Frame>,
    /// As of the tick, what this member needs to let each returning member back in ([`AgreeAt::asks`]).
    asks: BTreeMap<MemberKey, Option<Frame>>,
    acts: Vec<Act>,
    notices: Vec<String>,
    pub stats: JoinStats,
    /// Join by address (M2, `crate::address`): the card and its tickets, while the session's world is visible.
    pub(crate) address: Option<crate::address::Opener>,
    /// (M2 F5 piece A) Whom this member may let in: from the certified state it started from
    /// ([`Inviter::with_start_grant`]), then from its own fold's table each tick ([`Inviter::set_lets_in`]); `None` while
    /// neither has said. An `Admit` is handed out only on a known right (@coordinator-opus's ruling, 2026-12-08: an
    /// honest client never stamps an admin action on a guess, since F4b removes a member that stamps one without a grant).
    lets_in: Option<LetsIn>,
}

impl Inviter {
    /// `key` as this member's joiner whose `Admit` was written at `at` and who hasn't said since that it has the world.
    #[cfg(test)]
    pub(crate) fn has_let_in(&mut self, key: MemberKey, at: Frame, now: HostTime) {
        let mut j = Join::new(key, &[], now);
        (j.step, j.stamp, j.admitted) = (Step::Admitted, Some(at), Some(now));
        (j.up, j.clocked) = (true, true);
        self.joins.insert(key, j);
    }

    /// The join timeout, shared: a test shortens it after its setup (net.rs's held-join test). The inviter reads it at
    /// each check, so a change applies to the step in flight.
    pub fn t_join_handle(&self) -> Arc<AtomicU64> {
        self.t_join.clone()
    }

    /// The inviter of `invite`, made in the session on `line`, taking replies from `replies`.
    pub fn new(me: MemberKey, line: LineId, invite: Invite, replies: Receiver<Reply>, t_join: Duration) -> Inviter {
        let invite_life = invite.expiry_unix_s.saturating_sub(crate::net::unix_now()).max(60);
        Inviter {
            me,
            line,
            invite,
            replies,
            t_join: Arc::new(AtomicU64::new(u64::try_from(t_join.as_nanos()).unwrap_or(u64::MAX))),
            joins: BTreeMap::new(),
            readied: 0,
            builders: BTreeMap::new(),
            held: BTreeMap::new(),
            invite_bound: None,
            spent: std::collections::BTreeSet::new(),
            invite_life,
            invite_now: None,
            pin_seen: None,
            epoch: 0,
            admit_out: None,
            leaving: false,
            apart: false,
            kicks: Vec::new(),
            kick_out: None,
            watched: BTreeMap::new(),
            back_next: BTreeMap::new(),
            asks: BTreeMap::new(),
            acts: Vec::new(),
            notices: Vec::new(),
            stats: JoinStats::default(),
            address: None,
            lets_in: None,
        }
    }

    /// (M2 F5 piece A; @fable-reviewer's fix) This member's admin grant in the certified state it started from: the
    /// genesis record's roles for the member that made the session, the start record's governance table for a joiner
    /// (its import is checked against that start's root). It holds until the replica's first agreed state, which a
    /// joiner reaches only after its own first agreed cut, so a member that has just joined can let others in. Never
    /// the predicted present world: a predicted entry can still be voided.
    pub fn with_start_grant(mut self, lets_in: LetsIn) -> Inviter {
        self.note_right(lets_in);
        self
    }

    fn note_right(&mut self, now: LetsIn) -> Option<LetsIn> {
        if let Some(a) = self.address.as_mut() {
            a.note_right(now);
        }
        self.lets_in.replace(now)
    }

    /// (M2 F5 piece A) Whom this member may let in now, each tick. A join that hasn't reached its `Admit` and that it may
    /// no longer finish fails, saying so, and its `Admit` is never handed out ([`Inviter::take_entry`]). A join at its
    /// `Admit` or past it goes on untouched: its `Admit` was stamped while this member held the right.
    pub fn set_lets_in(&mut self, now: LetsIn, members: &[MemberKey]) {
        let was = self.note_right(now);
        if was == Some(now) {
            return;
        }
        self.publish(members);
        // Without the grant this member's kicks can't be written; a present admin's client kicks those joiners (the
        // backup). None is kept for a later grant, when the joiner may have joined again (@neon-reviewer).
        if now != LetsIn::Anyone {
            self.kicks.clear();
        }
        self.fail_unadmitted(Inviter::shut, members);
    }

    /// Why this member doesn't let `key` in, as far as its own right goes: `None` if it may, or that isn't known yet, and for
    /// a member that is coming back, whose own request does.
    fn shut(&self, key: MemberKey) -> Option<&'static str> {
        if self.find(key).is_some_and(|j| j.back.is_some()) {
            return None;
        }
        if self.kept_out(key) {
            return Some(crate::address::NOT_NOW);
        }
        let a = self.address.as_ref();
        let may = match self.lets_in? {
            LetsIn::Anyone => true,
            LetsIn::Friends => a.is_some_and(|a| a.lets_friend_in(key)),
            LetsIn::Nobody => false,
        };
        // Who is invited knows of the domain, and one that is open to anyone hides nothing.
        let known = || a.map(crate::address::Opener::known).unwrap_or_default();
        let open = |w: &crate::address::WorldAccess| {
            w.visibility != Default::default() && (w.who == Who::Anyone || w.invited.contains(&key))
        };
        (!may).then(|| if open(&known()) { NOT_ADMIN } else { crate::address::NOT_NOW })
    }

    /// Whether an admin keeps `key` out, as last read: an `Admit` of it would do nothing (agreement.md 8), so it isn't
    /// welcomed first.
    fn kept_out(&self, key: MemberKey) -> bool {
        self.address.as_ref().is_some_and(|a| a.known().kept_out.contains(&key))
    }

    /// Every join before its `Admit`, and every hello held for a reply, that `why` says something of ends with that.
    fn fail_unadmitted(&mut self, why: impl Fn(&Inviter, MemberKey) -> Option<&'static str>, members: &[MemberKey]) {
        let ready = self.joins.values().filter(|j| j.step < Step::Admitted).map(|j| j.key);
        let keys: Vec<MemberKey> = self.builders.keys().copied().chain(ready).collect();
        for key in keys {
            if let Some(why) = why(self, key) {
                self.fail_key(key, why, members);
            }
        }
        for key in self.held.keys().copied().collect::<Vec<_>>() {
            if let Some(why) = why(self, key) {
                self.held.remove(&key);
                self.acts.push(Act::Refuse(key, refusal(why)));
            }
        }
    }

    /// This member asked to leave (app.md 4, "A quit during a join"): its `Leave` waits only for the joins it has
    /// admitted ([`Inviter::holds_leave`]), so from here it takes no joiner and writes no `Admit`. Otherwise joiners
    /// that keep coming, each beside the last, would hold the `Leave` for as long as they come (@engine-architect).
    pub fn leaving(&mut self, members: &[MemberKey]) {
        if !std::mem::replace(&mut self.leaving, true) {
            self.fail_unadmitted(|_, _| Some(LEAVING), members);
        }
    }

    /// (Regions) Whether this member plays on in a version of its own, since it couldn't build a script that runs there ([`crate::own_version`]): the others hear nothing of whom it lets in.
    pub fn is_apart(&mut self, apart: bool, members: &[MemberKey]) {
        if !std::mem::replace(&mut self.apart, apart) && apart {
            self.fail_unadmitted(|_, _| Some(APART), members);
        }
    }

    /// Why this member takes no joiner now, whoever it is.
    fn closed(&self) -> Option<&'static str> {
        self.leaving.then_some(LEAVING).or(self.apart.then_some(APART))
    }

    /// Whether the session has no place left: the members and the joiners this member has admitted, each counted once
    /// (an own `Admit` may be in the present set already). Two members' `Admit`s that pass the cap together are the
    /// fold's to void (the user's C1 (a)).
    fn full(&self, members: &[MemberKey]) -> bool {
        let admitted = self.joins.values().filter(|j| j.step >= Step::Admitted && !members.contains(&j.key)).count();
        members.len() + admitted >= crate::address::MAX_PLAYERS
    }

    /// Publish the current invite in `slot`, now and at each fresh one (joins at n >= 3).
    ///
    /// The first publication already says why it can't be used (@neon-reviewer's L1 on piece A): before the first
    /// tick a member without a known grant published a usable invite for a frame.
    pub fn with_invite_slot(mut self, slot: InviteNow) -> Inviter {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Published { invite: self.invite.clone(), unavailable: self.unavailable(&[]), pin_now: None });
        self.invite_now = Some(slot);
        self
    }

    /// Why no friend can use the invite now, if none can ([`Published::unavailable`]).
    fn unavailable(&self, members: &[MemberKey]) -> Option<&'static str> {
        match self.lets_in {
            Some(LetsIn::Nobody) => Some(ADMINS_LET_IN),
            None => Some(NOT_YET),
            Some(_) if members.len() >= crate::address::MAX_PLAYERS => Some(crate::address::FULL),
            Some(_) if self.invite_bound.is_some() => Some(INVITE_IN_USE),
            Some(_) => None,
        }
    }

    /// Publish the current invite and why it can't be used now ([`Published`]), if either changed.
    fn publish(&self, members: &[MemberKey]) {
        let Some(slot) = &self.invite_now else { return };
        let unavailable = self.unavailable(members);
        let pin_now = self.pin_seen.as_ref().map(|(_, _, p)| *p);
        let mut s = slot.lock().unwrap_or_else(|e| e.into_inner());
        if !s.as_ref().is_some_and(|p| p.invite == self.invite && p.unavailable == unavailable && p.pin_now == pin_now)
        {
            *s = Some(Published { invite: self.invite.clone(), unavailable, pin_now });
        }
    }

    /// The pin of `epoch` and `members`, kept for [`Published::pin_now`]; hashed again only when either changed.
    fn see_pin(&mut self, members: &[MemberKey], epoch: u64) {
        if self.pin_seen.as_ref().is_some_and(|(e, m, _)| *e == epoch && m.as_slice() == members) {
            return;
        }
        self.pin_seen = Some((epoch, members.to_vec(), self.pin_now(members, epoch)));
    }

    /// The session's current invite: a fresh one replaces each one used.
    pub fn invite(&self) -> &Invite {
        &self.invite
    }

    /// The invite is used (its player is a member), or the join it bound to failed before its `Admit`: its id is spent,
    /// and a fresh one, with a new id and a full life, pinned to the session as it is now, replaces it (the
    /// coordinator's rulings 11-28). `since` ends the console's line: why there is a new invite.
    fn rotate(&mut self, members: &[MemberKey], epoch: u64, _since: &str) {
        self.spent.insert(self.invite.id);
        self.invite_bound = None;
        let mut id = [0u8; 8];
        if pe_net_crypto::random::os().fill(&mut id).is_err() {
            crate::err!("join: no randomness for a fresh invite; inviting by invite stops here");
            return;
        }
        self.invite = Invite {
            id,
            expiry_unix_s: crate::net::unix_now().saturating_add(self.invite_life),
            pin: Some(Pin { epoch, members: pe_agree::core::members_hash(self.line, epoch, members).0 }),
            ..self.invite.clone()
        };
        self.publish(members);
    }

    /// Whether this session's invite may start a join for `key` now: not spent, and not bound to another key.
    /// (The Private item, @design-reviewer's M2) A join by an invite link of a key that isn't a member and isn't on a
    /// Private domain's invited list: refused first, as by address. An invite link is a code, and Private admits keys
    /// only. (A reply code an admin pastes names the key itself, so it is that admin's own choice, and isn't judged.)
    fn private_refusal(&self, key: MemberKey, members: &[MemberKey]) -> Option<&'static str> {
        let a = self.address.as_ref()?;
        (!a.admits_key(key) && !members.contains(&key)).then_some(crate::address::NOT_NOW)
    }

    fn invite_refusal(&self, key: MemberKey) -> Option<&'static str> {
        match self.invite_bound {
            Some(k) if k != key => Some(INVITE_TAKEN),
            _ => None,
        }
    }

    /// The session's pin now: what a joiner's welcome names.
    fn pin_now(&self, members: &[MemberKey], epoch: u64) -> Pin {
        Pin { epoch, members: pe_agree::core::members_hash(self.line, epoch, members).0 }
    }

    /// Answer status queries and take joins by address (M2), signing the card with this machine's identity `seed`
    /// and naming the domain `label` and its lasting id `domain` (the genesis record's).
    pub fn with_address(mut self, seed: [u8; 32], label: String, domain: [u8; 16]) -> Inviter {
        self.address = Some(crate::address::Opener::new(seed, self.me, self.line, label).with_domain(domain));
        if let Some(l) = self.lets_in {
            self.note_right(l);
        }
        self
    }

    /// This session has `tag` on the machine's mux, whose player's presence is `presence` (its card names where the
    /// player is: `crate::address`, "Present at").
    pub fn set_presence(&mut self, presence: std::sync::Arc<crate::address::Presence>, tag: [u8; 4]) {
        if let Some(a) = self.address.as_mut() {
            a.set_presence(presence, tag);
        }
    }

    /// Who may join by address now, as the hook just read it from the agreed world (judged at request time).
    pub(crate) fn note_visibility(&mut self, v: pe_world::components::Visibility) {
        if let Some(a) = self.address.as_mut() {
            a.note_visibility(v);
        }
    }

    /// Who may join and who is invited, as the hook just read them from the agreed world (judged at request time, as
    /// the visibility is).
    pub(crate) fn note_who(&mut self, who: Who, invited: Vec<MemberKey>) {
        if let Some(a) = self.address.as_mut() {
            a.note_who(who, invited);
        }
    }

    /// Whom of the invited an admin invited by name, read with them.
    pub(crate) fn note_by_name(&mut self, keys: Vec<MemberKey>) {
        if let Some(a) = self.address.as_mut() {
            a.note_by_name(keys);
        }
    }

    /// Whom an admin keeps out, read with them.
    pub(crate) fn note_kept_out(&mut self, keys: Vec<MemberKey>) {
        if let Some(a) = self.address.as_mut() {
            a.note_kept_out(keys);
        }
    }

    /// The keys removed for cause, as the hook knows them ([`crate::address::Opener::friends`]).
    pub(crate) fn note_removed(&mut self, removed: &BTreeSet<MemberKey>) {
        if let Some(a) = self.address.as_mut() {
            a.note_removed(removed.clone());
        }
    }

    /// The join by address side, if this session has one.
    pub fn address(&self) -> Option<&crate::address::Opener> {
        self.address.as_ref()
    }

    /// Once a second, the status card pe-net is to answer with, if it changed (`crate::address::Opener::tick`).
    /// `access` is the agreed world's visibility and admins ([`crate::sim::WorldFacts::access`]); `None` (no agreed
    /// world) is unknown: the card keeps the last agreed ones ([`crate::address::Opener::known`]), so it neither clears
    /// its tickets nor voids a card already handed out, and changes only on an agreed value that differs (the
    /// session-row flake, @engine-architect).
    pub(crate) fn address_tick(
        &mut self,
        now: HostTime,
        access: Option<crate::address::WorldAccess>,
        members: Vec<MemberKey>,
        epoch: u64,
    ) -> Option<Option<Vec<u8>>> {
        // The card doesn't say when the builders are full: a joiner's hello is refused [`BUSY`] then, and dials again by
        // itself, where one that the card turned away would never ask (@design-reviewer).
        let a = self.address.as_mut()?;
        let crate::address::WorldAccess {
            visibility, reach, browsable, who, invited, by_name, admins, kept_out, ..
        } = access.unwrap_or_else(|| a.known());
        a.note_who(who, invited);
        a.note_by_name(by_name);
        a.note_kept_out(kept_out);
        let facts = crate::address::Facts { visibility, reach, browsable, members, admins, epoch };
        a.tick(now, crate::net::unix_now(), facts)
    }

    /// Whether the address side's once-a-second tick is due.
    pub(crate) fn address_due(&self, now: HostTime) -> bool {
        self.address.as_ref().is_some_and(|a| a.due(now))
    }

    /// The join furthest along (the first by key of those), a builder's included. Its key, its step, and whether it
    /// failed after its `Admit`.
    pub fn join(&self) -> Option<(MemberKey, Step, bool)> {
        let all = self.joins.values().chain(self.builders.values());
        all.min_by_key(|j| (std::cmp::Reverse(j.step), j.key)).map(|j| (j.key, j.step, j.failed))
    }

    /// Whether a joiner is ready for its `Admit` ([`Inviter::take_entry`]).
    pub fn admit_waiting(&self) -> bool {
        self.joins.values().any(|j| j.step == Step::Ready && !j.failed)
    }

    /// `key`'s join, past its `JoinReady` or building: its step, and whether it failed after its `Admit`.
    pub fn join_of(&self, key: MemberKey) -> Option<(Step, bool)> {
        self.find(key).map(|j| (j.step, j.failed))
    }

    /// The keys building, in key order (those past their `JoinReady` excluded).
    pub fn builders(&self) -> Vec<MemberKey> {
        self.builders.keys().copied().collect()
    }

    fn find(&self, key: MemberKey) -> Option<&Join> {
        self.joins.get(&key).or_else(|| self.builders.get(&key))
    }

    fn find_mut(&mut self, key: MemberKey) -> Option<&mut Join> {
        self.joins.get_mut(&key).or_else(|| self.builders.get_mut(&key))
    }

    /// The clock's members (transport.md 5.3): every member but this machine, and each joiner whose clock was ready
    /// here (its first `JoinReady`), whatever it does since. A joiner that has been a member is one no more:
    /// off the members it has left (or was removed), and its join ends at the next tick, so it isn't put back here
    /// (M2 F6 A: kept, pe-net would never close its link, and a leaver at n = 3 waited out its quit).
    fn clock(&self, members: &[MemberKey]) -> Vec<MemberKey> {
        let mut clock: Vec<MemberKey> = members.iter().copied().filter(|m| *m != self.me).collect();
        let joiners =
            self.joins.values().chain(self.builders.values()).filter(|j| j.clocked && !j.failed && !j.was_member);
        clock.extend(joiners.map(|j| j.key).filter(|k| !members.contains(k)));
        clock.sort();
        clock.dedup();
        clock
    }

    /// The list pe-net's clock and links take ([`Inviter::clock`]): the members but this machine, and each joiner
    /// whose clock is ready here. A list that drops such a joiner reads to pe-net as its removal, closing its link
    /// mid-join (M2 F6 A), so every list this machine gives pe-net while it invites is this one.
    pub fn clock_members(&self, members: &[MemberKey]) -> Vec<MemberKey> {
        self.clock(members)
    }

    /// The network's part of what the inviter decided since the last call.
    pub fn take_acts(&mut self) -> Vec<Act> {
        std::mem::take(&mut self.acts)
    }

    /// What the console should say since the last call.
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    /// The next `Admit` the simulation thread is to write: the earliest ready joiner's that built every script the world
    /// holds now (`scripts`, [`crate::sim::WorldFacts::join_scripts`]). One a frame, so joiners ready together are
    /// admitted on consecutive frames, with no line. A version that came after a joiner's batch goes to it instead, and
    /// its join waits for its `JoinReady` again; every join waits while one this member committed isn't stepped yet
    /// (`unstepped`). A joiner that waits holds up none behind it. From a joiner's first `JoinReady` this member's own
    /// script commits wait ([`Inviter::holds_script_commits`]), so this ends. A session with no place left refuses the
    /// joiner here, before its `Admit` ([`Inviter::full`]).
    ///
    /// A kick of a joiner that didn't finish goes first, on the same known grant (module doc). `stamp` is the frame
    /// the entry will be stamped at: `JoinAdmitted` names it.
    pub fn take_entry(
        &mut self,
        scripts: &[JoinScript],
        unstepped: bool,
        stamp: Frame,
        now: HostTime,
    ) -> Option<Vec<u8>> {
        // Only on a known right (piece A): while it is unknown the join waits at Ready, and once it is known to be
        // missing `set_lets_in` has failed the join.
        let admin = self.lets_in? == LetsIn::Anyone;
        if admin
            && self.kick_out.is_none()
            && let Some((key, reason)) = self.kicks.pop()
        {
            self.kick_out = Some((key, reason));
            return Some(pe_seams::Remove { key, reason }.encode().to_vec());
        }
        if self.closed().is_some() || self.admit_out.is_some() {
            return None;
        }
        let mut ready: Vec<(u64, MemberKey)> = (self.joins.values())
            .filter(|j| j.step == Step::Ready && !j.failed && !j.awaiting)
            .map(|j| (j.ready, j.key))
            .collect();
        ready.sort();
        let members = self.pin_seen.as_ref().map(|(_, m, _)| m.clone()).unwrap_or_default();
        for (_, key) in ready {
            // The domain may have closed since, or the player taken this one off the list.
            if let Some(why) = self.shut(key) {
                self.fail_key(key, why, &members);
                continue;
            }
            let Some(j) = self.joins.get_mut(&key) else { continue };
            if unstepped {
                j.since = now;
                continue;
            }
            let sent = j.sent.get_or_insert_with(BTreeSet::new);
            let new: Vec<JoinScript> = scripts.iter().filter(|s| !sent.contains(&s.v)).cloned().collect();
            if !new.is_empty() {
                // It stays among the joins past their ready: it is a clock member already, and this member's script
                // commits wait, so the round ends.
                j.step = Step::Welcomed;
                j.since = now;
                self.send_scripts(key, new);
                continue;
            }
            let by_address = j.by_address;
            if let Some(back) = &mut j.back {
                // Its old game may have stamped up to there (a lead of seconds at most).
                if self.back_next.get(&key).is_some_and(|next| *next > stamp) {
                    continue;
                }
                let request = match self.asks.get(&key) {
                    // An admin needs nothing. Anybody else waits for the tick that says so.
                    None if !admin => continue,
                    None | Some(None) => None,
                    // It counts only from a later frame on.
                    Some(Some(since)) if *since >= stamp => continue,
                    Some(Some(since)) => match back.request.filter(|q| q.since == *since && q.until >= stamp) {
                        None => {
                            if back.asked.replace(*since) != Some(*since) {
                                j.since = now;
                                self.acts.push(Act::Send(key, AppMsg::JoinSign { since: *since }));
                            }
                            continue;
                        }
                        signed => signed,
                    },
                };
                self.admit_out = Some((key, stamp));
                return Some(pe_seams::Return { key, request }.encode().to_vec());
            }
            if self.full(&members) {
                self.fail_key(key, crate::address::FULL, &members);
                continue;
            }
            self.admit_out = Some((key, stamp));
            return Some(Admit::by(key, self.relation(key, by_address)).encode().to_vec());
        }
        None
    }

    /// What `key` is to this member's player, as its `Admit` says it: by their own list, or else a friend if they came with
    /// this player's invitation, or an admin invited them by name. The role is the table's to give.
    fn relation(&self, key: MemberKey, by_address: bool) -> Relation {
        let invited = || !by_address || self.address.as_ref().is_some_and(|a| a.known().by_name.contains(&key));
        match crate::friends::relation(self.me, key) {
            Relation::Stranger if invited() => Relation::Friend,
            r => r,
        }
    }

    /// Whether a kick waits to be stamped ([`Inviter::take_entry`]): the simulation thread asks for an entry then
    /// even with no joiner ready.
    /// (The backup kick; @engine-architect's addition to the 2026-12-09 ruling, @fable-reviewer's deadline) A
    /// membership opened in this member's fold (`AgreeEvent::Joined`): `key` admitted at `at`, held here from `now`.
    /// An `undone` one is no longer watched.
    pub fn note_joined(&mut self, key: MemberKey, at: Frame, undone: bool, by: Option<MemberKey>, now: HostTime) {
        if undone {
            self.watched.remove(&key);
        } else if key != self.me {
            self.watched.entry(key).or_insert(Watched { at, held: now, by, back: false, from: now });
        }
    }

    /// (M3 A8, 1i) [`Inviter::note_joined`] for a member whose new game came in (`AgreeEvent::Returned`): watched afresh.
    pub fn note_returned(&mut self, key: MemberKey, at: Frame, undone: bool, by: Option<MemberKey>, now: HostTime) {
        if undone {
            self.watched.remove(&key);
        } else if key != self.me {
            self.watched.insert(key, Watched { at, held: now, by, back: true, from: now });
        }
    }

    /// (Regions) Whoever has stated a frame from after they were let in has a world, and has finished joining, however short they were here: they lost the line, and aren't removed for that. A pair of theirs
    /// is compared only seconds later, and somebody whose line broke two seconds after they were in was thrown out for good (case 4; @provenance-eng). `newest`: the newest frame that each has stated; one from
    /// before that is of an earlier game of theirs.
    pub fn have_stated(&mut self, newest: &dyn Fn(&MemberKey) -> Option<Frame>) {
        self.watched.retain(|key, w| newest(key).is_none_or(|f| f <= w.at));
    }

    /// The backup kick, once a tick: a joiner admitted by another member that this member holds no frame signature
    /// from (`signed`) once both `T_join` + [`BACKUP_MARGIN`] has passed since this member first held its `Admit`,
    /// and the present has passed its stamp by as much, is kicked by this member's client, on a known admin grant.
    /// Counting from the later of the two means an `Admit` that reaches this member late doesn't get its joiner
    /// kicked on arrival. A duplicate kick is a no-op in the fold. A joiner this member lets in itself is the
    /// primary kick's ([`Inviter::fail`]); a joiner that signed, or left the present set, is no longer watched.
    /// Whoever let the joiner in judges it for as long as they are a member, and its silence counts only while nobody else is
    /// silent ([`Self::another_silent`]): the wait begins again after that.
    #[allow(clippy::too_many_arguments)]
    pub fn backup_tick(
        &mut self,
        members: &[MemberKey],
        signed: &dyn Fn(MemberKey) -> Option<Frame>,
        heard: &dyn Fn(MemberKey) -> Option<HostTime>,
        present: Frame,
        rate_hz: u64,
        now: HostTime,
    ) {
        let wait = self.t_join.load(Ordering::Relaxed).saturating_add(BACKUP_MARGIN.as_nanos() as u64);
        let wait_frames = (u128::from(wait) * u128::from(rate_hz)).div_ceil(1_000_000_000) as u64;
        let mut due = Vec::new();
        let mut watched = std::mem::take(&mut self.watched);
        watched.retain(|key, w| members.contains(key) && signed(*key).is_none_or(|f| f < w.at));
        let unfinished: BTreeSet<MemberKey> = watched.keys().chain(self.joins.keys()).copied().collect();
        watched.retain(|key, w| {
            // (A3; the user's C2 (a)) The admitting admin judges its own joiner; another admin steps in only once it is gone:
            // out of the present set (@coordinator-opus's ruling, 2026-12-25; until then its silence was enough). When this
            // machine is the admitter itself, it kicks on the joiner's own silence, as it does anyway (@engine-architect).
            let judged = w.by.is_some_and(|b| b != self.me && members.contains(&b));
            if judged || self.another_silent(*key, w.held, members, &unfinished, heard, now) {
                w.from = now;
                return true;
            }
            // Only a joiner silent here for the whole wait is kicked: its own signs of life, never another machine's view.
            let from = heard(*key).map_or(w.from, |h| w.from.max(h));
            let waited = !just(from, now, Duration::from_nanos(wait));
            if waited && present.0 >= w.at.0.saturating_add(wait_frames) && !self.joins.contains_key(key) {
                due.push((*key, w.back));
                return false;
            }
            true
        });
        self.watched = watched;
        if self.lets_in != Some(LetsIn::Anyone) {
            return;
        }
        for (key, back) in due {
            if !self.kicks.iter().any(|(k, _)| *k == key) {
                // A member that came back is taken out as by its own leave, never kicked: it did nothing, and keeps its
                // place on a Private world's list.
                self.kicks.push((key, if back { RemoveReason::Departed } else { RemoveReason::Admin }));
                self.notices.push(removed_stuck(key));
            }
        }
    }

    /// Whether somebody besides `joiner` is silent here who wasn't when its `Admit` came, at `since`. Then its silence says nothing
    /// of the joiner: this member may be cut off, alone or with others, and the joiner play on with whoever is silent. That is
    /// the same from here as if both had crashed, so then a stuck joiner stays too, until the other is heard or has left; and a
    /// silent member holds back what settles by itself. Who was silent before doesn't count. Nor does another joiner who hasn't
    /// finished (`unfinished`), or two who are stuck would keep each other in for good; but both falling silent at once is a cut.
    /// With nobody else there, only the joiner can be silent.
    fn another_silent(
        &self,
        joiner: MemberKey,
        since: HostTime,
        members: &[MemberKey],
        unfinished: &BTreeSet<MemberKey>,
        heard: &dyn Fn(MemberKey) -> Option<HostTime>,
        now: HostTime,
    ) -> bool {
        let its = heard(joiner);
        let at_once = |h: HostTime| its.is_some_and(|j| just(j, h, SILENT) && just(h, j, SILENT));
        members.iter().filter(|m| ![joiner, self.me].contains(m)).any(|m| {
            let counts = |h| just(h, since, SILENT) && (!unfinished.contains(m) || at_once(h));
            heard(*m).is_some_and(|h| counts(h) && !just(h, now, SILENT))
        })
    }

    /// Whether a kick is ready for [`Inviter::take_entry`]: only on a known admin grant, which is all it writes on.
    pub fn kick_waiting(&self) -> bool {
        self.lets_in == Some(LetsIn::Anyone) && !self.kicks.is_empty() && self.kick_out.is_none()
    }

    /// Whether a joiner waits for the world's scripts ([`Inviter::offer_scripts`]): one is welcomed and none were
    /// sent to it yet. Only then is the world's list worth reading.
    pub fn wants_scripts(&self) -> bool {
        self.builders.values().any(|j| j.step == Step::Welcomed && j.sent.is_none() && !j.failed)
    }

    /// The world's scripts, for the joiner to build before its `JoinReady` (app.md 4): each as a `JoinScript`, then
    /// their count. Only once per join, while [`Inviter::wants_scripts`]; a later version goes from
    /// [`Inviter::take_entry`].
    pub fn offer_scripts(&mut self, scripts: Vec<JoinScript>, now: HostTime) {
        let wanting: Vec<MemberKey> = (self.builders.values())
            .filter(|j| j.step == Step::Welcomed && j.sent.is_none() && !j.failed)
            .map(|j| j.key)
            .collect();
        for key in wanting {
            if let Some(j) = self.builders.get_mut(&key) {
                j.since = now;
            }
            self.send_scripts(key, scripts.clone());
        }
    }

    fn send_scripts(&mut self, key: MemberKey, scripts: Vec<JoinScript>) {
        let n = u32::try_from(scripts.len()).unwrap_or(u32::MAX);
        let Some(j) = self.find_mut(key) else { return };
        j.batch = n;
        j.sent.get_or_insert_with(BTreeSet::new).extend(scripts.iter().map(|s| s.v));
        for s in scripts {
            self.acts.push(Act::Send(key, AppMsg::JoinScript(s)));
        }
        self.acts.push(Act::Send(key, AppMsg::JoinScripts(n)));
    }

    /// Whether every `Admit` waiting must wait longer. One whose key agreement removed for silence, its departure not
    /// followed by the world yet (S3 v1.14 `awaiting_departure`), does, since agreement would void it (coordinator): it
    /// stays queued, the join's clock doesn't fail it for the wait (about a round trip), the console says the player is
    /// rejoining, once, and the joiners ready beside it go first.
    pub fn awaits_departure(&mut self, awaiting: &[MemberKey], now: HostTime) -> bool {
        // At most DEPARTURE_WAIT x `T_join` in all: a departure that never goes final must not hold the join, and the
        // invite bound to its key, forever (@engine-architect's Low on J). Past it the `Admit` still waits, but the
        // join's clock runs, so `T_join` fails it before its `Admit` and a fresh invite replaces the bound one.
        let cap = self.t_join.load(Ordering::Relaxed).saturating_mul(DEPARTURE_WAIT);
        let (mut waits, mut free) = (false, false);
        for j in self.joins.values_mut().filter(|j| j.step == Step::Ready && !j.failed) {
            j.awaiting = awaiting.contains(&j.key);
            if !j.awaiting {
                free = true;
                continue;
            }
            waits = true;
            if j.awaiting_since.is_none() {
                self.notices.push(rejoining(j.key));
            }
            let since = *j.awaiting_since.get_or_insert(now);
            if u64::try_from(now.0.saturating_sub(since.0)).unwrap_or(0) <= cap {
                j.since = now;
            }
        }
        waits && !free
    }

    /// Whether a join this machine admitted is in flight: its `Leave` waits (app.md 4, "A quit during a join"), but not for a
    /// joiner who wasn't heard for `T_join`.
    pub fn holds_leave(&self) -> bool {
        self.joins.values().any(|j| j.step >= Step::Admitted && !j.failed && !j.quiet)
    }

    /// Whether a join this machine admits is past the joiner's first ready and not yet over (failed after its `Admit`
    /// included, since the joiner may still come in): pe-api then answers a script commit `unavailable` (app.md 4, "A
    /// world with scripts"), so the joiner's build of the world's scripts can't fall behind.
    /// Joins that overlap hold them from the first's ready to the last's end: bounded by no time, only by the
    /// session's places (app.md 4). A joiner who wasn't heard for `T_join` holds none: they get what was committed as anybody does
    /// who was away.
    pub fn holds_script_commits(&self) -> bool {
        self.joins.values().any(|j| (j.clocked || j.step >= Step::Ready) && !j.quiet)
    }

    /// Whether a member `j`'s welcome named has left since: by name, never by count, since one can leave as another
    /// comes (@engine-architect).
    fn left(j: &Join, members: &[MemberKey]) -> bool {
        j.named.iter().any(|m| !members.contains(m))
    }

    fn expired(&self) -> bool {
        self.invite.expiry_unix_s < crate::net::unix_now()
    }

    /// A reply a person pasted: take it if it answers this invite, names nobody in the session, and no join is in
    /// flight; the console says why otherwise.
    pub(crate) fn on_reply(&mut self, reply: Reply, members: &[MemberKey], now: HostTime) {
        let key = MemberKey(reply.key);
        let refused = if self.spent.contains(&reply.invite_id) {
            Some("That reply code answers an invite already used: give them the new one.".to_string())
        } else if reply.invite_id != self.invite.id || self.invite.key != self.me.0 {
            Some("That reply code answers another invite.".to_string())
        } else if self.expired() {
            Some("The invite has expired: start a new session to invite someone.".to_string())
        } else if key == self.me || key == DEV_MEMBER || members.contains(&key) {
            Some(format!("{} is in this session already.", capitalized(player(key))))
        } else if members.len() >= crate::address::MAX_PLAYERS {
            Some(format!("That reply code can't be used: {}.", crate::address::FULL))
        } else if self.kept_out(key) {
            Some(format!("That reply code can't be used: {KEPT_OUT}."))
        } else if self.shut(key).is_some() {
            let why = if self.lets_in == Some(LetsIn::Friends) { FRIENDS_ALONE } else { ADMINS_LET_IN };
            Some(format!("That reply code can't be used: {why}."))
        } else if let Some(why) = self.closed() {
            Some(format!("That reply code can't be used: {why}."))
        } else if let Some(k) = self.invite_bound.or_else(|| self.find(key).map(|j| j.key)) {
            Some(format!("{} is joining; paste the next reply code once that join ends.", capitalized(player(k))))
        } else {
            self.invite_refusal(key).map(|why| format!("That reply code can't be used: {why}."))
        };
        if let Some(why) = refused {
            self.stats.replies_refused += 1;
            self.notices.push(why);
            return;
        }
        self.stats.replies += 1;
        self.acts.push(Act::TakeReply(reply));
        self.invite_bound = Some(key);
        self.builders.insert(key, Join::new(key, members, now));
        // The joiner dialled when it printed its reply code, so its hello may be here already.
        if self.held.remove(&key).is_some() {
            self.welcome(key, now);
        }
    }

    /// Welcome the joiner, on every connection its hello comes on: one may be its early dial, already closed, and
    /// the next the inviter's own (pe-net keeps one of them).
    fn welcome(&mut self, key: MemberKey, now: HostTime) {
        let Some(j) = self.find_mut(key) else { return };
        if j.step == Step::Dialing {
            j.step = Step::Welcomed;
            j.since = now;
            self.stats.welcomed += 1;
        }
        self.acts.push(Act::Welcome(key));
    }

    /// A join request from a key that isn't a member: `true` if the inviter took it (welcomed it, holds it
    /// undecided while the invite is open and no join is in flight, or refused it itself, saying why); `false`
    /// refuses it, "not admitted". A hello whose `token` is this invite's id starts the join at once, as a pasted reply
    /// would (invite-only, the user's ruling): the invite is the ticket. It is single-use: it binds to the first key
    /// that uses it ([`INVITE_TAKEN`] for any other), and once that key is a member, or its join fails before its
    /// `Admit`, its id is spent ([`INVITE_USED`]) and a fresh invite replaces it. It works whatever epoch it was made in: the welcome names the session as it is
    /// (joins at n >= 3, the coordinator's ruling 11-28). A hello without it (an older build, or a joiner's dial to
    /// the members, which the hook takes once introduced) is held for a reply, the fallback. Its joiner builds
    /// the world's scripts before its `JoinReady` ([`Inviter::offer_scripts`]).
    ///
    /// A hello whose token is a live ticket of this session's status card (M2, `crate::address`) is a join by address
    /// ([`Inviter::on_address_join`]), decided before any of this.
    pub fn on_join_request(
        &mut self,
        peer: MemberKey,
        token: &[u8],
        from: Option<std::net::SocketAddr>,
        members: &[MemberKey],
        now: HostTime,
    ) -> bool {
        self.on_request(peer, token, from, members, None, now)
    }

    /// (M3 A8, 1i) A join request from a member's other game: its old one closed without a leave, or crashed. It goes the
    /// way of any join, by the same invite or ticket and on the same visibility, but no list or cap keeps out who is in
    /// already, its welcome names the others, and its entry is a `Return` ([`Inviter::take_entry`]). A member that may not
    /// write one on its own right asks for the player's signature first, so the only admin can come back through a guest.
    /// A try of an earlier game of its ends here; one admitted already, but not finished, is taken out first, and the
    /// player dials again.
    pub fn on_return_request(
        &mut self,
        peer: MemberKey,
        token: &[u8],
        from: Option<std::net::SocketAddr>,
        game: NewGame,
        members: &[MemberKey],
        now: HostTime,
    ) -> bool {
        let others: Vec<MemberKey> = members.iter().copied().filter(|m| *m != peer).collect();
        if self.find(peer).is_some_and(|j| j.step >= Step::Admitted) {
            self.fail_as(peer, STARTED_AGAIN, RemoveReason::Departed, members);
            return true;
        }
        self.joins.remove(&peer);
        self.builders.remove(&peer);
        let back = Back { opened: game.opened, tag: game.tag, asked: None, request: None };
        self.on_request(peer, token, from, &others, Some(back), now)
    }

    fn on_request(
        &mut self,
        peer: MemberKey,
        token: &[u8],
        from: Option<std::net::SocketAddr>,
        members: &[MemberKey],
        back: Option<Back>,
        now: HostTime,
    ) -> bool {
        // First whom this member may let in at all: a member's own key goes on to its own answer, and so does the joiner
        // this member already admitted, redialling before its key is in the present set: welcoming it again stamps no
        // admin action (@neon-reviewer's L2 on piece A).
        let admitted = self.joins.get(&peer).is_some_and(|j| j.step >= Step::Admitted);
        let known = peer == DEV_MEMBER || peer == self.me || members.contains(&peer) || admitted;
        let shut = if back.is_some() { None } else { self.shut(peer) };
        let closed = shut.or(self.closed());
        if let Some(why) = closed.filter(|_| !known) {
            self.acts.push(Act::Refuse(peer, refusal(why)));
            self.notices.push(couldnt_join(peer, why));
            return true;
        }
        if self.find(peer).is_none()
            && peer != DEV_MEMBER
            && peer != self.me
            && !members.contains(&peer)
            // A live ticket, whatever the visibility: `on_address_join` refuses it NOT_OPEN while Closed, never as
            // another session's invite (the session-row flake).
            && self.address.as_ref().is_some_and(|a| a.takes_token(token, crate::net::unix_now()))
        {
            return self.on_address_join(peer, from, members, back, now);
        }
        match self.find(peer).map(|j| (j.failed, j.step)) {
            Some((false, step)) => {
                if step <= Step::Welcomed && self.find(peer).is_some_and(|j| Self::left(j, members)) {
                    let why = self.member_left(peer);
                    self.fail_key(peer, why, members);
                } else {
                    // This welcome names the members as they are now.
                    if let Some(j) = self.find_mut(peer) {
                        j.named = members.to_vec();
                    }
                    // It dials anew, maybe from a new try after one that was called off before its link was up. The
                    // scripts went with the link they were sent on, so they go again: a joiner still building sends
                    // no `JoinReady` without them, and the join would stand until `T_join`.
                    if let Some(j) = self.builders.get_mut(&peer) {
                        (j.sent, j.batch) = (None, 0);
                    }
                    self.welcome(peer, now);
                }
                true
            }
            Some((true, _)) => false,
            // A member's own key: it dropped and came back (a relaunch by the invite), so it says why first, whichever
            // invite it dials with.
            None if peer != self.me && peer != DEV_MEMBER && members.contains(&peer) => {
                self.acts.push(Act::Refuse(peer, refusal(STILL_COUNTED)));
                self.notices.push(couldnt_join(peer, BACK_AFTER_DROP));
                true
            }
            // Another invite's id: one of this key's earlier sessions (a relaunch, a restart). No reply can let it in,
            // since a reply to another invite is refused, so it is refused at once, saying why (@design-reviewer's M1
            // on e7dff1eb). Every build's dial sends its invite's id; an empty token is held for a reply.
            // Expired between B's dial and here (or B's clock behind A's): say so, rather than "not admitted"
            // (@engine-architect's L1 on e7dff1eb).
            None if self.expired() && peer != DEV_MEMBER => {
                self.acts.push(Act::Refuse(peer, refusal(INVITE_EXPIRED)));
                self.notices.push(couldnt_join(peer, INVITE_EXPIRED));
                true
            }
            // One of this session's invites already used (joins at n >= 3): there is a new one to ask for.
            None if peer != DEV_MEMBER && <[u8; 8]>::try_from(token).is_ok_and(|t| self.spent.contains(&t)) => {
                self.acts.push(Act::Refuse(peer, refusal(INVITE_USED)));
                self.notices.push(couldnt_join(peer, INVITE_USED));
                true
            }
            None if !self.expired() && peer != DEV_MEMBER && !token.is_empty() && token != self.invite.id => {
                let why = stale_invite(self.me);
                self.acts.push(Act::Refuse(peer, refusal(&why)));
                self.notices.push(couldnt_join(peer, &why));
                true
            }
            // The invite is bound to another key's join: a hello without it waits for that join to end; one with it is
            // told the invite is taken (next).
            None if self.invite_bound.is_some() && token.is_empty() => false,
            None if !self.expired() && peer != DEV_MEMBER => {
                if token != self.invite.id {
                    self.held.insert(peer, now);
                } else if let Some(why) =
                    (self.private_refusal(peer, members).filter(|_| back.is_none())).or(self.invite_refusal(peer)).or(
                        // MAX_PLAYERS already (B5): as by address.
                        self.full(members).then_some(crate::address::FULL),
                    )
                {
                    self.acts.push(Act::Refuse(peer, refusal(why)));
                    self.notices.push(couldnt_join(peer, why));
                } else {
                    // The invite binds to this key until its `Admit` is final; the welcome names the session as it is
                    // now, whatever epoch the invite was made in (the coordinator's ruling 11-28).
                    self.stats.by_invite += 1;
                    self.notices.push(joining_by_invite(peer));
                    self.invite_bound = Some(peer);
                    let join = Join { back, ..Join::new(peer, members, now) };
                    self.builders.insert(peer, join);
                    self.welcome(peer, now);
                }
                true
            }
            None => false,
        }
    }

    /// A join by address (M2, C14): a hello with a live ticket, admitted at once while the world is visible to `from`; refused, saying why, when it isn't or the session is full (B5). Its joiner builds the
    /// world's scripts first, as one by invite does.
    fn on_address_join(
        &mut self,
        peer: MemberKey,
        from: Option<std::net::SocketAddr>,
        members: &[MemberKey],
        back: Option<Back>,
        now: HostTime,
    ) -> bool {
        let Some(a) = &self.address else { return false };
        let visibility = a.visibility();
        // (The Private item) First, so a key without an invite learns nothing else about the domain: not whether it is
        // closed, LAN only or full. A key that is a member already isn't judged by the list (@engine-architect's 2).
        let why = if back.is_none() && !a.admits_key(peer) && !members.contains(&peer) {
            Some(crate::address::NOT_NOW)
        } else if visibility == pe_world::components::Visibility::Closed {
            Some(crate::address::NOT_OPEN)
        } else if !crate::address::admits(visibility, from) {
            Some(crate::address::LAN_ONLY)
        } else if self.full(members) {
            Some(crate::address::FULL)
        } else if self.builders.values().filter(|j| j.by_address).count() >= max_address_builders(self.me)
            || from.is_some_and(|f| {
                let source = Some(source_of(f.ip()));
                self.builders.values().filter(|j| j.source == source).count() >= MAX_SOURCE_BUILDERS
            })
        {
            Some(BUSY)
        } else {
            None
        };
        if let Some(why) = why {
            self.stats.by_address_refused += 1;
            self.acts.push(Act::Refuse(peer, refusal(why)));
            self.notices.push(couldnt_join(peer, why));
            return true;
        }
        self.stats.by_address += 1;
        self.notices.push(joining_by_address(peer));
        let mut j = Join::new(peer, members, now);
        (j.source, j.by_address, j.back) = (from.map(|f| source_of(f.ip())), true, back);
        self.builders.insert(peer, j);
        self.welcome(peer, now);
        true
    }

    /// One of pe-app's messages from `from`.
    pub fn on_message(&mut self, from: MemberKey, msg: AppMsg, members: &[MemberKey], now: HostTime) {
        if let Some(j) = self.joins.get_mut(&from) {
            if j.failed {
                return;
            }
            // A joiner past its first ready: every step from here is bounded by `T_join`, a newer version's build
            // included ([`Inviter::take_entry`]), so a `JoinBuilding` no longer holds its clock.
            match (msg, j.step) {
                // Its player quit before its import: the join ends now, and its kick is the next entry once admitted.
                (AppMsg::JoinCancelled, _) => self.fail_as(from, JOIN_CANCELLED, RemoveReason::Departed, members),
                (AppMsg::JoinReady, Step::Welcomed) if j.sent.is_some() => {
                    j.step = Step::Ready;
                    j.since = now;
                    self.readied += 1;
                    j.ready = self.readied;
                }
                (AppMsg::JoinCantBuild { label, .. }, Step::Welcomed) if j.sent.is_some() => {
                    self.fail_key(from, &couldnt_build(&label), members);
                }
                // At any step before the entry: a newer script may have sent it back to building meanwhile.
                (AppMsg::JoinSigned { until, sig }, Step::Welcomed | Step::Ready) => {
                    if let Some(back) = &mut j.back
                        && let (Some(since), None) = (back.asked, back.request)
                    {
                        let q = BackRequest { line: self.line, tag: back.tag, asked: self.me, since, until, sig };
                        // One that isn't theirs is as if it hadn't come: the join's clock runs on.
                        back.request = Some(q).filter(|q| q.verify(&from, &pe_net_crypto::identity::StrictVerifier));
                    }
                }
                (AppMsg::JoinImported, Step::Admitted) => {
                    j.step = Step::Imported;
                    j.since = now;
                }
                _ => {}
            }
            return;
        }
        let Some(j) = self.builders.get_mut(&from) else {
            // A `JoinReady` from a key that isn't building here (dropped, failed, or never welcomed): refused, never
            // the start of a join.
            if msg == AppMsg::JoinReady && from != self.me && !members.contains(&from) {
                self.acts.push(Act::Refuse(from, refusal(NOT_JOINING)));
            }
            return;
        };
        if j.failed {
            return;
        }
        match (msg, j.step) {
            (AppMsg::JoinCancelled, _) => self.fail_key(from, JOIN_CANCELLED, members),
            // Ready only after the scripts went: the joiner built what it was sent. Its `Admit` is the next to go, after
            // those ready before it ([`Inviter::take_entry`]).
            (AppMsg::JoinReady, Step::Welcomed) if j.sent.is_some() => {
                j.step = Step::Ready;
                j.since = now;
                j.clocked = true;
                self.readied += 1;
                j.ready = self.readied;
                if let Some(j) = self.builders.remove(&from) {
                    self.joins.insert(from, j);
                }
                // The joiner's clock is ready, and the members it converged on are running: only now does it count
                // among this machine's clock members (transport.md 5.4, @design-reviewer's Low 3).
                self.acts.push(Act::ClockMembers(self.clock(members)));
            }
            // Still building: a slow build has no limit while the joiner says so (@coordinator-opus's ruling for joins,
            // after the user's slow-build ruling; app.md 4), but only
            // for the batch it was sent: one of at least one script, with that count, not yet done. Anything else is
            // ignored, so the join's clock runs on (@shader-reviewer's M1).
            (AppMsg::JoinBuilding { done, total }, Step::Welcomed)
                if j.sent.is_some() && j.batch > 0 && total == j.batch && done < total =>
            {
                j.since = now;
                if !j.building_told && done < total {
                    j.building_told = true;
                    self.notices.push(building(from, total));
                }
            }
            (AppMsg::JoinCantBuild { label, .. }, Step::Welcomed) if j.sent.is_some() => {
                self.fail_key(from, &couldnt_build(&label), members);
            }
            _ => {}
        }
    }

    /// What became of the entry [`Inviter::take_entry`] handed over: a kick, or the `Admit`, after which the joiner
    /// is told its stamp (`JoinAdmitted`).
    pub fn entry_written(&mut self, written: Result<(), SubmitError>, members: &[MemberKey], now: HostTime) {
        if let Some((key, reason)) = self.kick_out.take() {
            match written {
                Ok(()) if reason == RemoveReason::Departed => self.stats.departed += 1,
                Ok(()) => self.stats.kicked += 1,
                // Agreement refused it (this member is leaving, or no longer an admin there): a present admin's
                // client kicks the joiner instead (module doc).
                Err(e) => {
                    let what = if reason == RemoveReason::Departed { "departure" } else { "kick" };
                    crate::out!("join: the {what} of {} wasn't written ({e:?})", player(key))
                }
            }
            return;
        }
        let Some((key, stamp)) = self.admit_out.take() else { return };
        let Some(j) = self.joins.get_mut(&key).filter(|j| j.step == Step::Ready) else { return };
        match written {
            Ok(()) => {
                j.step = Step::Admitted;
                j.since = now;
                j.stamp = Some(stamp);
                j.admitted = Some(now);
                self.stats.admitted += 1;
                let back = j.back.is_some();
                self.notices.push(if back { rejoining(key) } else { joining(key) });
                self.acts.push(Act::Send(key, AppMsg::JoinAdmitted { stamp, back }));
            }
            Err(e) => self.fail(key, &format!("agreement refused the Admit ({e:?})"), members),
        }
    }

    /// A joiner's link came up (pe-net's `LinkUp`).
    pub fn on_link_up(&mut self, peer: MemberKey) {
        if let Some(j) = self.find_mut(peer) {
            (j.up, j.down) = (true, false);
        }
    }

    /// A joiner's link went down: its join past its welcome fails at once, ready or building, if that link had
    /// come up. pe-net reports the close of a dial that never came up too: one it closed after `T_welcome` while this
    /// machine stood still (a hitch, a slow frame) with the joiner's hello unread. The joiner dials again, and that
    /// close can come after this machine has read the hello and welcomed it; it isn't the joiner's link, which is the
    /// redial's, welcomed in turn ([`Inviter::on_join_request`]). A welcomed joiner whose link never comes up fails
    /// on `T_join`. Once admitted, the joiner may go on without this link: the tick judges it by its silence.
    pub fn on_link_down(&mut self, peer: MemberKey, members: &[MemberKey]) {
        let Some(j) = self.find_mut(peer).filter(|j| j.up && j.step >= Step::Welcomed) else { return };
        if j.step >= Step::Admitted {
            j.down = true;
            return;
        }
        self.fail_key(peer, CLOSED, members);
    }

    /// Once a tick: the replies pasted since, the joiner's key in the present set, and `T_join`.
    pub fn on_tick(&mut self, agree: &dyn Agreement, now: HostTime) {
        let members = agree.present();
        // Only a join asks for these: without one, a tick costs the same however many members there are.
        let (mut heard, mut signed) = (BTreeMap::new(), BTreeMap::new());
        if !self.joins.is_empty() {
            let keys = self.joins.keys().chain(&members).copied();
            heard = keys.filter_map(|k| agree.last_heard(k).map(|t| (k, t))).collect();
            signed = signed_here(agree);
            // (Regions) There nobody signs whole frames: each states its part, and that says as much.
            for (k, f) in self.joins.keys().filter_map(|k| agree.newest_stated(k).map(|f| (*k, f))) {
                let had = signed.entry(k).or_insert(f);
                *had = f.max(*had);
            }
        }
        let returning = self.returning();
        let back = memberships(&returning, agree);
        let asks =
            if returning.is_empty() { BTreeMap::new() } else { self.asks_of(&agree.present_table(), &returning) };
        let at = AgreeAt { members, epoch: agree.epoch(), heard, signed, back, asks };
        self.tick(&at, now);
    }

    /// Whose join here is a return.
    fn returning(&self) -> Vec<MemberKey> {
        self.joins.values().chain(self.builders.values()).filter(|j| j.back.is_some()).map(|j| j.key).collect()
    }

    /// Ends the returns whose membership has moved on, as [`Inviter::on_tick`] does, but before the network hears of the new
    /// members: whoever left would read there that they were removed. Whoever was `kicked` reads that here, and not only
    /// there: one who had just said that they are ready would stay on the list for a tick (@chunks-reviewer).
    pub fn end_moved(&mut self, agree: &dyn Agreement, kicked: &BTreeSet<MemberKey>) {
        let back = memberships(&self.returning(), agree);
        self.fail_moved(&back, &agree.present(), kicked);
    }

    /// (M3 A8, 1i) A returning member whose membership is no longer the one its join began on: it left, was kicked, or
    /// another admin let it back in. Nothing was written yet; its game dials again, and is judged as it stands then.
    fn fail_moved(
        &mut self,
        back: &BTreeMap<MemberKey, pe_seams::KnownMembership>,
        members: &[MemberKey],
        kicked: &BTreeSet<MemberKey>,
    ) {
        let moved: Vec<MemberKey> = (self.joins.values().chain(self.builders.values()))
            .filter(|j| !j.failed && j.step <= Step::Ready)
            .filter(|j| j.back.is_some_and(|b| back.get(&j.key).is_none_or(|m| m.opened != b.opened)))
            .map(|j| j.key)
            .collect();
        for key in moved {
            let why = if kicked.contains(&key) { REMOVED } else { PLAYERS_CHANGED };
            self.fail_key(key, why, members);
        }
    }

    /// [`AgreeAt::asks`]: the table itself says whether a `Return` of this member's would let `key`'s new game in.
    fn asks_of(&self, table: &pe_seams::GovTable, returning: &[MemberKey]) -> BTreeMap<MemberKey, Option<Frame>> {
        let own_right = |key: MemberKey| {
            let op = GovOp::Return { key, asked: None };
            let act = pe_seams::Act { by: self.me, at: Frame(u64::MAX), op, proof: Vec::new() };
            table.judge(&act).opens() == Some(key)
        };
        let ask = |k: &MemberKey| table.members().get(k).map(|m| (*k, (!own_right(*k)).then_some(m.since)));
        returning.iter().filter_map(ask).collect()
    }

    /// [`Inviter::on_tick`] on what it reads of agreement.
    pub(crate) fn tick(&mut self, at: &AgreeAt, now: HostTime) {
        self.tick_steps(at, now);
        // At the tick's end, whichever step returned: the invite as the tick left it (a join that just ended included).
        self.see_pin(&at.members, at.epoch);
        self.publish(&at.members);
    }

    /// [`Inviter::tick`]'s steps.
    fn tick_steps(&mut self, at: &AgreeAt, now: HostTime) {
        let (members, epoch) = (&at.members[..], at.epoch);
        while let Ok(reply) = self.replies.try_recv() {
            self.on_reply(reply, members, now);
        }
        let held = i64::try_from(HELD.as_nanos()).unwrap_or(i64::MAX);
        self.held.retain(|_, at| now.0.saturating_sub(at.0) < held);
        self.epoch = epoch;
        // A builder's `T_join` runs from its last step, its scripts sent, or its last `JoinBuilding` or `JoinReady`.
        let ns = self.t_join.load(Ordering::Relaxed);
        let t_join = i64::try_from(ns).unwrap_or(i64::MAX);
        let stalled: Vec<MemberKey> = (self.builders.values())
            .filter(|j| !j.failed && now.0.saturating_sub(j.since.0) > t_join)
            .map(|j| j.key)
            .collect();
        for key in stalled {
            let why = format!("the join took no step for {} s", Duration::from_nanos(ns).as_secs());
            self.fail_key(key, &why, members);
        }
        // Joiners are welcomed side by side, each on the members as they were then. One of those leaving before the
        // joiner's `Admit` fails its join, where it costs nothing: its clock samples them. A joiner by address dials
        // again with the new card, its builds kept. Another player let in fails none (batch joins).
        let stale: Vec<(MemberKey, &'static str)> = (self.joins.values().chain(self.builders.values()))
            .filter(|j| !j.failed && j.step <= Step::Ready && Self::left(j, members))
            .map(|j| (j.key, self.member_left(j.key)))
            .collect();
        for (key, why) in stale {
            self.fail_key(key, why, members);
        }
        self.fail_moved(&at.back, members, &BTreeSet::new());
        self.back_next = at.back.iter().map(|(k, m)| (*k, m.next)).collect();
        self.asks.clone_from(&at.asks);
        for key in self.joins.keys().copied().collect::<Vec<_>>() {
            self.step_join(key, at, now);
        }
    }

    /// One join's step at a tick ([`Inviter::tick`]), past its `JoinReady`: in, gone, or out of time.
    fn step_join(&mut self, key: MemberKey, at: &AgreeAt, now: HostTime) {
        let (members, epoch) = (&at.members[..], at.epoch);
        let Some(j) = self.joins.get_mut(&key) else { return };
        if members.contains(&key) {
            j.was_member = true;
        } else if j.was_member {
            // The joiner was a member and no longer is (it failed after its `Admit`, then was removed for silence, or
            // left): its import can't come, so the join ends here, and at n >= 3 the session lives on
            // (@engine-architect).
            self.notices.push(left_mid_join(key));
            self.joins.remove(&key);
            if self.invite_bound == Some(key) {
                self.rotate(members, epoch, "the last one's player left");
            }
            return;
        }
        // The joiner's import matched and its key is in this member's present set: it is in. Its invite is spent only
        // now, and a fresh one replaces it. Its word of that can be lost with the link; a frame it signed since its
        // `Admit` says the same.
        let since_then = |f: &Frame| j.stamp.is_some_and(|s| *f >= s);
        let caught_up = j.step == Step::Admitted && at.signed.get(&key).is_some_and(since_then);
        if (j.step == Step::Imported || caught_up) && members.contains(&key) {
            // One that came back was told by the return itself, to everyone (news.rs).
            if j.back.is_none() {
                self.notices.push(joined(key));
            }
            self.stats.joined += 1;
            self.joins.remove(&key);
            // Nor does the backup kick watch them any more: what they took in has matched. Frames are stated every two seconds, and whoever lost the line before the first one was removed all the same
            // (@chunks-reviewer).
            self.watched.remove(&key);
            if self.invite_bound == Some(key) {
                self.rotate(members, epoch, "the last one was used");
            }
            return;
        }
        let ns = self.t_join.load(Ordering::Relaxed);
        let t_join = i64::try_from(ns).unwrap_or(i64::MAX);
        // (A2; the user's C2 (a)) After its `Admit` a joiner is judged by its own signs of life, not by its steps: one
        // this member heard from within `T_join` is alive, however slow its import.
        let admitted = j.step >= Step::Admitted;
        let since = match (admitted, at.heard.get(&key)) {
            (true, Some(h)) => j.since.max(*h),
            _ => j.since,
        };
        let held = j.admitted.unwrap_or(j.since);
        j.quiet = admitted && now.0.saturating_sub(since.0) > t_join;
        // (As the backup, [`Inviter::backup_tick`]) Its silence counts only while nobody else is silent.
        if admitted && !just(since, now, SILENT) {
            let unfinished: BTreeSet<MemberKey> = self.joins.keys().chain(self.watched.keys()).copied().collect();
            let heard = |k: MemberKey| at.heard.get(&k).copied();
            if self.another_silent(key, held, members, &unfinished, &heard, now) {
                let j = self.joins.get_mut(&key).expect("its join");
                (j.clear, j.down) = (Some(now), false);
                return;
            }
        }
        let Some(j) = self.joins.get(&key) else { return };
        let since = j.clear.map_or(since, |c| c.max(since));
        if j.down && !just(since, now, LINK_GONE) {
            self.fail(key, CLOSED, members);
            return;
        }
        if !j.failed && now.0.saturating_sub(since.0) > t_join {
            let why = match j.awaiting_since {
                Some(_) => format!(
                    "their earlier departure didn't reach the world in {} s",
                    Duration::from_nanos(ns.saturating_mul(DEPARTURE_WAIT + 1)).as_secs()
                ),
                None => format!("the join took no step for {} s", Duration::from_nanos(ns).as_secs()),
            };
            self.fail(key, &why, members);
        }
    }

    /// The join failed (module doc). Before its `Admit`: the joiner's link closes, the clock's members are set back,
    /// and another reply may come. After it the same, and a kick of the joiner is stamped too, so a joiner that never
    /// finished leaves everyone's present set (it may join again).
    /// (M3 A8, 1i) A member that came back departs instead: it keeps its invitation, and its next try is an ordinary join.
    fn fail(&mut self, key: MemberKey, why: &str, members: &[MemberKey]) {
        let back = self.joins.get(&key).is_some_and(|j| j.back.is_some());
        self.fail_as(key, why, if back { RemoveReason::Departed } else { RemoveReason::Admin }, members);
    }

    /// [`Inviter::fail`], the joiner's removal after its `Admit` written with `reason`: a kick, or a departure for a
    /// joiner that cancelled ([`AppMsg::JoinCancelled`]), which every member then reads as its leave.
    fn fail_as(&mut self, key: MemberKey, why: &str, reason: RemoveReason, members: &[MemberKey]) {
        let Some(j) = self.joins.remove(&key) else { return };
        self.stats.failed += 1;
        // Only an admin's game removes a joiner that didn't finish: a guest's leaves it to theirs ([`Inviter::backup_tick`]).
        let admitted = j.step >= Step::Admitted && self.lets_in == Some(LetsIn::Anyone);
        if admitted && !self.kicks.iter().any(|(k, _)| *k == key) {
            self.kicks.push((key, reason));
        }
        // The refusal first, so the joiner hears why: a list without it, first, would close its link as a removal
        // (code 9, M2 F6 A) and the reason would never arrive.
        self.acts.push(Act::Refuse(key, refusal(why)));
        if j.clocked {
            self.acts.push(Act::ClockMembers(self.clock(members)));
        }
        let kicked = admitted && reason == RemoveReason::Admin;
        self.notices.push(if kicked { join_failed(key) } else { couldnt_join(key, why) });
        self.invite_after_failure(key, why, members);
    }

    /// Why `key`'s join fails when a member its welcome named has left: [`USE_AGAIN`] for the invite's friend, whose
    /// invite stays live, else [`PLAYERS_CHANGED`].
    fn member_left(&self, key: MemberKey) -> &'static str {
        if self.invite_bound == Some(key) { USE_AGAIN } else { PLAYERS_CHANGED }
    }

    /// The invite after `key`'s join failed before its `Admit`: if it was bound to `key`, spent and renewed, unless
    /// another player's departure caused the failure ([`USE_AGAIN`]): then it is only unbound.
    fn invite_after_failure(&mut self, key: MemberKey, why: &str, members: &[MemberKey]) {
        if self.invite_bound != Some(key) {
            return;
        }
        if why == USE_AGAIN {
            self.invite_bound = None;
        } else {
            self.rotate_after_failure(members);
        }
    }

    /// A fresh invite after the bound one's join failed before its `Admit`, for the session as this machine last
    /// ticked it: that failure changed nothing.
    fn rotate_after_failure(&mut self, members: &[MemberKey]) {
        self.rotate(members, self.epoch, "the last one's join failed");
    }

    /// `key`'s join failed, past its ready ([`Inviter::fail`]) or building: a builder's link closes, saying why, and
    /// its place goes.
    fn fail_key(&mut self, key: MemberKey, why: &str, members: &[MemberKey]) {
        if self.joins.contains_key(&key) {
            return self.fail(key, why, members);
        }
        let Some(j) = self.builders.remove(&key) else { return };
        self.stats.failed += 1;
        // The refusal first, as in `fail`.
        self.acts.push(Act::Refuse(key, refusal(why)));
        if j.clocked {
            self.acts.push(Act::ClockMembers(self.clock(members)));
        }
        self.notices.push(couldnt_join(key, why));
        // The invite was bound to this key, whose join won't reach its `Admit`: it is spent, so a leaked copy stays
        // dead, and a fresh one lets the next player in (the coordinator's ruling on @engine-architect's M1).
        self.invite_after_failure(key, why, members);
    }
}

/// What this member knows of each one's membership.
fn memberships(keys: &[MemberKey], agree: &dyn Agreement) -> BTreeMap<MemberKey, pe_seams::KnownMembership> {
    keys.iter().filter_map(|k| agree.membership_of(*k).map(|m| (*k, m))).collect()
}

fn refusal(why: &str) -> Refusal {
    if why == REMOVED {
        return Refusal::removed();
    }
    Refusal { code: CloseCode::NotAdmitted, detail: format!("not admitted: {why}") }
}

/// The inviter's console, from the `Admit` on (app.md 4).
pub fn joining(m: MemberKey) -> String {
    format!("{} is joining…", capitalized(player(m)))
}

/// The inviter's console, once the joiner says it is building the world's scripts (app.md 4).
pub fn building(m: MemberKey, total: u32) -> String {
    let scripts = if total == 1 { "script" } else { "scripts" };
    format!("{} is building this world's {total} {scripts} before joining…", capitalized(player(m)))
}

/// The inviter's console, while a player agreement removed for silence waits for the world to follow before its
/// `Admit` goes (S3 v1.14).
pub fn rejoining(m: MemberKey) -> String {
    format!("{} is rejoining…", capitalized(player(m)))
}

/// The inviter's console, when a join fails before its `Admit`: nothing is lost.
pub fn couldnt_join(m: MemberKey, why: &str) -> String {
    format!("{} couldn't join: {why}.", capitalized(player(m)))
}

/// Why this machine's pairs go out of sync when its history fetch failed with no member able to serve it (F5 owed row
/// 3, @engine-architect's ruling: no keeper is any desync), said with the desync notice.
pub const NO_HISTORY_KEEPER: &str = concat!(
    "this machine couldn't get all the actions it missed from the other players, ",
    "so it asks them for a newer copy of the world"
);

/// Why a join ends when the joiner's player quit before its import ([`AppMsg::JoinCancelled`]).
pub const JOIN_CANCELLED: &str = "they cancelled the join";

/// What the joiner's player is told when a quit before its import cancels the join (@engine-architect's ruling
/// 2026-12-10): no `Leave` could be signed yet, so the member it dialled ends the join instead.
pub const JOIN_WAS_CANCELLED: &str = "the join was cancelled.";

/// The inviter's console, when a join fails after its `Admit` (app.md 4).
pub fn join_failed(m: MemberKey) -> String {
    format!("{} couldn't finish joining and was removed; they can try again.", capitalized(player(m)))
}

/// Why a hello with another invite's id is refused: the invite is from an earlier session of the inviter's.
pub fn stale_invite(inviter: MemberKey) -> String {
    format!("this invite is from an earlier session of {}'s: ask them for a new one", player(inviter))
}

/// Whether a console line is the inviter's news of a join (for the status line).
pub fn is_join_news(line: &str) -> bool {
    line.ends_with(" is joining with your invite…")
        || line.ends_with(" is joining by your address…")
        || line.ends_with(" joined the session.")
}

/// The inviter's console when a join by address starts (M2).
pub fn joining_by_address(m: MemberKey) -> String {
    format!("{} is joining by your address…", capitalized(player(m)))
}

/// The inviter's console when a hello with the invite starts a join.
pub fn joining_by_invite(m: MemberKey) -> String {
    format!("{} is joining with your invite…", capitalized(player(m)))
}

/// The inviter's console, at the new epoch's first final cut.
pub fn joined(m: MemberKey) -> String {
    format!("{} joined the session.", capitalized(player(m)))
}

/// The joiner's console while its import runs (app.md 4: pe-api answers not-ready until the replica reaches the
/// present).
pub fn joining_here() -> String {
    "Joining the session…".into()
}

/// The joiner's console once it holds E's state: it simulates on to the present, then votes.
pub fn imported_here() -> String {
    "Joined: catching up to the present.".into()
}

/// This player's world went on without actions nobody here can give any more ([`crate::sim::Sim`]'s `start_over`).
pub const STARTED_OVER: &str = concat!(
    "Some of what a player did while they were cut off never got here, and nobody is left who could send it. Your world ",
    "goes on without it, so others can join you again."
);

/// (The slow member's jump) The player's notice once a slow machine's view skipped forward to where the others are.
pub fn caught_up(secs: u64) -> String {
    format!("Caught up: skipped {secs} s to where the others are.")
}

/// (Regions, step 4b) The status line of a slow player whose own part has ended, until they go on.
pub fn stands_still_status() -> String {
    "You're too far behind the others. Places where only you were stand still until you've caught up.".into()
}

/// (Regions) The same for a player whose own part of the world is known to be wrong: they are behind nobody.
pub fn goes_anew_status() -> String {
    "Something went wrong in your part of the world, so it's being loaded from the others. Places where only you were stand still until then."
        .into()
}

/// (Regions; `l45-1195d`) The same for whoever came while somebody's return wasn't in yet: nothing is wrong, and they are behind nobody.
pub fn waits_for_a_return_status() -> String {
    "Someone was cut off, and what they did is still being put together with the rest. You'll join in right after that. Places where only you were stand still until then."
        .into()
}

/// (The slow member's jump) Why a press of "catch up" had nothing to take ([`catch_up_nothing`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatchUpNothing {
    /// No other member is here to take a world from.
    NoOne,
    /// This machine is less than a second behind: it is with the others already.
    WithThem,
    /// It is behind, but the world every member has given it doesn't reach a second past its own yet (a member is
    /// quiet, or its entries are on their way).
    NotSettled,
}

/// (The slow member's jump) The player's notice when their press of "catch up" had nothing to take: never silent
/// (@design-reviewer's Low 2).
pub fn catch_up_nothing(why: CatchUpNothing) -> String {
    match why {
        CatchUpNothing::NoOne => "Nothing to catch up to: no one else is here.".into(),
        CatchUpNothing::WithThem => "Nothing to catch up to: you're already with the others.".into(),
        CatchUpNothing::NotSettled => {
            "Can't catch up yet: the others' world hasn't come in past yours. Press again in a moment.".into()
        }
    }
}

/// (The slow member's jump) The player's notice when their press of "catch up" found no member to give its world.
pub fn catch_up_failed() -> String {
    "Couldn't catch up: no one could give their world just now. You're still playing; press again in a moment.".into()
}

/// The joiner's console while its held start waits for the build service to load the world's scripts (app.md 4).
pub fn loading_scripts_here() -> String {
    "Joining: loading this world's scripts before stepping…".into()
}

/// The joiner's status line in the window, from the join's start until its replica first reaches the present (the
/// import, then the catch-up; render.md 8.1's status line).
pub fn catching_up_status() -> String {
    "Joining: catching up…".into()
}

/// The joiner's console when its import failed: it quits.
pub fn couldnt_join_here(why: &str) -> String {
    format!("Couldn't join the session: {why}.")
}

/// (Join alignment A7) Why this machine's own membership ended, as its own fold says: what the player is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnEnd {
    /// An admin's kick closed it.
    Kicked,
    /// Its `Admit`, or the `Return` it came back by, lost its effect (the admin who wrote it was kicked before it, or held
    /// no grant there).
    AdmissionVoid,
    /// Closed without this machine's own leave (a forged admin claim of its own, option A).
    Closed,
    /// (M3 A8, 1i) Another game of this player's came back into the session in its place.
    Elsewhere,
    /// Its `Admit` was past the player cap, voided in the agreed order (the user's C1 (a)).
    Full,
    /// (The split-on-proof item) An admin's game split the session from it on a proof (`Remove{me, Split}`): told as
    /// a split, never as an accusation.
    Split,
    /// No admin was reached for as long as the domain stays open without one ([`crate::last_admin`]).
    NoAdmin,
    /// This one, the last admin, left.
    AdminLeft(MemberKey),
    /// They were apart from the others for too long, and go on in the world of `to` ([`crate::way_out`]). `saved`: their version is, and `later`: with all that it takes to merge it later.
    Apart { saved: bool, later: bool, to: MemberKey },
    /// They were one with the others, and go on in the world of `to` ([`crate::way_out::Seen::only_behind`]). `all_there`: they were only too far behind, and what they did is there; else the two worlds differ.
    /// `saved`: their version is.
    FarBehind { all_there: bool, saved: bool, to: MemberKey },
    /// They were still coming in, and never got to where the others are: all began anew meanwhile ([`crate::standstill`]), or each start turned out wrong ([`crate::leap::OVER`]). They come in once more, to the world of `to`.
    ComesInAnew { to: MemberKey },
    /// They couldn't build a script that the others run, and chose to leave their own version and join again ([`crate::own_version`]). `saved`: their version is.
    JoinsAgain { saved: bool, to: MemberKey },
}

/// The player's message when this machine's own membership ends ([`OwnEnd`]).
pub fn removed_here(why: OwnEnd) -> String {
    match why {
        OwnEnd::Kicked => "An admin removed you from the session.".into(),
        OwnEnd::AdmissionVoid => {
            "Your admission was withdrawn: the admin who let you in couldn't admit players then.".into()
        }
        OwnEnd::Closed => "Your place in the session was closed.".into(),
        OwnEnd::Elsewhere => "You joined this session again from another game.".into(),
        OwnEnd::Full => "The session is full: another player was let in just before you.".into(),
        OwnEnd::Split => crate::split::SPLIT_OUT.into(),
        OwnEnd::Apart { saved, later, .. } => crate::way_out::line(saved, later),
        OwnEnd::FarBehind { all_there, saved, .. } => crate::way_out::behind_line(all_there, saved),
        OwnEnd::JoinsAgain { saved, .. } => crate::way_out::chosen_line(saved),
        OwnEnd::ComesInAnew { .. } => "Joining took too long.".into(),
        end @ (OwnEnd::NoAdmin | OwnEnd::AdminLeft(_)) => {
            crate::last_admin::at_home(end, "This domain").unwrap_or_default()
        }
    }
}

/// Why a join failed whose joiner's link closed.
const CLOSED: &str = "their connection closed";

/// The console of a member whose client removes a joiner that never caught up (the backup kick).
pub fn removed_stuck(m: MemberKey) -> String {
    format!("{} didn't finish joining and is being removed; they can try again.", capitalized(player(m)))
}

/// The inviter's console, when a joiner that was a member leaves the members before its join finished.
pub fn left_mid_join(m: MemberKey) -> String {
    format!("{} left before their join finished; you can invite someone else.", capitalized(player(m)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::NOT_NOW;

    impl Inviter {
        /// As the hook sets it each tick: this member is one of `admins`, or may let nobody in; `None`: no table yet.
        fn set_admins(&mut self, admins: Option<&[MemberKey]>, members: &[MemberKey]) {
            if let Some(admins) = admins {
                let lets_in = if admins.contains(&self.me) { LetsIn::Anyone } else { LetsIn::Nobody };
                self.set_lets_in(lets_in, members);
            }
        }
    }

    #[test]
    fn pe_app_s_messages_round_trip_and_pe_agree_never_reads_them() {
        let script = JoinScript {
            v: Hash([1; 32]),
            module: Hash([2; 32]),
            label: "a1b2c3d4".into(),
            archive: vec![9; 300].into(),
        };
        for m in [
            AppMsg::JoinReady,
            AppMsg::JoinAdmitted { stamp: Frame(0), back: false },
            AppMsg::JoinAdmitted { stamp: Frame(u64::MAX), back: true },
            AppMsg::JoinSign { since: Frame(77) },
            AppMsg::JoinSigned { until: Frame(78), sig: Signature([7; 64]) },
            AppMsg::JoinImported,
            AppMsg::Unmerged(Vec::new()),
            AppMsg::WantsActs(crate::home::far::Ask {
                nr: 1 << 50,
                author: MemberKey([3; 32]),
                chain: pe_seams::ChainId(Hash([4; 32])),
                from: 5,
                to: u64::MAX,
                first: Frame(6),
                last: Frame(7),
            }),
            AppMsg::Acts(crate::home::far::Answer { nr: 8, upto: Frame(9), whole: true, piece: vec![1; 40] }),
            AppMsg::Acts(crate::home::far::Answer { nr: 0, upto: Frame(9), whole: false, piece: Vec::new() }),
            AppMsg::Unmerged(
                [None, Some([7; 16])]
                    .map(|version| crate::home::kept::Unmerged {
                        line: pe_seams::LineId::origin(),
                        parted: Frame(1 << 40),
                        version,
                    })
                    .to_vec(),
            ),
            AppMsg::JoinScript(script.clone()),
            AppMsg::JoinScript(JoinScript { archive: Vec::new().into(), label: String::new(), ..script }),
            AppMsg::JoinScripts(7),
            AppMsg::JoinBuilding { done: 1, total: 2 },
            AppMsg::JoinCantBuild { label: "a1b2c3d4".into(), reason: "Compile".into() },
            AppMsg::JoinCancelled,
        ] {
            let bytes = m.encode();
            assert_eq!(AppMsg::decode(&bytes), Some(Some(m.clone())));
            // pe-agree's wire tags are single bytes from 1: the tag's first byte is none of them.
            assert!(pe_agree::codec::decode(&bytes).is_err(), "pe-agree reads {m:?}");
        }
        assert_eq!(AppMsg::decode(b"pe.app/\x11"), Some(None), "the tag, then no message this build knows");
        assert_eq!(AppMsg::decode(b"pe.app/\x0bx"), Some(None), "JoinCancelled carries nothing");
        assert_eq!(AppMsg::decode(b"pe.app/\x09\x01"), Some(None), "JoinWaiting is gone");
        assert_eq!(AppMsg::decode(b"pe.app/\x0a\x01\x02"), Some(None), "a JoinAdmitted stamp cut short");
        assert_eq!(AppMsg::decode(b"pe.app/\x05\x01\x00"), Some(None), "a JoinScripts count cut short");
        assert_eq!(AppMsg::decode(b"pe.app/\x02\x01\x00\x00"), Some(None), "JoinStart is gone");
        assert_eq!(AppMsg::decode(b"pe.app/\x08"), Some(None), "JoinBusy is gone");
        assert_eq!(AppMsg::decode(b"pe.app/\x01x"), Some(None), "JoinReady carries nothing");
        assert_eq!(AppMsg::decode(b"pe.app/\x04short"), Some(None), "a JoinScript cut short");
        assert_eq!(AppMsg::decode(b"pe.app/\x06\x01\x00\x00\x00"), Some(None), "a JoinBuilding cut short");
        assert_eq!(AppMsg::decode(&[2, 0, 0]), None, "not pe-app's");
    }

    const A: MemberKey = MemberKey([0xa1; 32]);
    const B: MemberKey = MemberKey([0x0b; 32]);
    const LINE: LineId = LineId(pe_seams::Hash([9; 32]));
    const T0: HostTime = HostTime(1_000_000_000);

    /// When a joiner whose link closed and who wasn't heard since `T0` is given up.
    fn silent() -> HostTime {
        HostTime(T0.0 + i64::try_from(LINK_GONE.as_nanos()).unwrap())
    }

    /// A's inviter in epoch 0, A alone, with B's reply to its invite.
    /// `k`'s join, building, past its `JoinReady` at `step`, as that and later steps would leave it.
    fn slotted(inv: &mut Inviter, k: MemberKey, step: Step) {
        let mut j = inv.builders.remove(&k).expect("building");
        j.step = step;
        inv.joins.insert(k, j);
    }

    fn inviter() -> (Inviter, Reply) {
        let pin = pe_net_crypto::identity::Pin { epoch: 0, members: pe_agree::core::members_hash(LINE, 0, &[A]).0 };
        let invite = Invite {
            tag: [0; 4],
            id: [4; 8],
            key: A.0,
            expiry_unix_s: crate::net::unix_now() + 600,
            addrs: vec!["127.0.0.1:1".parse().unwrap()],
            pin: Some(pin),
        };
        let reply = Reply { tag: [0; 4], invite_id: invite.id, key: B.0, addrs: vec!["127.0.0.1:2".parse().unwrap()] };
        let (_, replies) = std::sync::mpsc::channel();
        let mut inv = Inviter::new(A, LINE, invite, replies, T_JOIN);
        // A holds an admin grant, as every member does today (piece A: no `Admit` is handed out without one).
        inv.set_admins(Some(&[A]), &[A]);
        (inv, reply)
    }

    /// The published invite says when no friend can use it (the 'session full' follow-up). While B's join holds it, it
    /// is in use, through the end of B's join: B a member, then imported and present. Only then is it spent and a
    /// fresh one made, so no friend can be refused with a fresh invite while B's join still runs. At MAX_PLAYERS it is
    /// "full", and a hello or a reply with it is refused so, as by address (B5). A join it isn't bound
    /// to (by address) leaves it usable, and a hello with it builds beside that join.
    #[test]
    fn the_published_invite_says_when_it_is_in_use_or_the_session_is_full() {
        let slot: InviteNow = Default::default();
        let (inv, reply) = inviter();
        let mut inv = inv.with_invite_slot(slot.clone());
        let now = || slot.lock().unwrap().clone().expect("published");
        let at = |members: Vec<MemberKey>| AgreeAt { members, epoch: 1, ..Default::default() };
        assert_eq!(now().unavailable, None, "a fresh session's invite is usable");
        let first = now().invite.id;
        // B's join binds the invite: in use, even once B is a member, until B's join ends.
        assert!(inv.on_join_request(B, &first, None, &[A], T0));
        inv.tick(&at(vec![A]), T0);
        assert_eq!(now().unavailable, Some(INVITE_IN_USE));
        slotted(&mut inv, B, Step::Admitted);
        inv.tick(&at(vec![A, B]), T0);
        assert_eq!((now().invite.id, now().unavailable), (first, Some(INVITE_IN_USE)), "B is a member, still joining");
        let e = MemberKey([0x0e; 32]);
        let _ = (inv.take_acts(), inv.take_notices());
        assert!(inv.on_join_request(e, &first, None, &[A, B], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(e, refusal(INVITE_TAKEN))], "B's join still holds it");
        // B imports while present: B is in, the invite is spent, and the fresh one is usable at once.
        inv.joins.values_mut().next().expect("B's join").step = Step::Imported;
        inv.tick(&at(vec![A, B]), T0);
        assert_eq!(inv.join(), None, "B is in");
        assert_ne!(now().invite.id, first, "a fresh invite");
        assert_eq!(now().unavailable, None);
        let _ = (inv.take_acts(), inv.take_notices());
        assert!(inv.on_join_request(e, &first, None, &[A, B], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(e, refusal(INVITE_USED))], "the old one is used");
        // E's hello with the fresh invite starts E's join, which then holds it.
        assert!(inv.on_join_request(e, &now().invite.id, None, &[A, B], T0));
        assert_eq!(inv.join(), Some((e, Step::Welcomed, false)), "the fresh invite lets E in");
        inv.tick(&at(vec![A, B]), T0);
        assert_eq!(now().unavailable, Some(INVITE_IN_USE));
        // A join the invite isn't bound to (as by address) doesn't hold it up: a hello with it builds beside that join,
        // and binds the invite.
        inv.invite_bound = None;
        slotted(&mut inv, e, Step::Admitted);
        inv.tick(&at(vec![A, B]), T0);
        assert_eq!(now().unavailable, None);
        let c = MemberKey([0x0c; 32]);
        let _ = (inv.take_acts(), inv.take_notices());
        assert!(inv.on_join_request(c, &now().invite.id, None, &[A, B], T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(c)]);
        assert_eq!((inv.join_of(c), inv.invite_bound), (Some((Step::Welcomed, false)), Some(c)));
        inv.builders.clear();
        inv.invite_bound = None;
        // MAX_PLAYERS: full, and a hello or a reply with the invite is refused so; no join of C's starts.
        let mut full = vec![A, B];
        full.extend((2..crate::address::MAX_PLAYERS as u8).map(|i| MemberKey([0x20 + i; 32])));
        inv.tick(&at(full.clone()), T0);
        assert_eq!(now().unavailable, Some(crate::address::FULL));
        let _ = (inv.take_acts(), inv.take_notices());
        assert!(inv.on_join_request(c, &now().invite.id, None, &full, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(crate::address::FULL))]);
        assert_eq!(inv.take_notices(), vec![couldnt_join(c, crate::address::FULL)]);
        inv.joins.clear();
        assert!(inv.on_join_request(c, &now().invite.id, None, &full, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(crate::address::FULL))], "no join runs: full still");
        assert_eq!(inv.join(), None);
        let _ = inv.take_notices();
        let reply = Reply { invite_id: now().invite.id, key: c.0, ..reply };
        inv.on_reply(reply, &full, T0);
        assert_eq!(inv.take_notices(), vec![format!("That reply code can't be used: {}.", crate::address::FULL)]);
        assert_eq!(inv.join(), None);
    }

    /// A cut whose links close at once, where E's last word came 200 ms after B's: B isn't given up before E counts as silent.
    /// Red with one time for both.
    #[test]
    fn a_joiner_heard_last_a_moment_before_the_others_is_no_quitter() {
        let e = MemberKey([0x0e; 32]);
        let ms = |ms: i64| HostTime(T0.0 + ms * 1_000_000);
        let mut inv = ready();
        inv.take_entry(&[], false, Frame(100), T0).expect("the Admit");
        inv.entry_written(Ok(()), &[A], T0);
        inv.on_link_up(B);
        for now in (3_000..200_000).step_by(100) {
            if now == 3_300 {
                inv.on_link_down(B, &[A, B, e]);
            }
            let heard = [(B, ms(3_000)), (e, ms(now.min(3_200)))].into();
            inv.tick(&AgreeAt { members: vec![A, B, e], epoch: 1, heard, ..Default::default() }, ms(now));
            assert_eq!(inv.join(), Some((B, Step::Admitted, false)), "{now} ms");
        }
    }

    /// (M2 F5; @engine-architect's addition, @fable-reviewer's deadline) The backup kick: a joiner another member
    /// admitted, with no frame signature here, is kicked by this member's client once `T_join` + `BACKUP_MARGIN` has
    /// passed both since this member first held its `Admit` and past its stamp. An `Admit` held late isn't kicked on
    /// arrival; a joiner that signed, left, or whose opening was undone isn't kicked; nor without the grant, nor the
    /// joiner in this member's own slot (the primary kick's).
    #[test]
    fn a_joiner_another_member_admitted_is_kicked_here_only_once_it_never_caught_up() {
        let c = MemberKey([0x0c; 32]);
        let rate = 60u64;
        let wait_s = T_JOIN.as_secs() + BACKUP_MARGIN.as_secs();
        let at = |s: u64| HostTime(T0.0 + i64::try_from(s * 1_000_000_000).unwrap());
        let frame = |s: u64| Frame(1_000 + s * rate);
        let none = |_: MemberKey| None;
        let members = [A, c];
        // Held from 0 s, stamped at frame(0): due at wait_s on both counts.
        let (mut inv, _) = inviter();
        inv.note_joined(c, frame(0), false, None, at(0));
        inv.backup_tick(&members, &none, &|_| None, frame(wait_s - 1), rate, at(wait_s - 1));
        assert!(!inv.kick_waiting(), "not yet");
        inv.backup_tick(&members, &none, &|_| None, frame(wait_s), rate, at(wait_s));
        assert!(inv.kick_waiting(), "no signature by the deadline: kicked");
        let want = pe_seams::Remove { key: c, reason: pe_seams::RemoveReason::Admin }.encode().to_vec();
        assert_eq!(inv.take_entry(&[], false, Frame(9_999), at(wait_s)), Some(want));
        assert_eq!(inv.take_notices(), vec![removed_stuck(c)]);
        inv.entry_written(Ok(()), &members, at(wait_s));
        inv.backup_tick(&members, &none, &|_| None, frame(wait_s + 9), rate, at(wait_s + 9));
        assert!(!inv.kick_waiting(), "once");

        // Held late (at 40 s, stamped at frame(0)): counted from when it was held, not kicked on arrival.
        let (mut inv, _) = inviter();
        inv.note_joined(c, frame(0), false, None, at(40));
        inv.backup_tick(&members, &none, &|_| None, frame(41), rate, at(41));
        assert!(!inv.kick_waiting(), "an Admit held late isn't kicked on arrival");
        inv.backup_tick(&members, &none, &|_| None, frame(40 + wait_s), rate, at(40 + wait_s));
        assert!(inv.kick_waiting());

        // Signed, gone from the present set, undone, no grant, or this member's own joiner: no kick.
        let signed = |k: MemberKey| (k == c).then(|| frame(0));
        for case in 0..5 {
            let (mut inv, _) = inviter();
            inv.note_joined(c, frame(0), false, None, at(0));
            let mut members: Vec<MemberKey> = vec![A, c];
            let mut check: &dyn Fn(MemberKey) -> Option<Frame> = &none;
            match case {
                0 => check = &signed,
                1 => members = vec![A],
                2 => inv.note_joined(c, frame(0), true, None, at(1)),
                3 => inv.set_admins(Some(&[]), &members),
                _ => {
                    assert!(inv.on_join_request(c, &[4; 8], None, &[A], at(0)));
                    slotted(&mut inv, c, Step::Admitted);
                }
            }
            inv.backup_tick(&members, check, &|_| None, frame(wait_s + 1), rate, at(wait_s + 1));
            assert!(!inv.kick_waiting(), "case {case}");
        }
        // It was a member before, and what it signed then says nothing of this time.
        let (mut inv, _) = inviter();
        inv.note_joined(c, frame(0), false, None, at(0));
        let before = |k: MemberKey| (k == c).then(|| Frame(frame(0).0 - 1));
        inv.backup_tick(&members, &before, &|_| None, frame(wait_s), rate, at(wait_s));
        assert!(inv.kick_waiting());
    }

    /// Somebody joins, states a frame, and loses the line at once, before anything of theirs was compared: they aren't removed, and come back as anybody who was away. Somebody who has stated nothing since they were
    /// let in, or only in an earlier game, is. Red with only what was compared counted.
    #[test]
    fn whoever_has_stated_a_frame_has_joined_and_is_not_removed_for_a_lost_line() {
        let c = MemberKey([0x0c; 32]);
        let rate = 60u64;
        let wait_s = T_JOIN.as_secs() + BACKUP_MARGIN.as_secs();
        let at = |s: u64| HostTime(T0.0 + i64::try_from(s * 1_000_000_000).unwrap());
        let frame = |s: u64| Frame(1_000 + s * rate);
        let none = |_: MemberKey| None;
        for (stated, back, kicked) in [
            (None, false, true),
            (Some(frame(2)), false, false),
            (Some(Frame(900)), false, true),
            (Some(Frame(900)), true, true),
            (Some(frame(2)), true, false),
        ] {
            let (mut inv, _) = inviter();
            match back {
                true => inv.note_returned(c, frame(0), false, None, at(0)),
                false => inv.note_joined(c, frame(0), false, None, at(0)),
            }
            inv.have_stated(&|k| stated.filter(|_| *k == c));
            inv.backup_tick(&[A, c], &none, &|_| Some(at(2)), frame(wait_s + 3), rate, at(wait_s + 3));
            assert_eq!(inv.kick_waiting(), kicked, "stated {stated:?}, back {back}");
        }
    }

    /// Somebody this member let in has the world and is in, and loses the line before the first frame they would state: they aren't removed either. Red with them still watched.
    #[test]
    fn whoever_was_let_in_here_and_is_in_is_not_removed_for_a_lost_line() {
        let c = MemberKey([0x0c; 32]);
        let rate = 60u64;
        let wait_s = T_JOIN.as_secs() + BACKUP_MARGIN.as_secs();
        let at = |s: u64| HostTime(T0.0 + i64::try_from(s * 1_000_000_000).unwrap());
        let frame = |s: u64| Frame(1_000 + s * rate);
        let (mut inv, _) = inviter();
        assert!(inv.on_join_request(c, &[4; 8], None, &[A], at(0)));
        slotted(&mut inv, c, Step::Admitted);
        inv.note_joined(c, frame(0), false, Some(A), at(0));
        inv.on_message(c, AppMsg::JoinImported, &[A, c], at(1));
        inv.tick(&AgreeAt { members: vec![A, c], ..Default::default() }, at(1));
        assert_eq!((inv.join(), inv.stats.joined), (None, 1), "they are in");
        inv.have_stated(&|_| None);
        inv.backup_tick(&[A, c], &|_| None, &|k| (k == c).then(|| at(2)), frame(wait_s + 3), rate, at(wait_s + 3));
        assert!(!inv.kick_waiting());
    }

    /// (A3; the user's C2 (a)) A watched joiner this member keeps hearing from is alive, however slow: no backup kick
    /// until it has been silent for the whole wait. One whose admitting admin is still present is that admin's to judge.
    #[test]
    fn the_backup_kick_judges_a_joiner_by_its_own_signs_of_life() {
        let c = MemberKey([0x0c; 32]);
        let rate = 60u64;
        let wait_s = T_JOIN.as_secs() + BACKUP_MARGIN.as_secs();
        let at = |s: u64| HostTime(T0.0 + i64::try_from(s * 1_000_000_000).unwrap());
        let frame = |s: u64| Frame(1_000 + s * rate);
        let none = |_: MemberKey| None;
        let members = [A, c];
        // Heard at 20 s: the wait counts from there.
        let (mut inv, _) = inviter();
        inv.note_joined(c, frame(0), false, None, at(0));
        let heard = |_: MemberKey| Some(at(20));
        inv.backup_tick(&members, &none, &heard, frame(wait_s + 1), rate, at(wait_s + 1));
        assert!(!inv.kick_waiting(), "heard 20 s in: alive");
        inv.backup_tick(&members, &none, &heard, frame(20 + wait_s), rate, at(20 + wait_s));
        assert!(inv.kick_waiting(), "silent for the whole wait since: kicked");
        // Its admitting admin present: not this member's to kick, heard or not. Once it has left, any admin kicks the silent joiner.
        let (mut inv, _) = inviter();
        let d = MemberKey([0x0d; 32]);
        inv.note_joined(c, frame(0), false, Some(d), at(0));
        let d_heard = |k: MemberKey| (k == d).then(|| at(wait_s + 4));
        inv.backup_tick(&[A, c, d], &none, &d_heard, frame(wait_s + 5), rate, at(wait_s + 5));
        assert!(!inv.kick_waiting(), "the admitter is present and heard");
        let e = MemberKey([0x0e; 32]);
        let d_silent = |k: MemberKey| if k == e { Some(at(wait_s + 4)) } else { (k == d).then(|| at(0)) };
        inv.backup_tick(&[A, c, d, e], &none, &d_silent, frame(wait_s + 5), rate, at(wait_s + 5));
        assert!(!inv.kick_waiting(), "the admitter silent, but still a member: the joiner may be with them");
        let (mut inv, _) = inviter();
        inv.note_joined(c, frame(0), false, Some(d), at(0));
        inv.backup_tick(&members, &none, &|_| None, frame(wait_s + 6), rate, at(wait_s + 6));
        assert!(inv.kick_waiting(), "the admitter gone: any admin kicks a silent joiner");
    }

    /// D let C in, and seconds later this member hears neither of them: it's cut off, alone or with E, and C plays on with D. It
    /// removes nobody, neither meanwhile nor as it's back and hears E a moment before C. Once D has left, a joiner who never came is
    /// removed after a wait in which nobody else is silent.
    /// Red with a joiner's silence counted while others are silent, with a silent D taken for gone, with only those heard since the
    /// `Admit` counted, with who was silent before it counted, with two stuck joiners keeping each other in, with two who fell
    /// silent at once not counted for each other, and with a wait that doesn't begin again.
    #[test]
    fn who_is_cut_off_removes_no_joiner_alone_or_with_others() {
        let [c, d, e, f] = [0x0c, 0x0d, 0x0e, 0x0f].map(|k| MemberKey([k; 32]));
        let (rate, wait_s, came) = (60u64, T_JOIN.as_secs() + BACKUP_MARGIN.as_secs(), 10);
        let at = |s: u64| HostTime(T0.0 + i64::try_from(s * 1_000_000_000).unwrap());
        // When this member first writes a kick of C's, in the 300 s from C's `Admit` at 10 s on: `there` says who is a member in a
        // second besides this one and C, and `heard` whom it hears then. F, if there, was let in by D at the same time.
        let kicked = |there: &dyn Fn(u64) -> Vec<MemberKey>, heard: &dyn Fn(MemberKey, u64) -> bool| {
            let (mut inv, _) = inviter();
            for k in [c, f] {
                inv.note_joined(k, Frame(1_000), false, Some(d), at(came));
            }
            (came..came + 300).find(|s| {
                let last = |k: MemberKey| (0..=*s).rev().find(|x| k != A && heard(k, *x)).map(at);
                let members = [vec![A, c], there(*s)].concat();
                inv.backup_tick(&members, &|_| None, &last, Frame(1_000 + s * rate), rate, at(*s));
                inv.kicks.iter().any(|(k, _)| *k == c)
            })
        };
        let after =
            |when: Option<u64>, from: u64| when.is_some_and(|s| (from + wait_s - 1..from + wait_s + 6).contains(&s));
        let both = |_: u64| vec![d, e];
        let back = |k: MemberKey| if k == c { 101 } else { 100 };
        assert_eq!(kicked(&both, &|k, s| s < 13 || s >= back(k)), None, "cut off alone, then back");
        assert_eq!(kicked(&both, &|_, s| s < 13), None, "cut off for good");
        assert_eq!(kicked(&both, &|k, s| s < 13 || k == e), None, "cut off with E, for good");
        assert_eq!(kicked(&both, &|k, s| s < 13 || k == e || s >= back(k)), None, "cut off with E, then back");
        assert_eq!(kicked(&|_| vec![e], &|k, s| s < 13 || s >= back(k)), None, "D has left, and C plays on with E");
        // This member let C in itself, and is cut off from C and D, but not from E.
        let (mut inv, _) = inviter();
        inv.note_joined(c, Frame(1_000), false, Some(A), at(came));
        for s in came..came + 300 {
            let last = |k: MemberKey| Some(at(if k == e { s } else { s.min(13) }));
            inv.backup_tick(&[A, c, d, e], &|_| None, &last, Frame(1_000 + s * rate), rate, at(s));
            assert!(!inv.kick_waiting(), "{s}");
        }
        // D leaves at 60 s, and C never came.
        let d_left = |s: u64| if s < 60 { vec![d, e] } else { vec![e] };
        let never = |k: MemberKey, _: u64| k != c;
        let when = kicked(&d_left, &never);
        assert!(after(when, 60), "D gone, E here: {when:?}");
        let when = kicked(&d_left, &|k, s| k != c && (s < 13 || k == e));
        assert!(after(when, 60), "D silent until it has left: {when:?}");
        let when = kicked(&d_left, &|k, s| k != c && !(70..120).contains(&s));
        assert!(after(when, 120), "E silent for a while: the wait begins again: {when:?}");
        // D was gone as C's `Admit` came, and this member is cut off from everybody right after it, hearing E no more.
        assert_eq!(kicked(&|_| vec![e], &|k, s| k == e && s < came), None, "E was heard just before");
        let when = kicked(&|_| vec![d, e], &|k, s| k == e && s < 2);
        assert_eq!(when, None, "D is still a member");
        let when = kicked(&|_| vec![e], &|k, s| k == e && s < 2);
        assert!(after(when, came), "E had been silent before C came: {when:?}");
        // F is stuck as well: they don't keep each other in, unless both fell silent at once.
        let when = kicked(&|_| vec![e, f], &|k, _| k == e);
        assert!(after(when, came), "neither ever came: {when:?}");
        let when = kicked(&|_| vec![e, f], &|k, s| k == e || (k == c && s < 13) || (k == f && s < 30));
        assert!(after(when, 13), "one after the other: {when:?}");
        assert_eq!(kicked(&|_| vec![f], &|_, s| s < 13), None, "both at once: they may be together");
        // Nobody else is there: only C can be the silent one.
        let when = kicked(&|_| vec![], &|_, s| s < 13);
        assert!(after(when, 13), "the two of them alone: {when:?}");
    }

    /// The same for whoever let the joiner in, in their own game: B is admitted, and seconds later E and B aren't heard any more, and
    /// their links close. B may well finish joining with E's help. So nothing happens to it, and once both are back its join is over,
    /// though its word that it has the world never came. But B is removed when it alone is silent, sooner if its link closed.
    /// Red with a joiner removed as its link closes, with its silence counted while E is silent, and without its frame signature.
    #[test]
    fn who_let_a_joiner_in_and_is_cut_off_does_not_remove_them() {
        let [e, f] = [0x0e, 0x0f].map(|k| MemberKey([k; 32]));
        let at = |s: u64| HostTime(T0.0 + i64::try_from(s * 1_000_000_000).unwrap());
        // How B's join ends in 300 s, and when: whether it is removed. B's link closes at `down`, and B signs frames from `signs` on.
        let ends = |others: &[MemberKey], heard: &dyn Fn(MemberKey, u64) -> bool, down: u64, signs: u64| {
            let mut inv = ready();
            inv.take_entry(&[], false, Frame(100), T0).expect("the Admit");
            inv.entry_written(Ok(()), &[A], T0);
            inv.on_link_up(B);
            if others.contains(&f) {
                inv.note_joined(f, Frame(100), false, Some(A), T0);
            }
            let members = [&[A, B][..], others].concat();
            (0..300).find_map(|s| {
                if s == down {
                    inv.on_link_down(B, &members);
                }
                let last = |k: MemberKey| (0..=s).rev().find(|x| heard(k, *x)).map(|x| (k, at(x)));
                let now = AgreeAt {
                    members: members.clone(),
                    epoch: 1,
                    heard: members[1..].iter().filter_map(|k| last(*k)).collect(),
                    signed: [(B, Frame(if s >= signs { 101 } else { 99 }))].into(),
                    ..Default::default()
                };
                inv.tick(&now, at(s));
                inv.join().is_none().then(|| (s, inv.kick_waiting()))
            })
        };
        const NEVER: u64 = 999;
        let cut = |k: MemberKey, s: u64| s < 3 || s >= if k == B { 101 } else { 100 };
        assert_eq!(ends(&[e], &cut, 33, 103), Some((103, false)), "cut off, then back: B is in");
        assert_eq!(ends(&[e], &cut, 3, 103), Some((103, false)), "its link closed at once");
        assert_eq!(ends(&[e], &|_, s| s < 3, 33, NEVER), None, "cut off for good");
        assert_eq!(
            ends(&[f], &|_, s| s < 3, 33, NEVER),
            None,
            "F was let in just before, and is silent since the same moment"
        );
        assert_eq!(
            ends(&[e], &|_, _| true, 3, 20),
            Some((20, false)),
            "only its link is gone, and E passes on what it says"
        );
        let here = |k: MemberKey, s: u64| k == e || s < 3;
        let t_join = T_JOIN.as_secs();
        assert_eq!(ends(&[e], &here, NEVER, NEVER), Some((3 + t_join, true)), "E is heard, and B isn't");
        assert_eq!(ends(&[e], &here, 10, NEVER), Some((12, true)), "and its link closes");
        assert_eq!(ends(&[e], &here, 3, NEVER), Some((12, true)), "it quit");
        assert_eq!(ends(&[], &here, 3, NEVER), Some((12, true)), "it quit, and nobody else is there");
        assert_eq!(
            ends(&[f], &|k, s| s < if k == f { 20 } else { 3 }, NEVER, NEVER),
            Some((3 + t_join, true)),
            "F crashed later"
        );
    }

    /// B and somebody else fall silent just after B was let in, and it stays so. B isn't removed for that, but it holds up nothing
    /// for long either: once it wasn't heard for `T_join`, the scripts here can be saved again, and this player can leave. When B is
    /// heard again without having finished, it holds both as before. Red with both held for as long as the join is open.
    #[test]
    fn a_joiner_who_is_not_heard_holds_up_no_scripts_and_no_leave_for_long() {
        let e = MemberKey([0x0e; 32]);
        let at = |s: u64| HostTime(T0.0 + i64::try_from(s * 1_000_000_000).unwrap());
        let mut inv = ready();
        inv.take_entry(&[], false, Frame(100), T0).expect("the Admit");
        inv.entry_written(Ok(()), &[A], T0);
        let t_join = T_JOIN.as_secs();
        for s in 0..700 {
            let last = match s {
                0..3 => s,
                3..650 => 2,
                _ => s,
            };
            let heard = BTreeMap::from([(B, at(last)), (e, at(last))]);
            inv.tick(&AgreeAt { members: vec![A, B, e], epoch: 1, heard, ..Default::default() }, at(s));
            assert_eq!((inv.join().map(|j| j.0), inv.kick_waiting()), (Some(B), false), "B stays, at {s}");
            let holds = s <= 2 + t_join || s >= 650;
            assert_eq!((inv.holds_script_commits(), inv.holds_leave()), (holds, holds), "at {s}");
        }
    }

    /// A kick queued on the grant goes when the grant does, and isn't written once it comes back (the joiner may
    /// have joined again meanwhile): a present admin's backup kicks it instead (@neon-reviewer).
    #[test]
    fn a_kick_queued_on_the_admin_grant_is_dropped_when_the_grant_is_lost() {
        let c = MemberKey([0x0c; 32]);
        let rate = 60u64;
        let wait_s = T_JOIN.as_secs() + BACKUP_MARGIN.as_secs();
        let at = |s: u64| HostTime(T0.0 + i64::try_from(s * 1_000_000_000).unwrap());
        let members = [A, c];
        let (mut inv, _) = inviter();
        inv.note_joined(c, Frame(1_000), false, None, at(0));
        inv.backup_tick(&members, &|_| None, &|_| None, Frame(1_000 + wait_s * rate), rate, at(wait_s));
        assert!(inv.kick_waiting(), "queued on the grant");
        inv.set_admins(Some(&[]), &members);
        assert!(!inv.kick_waiting(), "no grant: nothing to write");
        assert_eq!(inv.take_entry(&[], false, Frame(9_999), at(wait_s)), None);
        inv.set_admins(Some(&[A]), &members);
        assert!(!inv.kick_waiting(), "the grant back: the old kick isn't kept");
    }

    /// A joiner that leaves the present set after its `Admit` and before its join finished (it left, or was removed
    /// for silence) ends its join: the session isn't closed to joins for good, its invite rotates, and a fresh one lets
    /// E in (@engine-architect's finding on J). An `Admit` not yet in A's fold, B not yet present, isn't a removal.
    #[test]
    fn a_joiner_that_leaves_the_present_set_mid_join_ends_its_join_and_frees_the_invite() {
        let slot: InviteNow = Default::default();
        let (inv, _) = inviter();
        let mut inv = inv.with_invite_slot(slot.clone());
        let now = || slot.lock().unwrap().clone().expect("published");
        let at = |members: Vec<MemberKey>| AgreeAt { members, epoch: 1, ..Default::default() };
        let (c, e) = (MemberKey([0x0c; 32]), MemberKey([0x0e; 32]));
        let first = now().invite.id;
        assert!(inv.on_join_request(B, &first, None, &[A, c], T0));
        slotted(&mut inv, B, Step::Admitted);
        // Not yet present (the Admit not yet in A's fold): the join goes on.
        inv.tick(&at(vec![A, c]), T0);
        assert_eq!(inv.join(), Some((B, Step::Admitted, false)));
        inv.tick(&at(vec![A, B, c]), T0);
        assert_eq!((now().invite.id, now().unavailable), (first, Some(INVITE_IN_USE)), "still B's");
        // Gone from the present set before its import: the join ends, the invite rotates, E's hello is taken.
        inv.tick(&at(vec![A, c]), T0);
        assert_eq!(inv.join(), None, "B's join ended");
        let notices = inv.take_notices();
        assert!(notices.contains(&left_mid_join(B)), "{notices:?}");
        assert!(!inv.kick_waiting(), "already out of the present set: no kick");
        assert_ne!(now().invite.id, first, "a fresh invite");
        assert_eq!(now().unavailable, None);
        let _ = inv.take_acts();
        assert!(inv.on_join_request(e, &now().invite.id, None, &[A, c], T0));
        assert_eq!(inv.join(), Some((e, Step::Welcomed, false)), "the fresh invite lets E in");
    }

    /// Invite-only (the user's ruling): B's hello carrying the invite's id starts the join with no
    /// reply, and B's addresses come from the hello. A hello with another token, or none (an older build), is held for
    /// a reply as before. A third player's hello with the same id, once B is a member, is refused: single-use.
    /// (The Private item, @design-reviewer's M2) An invite link is a code, and a Private domain admits keys: a hello
    /// with the invite's id from a key that isn't invited is refused first, as by address, and an invited one joins.
    #[test]
    fn a_private_domain_refuses_an_invite_link_from_a_key_that_isn_t_invited() {
        let (inv, _) = inviter();
        let mut inv = inv.with_address([9; 32], "Home".into(), [7; 16]);
        inv.note_who(Who::Invited, vec![A]);
        assert!(inv.on_join_request(B, &[4; 8], None, &[A], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(NOT_NOW))]);
        assert_eq!(inv.join(), None);
        inv.note_who(Who::Invited, vec![A, B]);
        assert!(inv.on_join_request(B, &[4; 8], None, &[A], T0));
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)), "invited: welcomed");
    }

    #[test]
    fn a_hello_with_the_invite_s_id_starts_the_join_without_a_reply() {
        let (mut inv, _) = inviter();
        assert!(inv.on_join_request(B, &[4; 8], None, &[A], T0));
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)), "welcomed at once");
        assert_eq!((inv.stats.by_invite, inv.stats.replies), (1, 0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)], "no dial of B's address: A needn't reach B");
        assert_eq!(inv.take_notices(), vec![joining_by_invite(B)]);
        assert!(is_join_news(&joining_by_invite(B)) && is_join_news(&joined(B)) && !is_join_news(&joining(B)));

        // No token: held for a reply, the fallback.
        let (mut held, _) = inviter();
        assert!(held.on_join_request(B, &[], None, &[A], T0), "held");
        assert_eq!((held.join(), held.stats.by_invite), (None, 0), "it waits for a reply");
        assert!(held.take_acts().is_empty());
        // Another invite's id (an earlier session of A's): refused at once, saying why (@design-reviewer's M1).
        let (mut stale, _) = inviter();
        assert!(stale.on_join_request(B, &[5; 8], None, &[A], T0), "answered by the inviter itself");
        let why = stale_invite(A);
        assert_eq!(stale.take_acts(), vec![Act::Refuse(B, refusal(&why))]);
        assert_eq!(stale.take_notices(), vec![couldnt_join(B, &why)]);
        assert_eq!(stale.join(), None);
        // Expired by the time the hello comes: refused saying so (@engine-architect's L1).
        let (mut late, _) = inviter();
        late.invite.expiry_unix_s = crate::net::unix_now() - 1;
        assert!(late.on_join_request(B, &[4; 8], None, &[A], T0));
        assert_eq!(late.take_acts(), vec![Act::Refuse(B, refusal(INVITE_EXPIRED))]);

        // Single use (the coordinator's ruling 11-28): the invite binds to B. While B's join runs, C is told another
        // player has it.
        let c = MemberKey([0x0c; 32]);
        let d = MemberKey([0x0d; 32]);
        assert!(inv.on_join_request(c, &[4; 8], None, &[A], T0), "answered by the inviter itself");
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(INVITE_TAKEN))]);
        // B's join fails before its `Admit` (the coordinator's ruling): the invite is spent and a fresh one replaces it,
        // so the inviter can invite someone else at once and a leaked copy of the old id stays dead, for B too.
        inv.tick(&AgreeAt { members: vec![A], epoch: 0, ..Default::default() }, T0);
        inv.on_link_up(B);
        inv.on_link_down(B, &[A]);
        let _ = inv.take_acts();
        let failed = inv.invite().clone();
        assert_ne!(failed.id, [4; 8]);
        assert_eq!(failed.pin, Some(Pin { epoch: 0, members: pe_agree::core::members_hash(LINE, 0, &[A]).0 }));
        let notices = inv.take_notices();
        assert!(!notices.iter().any(|n| n.contains(&failed.encode())), "no friend code on the console: {notices:?}");
        for k in [c, B] {
            assert!(inv.on_join_request(k, &[4; 8], None, &[A], T0));
            assert_eq!(inv.take_acts(), vec![Act::Refuse(k, refusal(INVITE_USED))], "the failed join's id is dead");
        }
        assert!(inv.on_join_request(c, &failed.id, None, &[A], T0));
        assert_eq!(inv.join(), Some((c, Step::Welcomed, false)), "the fresh one lets C in");
        let _ = (inv.take_acts(), inv.take_notices());
        // C a member is not yet the end of C's join: the invite is still C's.
        slotted(&mut inv, c, Step::Admitted);
        inv.tick(&AgreeAt { members: vec![A, c], epoch: 1, ..Default::default() }, T0);
        assert_eq!(inv.invite().id, failed.id, "C is a member, still joining");
        // Once C's join ends (imported and present), the invite is spent and a fresh one replaces it, pinned to the
        // session as it is now.
        inv.joins.values_mut().next().expect("C's join").step = Step::Imported;
        inv.tick(&AgreeAt { members: vec![A, c], epoch: 1, ..Default::default() }, T0);
        assert_eq!(inv.join(), None, "C is in");
        let fresh = inv.invite().clone();
        assert_ne!(fresh.id, failed.id);
        assert_eq!(fresh.pin, Some(Pin { epoch: 1, members: pe_agree::core::members_hash(LINE, 1, &[A, c]).0 }));
        assert!(!inv.take_notices().iter().any(|n| n.contains(&fresh.encode())), "no friend code on the console");
        inv.joins.clear();
        let _ = inv.take_acts();
        assert!(inv.on_join_request(d, &failed.id, None, &[A, c], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(d, refusal(INVITE_USED))], "the old text is used");
        assert!(inv.on_join_request(d, &fresh.id, None, &[A, c], T0));
        assert_eq!(inv.join(), Some((d, Step::Welcomed, false)), "the fresh one lets D in at n = 2");
        assert_eq!(inv.take_acts(), vec![Act::Welcome(d)]);
    }

    /// Join by address (M2, `crate::address`): a hello carrying a live ticket of a visible session's card starts the
    /// join at once (C14), and its `Admit` makes B an admin, as every joiner (11-29). It is refused, saying why, from an address
    /// the visibility doesn't take, once MAX_PLAYERS are in (B5), or while Closed; a ticket from no card of this
    /// session's is the old path's (another invite's id).
    #[test]
    fn a_hello_with_a_live_ticket_joins_by_address_as_an_admin() {
        use pe_world::components::Visibility;
        let lan: Option<std::net::SocketAddr> = Some("192.168.1.20:24642".parse().unwrap());
        let seed = [7; 32];
        let me = MemberKey(pe_net_crypto::identity::Identity::from_seed(&seed).public());
        let with_card = |v: Visibility, members: &[MemberKey]| {
            let (inv, _) = inviter();
            let mut inv = Inviter { me, ..inv }.with_address(seed, "A's domain".into(), [7; 16]);
            let card = inv
                .address_tick(
                    T0,
                    Some(crate::address::WorldAccess { visibility: v, admins: vec![me], ..Default::default() }),
                    members.to_vec(),
                    0,
                )
                .flatten();
            let ticket = card.map(|c| pe_net_crypto::status::StatusCard::verify(&c).unwrap().ticket);
            (inv, ticket)
        };
        let (mut inv, ticket) = with_card(Visibility::Lan, &[me]);
        let ticket = ticket.expect("a LAN session's card");
        assert!(inv.on_join_request(B, &ticket, lan, &[me], T0));
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)), "welcomed at once");
        assert_eq!((inv.stats.by_address, inv.stats.by_invite), (1, 0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)]);
        assert_eq!(inv.take_notices(), vec![joining_by_address(B)]);
        assert!(is_join_news(&joining_by_address(B)));
        // A joiner by address builds the world's scripts first, as one by invite does (here none).
        inv.offer_scripts(Vec::new(), T0);
        assert_eq!(inv.take_acts(), vec![Act::Send(B, AppMsg::JoinScripts(0))]);
        inv.on_message(B, AppMsg::JoinReady, &[me], T0);
        let entry = inv.take_entry(&[], false, Frame(100), T0).expect("the Admit");
        assert_eq!(
            Admit::decode(&entry),
            Some(Some(Admit::by(B, Relation::Stranger))),
            "what they are to A's player: the table gives the role"
        );
        // From the Internet at LAN and VPN: refused.
        let (mut inv, ticket) = with_card(Visibility::Lan, &[me]);
        let public = Some("203.0.113.9:4000".parse().unwrap());
        assert!(inv.on_join_request(B, &ticket.unwrap(), public, &[me], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(crate::address::LAN_ONLY))]);
        assert_eq!((inv.join(), inv.stats.by_address_refused), (None, 1));
        // No address (a connection that moved since its handshake): refused at LAN, taken at Internet (L1).
        let (mut inv, ticket) = with_card(Visibility::Lan, &[me]);
        assert!(inv.on_join_request(B, &ticket.unwrap(), None, &[me], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(crate::address::LAN_ONLY))]);
        let (mut inv, ticket) = with_card(Visibility::Internet, &[me]);
        assert!(inv.on_join_request(B, &ticket.unwrap(), None, &[me], T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)]);
        // The admin closed it since the last card: judged on the visibility read at the request (L2), and refused as
        // not open, never as another session's invite (the session-row flake; main said "an earlier session").
        let (mut inv, ticket) = with_card(Visibility::Lan, &[me]);
        inv.note_visibility(Visibility::Closed);
        assert!(inv.on_join_request(B, &ticket.unwrap(), lan, &[me], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(crate::address::NOT_OPEN))], "no ticket is taken");
        // Two players already: a third is welcomed (n >= 3). MAX_PLAYERS already: full (B5).
        let c = MemberKey([0x0c; 32]);
        let (mut inv, ticket) = with_card(Visibility::Internet, &[me, c]);
        assert!(inv.on_join_request(B, &ticket.unwrap(), lan, &[me, c], T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)]);
        let mut full = vec![me];
        full.extend((1..crate::address::MAX_PLAYERS as u8).map(|i| MemberKey([0x10 + i; 32])));
        let (mut inv, ticket) = with_card(Visibility::Internet, &full);
        assert!(inv.on_join_request(B, &ticket.unwrap(), lan, &full, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(crate::address::FULL))]);
        // Closed: no card, no ticket taken; a token nobody issued is another invite's id, refused as before.
        let (mut inv, ticket) = with_card(Visibility::Closed, &[me]);
        assert_eq!(ticket, None);
        assert!(inv.on_join_request(B, &[9; 8], lan, &[me], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(&stale_invite(me)))]);
        assert_eq!(inv.stats.by_address, 0);
    }

    /// The inviter, B's reply taken, B welcomed and ready: the `Admit` waits to be written.
    fn ready() -> Inviter {
        let (mut inv, reply) = inviter();
        inv.on_reply(reply.clone(), &[A], T0);
        assert!(inv.on_join_request(B, &[], None, &[A], T0), "B's hello is the join's");
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)), "not ready before the scripts went");
        assert!(inv.wants_scripts());
        inv.offer_scripts(Vec::new(), T0);
        assert!(!inv.wants_scripts(), "once");
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.join(), Some((B, Step::Ready, false)));
        assert_eq!(
            inv.take_acts(),
            vec![
                Act::TakeReply(reply),
                Act::Welcome(B),
                Act::Send(B, AppMsg::JoinScripts(0)),
                Act::ClockMembers(vec![B])
            ],
            "dial B, welcome it, send it the world's scripts (none), and count its ready clock"
        );
        inv
    }

    /// M2 F6 A: while B's join waits at Ready with its clock counted, the list for pe-net keeps B whatever the members
    /// are, so an epoch switch for another join (two joins at once) doesn't drop it, which pe-net would read as B's
    /// removal and close its link mid-join.
    #[test]
    fn a_ready_joiner_stays_on_the_clock_list_through_another_member_s_admission() {
        let inv = ready();
        let d = MemberKey([0x0d; 32]);
        assert_eq!(inv.clock_members(&[A]), vec![B]);
        let mut both = vec![B, d];
        both.sort();
        assert_eq!(inv.clock_members(&[A, d]), both, "D's admission switched the epoch: B is still on it");
    }

    /// M2 F6 A: a joiner that got in and then left before its join ended here (the final cut after its import not
    /// yet seen) is off pe-net's list at the leave's epoch switch. Kept, as GitHub's n = 3 quit showed, its inviter
    /// never closed its link with code 9 and its quit waited out its bound. `was_member` is set at the first tick
    /// that sees the joiner among the members; a joiner admitted and gone before any such tick would still be put
    /// back, but it has to import and act before its `Leave`, over many ticks, so that isn't reached
    /// (@engine-architect's read of the fix).
    #[test]
    fn a_joiner_that_got_in_and_left_is_off_the_clock_list() {
        let mut inv = ready();
        assert_eq!(inv.clock_members(&[A]), vec![B], "ready, not a member yet");
        inv.joins.values_mut().next().expect("B's join").was_member = true;
        assert_eq!(inv.clock_members(&[A, B]), vec![B], "a member");
        assert_eq!(inv.clock_members(&[A]), Vec::<MemberKey>::new(), "B left: off the list");
    }

    /// M2 F5 piece A (design note 6.1; @coordinator-opus, 2026-12-08: it lands before F4b, which removes a member that
    /// stamps an admin action without a grant). While the grant is unknown the `Admit` waits at Ready. Once the agreed
    /// world says this member holds no admin grant, it lets nobody in: the join whose `Admit` was about to be handed
    /// out fails, saying why, and the `Admit` never is, while a join already at its `Admit` goes on untouched. A hello
    /// with the invite, a join by address and a pasted reply are refused so, and the published invite says why. With
    /// no agreed world the last answer stands; with the grant back, joins go ahead.
    #[test]
    fn a_member_without_an_admin_grant_lets_nobody_in() {
        let slot: InviteNow = Default::default();
        // A member that has just joined, with no agreed world yet, takes its grant from the start it joined from.
        let mut started = ready();
        started.lets_in = None;
        let mut started = started.with_start_grant(LetsIn::Anyone);
        started.set_admins(None, &[A]);
        assert!(started.take_entry(&[], false, Frame(100), T0).is_some(), "the start's grant: the Admit goes");
        let mut no_grant = ready();
        no_grant.lets_in = None;
        let mut no_grant = no_grant.with_start_grant(LetsIn::Nobody);
        no_grant.set_admins(None, &[A]);
        assert_eq!(no_grant.take_entry(&[], false, Frame(100), T0), None, "the start gives no grant: held");
        // While the grant is unknown (no start grant and no agreed world) the Admit waits at Ready.
        let mut unknown = ready();
        unknown.lets_in = None;
        assert_eq!(unknown.take_entry(&[], false, Frame(100), T0), None, "no Admit on a guess");
        assert_eq!(unknown.join(), Some((B, Step::Ready, false)), "the join waits");
        unknown.set_admins(Some(&[A]), &[A]);
        assert!(unknown.take_entry(&[], false, Frame(100), T0).is_some(), "the Admit, once the grant is known");
        // A join at its Admit or past it goes on untouched when the grant goes: its Admit was stamped with it.
        let mut admitted = ready();
        slotted_step(&mut admitted, Step::Admitted);
        let _ = (admitted.take_acts(), admitted.take_notices());
        admitted.set_admins(Some(&[]), &[A]);
        assert_eq!(admitted.join(), Some((B, Step::Admitted, false)), "not failed");
        assert!(admitted.take_acts().is_empty() && admitted.take_notices().is_empty(), "nothing said");
        assert_eq!(admitted.stats.failed, 0);

        let mut inv = ready().with_invite_slot(slot.clone());
        let c = MemberKey([0x0c; 32]);
        inv.set_admins(Some(&[A]), &[A]);
        assert!(inv.take_acts().is_empty() && inv.take_notices().is_empty(), "an admin: nothing changes");
        inv.set_admins(Some(&[c]), &[A]);
        assert_eq!(inv.take_entry(&[], false, Frame(100), T0), None, "no Admit without the grant");
        assert_eq!(inv.join(), None);
        // The refusal before the shorter list, so B hears why rather than a removal (M2 F6 A).
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(NOT_NOW)), Act::ClockMembers(vec![])]);
        assert_eq!(inv.take_notices(), vec![couldnt_join(B, NOT_NOW)]);
        assert_eq!(slot.lock().unwrap().clone().expect("published").unavailable, Some(ADMINS_LET_IN));
        // A new hello with the (fresh) invite.
        let id = inv.invite().id;
        assert!(inv.on_join_request(c, &id, None, &[A], T0));
        assert_eq!(inv.join(), None);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(NOT_NOW))]);
        assert_eq!(inv.take_notices(), vec![couldnt_join(c, NOT_NOW)]);
        // A pasted reply.
        let reply = Reply { tag: [0; 4], invite_id: id, key: c.0, addrs: vec!["127.0.0.1:2".parse().unwrap()] };
        inv.on_reply(reply.clone(), &[A], T0);
        assert!(inv.take_acts().is_empty(), "no dial");
        assert_eq!(inv.take_notices(), vec![format!("That reply code can't be used: {ADMINS_LET_IN}.")]);
        // No agreed world: still refused.
        inv.set_admins(None, &[A]);
        assert!(inv.on_join_request(c, &id, None, &[A], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(NOT_NOW))]);
        let _ = inv.take_notices();
        // The grant back: the invite is usable, and the next hello is welcomed.
        inv.set_admins(Some(&[A, c]), &[A]);
        assert_eq!(slot.lock().unwrap().clone().expect("published").unavailable, None);
        assert!(inv.on_join_request(c, &id, None, &[A], T0));
        assert_eq!(inv.join(), Some((c, Step::Welcomed, false)));

        // By address: the same refusal, before the card's own checks.
        fn slotted_step(inv: &mut Inviter, step: Step) {
            inv.joins.values_mut().next().expect("ready").step = step;
        }
        let (mut inv, ticket, me) = by_address();
        inv.set_admins(Some(&[]), &[me]);
        assert!(inv.on_join_request(B, &ticket, lan(20), &[me], T0));
        assert_eq!((inv.join(), inv.stats.by_address), (None, 0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(NOT_ADMIN))], "open to anyone: an admin would");
    }

    /// (Guest rights) Whoever an admin keeps out is refused at once, by an admin's game as by a guest's with the right to
    /// let in, as from a closed domain; an `Admit` of them would do nothing. Once they may come again, they're welcomed.
    #[test]
    fn whoever_is_kept_out_is_refused_before_a_welcome() {
        use pe_world::components::Visibility;
        let pal = MemberKey([1; 32]);
        // A key of its own: the lists of friends are kept by key for the whole process, and tests run beside each other.
        let (_, _, me) = by_address_of(43);
        let _listed = Listed::new(me, &[pal], &[]);
        for lets_in in [LetsIn::Anyone, LetsIn::Friends] {
            for by_address in [true, false] {
                let (mut inv, ticket, _) = by_address_of(43);
                inv.set_lets_in(lets_in, &[me]);
                // As the hook reads it from the agreed world once a second.
                let world = crate::address::WorldAccess {
                    visibility: Visibility::Lan,
                    invited: vec![pal],
                    admins: vec![me],
                    kept_out: vec![pal],
                    ..Default::default()
                };
                let _ = inv.address_tick(T0, Some(world), vec![me], 0);
                let token = if by_address { ticket } else { inv.invite().id.to_vec() };
                assert!(inv.on_join_request(pal, &token, lan(20), &[me], T0));
                assert_eq!(inv.take_acts(), vec![Act::Refuse(pal, refusal(NOT_NOW))], "{lets_in:?} {by_address}");
                inv.note_kept_out(Vec::new());
                assert!(inv.on_join_request(pal, &token, lan(20), &[me], T0));
                assert_eq!(inv.take_acts(), vec![Act::Welcome(pal)], "{lets_in:?} {by_address}");
                // Kept out while they were joining: refused in place of the `Admit`.
                inv.note_kept_out(vec![pal]);
                assert_eq!(admit_of(&mut inv, pal, me), None);
                assert_eq!(inv.join(), None);
            }
        }
        // A reply code: its own console says why.
        let (mut inv, _, _) = by_address_of(43);
        inv.set_lets_in(LetsIn::Anyone, &[me]);
        inv.note_kept_out(vec![pal]);
        inv.invite.key = me.0;
        let addrs = vec!["127.0.0.1:2".parse().unwrap()];
        inv.on_reply(Reply { tag: [0; 4], invite_id: inv.invite().id, key: pal.0, addrs }, &[me], T0);
        assert_eq!(inv.take_notices(), vec![format!("That reply code can't be used: {KEPT_OUT}.")]);
    }

    /// The list of friends of the player `me` while a test runs.
    struct Listed(MemberKey, std::path::PathBuf);

    impl Listed {
        fn new(me: MemberKey, friends: &[MemberKey], confidants: &[MemberKey]) -> Listed {
            use crate::friends::{OF, Store, add, confide};
            let dir = std::env::temp_dir().join(format!("pe-joining-{}-{:02x}", std::process::id(), me.0[0]));
            std::fs::create_dir_all(&dir).expect("a folder");
            let s = Arc::new(std::sync::Mutex::new(Store::load(&dir, Some(me))));
            for k in friends.iter().chain(confidants) {
                add(&s, *k, None).expect("added");
            }
            confidants.iter().for_each(|k| confide(&s, *k, true).expect("confided"));
            OF.lock().unwrap().insert(me, s);
            Listed(me, dir)
        }
    }

    impl Drop for Listed {
        fn drop(&mut self) {
            crate::friends::OF.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    /// Builds what it was sent, says so, and takes the `Admit`'s payload.
    fn admit_of(inv: &mut Inviter, key: MemberKey, me: MemberKey) -> Option<Admit> {
        inv.offer_scripts(Vec::new(), T0);
        inv.on_message(key, AppMsg::JoinReady, &[me], T0);
        inv.take_entry(&[], false, Frame(100), T0).map(|e| Admit::decode(&e).flatten().expect("an Admit"))
    }

    /// (Guest rights) An `Admit` says what the joiner is to this player, and never the role: by this player's own list; else a
    /// friend if they came with this player's invitation, or an admin invited them by name; else a stranger, also when they
    /// are on the invited list only since they were here when the domain was made invite only.
    #[test]
    fn an_admit_says_what_the_joiner_is_to_this_player() {
        let [kin, pal, asked, other, was_here] = [1, 2, 3, 4, 5].map(|k| MemberKey([k; 32]));
        let (_, _, me) = by_address_of(41);
        let _listed = Listed::new(me, &[pal], &[kin]);
        let address = [
            (kin, Relation::Confidant),
            (pal, Relation::Friend),
            (asked, Relation::Friend),
            (other, Relation::Stranger),
            (was_here, Relation::Stranger),
        ];
        for (key, relation) in address {
            let (mut inv, ticket, _) = by_address_of(41);
            inv.note_who(Who::Invited, vec![me, kin, pal, asked, other, was_here]);
            inv.note_by_name(vec![asked]);
            assert!(inv.on_join_request(key, &ticket, lan(20), &[me], T0));
            assert_eq!(admit_of(&mut inv, key, me), Some(Admit::by(key, relation)), "by address");
        }
        for (key, relation) in [(kin, Relation::Confidant), (pal, Relation::Friend), (other, Relation::Friend)] {
            let (mut inv, _, _) = by_address_of(41);
            let id = inv.invite().id;
            assert!(inv.on_join_request(key, &id, None, &[me], T0));
            assert_eq!(admit_of(&mut inv, key, me), Some(Admit::by(key, relation)), "with the invitation");
        }
    }

    /// (Guest rights) A member with the right to let in, but no admin, lets in its own player's friends, while the domain is
    /// open to friends or to anyone. A stranger hears what a closed domain says, but in one open to anyone, and somebody who
    /// is only invited anywhere, that it takes an admin. Before the agreed world was ever read it lets nobody in, and it never removes a joiner.
    #[test]
    fn a_member_with_the_right_lets_in_its_own_friends_and_nobody_else() {
        use pe_world::components::Visibility;
        let [pal, asked, other, gone] = [1, 2, 3, 4].map(|k| MemberKey([k; 32]));
        let (_, _, me) = by_address_of(42);
        let _listed = Listed::new(me, &[pal, gone], &[]);
        let door = |who: Who, visibility: Visibility| {
            let (mut inv, ticket, _) = by_address_of(42);
            inv.set_lets_in(LetsIn::Friends, &[me]);
            inv.note_visibility(visibility);
            inv.note_who(who, vec![asked]);
            inv.note_removed(&BTreeSet::from([gone]));
            (inv, ticket)
        };
        let refused = |who, visibility, key: MemberKey| {
            // By address and by the invite's id alike.
            let [by_address, by_invite] = [true, false].map(|by_address| {
                let (mut inv, ticket) = door(who, visibility);
                let token = if by_address { ticket } else { inv.invite().id.to_vec() };
                assert!(inv.on_join_request(key, &token, lan(20), &[me], T0));
                match &inv.take_acts()[..] {
                    [Act::Welcome(k)] if *k == key => None,
                    [Act::Refuse(k, why)] if *k == key => Some(why.clone()),
                    acts => panic!("{acts:?}"),
                }
            });
            assert_eq!(by_address, by_invite, "{who:?} {visibility:?}");
            by_address
        };
        for who in [Who::Friends, Who::Anyone] {
            assert_eq!(refused(who, Visibility::Lan, pal), None);
            let stranger = if who == Who::Anyone { NOT_ADMIN } else { NOT_NOW };
            for (key, why) in [(asked, NOT_ADMIN), (other, stranger), (gone, stranger)] {
                assert_eq!(refused(who, Visibility::Lan, key), Some(refusal(why)));
            }
            for key in [pal, asked, other] {
                assert_eq!(
                    refused(who, Visibility::Closed, key),
                    Some(refusal(NOT_NOW)),
                    "closed: no admin would either"
                );
            }
        }
        assert_eq!(refused(Who::Invited, Visibility::Lan, pal), Some(refusal(NOT_NOW)));
        // Never read.
        let (inv, _) = inviter();
        let mut inv = Inviter { me, ..inv }.with_address([42; 32], "A's domain".into(), [7; 16]);
        inv.set_lets_in(LetsIn::Friends, &[me]);
        let id = inv.invite().id;
        assert!(inv.on_join_request(pal, &id, None, &[me], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(pal, refusal(NOT_NOW))]);
        // The `Admit`, unless the domain closed to friends meanwhile.
        let (mut inv, ticket) = door(Who::Friends, Visibility::Lan);
        assert!(inv.on_join_request(pal, &ticket, lan(20), &[me], T0));
        assert_eq!(admit_of(&mut inv, pal, me), Some(Admit::by(pal, Relation::Friend)));
        inv.entry_written(Ok(()), &[me], T0);
        inv.on_message(pal, AppMsg::JoinCancelled, &[me], T0);
        assert_eq!((inv.join(), inv.kicks.len()), (None, 0), "an admin's game removes it");
        let (mut inv, ticket) = door(Who::Friends, Visibility::Lan);
        assert!(inv.on_join_request(pal, &ticket, lan(20), &[me], T0));
        inv.note_who(Who::Invited, Vec::new());
        assert_eq!(admit_of(&mut inv, pal, me), None);
        assert_eq!(inv.join(), None, "refused in place of the Admit");
        // A reply code: its own console says why.
        let paste = |inv: &mut Inviter, key: MemberKey| {
            let addrs = vec!["127.0.0.1:2".parse().unwrap()];
            inv.invite.key = me.0;
            inv.on_reply(Reply { tag: [0; 4], invite_id: inv.invite().id, key: key.0, addrs }, &[me], T0);
            (inv.take_acts().len(), inv.take_notices())
        };
        let (mut inv, _) = door(Who::Friends, Visibility::Lan);
        assert_eq!(paste(&mut inv, other), (0, vec![format!("That reply code can't be used: {FRIENDS_ALONE}.")]));
        assert_eq!(paste(&mut inv, pal), (1, vec![]));
        // The right given to an admin's joins in progress, and taken: friends go on, the others end.
        let (mut inv, ticket, _) = by_address_of(42);
        for (n, key) in [(20, pal), (21, other)] {
            assert!(inv.on_join_request(key, &ticket, lan(n), &[me], T0));
        }
        inv.set_lets_in(LetsIn::Friends, &[me]);
        assert_eq!(inv.builders(), [pal]);
        inv.set_lets_in(LetsIn::Nobody, &[me]);
        assert!(inv.builders().is_empty());
    }

    /// (@neon-reviewer's L1 and L2 on piece A) The first published invite already says why it can't be used: not yet
    /// for a member whose grant isn't known, not an admin for one without it. A joiner this member admitted that
    /// redials after the grant went is welcomed again, not refused: that stamps no admin action.
    #[test]
    fn the_first_invite_says_why_and_an_admitted_joiner_s_redial_is_welcomed_without_the_grant() {
        let unknown = {
            let (inv, _) = inviter();
            let mut inv = inv;
            inv.lets_in = None;
            let slot: InviteNow = Default::default();
            let _ = inv.with_invite_slot(slot.clone());
            slot.lock().unwrap().clone().expect("published").unavailable
        };
        assert_eq!(unknown, Some(NOT_YET), "no grant known yet");
        let none = {
            let (mut inv, _) = inviter();
            inv.set_admins(Some(&[]), &[A]);
            let slot: InviteNow = Default::default();
            let _ = inv.with_invite_slot(slot.clone());
            slot.lock().unwrap().clone().expect("published").unavailable
        };
        assert_eq!(none, Some(ADMINS_LET_IN));
        let held = {
            let (inv, _) = inviter();
            let slot: InviteNow = Default::default();
            let _ = inv.with_invite_slot(slot.clone());
            slot.lock().unwrap().clone().expect("published").unavailable
        };
        assert_eq!(held, None, "an admin's first invite is usable");

        let mut inv = ready();
        inv.take_entry(&[], false, Frame(100), T0).expect("the Admit");
        inv.entry_written(Ok(()), &[A], T0);
        inv.set_admins(Some(&[]), &[A]);
        assert_eq!(inv.join(), Some((B, Step::Admitted, false)), "a join at Admitted is left alone");
        let _ = (inv.take_acts(), inv.take_notices());
        assert!(inv.on_join_request(B, &[], None, &[A], T0));
        assert!(
            !inv.take_acts().iter().any(|a| matches!(a, Act::Refuse(k, _) if *k == B)),
            "the admitted joiner's redial isn't refused"
        );
        let c = MemberKey([0x0c; 32]);
        assert!(inv.on_join_request(c, &[], None, &[A], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(NOT_NOW))], "anyone else still is");
    }

    /// The path to the `Admit`: written once, with what the joiner is to this player, stamped at the frame `take_entry` was given, and
    /// then the joiner is told that stamp (`JoinAdmitted`). From the `Admit` A's `Leave` waits for the join.
    #[test]
    fn the_inviter_writes_the_admit_once_b_is_ready_and_tells_b_its_stamp() {
        let mut inv = ready();
        assert!(!inv.holds_leave(), "nothing admitted yet");
        assert!(inv.holds_script_commits(), "B is ready: a script commit now would race the Admit (app.md 4)");
        let entry = inv.take_entry(&[], false, Frame(100), T0).expect("the Admit");
        assert_eq!(Admit::decode(&entry), Some(Some(Admit::by(B, Relation::Friend))));
        assert_eq!(inv.take_entry(&[], false, Frame(101), T0), None, "taken once");
        inv.entry_written(Ok(()), &[A], T0);
        assert_eq!(inv.join(), Some((B, Step::Admitted, false)));
        assert_eq!(inv.take_acts(), vec![Act::Send(B, AppMsg::JoinAdmitted { stamp: Frame(100), back: false })]);
        assert!(inv.holds_leave(), "a join A admitted is in flight");
        assert_eq!(inv.take_notices(), vec![joining(B)]);
    }

    /// (M2 F5 on the switch) The joiner is in once its import matched (`JoinImported`) and its key is in A's present
    /// set, in either order; not on A's word alone, and not on its key alone. Its invite is spent only then.
    #[test]
    fn a_joiner_is_in_once_imported_and_in_the_present_set() {
        for imported_first in [true, false] {
            let mut inv = ready();
            inv.take_entry(&[], false, Frame(100), T0).expect("the Admit");
            inv.entry_written(Ok(()), &[A], T0);
            let _ = (inv.take_acts(), inv.take_notices());
            let (before, after) = (
                AgreeAt { members: vec![A], epoch: 0, ..Default::default() },
                AgreeAt { members: vec![A, B], epoch: 0, ..Default::default() },
            );
            if imported_first {
                inv.on_message(B, AppMsg::JoinImported, &[A], T0);
                inv.tick(&before, T0);
                assert_eq!(inv.join(), Some((B, Step::Imported, false)), "imported, not yet in A's fold");
            } else {
                inv.tick(&after, T0);
                assert_eq!(inv.join(), Some((B, Step::Admitted, false)), "in A's fold, not yet imported");
                assert!(inv.holds_script_commits(), "the join isn't over");
                inv.on_message(B, AppMsg::JoinImported, &[A, B], T0);
            }
            inv.tick(&after, T0);
            assert_eq!(inv.join(), None, "B is in");
            assert_eq!(inv.take_notices(), vec![joined(B)]);
            assert_eq!((inv.stats.joined, inv.stats.kicked), (1, 0));
            assert!(!inv.holds_script_commits(), "B is in: script commits go ahead");
            assert!(!inv.kick_waiting());
        }
    }

    /// (M2 F5 on the switch; @coordinator-opus's ruling 2026-12-09, condition 2) A joiner that doesn't finish after
    /// its `Admit` is kicked: its link closes, the join ends at once (another may start), and a `Remove` of it,
    /// reason Admin, is the next entry this member writes, on the grant it admitted with. A kick isn't a ban: the same
    /// key may join again. The same for `T_join` passing with no step. And (@engine-architect's ruling 2026-12-10) at
    /// once for the joiner's `JoinCancelled`, its player's quit before its import; a cancel that is lost is the link's
    /// loss or `T_join` here, as before.
    #[test]
    fn a_joiner_that_does_not_finish_after_its_admit_is_kicked() {
        enum Ends {
            LinkDown,
            Timeout,
            Cancelled,
        }
        for ends in [Ends::LinkDown, Ends::Timeout, Ends::Cancelled] {
            let mut inv = ready();
            inv.take_entry(&[], false, Frame(100), T0).expect("the Admit");
            inv.entry_written(Ok(()), &[A], T0);
            let _ = (inv.take_acts(), inv.take_notices());
            match ends {
                Ends::Timeout => {
                    let late = HostTime(T0.0 + i64::try_from(T_JOIN.as_nanos()).unwrap() + 1);
                    inv.tick(&AgreeAt { members: vec![A, B], epoch: 0, ..Default::default() }, late);
                }
                Ends::LinkDown => {
                    inv.on_link_up(B);
                    inv.on_link_down(B, &[A, B]);
                    inv.tick(&AgreeAt { members: vec![A, B], epoch: 0, ..Default::default() }, silent());
                }
                // In the same tick as the Admit's write: no time passes before the kick is due.
                Ends::Cancelled => inv.on_message(B, AppMsg::JoinCancelled, &[A, B], T0),
            }
            let cancelled = matches!(ends, Ends::Cancelled);
            assert_eq!(inv.join(), None, "the join ended");
            assert!(!inv.holds_leave(), "nothing in flight: A's Leave may go");
            // A cancel is B's player quitting: A's console says B couldn't join, never that B was removed.
            let notice = if cancelled { couldnt_join(B, JOIN_CANCELLED) } else { join_failed(B) };
            assert_eq!(inv.take_notices(), vec![notice]);
            assert!(inv.take_acts().iter().any(|a| matches!(a, Act::Refuse(k, _) if *k == B)), "B's link closes");
            assert!(inv.kick_waiting());
            let kick = inv.take_entry(&[], false, Frame(400), T0).expect("the removal");
            // (@engine-architect) A cancelled join's removal is B's departure, not an admin's kick.
            let reason = if cancelled { RemoveReason::Departed } else { RemoveReason::Admin };
            assert_eq!(kick, pe_seams::Remove { key: B, reason }.encode().to_vec());
            assert!(!inv.kick_waiting(), "handed out once");
            inv.entry_written(Ok(()), &[A, B], T0);
            let counts = if cancelled { (0, 1, 1) } else { (1, 0, 1) };
            assert_eq!((inv.stats.kicked, inv.stats.departed, inv.stats.failed), counts);
            assert_eq!(inv.take_entry(&[], false, Frame(401), T0), None, "nothing more to write");
            if cancelled {
                // The fold reads A's departure of B as B's leave, as the world does (pe-replica's peworld: a member
                // author, B a member): B's row goes, A's stays (pe-agree reports `Left`, not `Kicked`).
                // `GovOp::of` reads the class and payload only; the fold's signature check is S1's, not this row's.
                let entry = crate::local::Chain::new(LINE, A, [1; 32]).entry(
                    pe_seams::DomainId(0),
                    Frame(400),
                    pe_seams::Class::Protocol,
                    kick.clone(),
                );
                let signed = pe_seams::SignedEntry { entry, sig: pe_seams::Signature([0; 64]) };
                let act = pe_seams::Act::of(&signed).expect("a membership action");
                assert_eq!(act.op, pe_seams::GovOp::Departed { key: B });
                let both = [(A, pe_seams::ROLE_ADMIN), (B, pe_seams::ROLE_ADMIN)];
                let mut table = pe_seams::GovTable::of_rights(Frame(0), both);
                assert!(table.step(&act).has_effect());
                assert_eq!(table.members().keys().copied().collect::<Vec<_>>(), vec![A]);
            }
        }
        // Without the grant the kick isn't stamped: a present admin's client does it (module doc).
        let mut inv = ready();
        inv.take_entry(&[], false, Frame(100), T0).expect("the Admit");
        inv.entry_written(Ok(()), &[A], T0);
        inv.on_link_up(B);
        inv.on_link_down(B, &[A, B]);
        inv.tick(&AgreeAt { members: vec![A, B], epoch: 0, ..Default::default() }, silent());
        assert!(inv.kick_waiting());
        inv.set_admins(Some(&[]), &[A, B]);
        assert_eq!(inv.take_entry(&[], false, Frame(400), T0), None, "no admin action on a missing grant");
    }

    /// (@engine-architect's ruling 2026-12-10) A `JoinCancelled` before the `Admit`, from a joiner still building or
    /// past its ready, ends its join at once with no kick: there is no member to remove.
    #[test]
    fn a_join_cancelled_before_its_admit_ends_with_no_kick() {
        for holding_slot in [false, true] {
            let mut inv = building_join();
            if holding_slot {
                inv.on_message(B, AppMsg::JoinReady, &[A], T0);
                assert!(inv.join().is_some(), "B is past its ready");
            }
            let _ = (inv.take_acts(), inv.take_notices());
            inv.on_message(B, AppMsg::JoinCancelled, &[A], T0);
            assert_eq!(inv.join(), None, "no join left");
            assert!(inv.take_acts().iter().any(|a| matches!(a, Act::Refuse(k, _) if *k == B)), "B's link closes");
            assert_eq!(inv.take_notices(), vec![couldnt_join(B, JOIN_CANCELLED)]);
            assert!(!inv.kick_waiting(), "no Admit, no kick");
            assert_eq!(inv.stats.failed, 1);
        }
    }

    fn script(n: u8) -> JoinScript {
        JoinScript {
            v: Hash([n; 32]),
            module: Hash([n + 1; 32]),
            label: format!("{n:02x}000000"),
            archive: vec![n; 9].into(),
        }
    }

    /// B welcomed and sent the world's scripts, with none of its messages yet.
    fn building_join() -> Inviter {
        let (mut inv, reply) = inviter();
        inv.on_reply(reply, &[A], T0);
        assert!(inv.on_join_request(B, &[], None, &[A], T0));
        inv.offer_scripts(vec![script(1), script(3)], T0);
        let acts = inv.take_acts();
        assert_eq!(
            acts[2..],
            [
                Act::Send(B, AppMsg::JoinScript(script(1))),
                Act::Send(B, AppMsg::JoinScript(script(3))),
                Act::Send(B, AppMsg::JoinScripts(2))
            ],
            "each script, then their count"
        );
        let _ = inv.take_notices();
        inv
    }

    /// A world with scripts (the user's build-asymmetry rulings, @coordinator-opus): B is sent every script and
    /// builds them before its `JoinReady`, with no limit while it says it is building; one it can't build refuses it
    /// before any `Admit`, saying who and why to both sides.
    #[test]
    fn a_joiner_builds_the_world_s_scripts_first_with_no_limit_and_one_it_can_t_build_refuses_it() {
        let t_join = i64::try_from(T_JOIN.as_nanos()).unwrap();
        let at = AgreeAt { members: vec![A], epoch: 0, ..Default::default() };
        let tick = |inv: &mut Inviter, ns: i64| inv.tick(&at, HostTime(T0.0 + ns));
        // Building for three T_join, saying so: the join waits.
        let mut inv = building_join();
        for k in 1..=6 {
            let now = HostTime(T0.0 + k * t_join / 2);
            inv.on_message(B, AppMsg::JoinBuilding { done: 0, total: 2 }, &[A], now);
            tick(&mut inv, k * t_join / 2 + 1);
        }
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)), "still building");
        assert_eq!(inv.take_notices(), vec![building(B, 2)], "said once");
        assert!(!inv.holds_script_commits(), "nothing is held while B builds");
        // Silent for longer than T_join: the join fails, as any step.
        tick(&mut inv, 4 * t_join + 2);
        assert_eq!(inv.join(), None);
        // Can't build: refused before the Admit, B told which script, A's console the same.
        let mut inv = building_join();
        let label = script(3).label;
        inv.on_message(B, AppMsg::JoinCantBuild { label: label.clone(), reason: "Compile".into() }, &[A], T0);
        assert_eq!(inv.join(), None);
        let acts = inv.take_acts();
        assert!(
            acts.iter().any(|a| matches!(a, Act::Refuse(k, r) if *k == B && r.detail.contains(&couldnt_build(&label)))),
            "B is told why: {acts:?}"
        );
        // A's console says why (and prints no friend code since 11-29).
        let notices = inv.take_notices();
        assert_eq!(notices, [couldnt_join(B, &couldnt_build(&label))]);
        assert_eq!(inv.stats.admitted, 0);
    }

    /// A `JoinBuilding` holds the join only for the batch B was sent: none for an empty batch, nor with another count,
    /// nor once done reaches the total; then `T_join` fails the join as any step (@shader-reviewer's M1).
    #[test]
    fn a_joiner_says_building_only_for_the_scripts_it_was_sent() {
        let t_join = i64::try_from(T_JOIN.as_nanos()).unwrap();
        let at = AgreeAt { members: vec![A], epoch: 0, ..Default::default() };
        let tick = |inv: &mut Inviter, ns: i64| inv.tick(&at, HostTime(T0.0 + ns));
        let claims: [(Vec<JoinScript>, u32, u32); 4] = [
            (Vec::new(), 0, 1),
            (vec![script(1), script(3)], 0, 3),
            (vec![script(1), script(3)], 2, 2),
            (vec![script(1)], 0, 0),
        ];
        for (batch, done, total) in claims {
            let (mut inv, reply) = inviter();
            inv.on_reply(reply, &[A], T0);
            assert!(inv.on_join_request(B, &[], None, &[A], T0));
            inv.offer_scripts(batch.clone(), T0);
            for k in 1..=6 {
                let now = HostTime(T0.0 + k * t_join / 2);
                inv.on_message(B, AppMsg::JoinBuilding { done, total }, &[A], now);
                tick(&mut inv, k * t_join / 2 + 1);
            }
            assert_eq!(inv.join(), None, "{} sent, building {done}/{total}: ignored, so T_join failed it", batch.len());
        }
    }

    /// A's inviter with join by address on, its LAN card out, A alone: the inviter, a live ticket and A's key.
    fn by_address() -> (Inviter, Vec<u8>, MemberKey) {
        by_address_of(7)
    }

    fn by_address_of(seed: u8) -> (Inviter, Vec<u8>, MemberKey) {
        let seed = [seed; 32];
        let me = MemberKey(pe_net_crypto::identity::Identity::from_seed(&seed).public());
        let (inv, _) = inviter();
        let mut inv = Inviter { me, ..inv }.with_address(seed, "A's domain".into(), [7; 16]);
        inv.set_admins(Some(&[me]), &[me]);
        let card = inv
            .address_tick(
                T0,
                Some(crate::address::WorldAccess {
                    visibility: pe_world::components::Visibility::Lan,
                    admins: vec![me],
                    ..Default::default()
                }),
                vec![me],
                0,
            )
            .flatten();
        let ticket = pe_net_crypto::status::StatusCard::verify(&card.expect("a LAN card")).unwrap().ticket;
        (inv, ticket.to_vec(), me)
    }

    /// (The session-row flake) While there is no agreed world (a member that has just joined: its settled frame not
    /// yet past its image's, or held below it by a late entry), visibility is unknown: the card keeps its tickets and
    /// the last agreed visibility, so a joiner holding the card is still taken; an agreed Closed still clears it. A
    /// session that never read its agreed world is Closed and makes no card. Main read unknown as Closed: the tick
    /// cleared the tickets and the joiner was refused as holding "an invite from an earlier session".
    #[test]
    fn with_no_agreed_world_the_card_keeps_its_tickets_and_a_ticket_holder_is_taken() {
        let (mut inv, ticket, me) = by_address();
        // Unknown on later ticks: no card change, nothing cleared, and the ticket is still taken.
        for s in 1..=3 {
            let card = inv.address_tick(T0.plus(Duration::from_secs(s)), None, vec![me], 0);
            assert_eq!(card, None, "tick {s}: the card stands");
        }
        assert!(inv.address().unwrap().takes(&ticket, crate::net::unix_now()), "the ticket is still live");
        assert_eq!(inv.address().unwrap().visibility(), pe_world::components::Visibility::Lan, "the last agreed");
        assert!(inv.on_join_request(B, &ticket, lan(20), &[me], T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)], "taken by address");
        // An agreed Closed still closes it: the card is cleared.
        let (mut inv, ticket, me) = by_address();
        let closed = Some(crate::address::WorldAccess { admins: vec![me], ..Default::default() });
        assert_eq!(inv.address_tick(T0.plus(Duration::from_secs(1)), closed, vec![me], 0), Some(None), "cleared");
        assert!(!inv.address().unwrap().takes_token(&ticket, crate::net::unix_now()));
        // Never read: Closed, so no card is made.
        let (inv, _) = inviter();
        let seed = [7; 32];
        let me = MemberKey(pe_net_crypto::identity::Identity::from_seed(&seed).public());
        let mut inv = Inviter { me, ..inv }.with_address(seed, "A's domain".into(), [7; 16]);
        assert_eq!(inv.address_tick(T0, None, vec![me], 0), None, "no card while never read");
        assert_eq!(inv.address().unwrap().known(), crate::address::WorldAccess::default());
    }

    fn lan(n: u8) -> Option<std::net::SocketAddr> {
        Some(std::net::SocketAddr::from(([192, 168, 1, n], 24642)))
    }

    /// Three joiners by address, welcomed by an inviter of one, with the world's one script built.
    fn three_built() -> (Inviter, Vec<u8>, MemberKey, [MemberKey; 3]) {
        let (mut inv, ticket, me) = by_address();
        let keys = [B, MemberKey([0x0c; 32]), MemberKey([0x0d; 32])];
        for (n, k) in keys.iter().enumerate() {
            assert!(inv.on_join_request(*k, &ticket, lan(20 + n as u8), &[me], T0));
        }
        assert_eq!(inv.builders(), keys, "all welcomed, building side by side");
        inv.offer_scripts(vec![script(1)], T0);
        let _ = (inv.take_acts(), inv.take_notices());
        (inv, ticket, me, keys)
    }

    /// The `Admit` written at `frame`, if one is: whose it is.
    fn admitted_at(inv: &mut Inviter, frame: u64, members: &[MemberKey]) -> Option<MemberKey> {
        let entry = inv.take_entry(&[script(1)], false, Frame(frame), T0)?;
        inv.entry_written(Ok(()), members, T0);
        Admit::decode(&entry).flatten().map(|a| a.key)
    }

    /// Batch joins (@ticket:primordial-engine/batch-joiners-admit-everyone-who-arrives-togethe; the user, 2026-12-09:
    /// joiners who arrive together don't wait in a line): three ready together are admitted on three consecutive frames,
    /// in the order they were ready, and none is told to wait. Each join then ends by itself.
    #[test]
    fn joiners_ready_together_are_admitted_on_consecutive_frames_and_none_is_told_to_wait() {
        let (mut inv, _, me, [b, c, d]) = three_built();
        for k in [c, b, d] {
            inv.on_message(k, AppMsg::JoinReady, &[me], T0);
        }
        assert!(inv.admit_waiting() && inv.holds_script_commits());
        let order: Vec<_> = (100..104).map(|f| admitted_at(&mut inv, f, &[me])).collect();
        assert_eq!(order, [Some(c), Some(b), Some(d), None], "one a frame, by when each was ready");
        let acts = inv.take_acts();
        for (k, stamp) in [(c, 100), (b, 101), (d, 102)] {
            assert!(
                acts.contains(&Act::Send(k, AppMsg::JoinAdmitted { stamp: Frame(stamp), back: false })),
                "{k:?}: {acts:?}"
            );
        }
        // All three are members. C imports first and is in; the others' joins go on, and hold this member's `Leave`.
        let all = AgreeAt { members: vec![me, b, c, d], epoch: 1, ..Default::default() };
        inv.on_message(c, AppMsg::JoinImported, &all.members, T0);
        inv.tick(&all, T0);
        assert_eq!((inv.join_of(c), inv.stats.joined), (None, 1), "C is in");
        assert_eq!([b, d].map(|k| inv.join_of(k)), [Some((Step::Admitted, false)); 2]);
        assert!(inv.holds_leave());
        for k in [b, d] {
            inv.on_message(k, AppMsg::JoinImported, &all.members, T0);
        }
        inv.tick(&all, T0);
        assert_eq!(
            (inv.join(), inv.stats.joined, inv.holds_leave(), inv.holds_script_commits()),
            (None, 3, false, false)
        );
    }

    /// One joiner's failure, its quit or its wait touches no other: B's link closes once admitted, C quits while ready,
    /// and D, ready last, is admitted at once.
    #[test]
    fn a_joiner_that_fails_quits_or_waits_leaves_the_others_joins_alone() {
        let (mut inv, _, me, [b, c, d]) = three_built();
        inv.on_link_up(b);
        for k in [b, c, d] {
            inv.on_message(k, AppMsg::JoinReady, &[me], T0);
        }
        // B waits for its earlier departure to reach the world: C goes first, and the hook isn't told to wait.
        assert!(!inv.awaits_departure(&[b], T0), "others can go");
        assert_eq!(admitted_at(&mut inv, 100, &[me]), Some(c));
        assert!(!inv.awaits_departure(&[], T0));
        assert_eq!(admitted_at(&mut inv, 101, &[me]), Some(b));
        let _ = (inv.take_acts(), inv.take_notices());
        inv.on_link_down(b, &[me]);
        inv.tick(&AgreeAt { members: vec![me], epoch: 1, ..Default::default() }, silent());
        inv.on_message(c, AppMsg::JoinCancelled, &[me], T0);
        assert_eq!([b, c, d].map(|k| inv.join_of(k)), [None, None, Some((Step::Ready, false))]);
        assert_eq!(inv.kicks, vec![(b, RemoveReason::Admin), (c, RemoveReason::Departed)], "each its own removal");
        inv.kicks.clear();
        inv.set_admins(Some(&[me]), &[me]);
        assert_eq!(admitted_at(&mut inv, 102, &[me]), Some(d));
    }

    /// Another player let in fails nobody: C, welcomed into a session of one, builds on and is admitted once B is in.
    /// A member its welcome named leaving does fail it, before any `Admit`, even when another player comes at the same
    /// tick and the count stays (@engine-architect: by name), and its later ready starts nothing.
    #[test]
    fn a_builder_fails_only_when_a_member_its_welcome_named_leaves() {
        let (mut inv, ticket, me, [b, c, d]) = three_built();
        inv.on_message(b, AppMsg::JoinReady, &[me], T0);
        assert_eq!(admitted_at(&mut inv, 100, &[me]), Some(b));
        let with_b = AgreeAt { members: vec![me, b], epoch: 1, ..Default::default() };
        inv.tick(&with_b, T0);
        assert_eq!([c, d].map(|k| inv.join_of(k)), [Some((Step::Welcomed, false)); 2], "B's Admit fails neither");
        inv.on_message(c, AppMsg::JoinReady, &with_b.members, T0);
        assert_eq!(admitted_at(&mut inv, 101, &with_b.members), Some(c));
        // E is welcomed on {me, B, C}. Then B leaves as D comes: as many members, but B is gone.
        let e = MemberKey([0x0e; 32]);
        let now = vec![me, b, c];
        assert!(inv.on_join_request(e, &ticket, lan(40), &now, T0));
        inv.offer_scripts(vec![script(1)], T0);
        let _ = (inv.take_acts(), inv.take_notices());
        inv.tick(&AgreeAt { members: vec![me, c, d], epoch: 2, ..Default::default() }, T0);
        assert_eq!(inv.join_of(e), None, "E failed");
        assert!(inv.take_acts().contains(&Act::Refuse(e, refusal(PLAYERS_CHANGED))), "E is told why");
        inv.on_message(e, AppMsg::JoinReady, &[me, c, d], T0);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(e, refusal(NOT_JOINING))], "its ready starts no join");
    }

    /// One inviter never passes the cap: the members and the joiners it has admitted, each counted once. With six
    /// members and three ready, two are admitted, whether or not the first is in the present set yet, and the third is
    /// refused "full" before any `Admit` (so it costs no kick).
    #[test]
    fn one_inviter_never_admits_past_the_cap_and_counts_an_admitted_member_once() {
        for seen in [false, true] {
            let (mut inv, _, me, [b, c, d]) = three_built();
            let mut members = vec![me];
            members.extend((1..crate::address::MAX_PLAYERS as u8 - 2).map(|i| MemberKey([0x60 + i; 32])));
            assert_eq!(members.len(), crate::address::MAX_PLAYERS - 2);
            inv.tick(&AgreeAt { members: members.clone(), epoch: 1, ..Default::default() }, T0);
            for k in [b, c, d] {
                inv.on_message(k, AppMsg::JoinReady, &members, T0);
            }
            assert_eq!(admitted_at(&mut inv, 100, &members), Some(b));
            if seen {
                members.push(b);
                inv.tick(&AgreeAt { members: members.clone(), epoch: 2, ..Default::default() }, T0);
            }
            assert_eq!(admitted_at(&mut inv, 101, &members), Some(c), "the last place (B seen: {seen})");
            let _ = inv.take_acts();
            assert_eq!(admitted_at(&mut inv, 102, &members), None);
            assert!(inv.take_acts().contains(&Act::Refuse(d, refusal(crate::address::FULL))), "D: full");
            assert_eq!((inv.join_of(d), inv.kicks.len()), (None, 0), "before its Admit, so nothing to undo");
        }
    }

    /// A member that asked to leave takes no joiner and writes no `Admit`, so joiners that keep coming can't hold its
    /// `Leave` (@engine-architect): only the join it had admitted does. Those before their `Admit` are told why.
    #[test]
    fn a_member_that_is_leaving_admits_nobody_and_waits_only_for_the_joins_it_admitted() {
        let (mut inv, ticket, me, [b, c, d]) = three_built();
        inv.on_message(b, AppMsg::JoinReady, &[me], T0);
        assert_eq!(admitted_at(&mut inv, 100, &[me]), Some(b));
        inv.on_message(c, AppMsg::JoinReady, &[me], T0);
        let _ = (inv.take_acts(), inv.take_notices());
        inv.leaving(&[me]);
        let acts = inv.take_acts();
        for k in [c, d] {
            assert!(acts.contains(&Act::Refuse(k, refusal(LEAVING))), "{k:?}: {acts:?}");
        }
        assert_eq!(admitted_at(&mut inv, 101, &[me]), None);
        assert!(inv.on_join_request(c, &ticket, lan(50), &[me], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(LEAVING))], "nobody new");
        assert!(inv.holds_leave(), "B's join is still in flight");
        let in_now = AgreeAt { members: vec![me, b], epoch: 1, ..Default::default() };
        inv.on_message(b, AppMsg::JoinImported, &in_now.members, T0);
        inv.tick(&in_now, T0);
        assert!(!inv.holds_leave(), "B is in: this member may leave");
    }

    /// (Regions) Whoever plays on in a version of their own admits nobody, and says why; once they are alone they do again. Red with those it was letting in going on.
    #[test]
    fn a_member_in_a_version_of_its_own_admits_nobody() {
        let (mut inv, ticket, me, [b, c, d]) = three_built();
        inv.on_message(b, AppMsg::JoinReady, &[me], T0);
        let _ = (inv.take_acts(), inv.take_notices());
        inv.is_apart(true, &[me]);
        let acts = inv.take_acts();
        for k in [b, c, d] {
            assert!(acts.contains(&Act::Refuse(k, refusal(APART))), "{k:?}: {acts:?}");
        }
        assert_eq!(admitted_at(&mut inv, 101, &[me]), None);
        inv.is_apart(true, &[me]);
        assert!(inv.on_join_request(c, &ticket, lan(50), &[me], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(APART))], "nobody new");
        inv.is_apart(false, &[me]);
        assert!(inv.on_join_request(c, &ticket, lan(50), &[me], T0));
        assert!(!inv.take_acts().contains(&Act::Refuse(c, refusal(APART))));
    }

    /// Ruling (U) (@coordinator-opus, 2026-11-29), under batch joins: a friend building by invite beside a joiner by
    /// address isn't touched by its `Admit`. When a member the friend's welcome named leaves, the friend is refused
    /// [`USE_AGAIN`], and its invite stays live and unbound, so its next hello with the same id builds again. A failure
    /// of the friend's own (here a script it can't build) still spends it.
    #[test]
    fn an_invite_s_friend_a_departure_overtook_uses_the_same_invite_again() {
        let (mut inv, ticket, me) = by_address();
        let (f, m) = (MemberKey([0x0f; 32]), MemberKey([0x1a; 32]));
        let id = inv.invite().id;
        assert!(inv.on_join_request(B, &ticket, lan(20), &[me, m], T0));
        assert!(inv.on_join_request(f, &id, None, &[me, m], T0));
        assert_eq!(inv.invite_bound, Some(f));
        inv.offer_scripts(vec![script(1)], T0);
        inv.on_message(B, AppMsg::JoinReady, &[me, m], T0);
        assert_eq!(admitted_at(&mut inv, 100, &[me, m]), Some(B));
        let _ = (inv.take_acts(), inv.take_notices());
        inv.tick(&AgreeAt { members: vec![me, m, B], epoch: 1, ..Default::default() }, T0);
        assert_eq!(inv.join_of(f), Some((Step::Welcomed, false)), "B's Admit leaves F's join alone");
        inv.tick(&AgreeAt { members: vec![me, B], epoch: 2, ..Default::default() }, T0);
        assert!(inv.take_acts().contains(&Act::Refuse(f, refusal(USE_AGAIN))), "F is told to use it again");
        assert_eq!((inv.join_of(f), inv.invite().id, inv.invite_bound), (None, id, None), "live and unbound");
        // F again, with the same invite: it builds.
        assert!(inv.on_join_request(f, &id, None, &[me, B], T0));
        assert_eq!((inv.join_of(f), inv.invite_bound), (Some((Step::Welcomed, false)), Some(f)));
        // A failure of F's own spends it.
        inv.offer_scripts(vec![script(1)], T0);
        let label = "lamp".to_string();
        inv.on_message(f, AppMsg::JoinCantBuild { label, reason: "rustc".into() }, &[me, B], T0);
        assert_eq!(inv.join_of(f), None);
        assert_ne!(inv.invite().id, id, "spent and renewed");
        assert_eq!(inv.invite_bound, None);
    }

    /// A source ([`MAX_SOURCE_BUILDERS`]): an IPv4 address, or an IPv6 /64, a v4-mapped address counting as its v4
    /// (@shader-reviewer's L1).
    #[test]
    fn a_source_is_an_ipv4_address_or_an_ipv6_64() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert_eq!(source_of(ip("192.168.1.20")), ip("192.168.1.20"));
        assert_eq!(source_of(ip("2001:db8:1:2:aaaa::1")), source_of(ip("2001:db8:1:2:bbbb::9")), "one /64");
        assert_ne!(source_of(ip("2001:db8:1:2::1")), source_of(ip("2001:db8:1:3::1")), "another /64");
        assert_eq!(source_of(ip("::ffff:192.168.1.20")), ip("192.168.1.20"));
    }

    /// At most [`MAX_ADDRESS_BUILDERS`] joiners by address build at once, [`MAX_SOURCE_BUILDERS`] per source address (a
    /// house's friends share one); the next is refused busy and nobody is evicted. An invite's joiner sits outside the
    /// cap.
    #[test]
    fn builders_by_address_are_capped_in_all_and_per_address_and_none_is_evicted() {
        let (mut inv, ticket, me) = by_address();
        let keys: Vec<MemberKey> = (0..MAX_ADDRESS_BUILDERS as u8).map(|n| MemberKey([0x40 + n; 32])).collect();
        for (n, k) in keys.iter().enumerate() {
            assert!(inv.on_join_request(*k, &ticket, lan(30 + n as u8), &[me], T0));
        }
        let _ = (inv.take_acts(), inv.take_notices());
        let (late, twin) = (MemberKey([0x50; 32]), MemberKey([0x51; 32]));
        assert!(inv.on_join_request(late, &ticket, lan(60), &[me], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(late, refusal(BUSY))], "past the cap: busy");
        assert_eq!(inv.builders(), keys, "nobody evicted");
        // Three per address, under the cap too.
        let (mut inv, ticket, me) = by_address();
        for k in &keys[..MAX_SOURCE_BUILDERS] {
            assert!(inv.on_join_request(*k, &ticket, lan(30), &[me], T0));
        }
        let _ = inv.take_acts();
        assert!(inv.on_join_request(twin, &ticket, lan(30), &[me], T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(twin, refusal(BUSY))], "one more from that address: busy");
        assert!(inv.on_join_request(twin, &ticket, lan(31), &[me], T0));
        assert_eq!((inv.take_acts(), inv.stats.by_address_refused), (vec![Act::Welcome(twin)], 1));
        // The invite's joiner beside a full table of builders by address.
        let (mut inv, ticket, me) = by_address();
        for (n, k) in keys.iter().enumerate() {
            assert!(inv.on_join_request(*k, &ticket, lan(30 + n as u8), &[me], T0));
        }
        let pin = pe_net_crypto::identity::Pin { epoch: 0, members: pe_agree::core::members_hash(LINE, 0, &[me]).0 };
        inv.invite.pin = Some(pin);
        let id = inv.invite.id;
        assert!(inv.on_join_request(B, &id, None, &[me], T0));
        assert_eq!(inv.join_of(B), Some((Step::Welcomed, false)), "the invite's joiner is welcomed");
        assert_eq!(inv.builders().len(), MAX_ADDRESS_BUILDERS + 1);
    }

    /// A `JoinReady` from a key that isn't building here (never welcomed, or whose join failed) is refused, never the
    /// start of a join.
    #[test]
    fn a_join_ready_from_a_key_not_building_here_is_refused() {
        let (mut inv, _) = inviter();
        let d = MemberKey([0x0d; 32]);
        inv.on_message(d, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(d, refusal(NOT_JOINING))]);
        assert_eq!(inv.join(), None);
        let mut inv = building_join();
        inv.on_message(B, AppMsg::JoinCantBuild { label: script(1).label, reason: "Compile".into() }, &[A], T0);
        let _ = inv.take_acts();
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(NOT_JOINING))], "its join failed");
        assert_eq!(inv.join(), None);
        // A member's own JoinReady is nobody's claim: ignored.
        inv.on_message(A, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.take_acts(), vec![]);
    }

    /// A script that came after B's batch (committed by another before B's ready) goes to B, and the `Admit` waits for
    /// B's `JoinReady` again; one this member committed that its world hasn't stepped yet waits too. B stays a clock
    /// member, and from its first ready this member's script commits wait, so the round ends.
    #[test]
    fn a_script_newer_than_the_joiner_s_batch_goes_to_it_before_the_admit() {
        let mut inv = building_join();
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.take_acts(), vec![Act::ClockMembers(vec![B])]);
        assert!(inv.holds_script_commits());
        assert_eq!(
            inv.take_entry(&[script(1), script(3)], true, Frame(100), T0),
            None,
            "a commit of this member's, unstepped"
        );
        assert_eq!(inv.take_entry(&[script(1), script(3), script(5)], false, Frame(100), T0), None, "a new one");
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)));
        assert_eq!(
            inv.take_acts(),
            vec![Act::Send(B, AppMsg::JoinScript(script(5))), Act::Send(B, AppMsg::JoinScripts(1))],
            "only the new one"
        );
        assert!(inv.holds_script_commits(), "still held, B ready once");
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.take_acts(), vec![], "B counts among the clock members already");
        let entry = inv.take_entry(&[script(1), script(3), script(5)], false, Frame(100), T0).expect("the Admit");
        assert_eq!(Admit::decode(&entry), Some(Some(Admit::by(B, Relation::Friend))));
        // The newer version's build is bounded by T_join: B was ready once, so a `JoinBuilding` doesn't restart it.
        let t_join = i64::try_from(T_JOIN.as_nanos()).unwrap();
        let at = AgreeAt { members: vec![A], epoch: 0, ..Default::default() };
        let mut inv = building_join();
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        let _ = inv.take_entry(&[script(1), script(3), script(5)], false, Frame(100), T0);
        for k in 1..=3 {
            let now = HostTime(T0.0 + k * t_join / 2);
            inv.on_message(B, AppMsg::JoinBuilding { done: 0, total: 1 }, &[A], now);
            inv.tick(&at, HostTime(now.0 + 1));
        }
        assert_eq!(inv.join(), None, "T_join failed it");
        // A failure from here sets the clock members back.
        let mut inv = building_join();
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        let _ = inv.take_entry(&[script(1), script(3), script(5)], false, Frame(100), T0);
        let _ = inv.take_acts();
        inv.on_link_up(B);
        inv.on_link_down(B, &[A]);
        assert!(inv.take_acts().contains(&Act::ClockMembers(Vec::new())));
        assert_eq!((inv.join(), inv.holds_script_commits()), (None, false));
    }

    /// The held start lifted the interim refusal (@coordinator-opus's ruling 2026-11-29, SCRIPTS_PAST_TWO): a world with
    /// scripts takes a join at any n, by invite or by address. A join whose replica lacks a module waits after its import
    /// instead (sim.rs's held start).
    #[test]
    fn a_world_with_scripts_takes_a_join_with_two_players_in() {
        let c = MemberKey([0x0c; 32]);
        let (mut inv, _) = inviter();
        assert!(inv.on_join_request(B, &[4; 8], None, &[A, c], T0));
        assert_eq!(inv.join_of(B), Some((Step::Welcomed, false)));
        let (mut inv, ticket, me) = by_address();
        assert!(inv.on_join_request(B, &ticket, lan(20), &[me, c], T0));
        assert_eq!(inv.join_of(B), Some((Step::Welcomed, false)));
    }

    /// A hitch longer than `T_welcome` (@logic-eng's measurement): pe-net closes B's unread dial, B dials again, and
    /// that close is read after B's welcome. It isn't B's link: the join goes on, and B's redial is welcomed again,
    /// not refused as a used invite. A link that came up and then closed still fails the join.
    #[test]
    fn a_dial_closed_before_it_came_up_leaves_a_welcomed_join_and_its_redial_is_welcomed() {
        let c = MemberKey([0x0c; 32]);
        let (mut inv, _) = inviter();
        assert!(inv.on_join_request(B, &[4; 8], None, &[A, c], T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)]);
        let _ = inv.take_notices();
        inv.on_link_down(B, &[A, c]);
        assert_eq!(
            (inv.take_acts(), inv.join_of(B)),
            (vec![], Some((Step::Welcomed, false))),
            "the unread dial's close"
        );
        assert!(inv.on_join_request(B, &[4; 8], None, &[A, c], T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)], "the redial, welcomed again");
        assert_eq!(inv.invite_bound, Some(B), "the invite still B's");
        inv.on_link_up(B);
        inv.on_link_down(B, &[A, c]);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal("their connection closed"))], "its link closed");
        assert_eq!(inv.join_of(B), None);
    }

    /// B calls its join off before its link is up, and joins again at once: the close it left says nothing, so the new dial
    /// finds the old join. It is welcomed, and gets the scripts, which went with the first link. Red before: nothing was
    /// sent, and B waited the 90 s of `T_join` (batch run 51587683576, one of four).
    #[test]
    fn a_joiner_that_dials_again_before_its_link_was_up_gets_the_scripts_again() {
        let (mut inv, ticket, me) = by_address();
        let sent = |inv: &mut Inviter| {
            assert!(inv.on_join_request(B, &ticket, lan(20), &[me], T0));
            assert!(inv.wants_scripts());
            inv.offer_scripts(vec![script(1), script(3)], T0);
            assert!(!inv.wants_scripts());
            inv.take_acts()
        };
        let first = sent(&mut inv);
        assert_eq!(first.len(), 4, "the welcome, two scripts and their count: {first:?}");
        inv.on_link_down(B, &[me]);
        assert_eq!(inv.join_of(B), Some((Step::Welcomed, false)));
        assert_eq!(sent(&mut inv), first);
        inv.on_link_up(B);
        inv.on_message(B, AppMsg::JoinReady, &[me], T0);
        assert_eq!(inv.join_of(B), Some((Step::Ready, false)));
        // Ready, it isn't sent anything again.
        assert!(inv.on_join_request(B, &ticket, lan(20), &[me], T0));
        assert!(!inv.wants_scripts());
    }

    /// The join slot on J and session-full: a builder by invite holds the invite as J's join did, and its failure
    /// before its `Admit` (here its link closing) renews the invite. An `Admit` waiting for its key's departure holds the join at most DEPARTURE_WAIT x `T_join`;
    /// past it, `T_join` fails the join and the invite is renewed (@engine-architect's Low on J).
    #[test]
    fn a_builder_by_invite_holds_the_invite_and_a_departure_that_never_comes_ends_its_join() {
        let c = MemberKey([0x0c; 32]);
        let at = AgreeAt { members: vec![A, c], epoch: 1, ..Default::default() };
        let (mut inv, _) = inviter();
        assert!(inv.on_join_request(B, &[4; 8], None, &[A, c], T0));
        assert_eq!(
            (inv.join_of(B), inv.invite_bound, inv.joins.is_empty()),
            (Some((Step::Welcomed, false)), Some(B), true)
        );
        let _ = (inv.take_acts(), inv.take_notices());
        inv.on_link_up(B);
        inv.on_link_down(B, &[A, c]);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal("their connection closed"))]);
        assert_eq!(inv.join_of(B), None);
        assert_ne!(inv.invite().id, [4; 8], "renewed");
        assert_eq!(inv.invite_bound, None);
        // The departure wait, capped.
        let (mut inv, _) = inviter();
        let t_join: i64 = 1_000;
        inv.t_join_handle().store(t_join as u64, Ordering::Relaxed);
        let first = inv.invite().id;
        assert!(inv.on_join_request(B, &first, None, &[A, c], T0));
        slotted(&mut inv, B, Step::Ready);
        let _ = (inv.take_acts(), inv.take_notices());
        let wait = t_join * DEPARTURE_WAIT as i64;
        for k in 0..=4 {
            let now = HostTime(T0.0 + k * wait / 4);
            assert!(inv.awaits_departure(&[B], now), "the Admit waits");
            inv.tick(&at, now);
            assert_eq!(inv.join(), Some((B, Step::Ready, false)), "held within the cap ({k})");
        }
        let past = HostTime(T0.0 + wait + t_join / 2);
        assert!(inv.awaits_departure(&[B], past), "still waits, but its clock runs");
        inv.tick(&at, past);
        assert_eq!(inv.join(), Some((B, Step::Ready, false)), "not yet T_join since the last reset");
        let late = HostTime(T0.0 + wait + 2 * t_join);
        assert!(inv.awaits_departure(&[B], late));
        inv.tick(&at, late);
        assert_eq!(inv.join(), None, "T_join failed it");
        let acts = inv.take_acts();
        assert!(
            acts.iter().any(|a| matches!(a, Act::Refuse(k, r) if *k == B && r.detail.contains("departure"))),
            "{acts:?}"
        );
        assert_ne!(inv.invite().id, first, "renewed");
    }

    /// Only B's reply to this invite starts a join, one at a time, and nobody else's hello is taken meanwhile.
    #[test]
    fn a_reply_to_another_invite_a_member_s_or_a_second_join_is_refused() {
        let (mut inv, reply) = inviter();
        inv.on_reply(Reply { invite_id: [5; 8], ..reply.clone() }, &[A], T0);
        inv.on_reply(Reply { key: A.0, ..reply.clone() }, &[A], T0);
        assert_eq!(inv.join(), None, "another invite's, and this machine's own");
        assert_eq!(inv.stats.replies_refused, 2);
        // The session's epoch moved since the invite (n >= 3): it is still taken.
        inv.on_reply(reply.clone(), &[A, MemberKey([0xdd; 32])], T0);
        assert_eq!(inv.join(), Some((B, Step::Dialing, false)));
        let c = MemberKey([0xcc; 32]);
        inv.on_reply(Reply { key: c.0, ..reply }, &[A], T0);
        assert_eq!(inv.join(), Some((B, Step::Dialing, false)), "a second join waits");
        assert!(!inv.on_join_request(c, &[], None, &[A], T0), "C's hello is refused while B joins");
        assert_eq!(inv.stats.replies_refused, 3);
    }

    /// How B's membership is open in the rows below, and what agreement says of it while its old game last announced
    /// `next`.
    fn again(opened: Option<pe_seams::Opening>, tag: [u8; 4]) -> NewGame {
        NewGame { opened, tag }
    }

    fn open_at(frame: u64) -> Option<pe_seams::Opening> {
        let at = (Frame(frame), 0, A, pe_seams::ChainId(Hash([9; 32])), 1);
        Some(pe_seams::Opening { at, by_return: false })
    }

    fn returning_at(members: &[MemberKey], opened: Option<pe_seams::Opening>, next: u64) -> AgreeAt {
        let known = pe_seams::KnownMembership { opened, next: Frame(next) };
        AgreeAt { members: members.to_vec(), epoch: 1, back: BTreeMap::from([(B, known)]), ..Default::default() }
    }

    /// B's new game, welcomed by this session's invite and ready, its scripts built.
    fn returning(inv: &mut Inviter, members: &[MemberKey]) {
        let id = inv.invite().id;
        assert!(inv.on_return_request(B, &id, None, again(open_at(5), [0; 4]), members, T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)]);
        inv.offer_scripts(Vec::new(), T0);
        inv.on_message(B, AppMsg::JoinReady, members, T0);
        inv.take_acts();
    }

    /// (M3 A8, 1i) A member's new game comes in by a `Return`: no `Admit`, written once its stamp is at or above what the
    /// old game last announced, and B is told which it is. Failing after that, it departs; it isn't kicked.
    #[test]
    fn a_member_s_new_game_comes_in_by_a_return_above_its_old_one_s_last_word() {
        let c = MemberKey([0xcc; 32]);
        let members = [A, B, c];
        let (mut inv, _) = inviter();
        inv.set_admins(Some(&members), &members);
        returning(&mut inv, &members);
        inv.tick(&returning_at(&members, open_at(5), 120), T0);
        assert_eq!(inv.take_entry(&[], false, Frame(119), T0), None, "the old game may have stamped up to 120");
        assert_eq!(inv.take_entry(&[], false, Frame(120), T0), Some(pe_seams::Return::of_member(B).encode().to_vec()));
        inv.entry_written(Ok(()), &members, T0);
        assert!(inv.take_acts().contains(&Act::Send(B, AppMsg::JoinAdmitted { stamp: Frame(120), back: true })));
        inv.on_link_up(B);
        inv.on_link_down(B, &members);
        inv.tick(&returning_at(&members, open_at(5), 120), silent());
        let departed = pe_seams::Remove { key: B, reason: RemoveReason::Departed }.encode().to_vec();
        assert_eq!(inv.take_entry(&[], false, Frame(200), T0), Some(departed));
    }

    /// (M3 A8, 1i) Who is in already takes no new place: a full session, and a Private world whose list doesn't name B,
    /// let its new game in by the invite, and refuse a newcomer. Red with the list or the cap applied to a return.
    #[test]
    fn a_full_or_private_world_lets_a_member_s_new_game_back_in() {
        let newcomer = MemberKey([0xdd; 32]);
        let mut full = vec![A, B];
        full.extend((2..crate::address::MAX_PLAYERS as u8).map(|i| MemberKey([i; 32])));
        for (members, private) in [(full, false), (vec![A, B], true)] {
            let (inv, _) = inviter();
            let mut inv = inv.with_address([9; 32], "Home".into(), [3; 16]);
            inv.set_admins(Some(&members), &members);
            inv.note_who(if private { Who::Invited } else { Who::Anyone }, vec![A]);
            assert!(inv.on_join_request(newcomer, &[4; 8], None, &members, T0));
            let why = if private { crate::address::NOT_NOW } else { crate::address::FULL };
            assert_eq!(inv.take_acts(), vec![Act::Refuse(newcomer, refusal(why))]);
            assert!(inv.on_return_request(B, &[4; 8], None, again(open_at(5), [0; 4]), &members, T0));
            assert_eq!(inv.take_acts(), vec![Act::Welcome(B)], "private {private}");
        }
    }

    /// (Guest rights) A member that may not return B on its own right asks for B's word, which names the frame it was told, and
    /// writes the `Return` with it: once, only with B's own signature, and never for a frame still to come. Red without the
    /// question: B's old membership stands, and with no admin there B is never let back in.
    #[test]
    fn a_member_without_the_right_lets_b_s_new_game_in_on_b_s_word() {
        use pe_net_crypto::identity::{Identity, StrictVerifier};
        let (id_b, tag) = (Identity::from_seed(&[43; 32]), [5, 6, 7, 8]);
        let b = Signer::key(&id_b);
        let members = [A, b];
        let known = |since: u64| pe_seams::KnownMembership { opened: open_at(since), next: Frame(0) };
        let at = |opened: u64, since: u64| AgreeAt {
            members: members.to_vec(),
            back: BTreeMap::from([(b, known(opened))]),
            asks: BTreeMap::from([(b, Some(Frame(since)))]),
            ..Default::default()
        };
        for lets_in in [LetsIn::Nobody, LetsIn::Friends] {
            let (mut inv, _) = inviter();
            inv.set_lets_in(lets_in, &members);
            let id = inv.invite().id;
            assert!(inv.on_return_request(b, &id, None, again(open_at(5), tag), &members, T0));
            assert_eq!(inv.take_acts(), vec![Act::Welcome(b)]);
            inv.offer_scripts(Vec::new(), T0);
            inv.on_message(b, AppMsg::JoinReady, &members, T0);
            inv.take_acts();
            assert_eq!(inv.take_entry(&[], false, Frame(120), T0), None, "never before it is known what it takes");
            inv.tick(&at(5, 5), T0);
            let entry = |inv: &mut Inviter, stamp| inv.take_entry(&[], false, Frame(stamp), T0);
            assert_eq!((entry(&mut inv, 5), inv.take_acts()), (None, vec![]), "it counts from a later frame on");
            assert_eq!(entry(&mut inv, 120), None);
            assert_eq!(inv.take_acts(), vec![Act::Send(b, AppMsg::JoinSign { since: Frame(5) })]);
            assert_eq!((entry(&mut inv, 121), inv.take_acts()), (None, vec![]), "asked once");
            // Not B's signature, or over something else.
            let mut q =
                BackRequest { line: LINE, tag, asked: A, since: Frame(5), until: Frame(130), sig: Signature([0; 64]) };
            let other = BackRequest { since: Frame(6), ..q };
            for sig in
                [q.sig, id_b.sign(&other.signed_bytes(&b)), Identity::from_seed(&[44; 32]).sign(&q.signed_bytes(&b))]
            {
                inv.on_message(b, AppMsg::JoinSigned { until: q.until, sig }, &members, T0);
                assert_eq!(entry(&mut inv, 122), None);
            }
            q.sig = id_b.sign(&q.signed_bytes(&b));
            inv.on_message(b, AppMsg::JoinSigned { until: q.until, sig: q.sig }, &members, T0);
            assert_eq!(entry(&mut inv, 131), None, "it has run out by then");
            let p = entry(&mut inv, 123).expect("the Return");
            assert_eq!(pe_seams::Return::decode(&p), Some(Some(pe_seams::Return { key: b, request: Some(q) })));
            assert!(q.verify(&b, &StrictVerifier));
            assert_eq!(entry(&mut inv, 124), None, "one");
            inv.entry_written(Ok(()), &members, T0);
            assert!(inv.take_acts().contains(&Act::Send(b, AppMsg::JoinAdmitted { stamp: Frame(123), back: true })));
        }
        // Another player commits a script between the question and the answer: B builds it first, and its word still counts.
        let (mut inv, _) = inviter();
        inv.set_lets_in(LetsIn::Nobody, &members);
        let id = inv.invite().id;
        assert!(inv.on_return_request(b, &id, None, again(open_at(5), tag), &members, T0));
        inv.offer_scripts(Vec::new(), T0);
        inv.on_message(b, AppMsg::JoinReady, &members, T0);
        inv.tick(&at(5, 5), T0);
        assert_eq!(inv.take_entry(&[], false, Frame(120), T0), None);
        let new = JoinScript { v: Hash([1; 32]), module: Hash([2; 32]), label: "new".into(), archive: vec![9].into() };
        assert_eq!(inv.take_entry(std::slice::from_ref(&new), false, Frame(121), T0), None);
        assert_eq!(inv.join(), Some((b, Step::Welcomed, false)));
        let mut q =
            BackRequest { line: LINE, tag, asked: A, since: Frame(5), until: Frame(130), sig: Signature([0; 64]) };
        q.sig = id_b.sign(&q.signed_bytes(&b));
        inv.on_message(b, AppMsg::JoinSigned { until: q.until, sig: q.sig }, &members, T0);
        inv.on_message(b, AppMsg::JoinReady, &members, T0);
        let p = inv.take_entry(&[new], false, Frame(122), T0).expect("the Return");
        assert_eq!(pe_seams::Return::decode(&p), Some(Some(pe_seams::Return { key: b, request: Some(q) })));
        let asked = inv.take_acts().iter().filter(|a| matches!(a, Act::Send(_, AppMsg::JoinSign { .. }))).count();
        assert_eq!(asked, 1);
        // Whom it may return, by the table.
        let guest = pe_seams::GUEST_RIGHTS;
        let admit = guest | pe_seams::ROLE_ADMIT;
        let (inv, _) = inviter();
        let asks = |mine: u32, theirs: u32| {
            let table = pe_seams::GovTable::of_rights(Frame(9), [(A, mine), (b, theirs)]);
            inv.asks_of(&table, &[b])[&b]
        };
        let cases =
            [(pe_seams::ADMIN_RIGHTS, pe_seams::ADMIN_RIGHTS, false), (admit, guest, false), (admit, admit, true)];
        for (mine, theirs, asked) in cases.into_iter().chain([(guest, guest, true)]) {
            assert_eq!(asks(mine, theirs), asked.then_some(Frame(9)), "{mine:x} {theirs:x}");
        }
    }

    /// A returning player's game gives its word once in a join, for the frame it is asked about, and never for one still to
    /// come. Red where it signs whatever it is asked: with a second one, the member that asked could end the new game later.
    #[test]
    fn a_returning_player_gives_their_word_once_and_for_no_frame_to_come() {
        use pe_net_crypto::identity::{Identity, StrictVerifier};
        let (id, tag) = (Identity::from_seed(&[45; 32]), [1, 2, 3, 4]);
        let mut word = Word::default();
        let mut give =
            |since: u64, present: Option<u64>| word.give(&id, (LINE, tag, A), Frame(since), present.map(Frame), 60);
        assert_eq!(give(700, Some(100)), None, "10 s ahead");
        assert_eq!(give(u64::MAX, None), None, "it can't tell what frame it is");
        let Some(AppMsg::JoinSigned { until, sig }) = give(100, Some(100)) else { panic!("its word") };
        assert_eq!(until, Frame(100 + 30 * 60));
        let q = BackRequest { line: LINE, tag, asked: A, since: Frame(100), until, sig };
        assert!(q.verify(&Signer::key(&id), &StrictVerifier));
        assert_eq!(give(100, Some(120)), None, "a second one");
    }

    /// (M3 A8, 1i) Before the return is written, B's membership turns out to be another: it left, or another admin let it
    /// back in. Its join fails, and nothing is written. And its game started again: before the return, the new try takes
    /// the old one's place; after it, B is taken out first and told to join again.
    #[test]
    fn a_return_whose_member_has_moved_on_is_never_written() {
        let members = [A, B];
        for (now, opened) in [(vec![A], open_at(5)), (vec![A, B], open_at(80))] {
            let (mut inv, _) = inviter();
            inv.set_admins(Some(&members), &members);
            returning(&mut inv, &members);
            let mut at = returning_at(&now, opened, 0);
            at.back.retain(|k, _| now.contains(k));
            inv.tick(&at, T0);
            assert_eq!(inv.take_entry(&[], false, Frame(200), T0), None);
            assert!(inv.take_acts().contains(&Act::Refuse(B, refusal(PLAYERS_CHANGED))), "{now:?}");
            assert_eq!(inv.join_of(B), None);
        }
        let (mut inv, _) = inviter();
        inv.set_admins(Some(&members), &members);
        returning(&mut inv, &members);
        returning(&mut inv, &members);
        inv.tick(&returning_at(&members, open_at(5), 0), T0);
        assert!(inv.take_entry(&[], false, Frame(200), T0).is_some());
        inv.entry_written(Ok(()), &members, T0);
        inv.take_acts();
        let id = inv.invite().id;
        assert!(inv.on_return_request(B, &id, None, again(open_at(200), [0; 4]), &members, T0));
        assert!(inv.take_acts().contains(&Act::Refuse(B, refusal(STARTED_AGAIN))));
        let departed = pe_seams::Remove { key: B, reason: RemoveReason::Departed }.encode().to_vec();
        assert_eq!(inv.take_entry(&[], false, Frame(210), T0), Some(departed));
    }

    /// @ticket:primordial-engine/friend-test-rejoining-after-a-drop-is-refused-wi: a key the session still names, asking as
    /// a newcomer (the hook asks for a return of a member's other game, and welcomes the same one): it is told to wait
    /// and join again; a third player with the invite is let in (n >= 3).
    #[test]
    fn a_key_still_counted_is_told_to_wait_and_join_again() {
        for token in [[4u8; 8], [5u8; 8]] {
            let (mut inv, _) = inviter();
            assert!(inv.on_join_request(B, &token, None, &[A, B], T0), "the inviter answers it itself");
            assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(STILL_COUNTED))], "token {token:?}");
            assert_eq!(inv.take_notices(), vec![couldnt_join(B, BACK_AFTER_DROP)]);
            assert_eq!(inv.join(), None);
        }
        let (mut inv, _) = inviter();
        let c = MemberKey([0xcc; 32]);
        assert!(inv.on_join_request(c, &[4; 8], None, &[A, B], T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(c)], "a third player");
    }

    /// An invite from before the players changed (n >= 3; the coordinator's ruling 11-28): a third player's early
    /// hello is held for its reply, as at n = 1, and the reply starts its join, welcomed with the session as it is now.
    #[test]
    fn an_invite_from_before_the_players_changed_still_lets_a_player_in() {
        let (mut inv, reply) = inviter();
        let c = MemberKey([0xcc; 32]);
        assert!(inv.on_join_request(c, &[], None, &[A, B], T0));
        assert_eq!((inv.take_acts(), inv.take_notices()), (vec![], vec![]), "held, undecided");
        inv.on_reply(Reply { key: c.0, ..reply }, &[A, B], T0);
        assert_eq!(
            inv.join(),
            Some((c, Step::Welcomed, false)),
            "its reply starts the join, and its held hello is taken"
        );
        assert_eq!(inv.stats.replies_refused, 0);
    }
}
