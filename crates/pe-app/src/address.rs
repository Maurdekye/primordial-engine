//! Join by address (M2, app.md 4.3; @ticket:primordial-engine/m2-tracks-e-f-status-query-join-by-address-visib).
//!
//! A session whose world is visible (`pe_world::components::Visibility`, set by any admin; the user's C12) answers
//! status queries on its own socket (transport.md 6.8) with a signed status card: an invite you fetch instead of
//! paste. A joiner queries the address, checks the card, turns it into today's [`Invite`] and joins as by invite.
//!
//! - **The opener's side** ([`Opener`]): once a second it reads the world's visibility and admins, and sets pe-net's
//!   card when anything in it changed, or every [`REISSUE`]; a Closed world clears it, so nothing answers (B7).
//!   The card's **ticket** (B6) is the invite id a join by address carries in its hello: a fresh one every
//!   [`TICKET_EVERY`], each taken for [`TICKET_VALID`], so a card more than 2 minutes old can't start a join.
//! - **Who is let in** (`crate::join`'s `Inviter`): a hello with a live ticket, from an address the visibility takes
//!   (`Visibility::admits`, "LAN and VPN" or any), with the role the domain gives them, at once (C14). A session with
//!   [`MAX_PLAYERS`] says "full" in its card and refuses (B5; two until joins at n >= 3).
//! - **The joiner's side** ([`query`], [`resolve`]): from the machine's one port ([`crate::way`]; no session needed), up
//!   to three queries [`RETRY`] apart within [`T_STATUS_WAIT`]; then the card's signature, its build against this one's, its
//!   "not joinable", and its ticket's expiry, before the invite is made.
//! - **Present at** (M2's domain browser, one endpoint, B5 option (b)): every session of a machine is on its one
//!   socket, [`PORT`] (pe-net's mux), each with a tag, and its player is present in one ([`Presence`], which the
//!   session manager keeps). Every other session's card names the present session's tag while that session has a card
//!   (`StatusCard::present`), and a joiner follows it with a query naming that tag at the address it asked
//!   ([`follow`], in [`resolve`] and the browser's rows) if the same key answers. A present session with no card
//!   (Closed) gives no other card its tag, so where the player is stays unsaid (Q4: "not answering").
//! - **Every dial names a tag** (one endpoint): a card's `tag` goes into the invite it stands for, and a card without
//!   one (an older build's) can't be dialled, which [`not_joinable`] says at once (@design-reviewer's M2 on a7c55f9df).

use std::net::{IpAddr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pe_net_crypto::identity::{Identity, Invite, Pin};
use pe_net_crypto::status::{StatusCard, Tag, Visibility as CardVisibility};
use pe_seams::world_api::{ApplyOpts, Caller, Query, RefusalCode, Status, Transaction, WorldApi};
use pe_seams::{HostTime, LineId, MemberKey};
use pe_world::components::{Reach, SimRange, Visibility, Who};
use serde_json::json;

use crate::leave::player;
use crate::way::{Missed, Way};

/// The port every session binds by default and an address without one names (C13: dedicated, unassigned by IANA).
pub const PORT: u16 = 24642;
/// How often the opener's ticket is replaced.
pub const TICKET_EVERY: Duration = Duration::from_secs(60);
/// How long a ticket is taken after it was issued (B6: 2 minutes).
pub const TICKET_VALID: Duration = Duration::from_secs(120);
/// The card is signed again at least this often, so its `issued` stays recent.
pub const REISSUE: Duration = Duration::from_secs(30);
/// `T_status_wait` (transport.md 10): how long a joiner waits for a card.
pub const T_STATUS_WAIT: Duration = Duration::from_secs(2);
/// The gap between a joiner's queries to one address (a lost datagram is asked again).
pub const RETRY: Duration = Duration::from_millis(600);
/// The most players a session takes (B5): pe-agree's tested range, n = 3 to 8, now that joins at n >= 3 are built.
/// The membership fold's cap (join alignment C1): an `Admit` past it is void on every machine.
pub const MAX_PLAYERS: usize = pe_seams::MAX_MEMBERS;

/// The card's "not joinable" when the session already has [`MAX_PLAYERS`] (B5).
pub const FULL: &str = "full: 8 players is the most a domain takes";
/// Why a join by address is refused when the world isn't visible any more.
pub const NOT_OPEN: &str = "this domain is closed: nobody can join it now";
/// Why a join by address from outside the LAN is refused at "LAN and VPN".
pub const LAN_ONLY: &str = "this domain takes joins from its LAN and VPN only";
/// Why a join by address of a key that isn't invited to a Private domain is refused (the Private item). It doesn't
/// say "private" (@engine-architect's 5): someone without an invite learns nothing about the domain from it.
pub const NOT_NOW: &str = "you can't join this domain now";

/// The agreed world's access as the opener reads it (pe-world's `Access` row): who may join (Closed when not
/// joinable), how far joins and browsing reach, whether it is browsable (Q6), who may (the Private item) and who is
/// invited, and its admins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorldAccess {
    pub visibility: Visibility,
    pub reach: Reach,
    pub browsable: bool,
    pub who: Who,
    pub invited: Vec<MemberKey>,
    /// Those of `invited` whom an admin invited by name: friends to an admin, as far as their role goes.
    pub by_name: Vec<MemberKey>,
    pub admins: Vec<MemberKey>,
    /// Whom an admin keeps out (agreement.md 8): nobody can let them in.
    pub kept_out: Vec<MemberKey>,
    /// Not the world's: whom this machine's player lets in as friends ([`Opener::friends`]).
    pub friends: Vec<MemberKey>,
}

impl WorldAccess {
    /// Whether a key that isn't a member may join or browse as far as [`Who`] goes: always when that is anyone, else
    /// one of [`Self::admitted`]. Never one that is kept out.
    pub fn admits_key(&self, key: MemberKey) -> bool {
        !self.kept_out.contains(&key) && (self.who == Who::Anyone || self.admitted().contains(&key))
    }

    /// The keys outside the members that a domain not open to anyone admits, each once: the invited, the admins
    /// (@coordinator-opus, 2026-12-17: always admitted) and this machine's player's friends, but nobody who is kept out.
    /// A join, a browse
    /// (`serve::State::admitted`) and the machine-wide ask are all judged by this one set.
    pub fn admitted(&self) -> Vec<MemberKey> {
        let mut out: Vec<MemberKey> = Vec::new();
        for k in self.invited.iter().chain(&self.admins).chain(&self.friends) {
            if !out.contains(k) && !self.kept_out.contains(k) {
                out.push(*k);
            }
        }
        out
    }
}

/// [`AccessEdit`]'s last read and when.
type AccessRead = Option<(Instant, Option<AccessNow>)>;

/// The card's network level for a reach.
pub fn card_reach(r: Reach) -> CardVisibility {
    match r {
        Reach::Lan => CardVisibility::Lan,
        Reach::Anyone => CardVisibility::Internet,
    }
}

/// The card's network level, if the domain answers status queries at all: when it is joinable (its join setting's
/// level) or browsable (its reach's), the user's 12-16 ruling; neither, no card.
pub fn card_visibility_of(v: Visibility, reach: Reach, browsable: bool) -> Option<CardVisibility> {
    match card_visibility(v) {
        None if browsable => Some(card_reach(reach)),
        c => c,
    }
}

/// The card's visibility for the world's, for a join; `None` for Closed, which takes none.
pub fn card_visibility(v: Visibility) -> Option<CardVisibility> {
    match v {
        Visibility::Closed => None,
        Visibility::Lan => Some(CardVisibility::Lan),
        Visibility::Internet => Some(CardVisibility::Internet),
    }
}

/// Whether a join from `from` is taken at visibility `v`. At Internet the address doesn't matter, so a connection
/// that moved since its handshake (`None`) is taken too; at LAN and VPN it must be a handshake-validated LAN address
/// (@design-reviewer's L1 on f4ac4171).
pub fn admits(v: Visibility, from: Option<SocketAddr>) -> bool {
    match (card_visibility(v), from) {
        (Some(CardVisibility::Internet), _) => true,
        (Some(c), Some(a)) => c.admits(a.ip()),
        _ => false,
    }
}

fn unix_now() -> u64 {
    crate::net::unix_now()
}

fn random8() -> [u8; 8] {
    let mut b = [0u8; 8];
    // The OS's randomness; a failure leaves a zero ticket, which `takes` never accepts.
    if pe_net_crypto::random::os().fill(&mut b).is_err() {
        b = [0; 8];
    }
    b
}

/// Where this machine's player is present (module doc, "Present at"): the present session's tag, and its latest card
/// with its visibility while it has one. One per machine, kept by the session manager ([`crate::session::Kept`]): every
/// session's [`Opener`] reads it, and the present one's writes its card into it.
#[derive(Default)]
pub struct Presence {
    state: Mutex<PresentState>,
    /// (Private) Every session's card on this machine, for the machine-wide ask ([`Presence::here_for`]).
    here: Mutex<std::collections::BTreeMap<Tag, Here>>,
    /// (One endpoint) The machine's one socket ([`Presence::mux`]).
    port: Mutex<Port>,
}

/// The machine's one socket: every session of the machine registers on it, and it closes once the last of them stops,
/// or, held ([`Presence::hold_port`]), once the run lets go of it.
#[derive(Default)]
struct Port {
    mux: std::sync::Weak<pe_net::mux::Mux>,
    /// Whether the run keeps the socket through the time between two sessions, and the socket it keeps.
    hold: bool,
    held: Option<Arc<pe_net::mux::Mux>>,
}

impl std::fmt::Debug for Presence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Presence").field("state", &self.state).finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct PresentState {
    tag: Option<Tag>,
    card: Option<(Vec<u8>, CardVisibility)>,
}

/// (Private) A session's card as the machine-wide ask answers it ([`Presence::here_for`]).
#[derive(Clone, Debug)]
struct Here {
    card: Vec<u8>,
    level: CardVisibility,
    /// While the domain is Private: the keys it admits (its invited list, its admins and its members).
    open_to: Option<Vec<MemberKey>>,
}

/// The members the last card was made with.
fn facts_members(last: &Option<(Facts, u64)>) -> Vec<MemberKey> {
    last.as_ref().map(|(f, _)| f.members.clone()).unwrap_or_default()
}

impl Presence {
    /// The session with `tag` is present now (`None`: none is). Its card comes with its opener's next tick.
    pub fn set(&self, tag: Option<Tag>) {
        let mut p = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if p.tag != tag {
            *p = PresentState { tag, card: None };
        }
    }

    /// The session with `tag` stopped: if it was the present one, none is now.
    pub fn ended(&self, tag: Tag) {
        // (Private) Its card leaves the machine-wide ask's answers too.
        self.here.lock().unwrap_or_else(|e| e.into_inner()).remove(&tag);
        let mut p = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if p.tag == Some(tag) {
            *p = PresentState::default();
        }
    }

    /// The present session's tag.
    pub fn tag(&self) -> Option<Tag> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).tag
    }

    /// The present session's latest signed card and its visibility, while it has one.
    pub fn card(&self) -> Option<(Vec<u8>, CardVisibility)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).card.clone()
    }

    /// The present session's tag while it has a card: the tag other cards name.
    fn shown_tag(&self) -> Option<Tag> {
        let p = self.state.lock().unwrap_or_else(|e| e.into_inner());
        p.card.as_ref().and(p.tag)
    }

    /// (Private) Session `tag`'s card and the level it answers, and, while it is Private, the keys it admits (its
    /// invited list and its members): what the machine-wide ask answers from. `None` card: it answers nothing.
    pub(crate) fn offer(&self, tag: Tag, card: Option<(Vec<u8>, CardVisibility)>, open_to: Option<Vec<MemberKey>>) {
        let mut h = self.here.lock().unwrap_or_else(|e| e.into_inner());
        match card {
            Some((card, level)) => {
                h.insert(tag, Here { card, level, open_to });
            }
            None => {
                h.remove(&tag);
            }
        }
    }

    /// (Private, transport.md 6.10) The answer to the machine-wide ask from `key` at `from`: the signed card of every
    /// domain on this machine whose own settings admit that key from that source (its level admits the source, and,
    /// if it is Private, the key is invited, an admin or a member), Private ones included, in tag order, at most
    /// `pe_net::browse::MAX_HERE`. The same empty answer whether nothing here is Private or nothing admits the key.
    pub fn here_for(&self, key: MemberKey, from: std::net::SocketAddr) -> Vec<Vec<u8>> {
        let h = self.here.lock().unwrap_or_else(|e| e.into_inner());
        h.values()
            .filter(|e| e.level.admits(from.ip()) && e.open_to.as_ref().is_none_or(|k| k.contains(&key)))
            .map(|e| e.card.clone())
            .take(pe_net::browse::MAX_HERE)
            .collect()
    }

    /// (One endpoint) The machine's mux while any session holds it, else one that `bind` makes, kept for the next
    /// session; and whether `bind` made it (the caller says why a fallback port was taken).
    pub fn mux(
        &self,
        bind: impl FnOnce() -> Result<Arc<pe_net::mux::Mux>, String>,
    ) -> Result<(Arc<pe_net::mux::Mux>, bool), String> {
        let mut p = self.port.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mux) = p.mux.upgrade() {
            // One that has gone bad serves nobody: it closes, and `bind` waits until it has.
            if !(mux.failing() && mux.idle()) {
                return Ok((mux, false));
            }
            crate::err!("address: the machine's socket stopped working; opening it again");
            mux.retire();
            p.held = None;
        }
        let mux = bind()?;
        p.mux = Arc::downgrade(&mux);
        Ok((mux, true))
    }

    /// From now until [`Presence::release_port`] the machine's socket outlives its sessions, once it is on the set port
    /// ([`Presence::keep`]): the run asks this of itself, so that no other program takes the port between two sessions,
    /// and the next session answers what is left of the last one's connections with resets their peers accept.
    pub fn hold_port(&self) {
        self.port.lock().unwrap_or_else(|e| e.into_inner()).hold = true;
    }

    /// `mux` is on the set port: held from now on if the run holds the port. A socket on another port, taken while the
    /// set one was busy, isn't given here: it closes with its last session, and the next session tries the set port
    /// again.
    pub(crate) fn keep(&self, mux: &Arc<pe_net::mux::Mux>) {
        let mut p = self.port.lock().unwrap_or_else(|e| e.into_inner());
        if p.hold {
            p.held = Some(mux.clone());
        }
    }

    /// The socket held on the set port, if there is one: where the standing connections live (crate::standing).
    pub(crate) fn held(&self) -> Option<Arc<pe_net::mux::Mux>> {
        self.port.lock().unwrap_or_else(|e| e.into_inner()).held.clone()
    }

    /// The run ends: the socket closes with its last session, and none is held again. A relaunched run binds the port.
    pub fn release_port(&self) {
        let held = {
            let mut p = self.port.lock().unwrap_or_else(|e| e.into_inner());
            p.hold = false;
            p.held.take()
        };
        // Outside the lock: the last holder waits for the socket's reader to end. Whoever only asks or browses from it
        // leaves now.
        if let Some(m) = held {
            m.retire();
        }
    }

    /// The session with `tag` has `card` now: kept if it is the present one.
    pub(crate) fn publish(&self, tag: Tag, card: Option<(Vec<u8>, CardVisibility)>) {
        let mut p = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if p.tag == Some(tag) && p.card != card {
            p.card = card;
        }
    }
}

/// What the opener's card says about the session now (module doc).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// Who may join (Closed when not joinable).
    pub visibility: Visibility,
    /// How far the card and browsing reach: the card's level when the domain isn't joinable but is browsable.
    pub reach: Reach,
    /// (Q6) The world's `Access.browsable`.
    pub browsable: bool,
    pub members: Vec<MemberKey>,
    pub admins: Vec<MemberKey>,
    pub epoch: u64,
}

/// The opener's side (module doc): the tickets, and the card pe-net answers with.
pub struct Opener {
    seed: [u8; 32],
    me: MemberKey,
    line: LineId,
    label: String,
    /// (Remembered domains) The world's lasting id, which the card carries (`StatusCard::domain`).
    domain: Option<[u8; 16]>,
    build: String,
    /// The current ticket and when it was issued, then the one before it.
    tickets: Vec<([u8; 8], u64)>,
    /// The facts the last card set said, and when it was signed (unix s); `None` when no card is set.
    last: Option<(Facts, u64)>,
    /// The visibility the last tick read (admission uses it between ticks).
    visibility: Visibility,
    /// (Q6) Whether the world was browsable at the last tick, and its reach.
    browsable: bool,
    reach: Reach,
    /// (The Private item) Who could join the world, and its invited list, at the last tick or join request.
    who: Who,
    invited: Vec<MemberKey>,
    by_name: Vec<MemberKey>,
    kept_out: Vec<MemberKey>,
    /// The keys removed for cause that this machine knows of: never let in as friends.
    removed: std::collections::BTreeSet<MemberKey>,
    /// This member may let in its player's friends, without being an admin ([`Opener::note_right`]).
    lets_friends_in: bool,
    /// Whether the last card signed said Private: a change reissues it at the next tick.
    carded_private: bool,
    next_tick: Option<HostTime>,
    /// The machine's [`Presence`] and this session's own tag, once the session is on the mux (module doc, "Present
    /// at").
    presence: Option<(Arc<Presence>, Tag)>,
    /// Where the last card said the player is, and the last card set with its visibility (for the [`Presence`]).
    named: Option<Tag>,
    card: Option<(Vec<u8>, CardVisibility)>,
    /// Cards set (signed and handed to pe-net) and cleared, for the log and tests.
    pub cards: u64,
    pub cleared: u64,
}

impl Opener {
    /// The opener of the session on `line`, signing with this machine's identity seed, its card naming `label`.
    pub fn new(seed: [u8; 32], me: MemberKey, line: LineId, label: String) -> Opener {
        let build = String::from_utf8_lossy(crate::net::build_id()).into_owned();
        Opener {
            seed,
            me,
            line,
            label,
            domain: None,
            build,
            tickets: Vec::new(),
            last: None,
            visibility: Visibility::Closed,
            browsable: false,
            reach: Reach::Lan,
            who: Who::Anyone,
            invited: Vec::new(),
            by_name: Vec::new(),
            kept_out: Vec::new(),
            removed: Default::default(),
            lets_friends_in: false,
            carded_private: false,
            next_tick: None,
            presence: None,
            named: None,
            card: None,
            cards: 0,
            cleared: 0,
        }
    }

    /// (Remembered domains) The card names the world's lasting id `domain` (the session's genesis record's).
    pub fn with_domain(mut self, domain: [u8; 16]) -> Opener {
        self.domain = Some(domain);
        self
    }

    /// This session has `tag` on the machine's mux, whose player's presence is `presence` (module doc, "Present at").
    pub fn set_presence(&mut self, presence: Arc<Presence>, tag: Tag) {
        self.presence = Some((presence, tag));
    }

    /// (Private) The machine's presence, which answers the machine-wide ask, once the session is on the mux.
    pub fn presence(&self) -> Option<&Arc<Presence>> {
        self.presence.as_ref().map(|(p, _)| p)
    }

    /// (Private) Whether a status query may get this session's card: only while the domain is open to anyone. Another's
    /// card goes only by the machine-wide ask (transport.md 6.10), and to friends (6.13).
    pub fn listed(&self) -> bool {
        self.who == Who::Anyone
    }

    /// Where this session's card says the player is present now (module doc): the present session's tag while it
    /// has a card, when that is another session's; `None` for the present one's own card.
    fn present(&self) -> Option<Tag> {
        let (presence, own) = self.presence.as_ref()?;
        presence.shown_tag().filter(|t| t != own)
    }

    /// This session's own tag (all zeros before it is on the mux: no card is dialled by it then).
    fn own_tag(&self) -> Tag {
        self.presence.as_ref().map_or([0; 4], |(_, t)| *t)
    }

    /// The visibility the last tick read.
    pub fn visibility(&self) -> Visibility {
        self.visibility
    }

    /// The card's visibility as the last tick read it, the minimal card's included (Q6): what pe-net answers to.
    pub fn card_visibility(&self) -> Option<CardVisibility> {
        card_visibility_of(self.visibility, self.reach, self.browsable)
    }

    /// The last agreed access and admins (the last card's), for a tick while there is no agreed world: unknown keeps
    /// them. Never read: Closed, not browsable and none, so a session that never saw its agreed world takes no join by
    /// address and answers nothing.
    pub fn known(&self) -> WorldAccess {
        let admins = self.last.as_ref().map(|(f, _)| f.admins.clone()).unwrap_or_default();
        WorldAccess {
            visibility: self.visibility,
            reach: self.reach,
            browsable: self.browsable,
            who: self.who,
            invited: self.invited.clone(),
            by_name: self.by_name.clone(),
            kept_out: self.kept_out.clone(),
            friends: self.friends(self.who, &admins),
            admins,
        }
    }

    /// Whom this machine's player lets in as friends now: everyone on their own list ([`crate::friends`]), if the
    /// domain is for friends and they may admit them, which its admins may (the user, 2026-12-22), and whoever else has
    /// the right ([`crate::join::LetsIn::Friends`]). Nobody else learns
    /// of the list: a player this one hasn't added is refused, though another here may have added them
    /// (@coordinator-opus). One removed for cause comes back only by an admin's invite.
    pub fn friends(&self, who: Who, admins: &[MemberKey]) -> Vec<MemberKey> {
        if who != Who::Friends || !(admins.contains(&self.me) || self.lets_friends_in) {
            return Vec::new();
        }
        crate::friends::added(self.me).into_iter().filter(|k| !self.removed.contains(k)).collect()
    }

    /// Whether a member that may let in its friends alone lets `key` in: a friend, while the domain is open to friends or to
    /// anyone. Never before the agreed world was read.
    pub fn lets_friend_in(&self, key: MemberKey) -> bool {
        self.visibility != Visibility::Closed
            && self.who != Who::Invited
            && !self.removed.contains(&key)
            && crate::friends::relation(self.me, key) != pe_seams::Relation::Stranger
    }

    /// Whom this member may let in, as the inviter knows it.
    pub fn note_right(&mut self, lets_in: crate::join::LetsIn) {
        self.lets_friends_in = lets_in == crate::join::LetsIn::Friends;
    }

    /// The keys removed for cause, as the hook knows them.
    pub fn note_removed(&mut self, removed: std::collections::BTreeSet<MemberKey>) {
        self.removed = removed;
    }

    /// Who may join, and who is invited, as the hook last read them from the agreed world: a join by address of a key
    /// that isn't a member is judged on them (the Private item).
    pub fn note_who(&mut self, who: Who, invited: Vec<MemberKey>) {
        (self.who, self.invited) = (who, invited);
    }

    /// Whom of the invited an admin invited by name, read with them.
    pub fn note_by_name(&mut self, keys: Vec<MemberKey>) {
        self.by_name = keys;
    }

    /// Whom an admin keeps out, read with them.
    pub fn note_kept_out(&mut self, keys: Vec<MemberKey>) {
        self.kept_out = keys;
    }

    /// Whether a key that isn't a member may join as far as [`Who`] goes ([`WorldAccess::admits_key`]), as last read.
    pub fn admits_key(&self, key: MemberKey) -> bool {
        self.known().admits_key(key)
    }

    /// The visibility the hook read from the agreed world at a join request: the join is judged on it.
    pub fn note_visibility(&mut self, v: Visibility) {
        self.visibility = v;
    }

    /// Whether the once-a-second tick is due (the hook reads the world only then).
    pub fn due(&self, now: HostTime) -> bool {
        self.next_tick.is_none_or(|t| now >= t)
    }

    /// Whether `token` is a ticket this opener issued within [`TICKET_VALID`], while the world is visible.
    pub fn takes(&self, token: &[u8], now_unix_s: u64) -> bool {
        self.visibility != Visibility::Closed && self.takes_token(token, now_unix_s)
    }

    /// Whether `token` is one of this opener's live tickets, whatever the visibility (the hook then reads the agreed
    /// visibility before the join is judged).
    pub fn takes_token(&self, token: &[u8], now_unix_s: u64) -> bool {
        token.len() == 8
            && token != [0u8; 8]
            && self
                .tickets
                .iter()
                .any(|(t, at)| t[..] == *token && now_unix_s < at.saturating_add(TICKET_VALID.as_secs()))
    }

    /// The pin a join by address is checked against now: the current epoch and its members (as an invite's).
    pub fn pin(&self, epoch: u64, members: &[MemberKey]) -> Pin {
        Pin { epoch, members: pe_agree::core::members_hash(self.line, epoch, members).0 }
    }

    /// Once a second: the card pe-net is to answer with, if it changed. `Some(None)` clears it (Closed);
    /// `Some(Some(bytes))` sets a new one; `None` leaves pe-net's as it is.
    pub fn tick(&mut self, now: HostTime, now_unix_s: u64, facts: Facts) -> Option<Option<Vec<u8>>> {
        let out = self.tick_card(now, now_unix_s, facts);
        if let Some(c) = &out {
            self.card = c.clone().zip(self.card_visibility());
        }
        // Every tick, so a session that just became present hands over the card it has. A Private one hands over
        // none: no other card may name its tag (a tag is 4 public bytes; the Private item).
        if let Some((presence, own)) = &self.presence {
            presence.publish(*own, self.card.clone().filter(|_| self.listed()));
            let open_to = (!self.listed()).then(|| {
                let mut k = self.known().admitted();
                k.extend(facts_members(&self.last));
                k
            });
            presence.offer(*own, self.card.clone(), open_to);
        }
        out
    }

    fn tick_card(&mut self, now: HostTime, now_unix_s: u64, facts: Facts) -> Option<Option<Vec<u8>>> {
        self.next_tick = Some(now.plus(Duration::from_secs(1)));
        self.visibility = facts.visibility;
        self.browsable = facts.browsable;
        self.reach = facts.reach;
        let Some(vis) = card_visibility_of(facts.visibility, facts.reach, facts.browsable) else {
            self.tickets.clear();
            return self.last.take().map(|_| {
                self.cleared += 1;
                None
            });
        };
        // (Q6) A domain that isn't joinable but is browsable: its label, line and key, and nothing a join could use:
        // no ticket, pin, players, admins or present port (Q4's "not answering" still holds for where the player is).
        let minimal = facts.visibility == Visibility::Closed;
        if minimal {
            self.tickets.clear();
        }
        let present = if minimal { None } else { self.present() };
        let fresh = self.tickets.first().is_some_and(|(_, at)| now_unix_s < at.saturating_add(TICKET_EVERY.as_secs()));
        let rotated = !minimal && !fresh;
        if rotated {
            self.tickets.insert(0, (random8(), now_unix_s));
            self.tickets.truncate(2);
        }
        let stale = self.last.as_ref().is_none_or(|(f, at)| {
            *f != facts || now_unix_s >= at.saturating_add(REISSUE.as_secs()) || now_unix_s < *at
        }) || self.named != present
            || self.carded_private == self.listed();
        if !rotated && !stale {
            return None;
        }
        let (ticket, expiry) = match self.tickets.first() {
            Some((t, at)) => (*t, at.saturating_add(TICKET_VALID.as_secs())),
            None => ([0; 8], 0),
        };
        let not_joinable = if minimal {
            Some(NOT_OPEN.to_string())
        } else if facts.members.len() >= MAX_PLAYERS {
            Some(FULL.to_string())
        } else {
            None
        };
        let mut admins: Vec<String> = if minimal {
            Vec::new()
        } else {
            facts.admins.iter().take(pe_net_crypto::status::MAX_ADMINS).map(|a| player(*a)).collect()
        };
        admins.sort();
        let players = if minimal { 0 } else { u16::try_from(facts.members.len()).unwrap_or(u16::MAX) };
        let card = StatusCard {
            tag: self.own_tag(),
            key: self.me.0,
            issued_unix_s: now_unix_s,
            ticket,
            ticket_expiry_unix_s: expiry,
            pin: (!minimal).then(|| self.pin(facts.epoch, &facts.members)),
            visibility: vis,
            players,
            max_players: if minimal { 0 } else { MAX_PLAYERS as u16 },
            not_joinable,
            build: self.build.chars().take(pe_net_crypto::status::MAX_BUILD).collect(),
            label: truncated(&self.label, pe_net_crypto::status::MAX_LABEL),
            admins,
            present,
            line: Some(self.line.0.0),
            domain: self.domain,
            browsable: facts.browsable,
            // (The Private item) Display only, like `browsable`: such a card goes only by the ask, and to friends. It
            // doesn't say which of the two it is.
            private: !self.listed(),
        };
        match card.sign(&Identity::from_seed(&self.seed)) {
            Ok(bytes) => {
                self.last = Some((facts, now_unix_s));
                self.named = present;
                self.carded_private = !self.listed();
                self.cards += 1;
                Some(Some(bytes))
            }
            Err(e) => {
                crate::err!("address: the status card couldn't be made ({e}); nothing answers queries");
                self.last = None;
                Some(None)
            }
        }
    }
}

/// `s` cut to at most `max` bytes on a character boundary, control characters dropped.
fn truncated(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

/// A card that answered a query.
#[derive(Clone, Debug)]
pub struct Found {
    pub card: StatusCard,
    /// The address that answered: the one to dial.
    pub from: SocketAddr,
    pub rtt: Duration,
    /// (One endpoint) The machine's other domains that answer this asker too: ask each with [`query_for`].
    pub also: Vec<Tag>,
}

/// An address as a player types it, checked without a lookup ([`parse_target`]): an IP address with its port, or a
/// name with its port, looked up only when it is joined ([`Target::lookup`], off the frame thread).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    At(SocketAddr),
    /// `host:port`, the host a name ([`is_host_name`]).
    Name(String),
    /// (One endpoint) One session of the machine at this address, by its tag: a LAN row of a domain the machine has
    /// open beside its present one. Its card is asked for by the tag and never followed elsewhere.
    Session(SocketAddr, Tag),
}

impl Target {
    /// The address: an IP address at once, a name by the system's lookup (the first address it gives). A lookup can
    /// block for seconds (5.3 s on the user's PC for a name that doesn't resolve), so never call it on the frame thread.
    pub fn lookup(&self) -> Result<SocketAddr, String> {
        match self {
            Target::At(a) | Target::Session(a, _) => Ok(*a),
            // IPv4 first: hosts listen on IPv4, and a LAN name often resolves to an IPv6 or link-local address
            // first (LLMNR, mDNS), which nothing serves.
            Target::Name(n) => {
                let all: Vec<SocketAddr> =
                    n.to_socket_addrs().map_err(|e| format!("couldn't find `{n}`: {e}"))?.collect();
                all.iter()
                    .find(|a| a.is_ipv4())
                    .or_else(|| all.first())
                    .copied()
                    .ok_or_else(|| format!("couldn't find `{n}`"))
            }
        }
    }

    /// The session it names, if one: a query there asks for this tag.
    pub fn tag(&self) -> Option<Tag> {
        match self {
            Target::Session(_, t) => Some(*t),
            Target::At(_) | Target::Name(_) => None,
        }
    }

    /// A row's session at `at`, by the tag its card carried (an older build's untagged card: the address alone).
    pub fn session(at: SocketAddr, tag: Option<Tag>) -> Target {
        match tag {
            Some(t) if t != [0; 4] => Target::Session(at, t),
            _ => Target::At(at),
        }
    }
}

impl From<SocketAddr> for Target {
    fn from(a: SocketAddr) -> Target {
        Target::At(a)
    }
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::At(a) | Target::Session(a, _) => a.fmt(f),
            Target::Name(n) => f.write_str(n),
        }
    }
}

/// Whether `h` can be a host name: dot-separated labels of letters, digits, `-` and `_`, none empty or longer than
/// 63, none starting or ending with `-`, and the last not all digits (so half-typed IPv4 such as `192.168.` or `2`
/// is no name).
pub fn is_host_name(h: &str) -> bool {
    let labels: Vec<&str> = h.split('.').collect();
    h.len() <= 253
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
        && labels.last().is_some_and(|l| !l.chars().all(|c| c.is_ascii_digit()))
}

/// An address as a player types it: `host`, `host:port`, `[v6]:port` or a bare IPv6 address, the port [`PORT`] when
/// none is given. Syntax only: nothing is looked up, so the menu may check what is typed every frame.
pub fn parse_target(s: &str) -> Result<Target, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("type an address, such as 192.168.1.20 or sam-pc:24642".into());
    }
    if let Ok(a) = s.parse::<SocketAddr>() {
        return Ok(Target::At(a));
    }
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Ok(Target::At(SocketAddr::new(ip, PORT)));
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|r| r.strip_suffix(']'))
        && let Ok(ip) = inner.parse::<Ipv6Addr>()
    {
        return Ok(Target::At(SocketAddr::new(ip.into(), PORT)));
    }
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) => match p.parse::<u16>() {
            Ok(p) => (h, p),
            Err(_) => return Err(format!("`{s}` isn't an address: the part after `:` must be a port number")),
        },
        None => (s, PORT),
    };
    if !is_host_name(host) {
        return Err(format!("`{s}` isn't an address yet: type a whole one, such as 192.168.1.20 or sam-pc:24642"));
    }
    Ok(Target::Name(format!("{host}:{port}")))
}

/// [`parse_target`], then [`Target::lookup`]: for the command line and threads of their own, never the frame thread.
pub fn parse_address(s: &str) -> Result<SocketAddr, String> {
    parse_target(s)?.lookup()
}

/// Query `addr` for its card ([`crate::way`]), waiting up to `wait`: whichever domain there answers (the present one
/// first), with the others that answer on its also-here list ([`Found::also`]).
pub fn query(addr: SocketAddr, wait: Duration) -> Result<Found, String> {
    query_for(addr, None, wait)
}

/// [`query`], naming the session with `tag` (`None`: whichever answers).
pub fn query_for(addr: SocketAddr, tag: Option<Tag>, wait: Duration) -> Result<Found, String> {
    Way::run().query_for(addr, tag, wait)
}

/// Why a card can't be joined now, in player words; `None` if it can.
pub fn not_joinable(card: &StatusCard, now_unix_s: u64) -> Option<String> {
    let own = String::from_utf8_lossy(crate::net::build_id());
    if card.build != own.chars().take(pe_net_crypto::status::MAX_BUILD).collect::<String>() {
        return Some(format!("it runs another build of the game ({})", card.build));
    }
    if let Some(why) = &card.not_joinable {
        return Some(why.clone());
    }
    // (One endpoint) A card without a tag can't be dialled: the machine's socket drops a dial naming none.
    if card.tag == [0; 4] {
        return Some(format!("it runs another version of the game ({})", card.build));
    }
    if now_unix_s >= card.ticket_expiry_unix_s {
        return Some("its answer is too old (check this machine's clock)".into());
    }
    None
}

/// The card `found` that answered at `asked`, or, where it names another session as the present one
/// (`StatusCard::present`), that session's card at the same address, asked by its tag, if the same key answers within
/// `wait`. Followed once: the present session's own card names none. When it doesn't answer with the same key, the
/// card that answered stands: its own domain is joined where it answered.
pub fn follow(way: &Way, asked: SocketAddr, found: Found, wait: Duration) -> Result<(SocketAddr, Found), String> {
    let Some(tag) = found.card.present else { return Ok((asked, found)) };
    let why = match way.query_for(asked, Some(tag), wait) {
        Ok(there) if there.card.key == found.card.key => return Ok((asked, there)),
        Ok(_) => "another key answers for it".to_string(),
        Err(e) => e,
    };
    crate::out!("address: {asked} names its player's present domain; {why}");
    Ok((asked, found))
}

/// (The Private item, transport.md 6.10) The card of a domain on the machine at `addr` (key `key`) that admits this
/// machine's key, by the machine-wide ask (`crate::browsing::Browsing::ask_here`): the one with `tag` if one is named,
/// else the present one's (the card naming no other), else the first. Only cards signed by `key` count. Blocks up to
/// `browsing::HERE_WAIT`.
pub fn here_card(addr: SocketAddr, key: MemberKey, tag: Option<Tag>) -> Result<Found, String> {
    let b = crate::browsing::installed().ok_or("nothing to ask with")?;
    let start = Instant::now();
    let cards: Vec<StatusCard> =
        b.ask_here(addr, key)?.iter().filter_map(|c| StatusCard::verify(c).ok()).filter(|c| c.key == key.0).collect();
    let pick = match tag {
        Some(t) => cards.into_iter().find(|c| c.tag == t),
        None => {
            let present = cards.iter().position(|c| c.present.is_none()).unwrap_or(0);
            cards.into_iter().nth(present)
        }
    };
    let card = pick.ok_or_else(|| format!("no domain at {addr} admits this machine"))?;
    Ok(Found { card, from: addr, rtt: start.elapsed(), also: Vec::new() })
}

/// Query `addr`, follow its card to where its player is present ([`follow`]), and make the invite that card stands
/// for, or say why it can't be joined. `pinned`: a favourite's key, which the card must carry (the key-changed warning
/// is the caller's, before it passes `None` to join anyway).
pub fn resolve(addr: SocketAddr, pinned: Option<MemberKey>) -> Result<(Invite, Found), Missed> {
    resolve_in(addr, pinned, None)
}

/// [`resolve`], or with `tag` the session of the machine at `addr` that has it ([`Target::Session`]): its card is
/// asked for by the tag and not followed, since the row named that domain and no other.
pub fn resolve_in(addr: SocketAddr, pinned: Option<MemberKey>, tag: Option<Tag>) -> Result<(Invite, Found), Missed> {
    resolve_by(&Way::run(), addr, pinned, tag)
}

/// [`resolve_in`], by `way`: a pinned player with a standing connection is asked where that is, too ([`Way::card`]).
pub fn resolve_by(
    way: &Way,
    addr: SocketAddr,
    pinned: Option<MemberKey>,
    tag: Option<Tag>,
) -> Result<(Invite, Found), Missed> {
    let (at, first) = way.card(addr, pinned, tag, T_STATUS_WAIT)?;
    // The saved key first, so a card with another key draws no query to the port it names (@neon-reviewer's Low 4 on
    // 6ba82d7c7); a followed card carries the same key.
    if let Some(k) = pinned
        && k.0 != first.card.key
    {
        return Err(format!("{addr} now answers with another key than the one saved for {}", first.card.label).into());
    }
    let (at, found) = if tag.is_some() { (at, first) } else { follow(way, at, first, T_STATUS_WAIT)? };
    let label = &found.card.label;
    if let Some(why) = not_joinable(&found.card, unix_now()) {
        return Err(format!("{label} can't be joined: {why}").into());
    }
    // The address asked, not the reply's source: a reply had to carry the query's nonce, but the dial
    // goes where the player pointed (@design-reviewer's L4 on 387d0ab1).
    Ok((found.card.invite(at), found))
}

// ---- the domain's access: joinable, browsable and the network level, changed by an admin's edit (C12; Q6) ------------

/// The domain's three access settings as a session reads them (pe-world's `Access` row; the user's 12-16 ruling, "two
/// separate toggles, "joinable" and "browsable", and then a separate network access level").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccessNow {
    /// How far joins and browsing reach.
    pub reach: Reach,
    pub joinable: bool,
    pub browsable: bool,
    /// (The Private item) Who may join or browse it.
    pub who: Who,
    /// (Regions) How far things move and are drawn, in cells (pe-world's `SimRange`); `None` where nothing says so, which is all of it.
    pub range: Option<u32>,
}

/// (Regions) How far things move and are drawn, as the menu offers it. Another number of cells is an agent's or the console's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Distance {
    Near,
    Far,
    Everything,
}

impl Distance {
    pub const ALL: [Distance; 3] = [Distance::Near, Distance::Far, Distance::Everything];

    pub fn label(self) -> &'static str {
        match self {
            Distance::Near => "Near",
            Distance::Far => "Far",
            Distance::Everything => "Everything",
        }
    }

    /// Which of them `cells` is. All of it is 0, or the widest range where that was chosen while the domain ran.
    pub fn of(cells: u32) -> Option<Distance> {
        Distance::ALL.into_iter().find(|d| d.cells() == cells).or((cells == 0).then_some(Distance::Everything))
    }

    /// What choosing it writes: never 0, which no domain that runs can go back to.
    fn cells(self) -> u32 {
        use pe_seams::presence::Reach::{self, Cells};
        let n = |r: Reach| if let Cells(n) = r { u32::from(n) } else { 0 };
        match self {
            Distance::Near => n(Reach::NEAR),
            Distance::Far => n(Reach::FAR),
            Distance::Everything => SimRange::WIDEST,
        }
    }
}

impl AccessNow {
    /// The join setting it makes (Closed when not joinable).
    pub fn visibility(&self) -> Visibility {
        Visibility::of(self.reach, self.joinable)
    }
}

/// Which setting a change was to: each has its own last result on the Sessions page (@design-reviewer's L1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessField {
    Joinable,
    Reach,
    Browsable,
    Who,
    /// (Regions) Not of the `Access` row, but beside it.
    Range,
}

impl AccessField {
    /// Its value in the row.
    fn code(self, now: &AccessNow) -> u32 {
        match self {
            AccessField::Joinable => now.joinable.into(),
            AccessField::Reach => now.reach.code(),
            AccessField::Browsable => now.browsable.into(),
            AccessField::Who => now.who.code(),
            AccessField::Range => now.range.unwrap_or(0),
        }
    }

    /// Its name in the world's `Access` row, or in its `SimRange`.
    fn name(self) -> &'static str {
        match self {
            AccessField::Joinable => "joinable",
            AccessField::Reach => "reach",
            AccessField::Browsable => "browsable",
            AccessField::Who => "private",
            AccessField::Range => "cells",
        }
    }
}

/// The last change's result of each setting, for the page and the console.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccessStatus {
    pub joinable: Option<String>,
    pub reach: Option<String>,
    pub browsable: Option<String>,
    pub who: Option<String>,
    /// While it is asked for, and why it wasn't taken: what was says itself.
    pub range: Option<String>,
}

impl AccessStatus {
    fn slot(&mut self, f: AccessField) -> &mut Option<String> {
        match f {
            AccessField::Joinable => &mut self.joinable,
            AccessField::Reach => &mut self.reach,
            AccessField::Browsable => &mut self.browsable,
            AccessField::Who => &mut self.who,
            AccessField::Range => &mut self.range,
        }
    }
}

/// The session's handle on its world's access settings: the console's `visibility` and the Sessions page read and
/// change them through pe-api, as this machine's member, off the caller's thread for a change. One per session, as the
/// spawner.
pub struct AccessEdit {
    api: Arc<dyn WorldApi>,
    caller: Caller,
    /// Each setting's last change's result, for the page and the console.
    status: Arc<Mutex<AccessStatus>>,
    /// The last read and when, so a page drawn every frame asks pe-api at most every [`ACCESS_READ_EVERY`].
    read: Mutex<AccessRead>,
    /// (The Private item) The invited list's last read and when, as `read`.
    invited: Mutex<Option<(Instant, Vec<MemberKey>)>>,
    /// The home's own network level, when this session is the home.
    home: Option<HomeReach>,
    /// The session ended ([`AccessEdit::end`]): a change that still waits to be taken is given up.
    ended: Arc<AtomicBool>,
    /// This machine opened the domain ([`carry_over`]), rather than joining it.
    opened: AtomicBool,
    /// (Regions) Whether this game has domains that aren't there whole for everybody: else nobody asks how far things move and are drawn.
    ranges: bool,
    turns: Arc<Mutex<Turns>>,
    /// Held while a change is asked for, so that a newer one of the same setting is taken after an older one.
    asking: Arc<Mutex<()>>,
}

/// Each setting's newest change, by its number, and whether it still waits to be taken.
#[derive(Default)]
struct Turns([(u64, bool); 5]);

/// One change's place among the changes of the settings it is to. While a machine is behind, changes wait side by side,
/// and a newer one of a setting takes the older one's place there.
struct Turn {
    turns: Arc<Mutex<Turns>>,
    mine: Vec<(AccessField, u64)>,
}

impl Turn {
    /// Whether this is still the newest change of `f`.
    fn holds(&self, f: AccessField) -> bool {
        let t = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        self.mine.iter().any(|(x, n)| *x == f && t.0[f as usize].0 == *n)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut t = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        for (f, n) in &self.mine {
            let newest = &mut t.0[*f as usize];
            if newest.0 == *n {
                newest.1 = false;
            }
        }
    }
}

/// A change of the settings: its label, and each setting's new value.
struct Change {
    label: String,
    values: Vec<(AccessField, u32)>,
}

/// How long something is waited for that may never come: a world's Access row, or the world showing a change it took. A
/// change waits as long as the session runs while pe-api answers not ready.
pub const ACCESS_RETRY: Duration = Duration::from_secs(10);
/// How often [`AccessEdit::cached`] reads the world again.
pub const ACCESS_READ_EVERY: Duration = Duration::from_millis(500);

static ACCESS: Mutex<Option<Arc<AccessEdit>>> = Mutex::new(None);

/// The file beside the identity that keeps this machine's own choice of who may join: its network level, whether its
/// domains are joinable, and who may join them unless that is anyone: `lan joinable`, `anyone closed friends`, or
/// `unset closed` while no level was ever chosen (an older build's single word, `closed`, `lan` or `internet`, still
/// reads: closed is LAN and VPN, not joinable; and an older build reads the first two words of this one's).
pub const CARRIED_FILE: &str = "who-may-join.txt";

/// The network level a new domain starts at while its player never chose one (the user, 2026-12-22: "Start as
/// "Anyone"", and, having seen what a stranger who joins can do, "we'll just allow it for now without restrictions").
/// The home has a level of its own ([`HomeReach`]).
pub const NEW_REACH: Reach = Reach::Anyone;

/// The home's own network level, which only its player's own choice there changes: `domain.toml`'s, kept by the home's
/// saver (`crate::home`). A choice made in another domain never reaches it, so a home whose Private is switched off
/// stays at LAN and VPN until its player opens the home itself to anyone (@design-reviewer).
pub type HomeReach = Arc<Mutex<Reach>>;

/// This machine's own choice of who may join the domains it opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    /// The network level, `None` while it never chose one.
    pub reach: Option<Reach>,
    pub joinable: bool,
    pub who: Who,
}

impl Default for Choice {
    fn default() -> Self {
        Choice { reach: None, joinable: true, who: Who::Anyone }
    }
}

/// This machine's own last choice, and the file it lives in: `None` until
/// [`load_carried`] (a test process never loads one, so nothing it sets carries over into another test's session).
static CARRIED: Mutex<Option<(Choice, std::path::PathBuf)>> = Mutex::new(None);

/// Load this machine's choice from `dir`'s [`CARRIED_FILE`] (the user's bug, 11-29:
/// the choice reset on every domain change). Without the file, or with text it can't read, it is joinable, with no
/// level chosen. From now on every change that applies is written back, and every session this machine opens takes it
/// ([`carry_over`]).
pub fn load_carried(dir: &std::path::Path) -> Choice {
    let path = dir.join(CARRIED_FILE);
    let v = read_carried(&path);
    *CARRIED.lock().unwrap_or_else(|e| e.into_inner()) = Some((v, path));
    v
}

/// The choice `path` holds (see [`CARRIED_FILE`]); joinable, with no level chosen, without the file or with text it
/// can't read.
fn read_carried(path: &std::path::Path) -> Choice {
    std::fs::read_to_string(path).ok().and_then(|t| parse_carried(&t)).unwrap_or_default()
}

/// The word [`CARRIED_FILE`] holds for a level never chosen.
const UNSET: &str = "unset";

/// `lan joinable`, `anyone closed friends`, `unset closed`; or an older build's single word. A third word it doesn't
/// know is read as the narrowest.
fn parse_carried(t: &str) -> Option<Choice> {
    let mut words = t.split_whitespace();
    let first = words.next()?;
    match words.next() {
        None => {
            let (reach, joinable) = Visibility::parse(first)?.split();
            Some(Choice { reach: Some(reach), joinable, ..Choice::default() })
        }
        Some(j) => {
            let joinable = match j.to_ascii_lowercase().as_str() {
                "joinable" => true,
                "closed" => false,
                _ => return None,
            };
            let reach = if first.eq_ignore_ascii_case(UNSET) { None } else { Some(Reach::parse(first)?) };
            let who = words.next().map_or(Who::Anyone, |w| Who::parse(w).unwrap_or(Who::Invited));
            Some(Choice { reach, joinable, who })
        }
    }
}

/// The text [`parse_carried`] reads.
fn carried_text(c: Choice) -> String {
    let joinable = if c.joinable { "joinable" } else { "closed" };
    let who = if c.who == Who::Anyone { String::new() } else { format!(" {}", c.who.as_str()) };
    format!("{} {joinable}{who}\n", c.reach.map_or(UNSET, Reach::as_str))
}

/// What a session this machine opens takes; `None` leaves the world's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Taken {
    reach: Option<Reach>,
    joinable: Option<bool>,
    who: Option<Who>,
}

impl Taken {
    /// Whether the carried choice of who may join changes the world's: only a domain open to anyone, as a new one is,
    /// takes it, so a carried choice never opens a domain wider.
    fn narrows(&self, now: AccessNow) -> bool {
        now.who == Who::Anyone && self.who.is_some_and(|w| w != Who::Anyone)
    }
}

/// See [`Taken`]: `chosen` is this machine's choice, if one was loaded, and `home` the home's own level when the
/// session is the home, which `chosen`'s level and who may join never touch.
fn taken(chosen: Option<Choice>, home: Option<Reach>) -> Taken {
    Taken {
        reach: home.or(chosen.map(|c| c.reach.unwrap_or(NEW_REACH))),
        joinable: chosen.map(|c| c.joinable),
        who: chosen.map(|c| c.who).filter(|_| home.is_none()),
    }
}

/// A change of the network level or joinable made here applied: in the `home` the level is the home's own, anywhere
/// else it is this machine's choice for the domains it opens.
fn chose(home: Option<&HomeReach>, reach: Option<Reach>, joinable: Option<bool>) {
    match (home, reach) {
        (Some(h), Some(r)) => *h.lock().unwrap_or_else(|e| e.into_inner()) = r,
        (None, Some(_)) => remember(|c| c.reach = reach),
        (_, None) => {}
    }
    if let Some(j) = joinable {
        remember(|c| c.joinable = j);
    }
}

/// This machine's carried choice, once [`load_carried`] ran.
pub fn carried() -> Option<Choice> {
    CARRIED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(v, _)| *v)
}

/// Remember a change that applied as this machine's choice, if a choice was loaded: in memory, and in its file (a
/// failed write is said and the choice still holds for this run).
fn remember(change: impl FnOnce(&mut Choice)) {
    let mut c = CARRIED.lock().unwrap_or_else(|e| e.into_inner());
    let Some((now, path)) = c.as_mut() else { return };
    let mut next = *now;
    change(&mut next);
    if *now == next {
        return;
    }
    *now = next;
    if let Err(e) = std::fs::write(&*path, carried_text(next)) {
        crate::err!(
            "address: this machine's choice of who may join (\"{}\") wasn't written to {}: {e}",
            carried_text(next).trim_end(),
            path.display()
        );
    }
}

/// A session this machine opened takes its carried choice (the user's bug, 11-29): one admin edit, as a press on the
/// dash would make, of the settings where the world's differ. On a thread of its own, for as long as the session runs
/// while this machine is behind. A world that has no Access row is left as it is, after [`ACCESS_RETRY`]. A home takes its
/// own network level ([`HomeReach`]). Nothing where there is nothing to take.
pub fn carry_over(access: &Arc<AccessEdit>) {
    access.opened.store(true, Ordering::Release);
    carry(access, taken(carried(), access.own_reach()));
}

/// [`carry_over`], taking `v`. A setting its player changes meanwhile is theirs.
fn carry(access: &Arc<AccessEdit>, v: Taken) {
    if v == Taken::default() {
        return;
    }
    let turn = access.turn(&[AccessField::Reach, AccessField::Joinable, AccessField::Who]);
    let access = access.clone();
    let spawned = std::thread::Builder::new().name("pe-access-carry".into()).spawn(move || {
        let end = Instant::now() + ACCESS_RETRY;
        loop {
            match access.read_row() {
                Some(Ok(now)) => {
                    if let Some(change) = carry_change(v, now) {
                        // The line names the network level, on its row, whenever the level is among the changes, else
                        // visibility.
                        let level = v.reach.filter(|r| *r != now.reach).map(|r| on_off(r == Reach::Lan));
                        let who = v.who.filter(|_| v.narrows(now)).map(Who::label);
                        let (field, what, pending) = match (level, who) {
                            (Some(l), _) => {
                                (AccessField::Reach, LAN_ONLY_ROW, format!("{LAN_ONLY_ROW}: turning it {l}…"))
                            }
                            (None, Some(w)) => (AccessField::Who, "Visibility", format!("Visibility: setting {w}…")),
                            (None, None) => {
                                let pending = "Who may join: taking this machine's choice…".to_string();
                                (AccessField::Joinable, "Who may join", pending)
                            }
                        };
                        access.ask(turn, change, field, pending, move |r| match (r, level, who) {
                            (Ok(took), Some(l), _) if took.contains(&AccessField::Reach) => {
                                format!("{LAN_ONLY_ROW}: {l} (this machine's choice)")
                            }
                            (Ok(took), _, Some(w)) if took.contains(&AccessField::Who) => {
                                format!("Visibility: {w} (this machine's choice)")
                            }
                            (Ok(_), ..) => "Who may join: this machine's choice".into(),
                            (Err(_), ..) => format!("{what}: stays as the world has it"),
                        });
                    }
                    return;
                }
                _ if access.has_ended() => return,
                Some(Err(e)) if Instant::now() >= end => {
                    return crate::err!("address: who may join stays as the world has it ({e})");
                }
                _ => std::thread::sleep(Duration::from_millis(200)),
            }
        }
    });
    if let Err(e) = spawned {
        crate::err!("address: the carried who-may-join didn't start ({e})");
    }
}

/// The edit [`carry_over`] makes: the network level and joinable it takes, each where the world's differs.
fn carry_change(v: Taken, now: AccessNow) -> Option<Change> {
    let who = v.who.filter(|_| v.narrows(now)).map(|w| (AccessField::Who, w.code()));
    let reach = v.reach.filter(|r| *r != now.reach).map(|r| (AccessField::Reach, r.code()));
    let joinable = v.joinable.filter(|j| *j != now.joinable).map(|j| (AccessField::Joinable, u32::from(j)));
    let values: Vec<_> = who.into_iter().chain(reach).chain(joinable).collect();
    (!values.is_empty()).then(|| Change { label: "Who may join: this machine's choice".into(), values })
}

/// A home setting `domain.toml` carries into the world ([`carry_browsable`]; a home's Private and invited list are
/// set by its genesis instead): its name for the log, how to read it from the world's access, and how to change it.
#[derive(Clone, Copy)]
struct Carried {
    name: &'static str,
    field: AccessField,
    read: fn(&AccessNow) -> bool,
    set: fn(&AccessEdit, Turn, bool),
}

const BROWSABLE: Carried =
    Carried { name: "browsable", field: AccessField::Browsable, read: |a| a.browsable, set: AccessEdit::ask_browsable };

/// (Q6) A home this machine opened takes its `domain.toml`'s browsable (`crate::home::Settings::browsable`): one admin
/// edit when the world's differs, on a thread of its own, as [`carry_over`]. `done` is set once the carry has ended,
/// with the world seen at `want`, or seen already there, or given up [`ACCESS_RETRY`] after the edit was answered (it
/// waits for as long as this machine is behind): the home's saver writes the world's value back only from then on, so a
/// save before the carry can't undo the file, and a change made any time after it is kept (@design-reviewer's M on
/// cf7a65e18). A change its player makes while the carry waits is theirs: the carry ends once that one is answered.
pub fn carry_browsable(access: &Arc<AccessEdit>, want: bool, done: Arc<AtomicBool>) {
    carry_within(BROWSABLE, access, want, done, ACCESS_RETRY);
}

/// [`carry_browsable`] (`what`), giving up after `limit` (a test's shorter one).
fn carry_within(what: Carried, access: &Arc<AccessEdit>, want: bool, done: Arc<AtomicBool>, limit: Duration) {
    let access = access.clone();
    let finish = done.clone();
    let name = what.name;
    let turn = access.turn(&[what.field]);
    let spawned = std::thread::Builder::new().name(format!("pe-{name}-carry")).spawn(move || {
        let mut end = Instant::now() + limit;
        let mine = turn.mine[0].1;
        let mut turn = Some(turn);
        loop {
            let (newest, waits) = access.newest(what.field);
            // Its player changed it meanwhile, and that was answered, or given up with the session: then the file's stays.
            if newest != mine && !waits {
                if access.has_ended() {
                    return;
                }
                break;
            }
            // The limit runs once the edit was answered: it may wait for as long as this machine is behind.
            if waits && (newest != mine || turn.is_none()) {
                end = Instant::now() + limit;
            }
            match access.read_row() {
                Some(Ok(now)) if (what.read)(&now) == want => break,
                // Not `finish`: the world never showed it, so the file's stays.
                _ if access.has_ended() => return,
                Some(Ok(_)) if newest == mine && turn.is_some() => {
                    if let Some(turn) = turn.take() {
                        (what.set)(&access, turn, want);
                    }
                }
                Some(Err(e)) if Instant::now() >= end => {
                    crate::err!("address: {name} stays as the world has it ({e})");
                    break;
                }
                Some(Ok(_)) if Instant::now() >= end => {
                    crate::err!("address: the home's {name} didn't take; the world's is kept from now on");
                    break;
                }
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        finish.store(true, Ordering::Release);
    });
    if let Err(e) = spawned {
        crate::err!("address: the home's {name} didn't carry over ({e})");
        done.store(true, Ordering::Release);
    }
}

/// The session's handle over `api`, as `member`, installed in place of any before.
pub fn install_access(api: Arc<dyn WorldApi>, member: MemberKey) -> Arc<AccessEdit> {
    let a = make_access(api, member, None);
    put_access(&a);
    a
}

/// The session's handle over `api`, as `member`, not installed: a domain connected in the background (B2). `home`: the
/// home's own network level, when the session is this machine's home.
pub fn make_access(api: Arc<dyn WorldApi>, member: MemberKey, home: Option<HomeReach>) -> Arc<AccessEdit> {
    Arc::new(AccessEdit {
        api,
        caller: crate::spawn::person(member),
        status: Arc::new(Mutex::new(AccessStatus::default())),
        read: Mutex::new(None),
        invited: Mutex::new(None),
        home,
        opened: AtomicBool::new(false),
        ranges: crate::genesis::states_parts(),
        ended: Arc::default(),
        turns: Arc::default(),
        asking: Arc::default(),
    })
}

/// Make `a` the installed handle: the domain this machine travelled to (B2).
pub fn put_access(a: &Arc<AccessEdit>) {
    *ACCESS.lock().unwrap_or_else(|e| e.into_inner()) = Some(a.clone());
}

/// Takes the installed handle out only if it is `mine` (as `spawn::uninstall_if`).
pub fn uninstall_access_if(mine: &Arc<AccessEdit>) {
    let mut slot = ACCESS.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, mine)) {
        *slot = None;
    }
}

/// The running session's handle, if it has a member.
pub fn access() -> Option<Arc<AccessEdit>> {
    ACCESS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The settings' change: `/World settings`' `Access.<field>` to each value, labelled `label`. `ranged`: whether it has a
/// `SimRange` already.
fn access_tx(label: &str, values: &[(AccessField, u32)], ranged: bool) -> Transaction {
    let set = |(f, v): &(AccessField, u32)| match f {
        AccessField::Range if !ranged => {
            json!({"op": "add", "id": crate::spawn::SETTINGS, "component": "SimRange", "fields": {"cells": v}})
        }
        _ => {
            let row = if *f == AccessField::Range { "SimRange" } else { "Access" };
            json!({"op": "set", "id": crate::spawn::SETTINGS, "field": format!("{row}.{}", f.name()), "value": v})
        }
    };
    let ops: Vec<_> = values.iter().map(set).collect();
    serde_json::from_value(json!({"label": label, "ops": ops})).expect("an access change is a transaction")
}

/// The old one-word change (`visibility closed|lan|internet`): joinable, and the network level unless Closed.
fn visibility_change(v: Visibility) -> Change {
    let (reach, joinable) = v.split();
    let reach = joinable.then_some((AccessField::Reach, reach.code()));
    let values = [(AccessField::Joinable, u32::from(joinable))].into_iter().chain(reach).collect();
    Change { label: format!("Who may join: {}", v.label()), values }
}

/// What a player reads for the network level, a switch (the user, 2026-12-22: "LAN toggle"): on is [`Reach::Lan`].
pub const LAN_ONLY_ROW: &str = "LAN and VPN only";

/// What a player reads for how far things move and are drawn ([`Distance`]).
pub const RANGE_ROW: &str = "How far things move and are drawn";

/// On or off, as the page and the console say it.
fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// (The Private item) The keys of an `Invited` row as pe-api shows it (`count`, then `keys` as member ids), the first
/// `count`; empty for anything else.
fn invited_of(row: Option<&serde_json::Value>) -> Vec<MemberKey> {
    let Some(row) = row else { return Vec::new() };
    let n = row["count"].as_u64().map_or(0, |n| n as usize).min(pe_world::components::MAX_INVITED);
    let keys = row["keys"].as_array().map(|a| a.as_slice()).unwrap_or_default();
    keys.iter()
        .take(n)
        .filter_map(|k| pe_seams::world_api::MemberId::parse(k.as_str()?))
        .map(|m| MemberKey(m.0))
        .collect()
}

/// The world's access settings now, with `ranges` also how far things move and are drawn; an error when it has no Access row, `None`
/// while pe-api answers no query.
fn access_row(api: &dyn WorldApi, caller: &Caller, ranges: bool) -> Option<Result<AccessNow, String>> {
    let fields = if ranges { &["Access", "SimRange"][..] } else { &["Access"] };
    let q: Query =
        serde_json::from_value(json!({"where": {"path": crate::spawn::SETTINGS}, "fields": fields})).expect("a query");
    let found = api.query(caller, &q).ok()?;
    let rows = serde_json::to_value(&found).ok().map(|v| v["objects"][0]["components"].clone());
    let range = rows.as_ref().and_then(|r| r["SimRange"]["cells"].as_u64()).and_then(|n| u32::try_from(n).ok());
    let row = rows.map(|r| r["Access"].clone());
    let field = |name: &str| row.as_ref().and_then(|a| a[name].as_u64()).and_then(|c| u32::try_from(c).ok());
    let (reach, who) = (field("reach").and_then(Reach::of_code), field("private").and_then(Who::of_code));
    Some(match (reach, field("joinable"), field("browsable"), who) {
        (Some(reach), Some(j @ 0..=1), Some(b @ 0..=1), Some(who)) => {
            Ok(AccessNow { reach, joinable: j == 1, browsable: b == 1, who, range })
        }
        _ => Err("this world has no Access row: nobody can join it".into()),
    })
}

impl AccessEdit {
    /// The world's access settings now, from pe-api; an error when the world has no Access row.
    pub fn read_now(&self) -> Result<AccessNow, String> {
        self.read_row().unwrap_or_else(|| Err("the world doesn't answer yet".into()))
    }

    /// [`access_row`] for this session.
    fn read_row(&self) -> Option<Result<AccessNow, String>> {
        access_row(&*self.api, &self.caller, self.ranges)
    }

    /// (The Private item) The domain's invited keys, from pe-api's `Invited` row on the settings object (empty without
    /// one), read again at most every [`ACCESS_READ_EVERY`].
    pub fn invited_cached(&self) -> Vec<MemberKey> {
        let mut r = self.invited.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, v)) = &*r
            && at.elapsed() < ACCESS_READ_EVERY
        {
            return v.clone();
        }
        let q: Query =
            serde_json::from_value(json!({"where": {"path": crate::spawn::SETTINGS}, "fields": ["Invited"]}))
                .expect("a query");
        let row = self
            .api
            .query(&self.caller, &q)
            .ok()
            .and_then(|r| serde_json::to_value(&r).ok())
            .map(|v| v["objects"][0]["components"]["Invited"].clone());
        let v = invited_of(row.as_ref());
        *r = Some((Instant::now(), v.clone()));
        v
    }

    /// The world's join setting now (Closed when not joinable), from pe-api; an error without an Access row.
    pub fn now(&self) -> Result<Visibility, String> {
        self.read_now().map(|a| a.visibility())
    }

    /// [`AccessEdit::read_now`], read again at most every [`ACCESS_READ_EVERY`] (the page asks each frame); `None`
    /// without an Access row.
    pub fn cached(&self) -> Option<AccessNow> {
        let mut r = self.read.lock().unwrap_or_else(|e| e.into_inner());
        match *r {
            Some((at, v)) if at.elapsed() < ACCESS_READ_EVERY => v,
            _ => {
                let v = self.read_now().ok();
                *r = Some((Instant::now(), v));
                v
            }
        }
    }

    /// The old one-word change (the console's `visibility closed|lan|internet`): joinable and the network level.
    pub fn set(&self, v: Visibility) {
        let (reach, joinable) = v.split();
        let home = self.home.clone();
        self.apply(
            visibility_change(v),
            AccessField::Joinable,
            format!("Who may join: setting {}…", v.label()),
            move |r| match r {
                Ok(took) => {
                    let took = |f| took.contains(&f);
                    chose(
                        home.as_ref(),
                        took(AccessField::Reach).then_some(reach),
                        took(AccessField::Joinable).then_some(joinable),
                    );
                    format!("Who may join: {} (every member takes it at this change's frame)", v.label())
                }
                Err(e) => refused("Who may join", e),
            },
        );
    }

    /// Whether players may join (an admin's edit; the network level stays).
    pub fn set_joinable(&self, on: bool) {
        let label = format!("Joinable: {}", on_off(on));
        let change = Change { label, values: vec![(AccessField::Joinable, u32::from(on))] };
        self.apply(change, AccessField::Joinable, format!("Joinable: turning it {}…", on_off(on)), move |r| match r {
            Ok(_) => {
                chose(None, None, Some(on));
                format!("Joinable: {} (every member takes it at this change's frame)", on_off(on))
            }
            Err(e) => refused("Joinable", e),
        });
    }

    /// How far joins and browsing reach (an admin's edit).
    pub fn set_reach(&self, reach: Reach) {
        let what = on_off(reach == Reach::Lan);
        let label = format!("{LAN_ONLY_ROW}: {what}");
        let change = Change { label, values: vec![(AccessField::Reach, reach.code())] };
        let home = self.home.clone();
        self.apply(change, AccessField::Reach, format!("{LAN_ONLY_ROW}: turning it {what}…"), move |r| match r {
            Ok(_) => {
                chose(home.as_ref(), Some(reach), None);
                format!("{LAN_ONLY_ROW}: {what} (every member takes it at this change's frame)")
            }
            Err(e) => refused(LAN_ONLY_ROW, e),
        });
    }

    /// (Q6) Change browsable: one pe-api edit (only an admin's is applied).
    pub fn set_browsable(&self, on: bool) {
        self.ask_browsable(self.turn(&[AccessField::Browsable]), on);
    }

    /// [`AccessEdit::set_browsable`] at `turn`'s place.
    fn ask_browsable(&self, turn: Turn, on: bool) {
        let what = on_off(on);
        let label = format!("Browsable: {what}");
        let change = Change { label, values: vec![(AccessField::Browsable, u32::from(on))] };
        self.ask(turn, change, AccessField::Browsable, format!("Browsable: turning it {what}…"), move |r| match r {
            Ok(_) => format!("Browsable: {what} (every member takes it at this change's frame)"),
            Err(e) => refused("Browsable", e),
        });
    }

    /// Whether who may join here, chosen by this machine's player, is their choice for the domains they open next. Not in
    /// the home, whose own is kept by its saver, nor in somebody else's domain: what suits that one would open their own
    /// next domain wider than they chose for theirs (@design-reviewer).
    fn keeps_who(&self) -> bool {
        self.home.is_none() && self.opened.load(Ordering::Acquire)
    }

    /// (The Private item) Change who may join or browse: one pe-api edit (only an admin's is applied). Invite only puts
    /// every member then on the invited list.
    pub fn set_who(&self, who: Who) {
        let (what, keeps) = (who.label(), self.keeps_who());
        let change = Change { label: format!("Visibility: {what}"), values: vec![(AccessField::Who, who.code())] };
        self.apply(change, AccessField::Who, format!("Visibility: setting {what}…"), move |r| match r {
            Ok(_) => {
                if keeps {
                    remember(|c| c.who = who);
                }
                format!("Visibility: {what} (every member takes it at this change's frame)")
            }
            Err(e) => refused("Visibility", e),
        });
    }

    /// (Regions) Change how far things move and are drawn, for everybody in the domain (an admin's edit). In a domain that is all there
    /// "everything" changes nothing.
    pub fn set_range(&self, to: Distance) {
        let now = self.cached().map(|a| a.range.unwrap_or(0));
        if !self.ranges || (now, to) == (Some(0), Distance::Everything) {
            return;
        }
        let what = to.label();
        let change = Change { label: format!("{RANGE_ROW}: {what}"), values: vec![(AccessField::Range, to.cells())] };
        self.apply(change, AccessField::Range, format!("Setting {what}…"), move |r| match r {
            Ok(_) => format!("{RANGE_ROW}: {what} (every member takes it at this change's frame)"),
            Err(e) => refused(RANGE_ROW, e),
        });
    }

    /// Whether this game has domains that aren't there whole for everybody, so that the menu asks how far.
    pub fn has_ranges(&self) -> bool {
        self.ranges
    }

    /// The session ended: a change that still waits to be taken is given up, and its thread ends. An ended session answers
    /// "not ready" for good.
    pub fn end(&self) {
        self.ended.store(true, Ordering::Release);
    }

    fn has_ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    /// The place of a change of `fields` that begins now: the newest of each.
    fn turn(&self, fields: &[AccessField]) -> Turn {
        let mut t = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        let mut take = |f: &AccessField| {
            let newest = &mut t.0[*f as usize];
            *newest = (newest.0 + 1, true);
            (*f, newest.0)
        };
        Turn { turns: self.turns.clone(), mine: fields.iter().map(&mut take).collect() }
    }

    /// The number of `f`'s newest change, and whether it still waits to be taken.
    fn newest(&self, f: AccessField) -> (u64, bool) {
        self.turns.lock().unwrap_or_else(|e| e.into_inner()).0[f as usize]
    }

    /// [`AccessEdit::ask`] for a change made now.
    fn apply(
        &self,
        change: Change,
        field: AccessField,
        pending: String,
        said: impl FnOnce(Result<Vec<AccessField>, Option<RefusalCode>>) -> String + Send + 'static,
    ) {
        let fields: Vec<AccessField> = change.values.iter().map(|(f, _)| *f).collect();
        self.ask(self.turn(&fields), change, field, pending, said);
    }

    /// Applies `change` on a thread of its own, asked again while pe-api answers not ready or rate limited, until the
    /// session ends: a machine may be behind for a long time. A setting changed again meanwhile is left to the newer
    /// change. `field`'s line on the page says `pending`, then what `said` makes of the outcome (the settings it took).
    fn ask(
        &self,
        turn: Turn,
        change: Change,
        field: AccessField,
        pending: String,
        said: impl FnOnce(Result<Vec<AccessField>, Option<RefusalCode>>) -> String + Send + 'static,
    ) {
        let (api, caller, status, ended, asking) =
            (self.api.clone(), self.caller.clone(), self.status.clone(), self.ended.clone(), self.asking.clone());
        let ranges = self.ranges;
        {
            let mut s = status.lock().unwrap_or_else(|e| e.into_inner());
            if turn.holds(field) {
                *s.slot(field) = Some(pending);
            }
        }
        let spawned = std::thread::Builder::new().name("pe-access".into()).spawn(move || {
            let mut sent = false;
            let (outcome, took) = loop {
                let one = asking.lock().unwrap_or_else(|e| e.into_inner());
                let left: Vec<_> = change.values.iter().copied().filter(|(f, _)| turn.holds(*f)).collect();
                if left.is_empty() {
                    return;
                }
                let took = || left.iter().map(|(f, _)| *f).collect::<Vec<_>>();
                let shown = || {
                    let all = |now: AccessNow| left.iter().all(|(f, v)| f.code(&now) == *v);
                    matches!(access_row(&*api, &caller, ranges), Some(Ok(now)) if all(now))
                };
                let ranged = ranges
                    && left.iter().any(|(f, _)| *f == AccessField::Range)
                    && matches!(access_row(&*api, &caller, ranges), Some(Ok(now)) if now.range.is_some());
                // Sent before, and shown late: sent again, it could undo what another admin changes next.
                if sent && shown() {
                    break (Ok(()), took());
                }
                let r = api.apply(&caller, access_tx(&change.label, &left, ranged), &ApplyOpts::default());
                drop(one);
                match &r {
                    Ok(o)
                        if o.refusal
                            .as_ref()
                            .is_some_and(|f| matches!(f.code, RefusalCode::NotReady | RefusalCode::RateLimited)) => {}
                    // Sent, and this machine is too slow to know yet what came of it: the world shows it, or it is
                    // asked for again.
                    Ok(o) if matches!(o.status, Status::Queued | Status::Dropped | Status::Unknown) => {
                        sent = true;
                        let end = Instant::now() + ACCESS_RETRY;
                        let seen = loop {
                            if shown() {
                                break true;
                            }
                            if Instant::now() >= end || ended.load(Ordering::Acquire) {
                                break false;
                            }
                            std::thread::sleep(Duration::from_millis(200));
                        };
                        if seen {
                            break (Ok(()), took());
                        }
                    }
                    Ok(o) if matches!(o.status, Status::Accepted | Status::Settled) => break (Ok(()), took()),
                    Ok(o) => break (Err(o.refusal.as_ref().map(|f| f.code)), took()),
                    Err(_) => break (Err(None), took()),
                }
                if ended.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            };
            // What was changed again meanwhile is the newer change's to remember and to say.
            let took: Vec<_> = took.into_iter().filter(|f| turn.holds(*f)).collect();
            let Some(&first) = took.first() else { return };
            let at = if took.contains(&field) { field } else { first };
            // How far things move and are drawn says itself what it is, and how it goes.
            let says_itself = at == AccessField::Range && outcome.is_ok();
            let line = said(outcome.map(|()| took));
            crate::out!("address: {line}");
            let mut s = status.lock().unwrap_or_else(|e| e.into_inner());
            if turn.holds(at) {
                *s.slot(at) = (!says_itself).then_some(line);
            }
        });
        *self.read.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Err(e) = spawned {
            crate::err!("address: the access change didn't start ({e})");
        }
    }

    /// The home's own network level, which it opens at next time ([`HomeReach`]); `None` in any other session.
    pub fn own_reach(&self) -> Option<Reach> {
        self.home.as_ref().map(|h| *h.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Each setting's last change's result.
    pub fn status(&self) -> AccessStatus {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The console's `visibility` (the settings now), `visibility closed|lan|internet` (the old one-word change),
    /// `visibility invited|friends|anyone`, `visibility lan on|off`, `visibility joinable on|off` and
    /// `visibility browsable on|off`. Older words still work: `network lan|anyone`, and `private on|off`, which is
    /// invited or anyone.
    pub fn on_command(&self, args: &str) -> Result<String, String> {
        const USAGE: &str = "say invited, friends, anyone, `lan on|off`, `joinable on|off`, `browsable on|off`, closed, lan or internet";
        let words: Vec<&str> = args.split_whitespace().collect();
        let on = |w: &str| match w.to_ascii_lowercase().as_str() {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        };
        match words.as_slice() {
            [] => self.read_now().map(|a| {
                format!(
                    "visibility: {}, {LAN_ONLY_ROW}: {}, joinable: {}, browsable: {} (`visibility \
                     invited|friends|anyone`, `visibility lan on|off`, `visibility joinable on|off`, `visibility \
                     browsable on|off`)",
                    a.who.label(),
                    on_off(a.reach == Reach::Lan),
                    on_off(a.joinable),
                    on_off(a.browsable)
                )
            }),
            ["joinable", w] => on(w)
                .map(|j| self.set_joinable(j))
                .map(|()| format!("joinable {w}: queued"))
                .ok_or_else(|| USAGE.into()),
            ["browsable", w] => on(w)
                .map(|b| self.set_browsable(b))
                .map(|()| format!("browsable {w}: queued"))
                .ok_or_else(|| USAGE.into()),
            ["private", w] => on(w)
                .map(|p| self.set_who(if p { Who::Invited } else { Who::Anyone }))
                .map(|()| format!("private {w}: queued"))
                .ok_or_else(|| USAGE.into()),
            ["lan", w] => on(w)
                .map(|l| self.set_reach(if l { Reach::Lan } else { Reach::Anyone }))
                .map(|()| format!("lan {w}: queued"))
                .ok_or_else(|| USAGE.into()),
            ["network", w] => Reach::parse(w)
                .map(|r| self.set_reach(r))
                .map(|()| format!("network {w}: queued"))
                .ok_or_else(|| USAGE.into()),
            [w] if Who::parse(w).is_some() => {
                let who = Who::parse(w).unwrap_or_default();
                self.set_who(who);
                Ok(format!("visibility {}: queued", who.as_str()))
            }
            [w] => {
                let v = Visibility::parse(w).ok_or_else(|| format!("`visibility {w}`: {USAGE}"))?;
                self.set(v);
                Ok(format!("visibility {}: queued", v.as_str()))
            }
            _ => Err(format!("`visibility {}`: {USAGE}", args.trim())),
        }
    }
}

/// A refused change's line: an admin's only, or why.
fn refused(what: &str, e: Option<RefusalCode>) -> String {
    match e {
        Some(RefusalCode::NotPermitted) => format!("{what}: only an admin can change it"),
        Some(code) => format!("{what}: refused ({code:?})"),
        None => format!("{what}: not changed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, UdpSocket};

    fn facts(v: Visibility, members: Vec<MemberKey>) -> Facts {
        let reach = v.split().0;
        Facts { visibility: v, reach, browsable: false, admins: members.clone(), members, epoch: 0 }
    }

    fn opener() -> (Opener, MemberKey) {
        let seed = [3; 32];
        let me = MemberKey(Identity::from_seed(&seed).public());
        (Opener::new(seed, me, LineId::origin(), "Sam's domain".into()), me)
    }

    fn s(n: i64) -> HostTime {
        HostTime(n * 1_000_000_000)
    }

    use pe_seams::world_api::{ApiError, Outcome};
    use std::sync::atomic::AtomicUsize;

    const ME: MemberKey = MemberKey([1; 32]);

    /// A world with those access settings, read through a real port. No simulation runs behind it, so it refuses every
    /// change as not ready.
    fn plane(access: AccessNow) -> Arc<dyn WorldApi> {
        let line = LineId(pe_seams::Hash([7; 32]));
        let mut w = pe_world::preset::plane_on(line, 5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN);
        w.set_member(ME, pe_world::perm::EDITOR | pe_world::perm::ADMIN);
        let snap = w.snapshot(pe_seams::Frame(0));
        let id = snap.roots().into_iter().find(|r| snap.name(*r).as_deref() == Some("World settings"));
        let mut a = w.access().expect("the plane's Access row");
        (a.reach, a.joinable, a.browsable) = (access.reach.code(), access.joinable.into(), access.browsable.into());
        w.set_access(id.expect("World settings"), a).expect("set");
        w.set_frame(pe_seams::Frame(4));
        let facts =
            crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(ME) };
        crate::api::Ports::new(w.snapshot(pe_seams::Frame(4)), facts, || {}).api()
    }

    const NEW: AccessNow =
        AccessNow { reach: Reach::Lan, joinable: true, browsable: false, who: Who::Anyone, range: None };

    /// A session: it refuses changes as not ready until it is `ready`; then it answers each with `status`, and its world
    /// shows it if it `takes` it.
    struct Stub {
        off: Arc<dyn WorldApi>,
        now: Mutex<AccessNow>,
        /// It answers no query yet.
        silent: AtomicBool,
        ready: AtomicBool,
        status: Status,
        takes: AtomicBool,
        applied: AtomicUsize,
        /// Each value it was asked for once ready, in order.
        asked: Mutex<Vec<(String, u64)>>,
    }

    impl Stub {
        fn new(now: AccessNow, ready: bool, status: Status, takes: bool) -> Arc<Stub> {
            Arc::new(Stub {
                off: plane(NEW),
                now: Mutex::new(now),
                silent: AtomicBool::new(false),
                ready: AtomicBool::new(ready),
                status,
                takes: AtomicBool::new(takes),
                applied: AtomicUsize::new(0),
                asked: Mutex::default(),
            })
        }

        fn asked(&self) -> Vec<(String, u64)> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl WorldApi for Stub {
        fn session(&self, c: &Caller) -> pe_seams::world_api::SessionInfo {
            self.off.session(c)
        }
        fn schema(
            &self,
            c: &Caller,
            q: &pe_seams::world_api::SchemaQuery,
        ) -> Result<pe_seams::world_api::Schema, ApiError> {
            self.off.schema(c, q)
        }
        fn query(&self, c: &Caller, q: &Query) -> Result<pe_seams::world_api::QueryResult, ApiError> {
            if self.silent.load(Ordering::SeqCst) {
                return Err(ApiError::new(pe_seams::world_api::ErrorCode::Unavailable, "not yet"));
            }
            let now = *self.now.lock().unwrap();
            plane(now).query(c, q)
        }
        fn apply(&self, c: &Caller, tx: Transaction, opts: &ApplyOpts) -> Result<Outcome, ApiError> {
            if !self.ready.load(Ordering::SeqCst) {
                return self.off.apply(c, tx, opts);
            }
            self.applied.fetch_add(1, Ordering::SeqCst);
            let v = serde_json::to_value(&tx).unwrap();
            for o in v["ops"].as_array().unwrap() {
                let (field, value) = (o["field"].as_str().unwrap().to_string(), o["value"].as_u64().unwrap());
                if self.takes.load(Ordering::SeqCst) {
                    let mut now = self.now.lock().unwrap();
                    match field.as_str() {
                        "Access.reach" => now.reach = Reach::of_code(value as u32).unwrap(),
                        "Access.joinable" => now.joinable = value == 1,
                        "Access.browsable" => now.browsable = value == 1,
                        _ => {}
                    }
                }
                self.asked.lock().unwrap().push((field, value));
            }
            let dry = ApplyOpts { mode: pe_seams::world_api::Mode::DryRun, ..Default::default() };
            let o = self.off.apply(c, tx, &dry)?;
            Ok(Outcome { status: self.status, dry_run: false, ..o })
        }
        fn watch(
            &self,
            c: &Caller,
            f: &pe_seams::world_api::Filter,
            cursor: Option<&pe_seams::world_api::Cursor>,
            wait: Duration,
        ) -> Result<pe_seams::world_api::Changes, ApiError> {
            self.off.watch(c, f, cursor, wait)
        }
        fn history(
            &self,
            c: &Caller,
            q: &pe_seams::world_api::HistoryQuery,
        ) -> Result<pe_seams::world_api::History, ApiError> {
            self.off.history(c, q)
        }
        fn revert(&self, c: &Caller, change: pe_seams::world_api::TxId, opts: &ApplyOpts) -> Result<Outcome, ApiError> {
            self.off.revert(c, change, opts)
        }
        fn capture(
            &self,
            c: &Caller,
            r: &pe_seams::world_api::CaptureRequest,
            deadline: Instant,
        ) -> Result<pe_seams::world_api::Capture, ApiError> {
            self.off.capture(c, r, deadline)
        }
        fn code_check(
            &self,
            c: &Caller,
            r: &pe_seams::world_api::CodeCheck,
        ) -> Result<pe_seams::world_api::Diagnostics, ApiError> {
            self.off.code_check(c, r)
        }
    }

    fn waits(access: &AccessEdit, f: AccessField) -> bool {
        access.newest(f).1
    }

    fn within(d: Duration, f: impl Fn() -> bool) -> bool {
        let end = Instant::now() + d;
        while !f() {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// A machine that is behind when it opens a domain may stay behind for longer than a few seconds: the domain takes its
    /// player's choice all the same, once it can. Red before: given up after 10 s, the domain stayed at LAN and VPN, and only
    /// a line said so.
    #[test]
    fn a_new_domain_takes_its_player_s_choice_however_long_the_machine_is_behind() {
        let stub = Stub::new(NEW, false, Status::Accepted, true);
        let access = make_access(stub.clone(), ME, None);
        carry(&access, Taken { reach: Some(Reach::Anyone), joinable: Some(true), who: None });
        std::thread::sleep(ACCESS_RETRY + Duration::from_secs(3));
        assert_eq!(access.status().reach.as_deref(), Some("LAN and VPN only: turning it off…"), "it says so");
        stub.ready.store(true, Ordering::SeqCst);
        assert!(within(Duration::from_secs(20), || access.read_now().is_ok_and(|a| a.reach == Reach::Anyone)));
        assert!(within(Duration::from_secs(5), || !waits(&access, AccessField::Reach)));
        assert_eq!(access.status().reach.as_deref(), Some("LAN and VPN only: off (this machine's choice)"));
        assert_eq!(stub.asked(), [("Access.reach".to_string(), u64::from(Reach::Anyone.code()))], "asked for once");
    }

    /// While changes wait, a setting's newest one counts: the player who picks LAN and VPN in a domain that hasn't taken
    /// Anyone yet never gets Anyone afterwards. What nobody changed again is still taken.
    #[test]
    fn a_later_choice_takes_the_place_of_one_that_still_waits() {
        let stub = Stub::new(NEW, false, Status::Accepted, true);
        let access = make_access(stub.clone(), ME, None);
        carry(&access, Taken { reach: Some(Reach::Anyone), joinable: Some(false), who: None });
        access.set_browsable(true);
        std::thread::sleep(Duration::from_millis(1_500));
        access.set_reach(Reach::Anyone);
        access.set_reach(Reach::Lan);
        access.set_browsable(false);
        stub.ready.store(true, Ordering::SeqCst);
        let fields = [AccessField::Reach, AccessField::Joinable, AccessField::Browsable];
        assert!(
            within(Duration::from_secs(20), || !fields.iter().any(|f| waits(&access, *f))),
            "{:?}",
            access.status()
        );
        let mut asked = stub.asked();
        asked.sort();
        let want = [("Access.browsable", 0), ("Access.joinable", 0), ("Access.reach", Reach::Lan.code())];
        assert_eq!(asked, want.map(|(f, v)| (f.to_string(), u64::from(v))));
        assert!(access.status().reach.is_some_and(|l| l.starts_with("LAN and VPN only: on")), "{:?}", access.status());
    }

    /// A change this machine is too slow to hear about within pe-api's wait isn't lost to its player: the world shows it, or
    /// it is asked for again.
    #[test]
    fn a_change_whose_outcome_isn_t_known_yet_is_followed_until_the_world_shows_it() {
        let stub = Stub::new(NEW, true, Status::Queued, false);
        let access = make_access(stub.clone(), ME, None);
        access.set_reach(Reach::Anyone);
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(access.status().reach.as_deref(), Some("LAN and VPN only: turning it off…"));
        stub.takes.store(true, Ordering::SeqCst);
        assert!(within(ACCESS_RETRY + Duration::from_secs(10), || !waits(&access, AccessField::Reach)));
        assert!(
            access.status().reach.is_some_and(|l| l.starts_with("LAN and VPN only: off (")),
            "{:?}",
            access.status()
        );
        assert_eq!(stub.applied.load(Ordering::SeqCst), 2, "sent again once");
    }

    /// A change that was sent and shown late isn't sent a second time: by then another admin may have changed the setting.
    /// Red before: it was sent again as soon as the session took changes.
    #[test]
    fn a_change_the_world_showed_late_is_not_sent_again() {
        let stub = Stub::new(NEW, true, Status::Queued, false);
        let access = make_access(stub.clone(), ME, None);
        access.set_reach(Reach::Anyone);
        assert!(within(Duration::from_secs(5), || stub.applied.load(Ordering::SeqCst) == 1));
        // Behind for longer than the change is followed, and then the world shows it.
        stub.ready.store(false, Ordering::SeqCst);
        std::thread::sleep(ACCESS_RETRY + Duration::from_secs(2));
        assert!(waits(&access, AccessField::Reach));
        stub.now.lock().unwrap().reach = Reach::Anyone;
        assert!(within(Duration::from_secs(10), || !waits(&access, AccessField::Reach)), "seen while still behind");
        assert!(
            access.status().reach.is_some_and(|l| l.starts_with("LAN and VPN only: off (")),
            "{:?}",
            access.status()
        );
        assert_eq!(stub.applied.load(Ordering::SeqCst), 1, "sent once");
    }

    /// What its player changes before the home's carry first reads the world is theirs, not the file's older value, and the
    /// carry says done as soon as that change is answered. Red before: the carry took its place at that first read, after
    /// the player's.
    #[test]
    fn a_choice_made_before_the_home_s_carry_reads_the_world_is_kept() {
        let stub = Stub::new(NEW, false, Status::Accepted, true);
        stub.silent.store(true, Ordering::SeqCst);
        let access = make_access(stub.clone(), ME, None);
        let done = Arc::new(AtomicBool::new(false));
        carry_within(BROWSABLE, &access, true, done.clone(), Duration::from_secs(60));
        access.set_browsable(false);
        stub.silent.store(false, Ordering::SeqCst);
        std::thread::sleep(Duration::from_secs(1));
        assert!(!done.load(Ordering::Acquire), "not while the player's change waits");
        stub.ready.store(true, Ordering::SeqCst);
        assert!(within(Duration::from_secs(20), || done.load(Ordering::Acquire)), "well before the limit");
        assert_eq!(stub.asked(), [("Access.browsable".to_string(), 0)], "only the player's");
    }

    /// (Q6; @design-reviewer's L1 on slice 1) The home's browsable carry ends on each of its exits, and only then says
    /// so (`done`), which is when the saver may write the world's value back: seen already there (no edit), the edit
    /// taken and seen, or given up at its time limit while the world never takes it. While the machine is behind, the
    /// limit doesn't count.
    #[test]
    fn the_home_s_browsable_carry_says_done_on_each_exit_and_only_then() {
        let run = |already: bool, takes: bool, ready_after: Duration, limit: Duration| {
            let stub =
                Stub::new(AccessNow { browsable: already, ..NEW }, ready_after.is_zero(), Status::Accepted, takes);
            let access = make_access(stub.clone(), ME, None);
            let done = Arc::new(AtomicBool::new(false));
            let t0 = Instant::now();
            carry_within(BROWSABLE, &access, true, done.clone(), limit);
            while !done.load(Ordering::Acquire) && t0.elapsed() < Duration::from_secs(10) {
                if t0.elapsed() >= ready_after {
                    stub.ready.store(true, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            (done.load(Ordering::Acquire), stub.applied.load(Ordering::SeqCst), t0.elapsed(), stub)
        };
        let on = |s: &Stub| s.now.lock().unwrap().browsable;
        // Already there: done at once, no edit.
        let (done, applied, took, _) = run(true, true, Duration::ZERO, Duration::from_secs(5));
        assert!(done && applied == 0 && took < Duration::from_secs(2), "{done} {applied} {took:?}");
        // The edit taken: one edit, done once the world is seen browsable.
        let (done, applied, took, stub) = run(false, true, Duration::ZERO, Duration::from_secs(5));
        assert!(done && applied == 1 && took < Duration::from_secs(3), "{done} {applied} {took:?}");
        assert!(on(&stub));
        // Never taken: one edit, done only at the time limit, not before.
        let (done, applied, took, stub) = run(false, false, Duration::ZERO, Duration::from_secs(1));
        assert!(done && applied == 1, "{done} {applied}");
        assert!(took >= Duration::from_secs(1), "not before the limit: {took:?}");
        assert!(!on(&stub));
        // Behind for longer than the limit: not done until the edit is taken.
        let (done, applied, took, stub) = run(false, true, Duration::from_secs(3), Duration::from_secs(1));
        assert!(done && applied == 1 && took >= Duration::from_secs(3), "{done} {applied} {took:?}");
        assert!(on(&stub));
    }

    /// A change that waits for a session to take changes is given up when that session ends, and its thread ends with it.
    /// Red before: the ended session was asked for the rest of 10 s, so twenty new sessions in a row left up to that many
    /// threads (tests/sessions.rs).
    #[test]
    fn an_access_change_still_waiting_ends_with_its_session() {
        let access = make_access(plane(NEW), ME, None);
        // The change's thread holds the status it reports in.
        let waits = || Arc::strong_count(&access.status) > 1;
        access.set_reach(Reach::Anyone);
        std::thread::sleep(Duration::from_millis(1_500));
        assert!(waits(), "it is asked again while the session isn't ready");
        access.end();
        let end = Instant::now() + Duration::from_secs(4);
        while waits() {
            assert!(Instant::now() < end, "the ended session's change is still being asked");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_carried_choice_reads_back_and_is_applied_only_where_it_differs() {
        let dir = std::env::temp_dir().join(format!("pe-app-carried-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CARRIED_FILE);
        let c = |reach, joinable| Choice { reach, joinable, ..Choice::default() };
        assert_eq!(read_carried(&path), c(None, true), "no file: joinable by anyone, no level chosen");
        // An older build's single word.
        std::fs::write(&path, "internet\n").unwrap();
        assert_eq!(read_carried(&path), c(Some(Reach::Anyone), true));
        std::fs::write(&path, "closed").unwrap();
        assert_eq!(read_carried(&path), c(Some(Reach::Lan), false), "closed is LAN and VPN, not joinable");
        std::fs::write(&path, "invite").unwrap();
        assert_eq!(read_carried(&path), c(None, true), "the old text form names no level now");
        // This build's words, written as it reads them; the third only unless it is anyone, as before there was one.
        for v in [(Some(Reach::Anyone), false), (Some(Reach::Lan), true), (Some(Reach::Anyone), true), (None, false)] {
            for who in Who::ALL {
                let v = Choice { who, ..c(v.0, v.1) };
                let text = carried_text(v);
                std::fs::write(&path, &text).unwrap();
                assert_eq!(
                    (read_carried(&path), text.split_whitespace().count()),
                    (v, 2 + usize::from(who != Who::Anyone))
                );
            }
        }
        std::fs::write(&path, "anyone maybe").unwrap();
        assert_eq!(read_carried(&path), c(None, true));
        std::fs::write(&path, "anyone joinable everybody").unwrap();
        assert_eq!(read_carried(&path).who, Who::Invited, "a word it doesn't know opens nothing");
        let _ = std::fs::remove_dir_all(dir);
        // The session's first edit: only the settings where the world's differ.
        let world = AccessNow { reach: Reach::Lan, joinable: true, browsable: false, who: Who::Anyone, range: None };
        let ops = |reach, joinable, who, w| carry_change(Taken { reach, joinable, who }, w).map(|c| c.values.len());
        assert_eq!(ops(Some(Reach::Anyone), Some(true), None, world), Some(1));
        assert_eq!(ops(Some(Reach::Anyone), Some(false), None, world), Some(2));
        assert_eq!(ops(Some(Reach::Lan), Some(true), None, world), None);
        assert_eq!(ops(None, None, None, world), None, "nothing to take: the world's stays");
        assert_eq!(ops(Some(Reach::Anyone), Some(false), Some(Who::Friends), world), Some(3));
        // Who may join only ever narrows: a domain that isn't open to anyone keeps its own.
        for (who, now, takes) in [
            (Who::Friends, Who::Anyone, true),
            (Who::Invited, Who::Anyone, true),
            (Who::Anyone, Who::Anyone, false),
            (Who::Anyone, Who::Friends, false),
            (Who::Friends, Who::Invited, false),
        ] {
            let got = ops(None, None, Some(who), AccessNow { who: now, ..world });
            assert_eq!(got.is_some(), takes, "{who:?} into {now:?}");
        }
    }

    /// (@design-reviewer) The home never takes a network level chosen for another domain: only its own, which its
    /// player chose there. So a home whose Private is switched off stays at LAN and VPN. Nor does it take who may join
    /// (@coordinator-opus, 2026-12-23), which a new domain does. Joinable carries over as before.
    /// Red before: the home took this machine's last choice, Anyone.
    #[test]
    fn a_new_domain_starts_at_anyone_and_a_home_keeps_its_own_network_level() {
        let c = |reach, joinable| Choice { reach, joinable, who: Who::Friends };
        let elsewhere =
            [None, Some(c(None, true)), Some(c(Some(Reach::Lan), true)), Some(c(Some(Reach::Anyone), true))];
        for chosen in elsewhere {
            for own in [Reach::Lan, Reach::Anyone] {
                let t = taken(chosen, Some(own));
                assert_eq!((t.reach, t.who), (Some(own), None), "its own choice holds: {chosen:?}");
            }
        }
        let t = |reach, joinable, who| Taken { reach: Some(reach), joinable: Some(joinable), who };
        assert_eq!(taken(Some(c(Some(Reach::Anyone), false)), Some(Reach::Lan)), t(Reach::Lan, false, None));
        // Another domain takes this machine's choice, or the start of a new one; with none loaded, the world's stays.
        assert_eq!(taken(Some(c(Some(Reach::Anyone), true)), None), t(Reach::Anyone, true, Some(Who::Friends)));
        assert_eq!(taken(Some(c(None, true)), None), t(NEW_REACH, true, Some(Who::Friends)));
        assert_eq!(taken(None, None), Taken::default());
        // A new domain is open to anyone until its player chooses otherwise, and a choice of LAN and VPN holds.
        let world = AccessNow { reach: Reach::Lan, joinable: true, browsable: false, who: Who::Anyone, range: None };
        let reach = |chosen| {
            let change = carry_change(taken(Some(chosen), None), world)?;
            let v = serde_json::to_value(access_tx(&change.label, &change.values, false)).expect("json");
            let op = v["ops"].as_array()?.iter().find(|o| o["field"] == "Access.reach")?.clone();
            Reach::of_code(u32::try_from(op["value"].as_u64()?).ok()?)
        };
        assert_eq!((reach(c(None, true)), reach(c(None, false))), (Some(Reach::Anyone), Some(Reach::Anyone)));
        assert_eq!(reach(c(Some(Reach::Lan), true)), None, "the world's LAN and VPN stays");
        // A level chosen in the home is the home's own.
        let home: HomeReach = Arc::new(Mutex::new(Reach::Lan));
        chose(Some(&home), Some(Reach::Anyone), None);
        assert_eq!(*home.lock().unwrap(), Reach::Anyone);
        assert_eq!(carried(), None, "and no other domain's");
    }

    /// (Friends; @design-reviewer) Who may join is this player's choice for their next domain only where they chose it in a
    /// domain they opened: not in one they joined, and not in their home, which keeps its own.
    #[test]
    fn who_may_join_is_kept_for_the_next_domain_only_from_one_opened_here() {
        let joined = make_access(plane(NEW), ME, None);
        assert!(!joined.keeps_who(), "somebody else's domain");
        let opened = make_access(plane(NEW), ME, None);
        carry_over(&opened);
        assert!(opened.keeps_who(), "one opened here");
        let home = make_access(plane(NEW), ME, Some(Arc::new(Mutex::new(Reach::Lan))));
        carry_over(&home);
        assert!(!home.keeps_who(), "the home");
    }

    /// (Q6) A domain that isn't joinable but is browsable answers with a card that carries nothing a join could use:
    /// its label, line and key, browsable, at its reach's level; it takes no ticket. A joinable browsable world's card
    /// says browsable too; one neither joinable nor browsable clears its card (the user's 12-16 ruling).
    #[test]
    fn a_browsable_world_that_isn_t_joinable_answers_with_no_join_in_its_card() {
        let (mut o, me) = opener();
        let browsable = |v| Facts { browsable: true, ..facts(v, vec![me]) };
        let card = |o: &Opener| o.card.as_ref().map(|(b, v)| (StatusCard::verify(b).unwrap(), *v));
        assert!(matches!(o.tick(s(0), 1_000, browsable(Visibility::Closed)), Some(Some(_))));
        let (c, vis) = card(&o).expect("the card of a domain that isn't joinable");
        assert_eq!((vis, o.card_visibility()), (CardVisibility::Lan, Some(CardVisibility::Lan)), "its reach's level");
        assert_eq!(
            (c.visibility, c.browsable, c.pin, c.ticket, c.ticket_expiry_unix_s),
            (CardVisibility::Lan, true, None, [0; 8], 0)
        );
        assert_eq!((c.players, c.max_players, c.admins.len(), c.present), (0, 0, 0, None));
        assert_eq!((c.label.as_str(), c.line, MemberKey(c.key)), ("Sam's domain", Some(LineId::origin().0.0), me));
        assert_eq!(not_joinable(&c, 1_000), Some(NOT_OPEN.into()), "a join is refused before it dials");
        assert!(!o.takes(&[0; 8], 1_000) && !o.takes(&c.ticket, 1_000), "no ticket is taken");
        // Reaching anyone, not joinable: the card goes to any source.
        let anyone = Facts { reach: Reach::Anyone, ..browsable(Visibility::Closed) };
        assert!(matches!(o.tick(s(1), 1_001, anyone), Some(Some(_))));
        assert_eq!(
            card(&o).map(|(c, v)| (c.visibility, v)),
            Some((CardVisibility::Internet, CardVisibility::Internet))
        );
        // Joinable and browsable: the full card, browsable.
        assert!(matches!(o.tick(s(2), 1_002, browsable(Visibility::Lan)), Some(Some(_))));
        let (c, vis) = card(&o).unwrap();
        assert_eq!((vis, c.browsable, c.players), (CardVisibility::Lan, true, 1));
        assert!(c.pin.is_some() && o.takes(&c.ticket, 1_002));
        // Neither joinable nor browsable: the card goes.
        assert_eq!(o.tick(s(3), 1_003, facts(Visibility::Closed, vec![me])), Some(None));
        assert_eq!((o.card_visibility(), o.card.is_none()), (None, true));
    }

    #[test]
    fn closed_sets_no_card_and_takes_no_ticket() {
        let (mut o, me) = opener();
        assert_eq!(o.tick(s(0), 1_000, facts(Visibility::Closed, vec![me])), None);
        assert!(!o.takes(&[1; 8], 1_000));
    }

    /// (One endpoint) What a card names (module doc, "Present at"): its own session's tag always, and the present
    /// session's tag when that is another session's and has a card; the present one's own card names none, and none
    /// is named while the present session is Closed. The present session's card goes into the presence, and a change
    /// of the present session is signed into a new card at the next tick.
    #[test]
    fn every_card_names_its_tag_and_where_the_player_is_present_while_that_session_has_a_card() {
        let presence = Arc::new(Presence::default());
        let card = |o: &mut Opener, t: i64, v: Visibility, me: MemberKey| {
            o.tick(s(t), 1_000 + t as u64, facts(v, vec![me]));
            o.card.as_ref().map(|(b, _)| StatusCard::verify(b).unwrap())
        };
        let named = |o: &mut Opener, t: i64, v: Visibility, me: MemberKey| card(o, t, v, me).map(|c| c.present);
        let (one, two) = ([1, 1, 1, 1], [2, 2, 2, 2]);
        let (mut first, me) = opener();
        first.set_presence(presence.clone(), one);
        let (mut later, _) = opener();
        later.set_presence(presence.clone(), two);
        presence.set(Some(one));
        let c = card(&mut first, 0, Visibility::Lan, me).unwrap();
        assert_eq!((c.tag, c.present), (one, None), "the present session's own card names its tag, and no other");
        assert!(presence.card().is_some(), "the present session's card is the presence's");
        assert_eq!(
            named(&mut later, 0, Visibility::Lan, me),
            Some(Some(one)),
            "a connected session names the present one"
        );
        // Travel to the other session: its card names none, and the first session's names it at its next tick.
        presence.set(Some(two));
        assert_eq!(presence.card(), None, "the new present session's card comes with its tick");
        assert_eq!(named(&mut later, 1, Visibility::Lan, me), Some(None));
        assert_eq!(presence.card().map(|(b, _)| StatusCard::verify(&b).unwrap().label), Some("Sam's domain".into()));
        assert_eq!(named(&mut first, 1, Visibility::Lan, me), Some(Some(two)));
        // The present session goes Closed: no card names it any more.
        assert_eq!(named(&mut later, 2, Visibility::Closed, me), None);
        assert_eq!(presence.card(), None);
        assert_eq!(named(&mut first, 2, Visibility::Lan, me), Some(None), "where the player is stays unsaid");
        // The present session ends: none is present.
        presence.set(Some(two));
        presence.ended(two);
        assert_eq!((presence.tag(), presence.card()), (None, None));
    }

    /// (Private, transport.md 6.10) A Private domain's card says so and answers no status query (`listed` false), and
    /// no other card of the machine names its tag while it is present. Switching Private on or off reissues the card
    /// at the next tick. The machine-wide ask answers every domain whose own settings admit the asker: a domain that
    /// isn't Private to any key its level admits from that source, a Private one only to its invited keys and members;
    /// the same empty answer when none does; an ended session's card leaves the answers.
    #[test]
    fn a_private_card_goes_only_by_the_ask_to_the_keys_it_admits() {
        let presence = Arc::new(Presence::default());
        let (one, two) = ([1, 1, 1, 1], [2, 2, 2, 2]);
        let (mut private, me) = opener();
        private.set_presence(presence.clone(), one);
        let (mut open, _) = opener();
        open.set_presence(presence.clone(), two);
        presence.set(Some(one));
        let (friend, stranger) = (MemberKey([7; 32]), MemberKey([8; 32]));
        let card = |o: &mut Opener, t: i64| {
            o.tick(s(t), 1_000 + t as u64, facts(Visibility::Lan, vec![me]));
            o.card.as_ref().map(|(b, _)| StatusCard::verify(b).unwrap())
        };
        // Not Private yet: listed, and the other card names the present one.
        assert_eq!(card(&mut private, 0).map(|c| c.private), Some(false));
        assert!(private.listed());
        assert_eq!(card(&mut open, 0).map(|c| c.present), Some(Some(one)));
        // Private on: the card is reissued at the next tick and says so, it isn't listed, and the present card's tag
        // goes from the other card.
        private.note_who(Who::Invited, vec![friend]);
        assert!(!private.listed());
        assert_eq!(card(&mut private, 1).map(|c| c.private), Some(true), "reissued at once");
        assert_eq!(card(&mut open, 1).map(|c| c.present), Some(None), "no card names a Private domain's tag");
        // The ask: the open domain to anyone its level admits; the Private one to its invited key and its member.
        let lan: SocketAddr = "10.0.0.3:5".parse().unwrap();
        let public: SocketAddr = "203.0.113.9:5".parse().unwrap();
        let labels = |key, from| -> Vec<bool> {
            presence.here_for(key, from).iter().map(|b| StatusCard::verify(b).unwrap().private).collect()
        };
        assert_eq!(labels(friend, lan), [true, false], "invited: both, the Private one's tag first");
        assert_eq!(labels(me, lan), [true, false], "a member: both");
        assert_eq!(labels(stranger, lan), [false], "not invited: only the open one");
        assert!(labels(friend, public).is_empty(), "a LAN level admits no public source, Private or not");
        // The same answer from every machine (@fable-reviewer's 4): one with nothing Private, and one whose Private
        // domain doesn't admit the key, both answer a key nothing admits with the same empty list.
        let nothing_private = Presence::default();
        let closed_only = Presence::default();
        closed_only.offer(two, None, None);
        assert_eq!(nothing_private.here_for(stranger, lan), closed_only.here_for(stranger, lan));
        let only_private = Presence::default();
        only_private.offer(
            one,
            presence.here.lock().unwrap().get(&one).map(|h| (h.card.clone(), h.level)),
            Some(vec![]),
        );
        assert_eq!(only_private.here_for(stranger, lan), nothing_private.here_for(stranger, lan), "byte for byte");
        assert!(only_private.here_for(stranger, lan).is_empty());
        // Ended: its card leaves.
        presence.ended(one);
        assert_eq!(labels(friend, lan), [false]);
        // Off again: reissued, listed.
        private.note_who(Who::Anyone, vec![friend]);
        assert_eq!(card(&mut private, 2).map(|c| c.private), Some(false));
        assert!(private.listed());
    }

    /// (@neon-reviewer's retro low on b48fbad45) The machine-wide ask's answer comes in tag order, whatever order the
    /// domains were offered in (`here_for`'s doc).
    #[test]
    fn the_machine_wide_ask_answers_in_tag_order() {
        let presence = Presence::default();
        let lan: SocketAddr = "10.0.0.3:5".parse().unwrap();
        for (tag, card) in [([9; 4], b"nine"), ([1; 4], b"one!"), ([5; 4], b"five")] {
            presence.offer(tag, Some((card.to_vec(), CardVisibility::Lan)), None);
        }
        let got = presence.here_for(MemberKey([3; 32]), lan);
        assert_eq!(got, [b"one!".to_vec(), b"five".to_vec(), b"nine".to_vec()]);
    }

    /// (The Private item; @coordinator-opus, 2026-12-17) Admins are always admitted: a Private domain admits an
    /// invited key or an admin, whether or not it is a member now, and the machine-wide ask answers an admin too.
    #[test]
    fn a_private_domain_admits_its_admins_as_well_as_its_invited() {
        let (boss, friend, stranger) = (MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32]));
        let a = WorldAccess {
            visibility: Visibility::Lan,
            reach: Reach::Lan,
            browsable: true,
            who: Who::Invited,
            invited: vec![friend],
            by_name: Vec::new(),
            admins: vec![boss],
            kept_out: Vec::new(),
            friends: Vec::new(),
        };
        assert!(a.admits_key(boss) && a.admits_key(friend) && !a.admits_key(stranger));
        // The browse server judges by `admitted` (@neon-reviewer's retro low on b48fbad45): the same keys, the admin
        // who isn't invited included, each once.
        assert_eq!(a.admitted(), [friend, boss]);
        for k in [boss, friend, stranger] {
            assert_eq!(a.admitted().contains(&k), a.admits_key(k), "{k:?}");
        }
        assert_eq!(WorldAccess { admins: vec![friend, boss], ..a.clone() }.admitted(), [friend, boss]);
        // (Guest rights) Whoever an admin keeps out is admitted nowhere, on the invited list or in a domain open to anyone.
        let out = WorldAccess { kept_out: vec![friend], ..a.clone() };
        assert_eq!(out.admitted(), [boss]);
        assert!(out.admits_key(boss) && !out.admits_key(friend));
        let anyone = WorldAccess { who: Who::Anyone, ..out };
        assert!(anyone.admits_key(stranger) && !anyone.admits_key(friend));
        let (mut o, me) = opener();
        let presence = Arc::new(Presence::default());
        o.set_presence(presence.clone(), [4, 4, 4, 4]);
        o.note_who(Who::Invited, vec![friend]);
        let f = Facts { admins: vec![me, boss], ..facts(Visibility::Lan, vec![me]) };
        o.tick(s(0), 1_000, f);
        assert!(o.admits_key(boss) && o.admits_key(friend) && !o.admits_key(stranger));
        let lan: SocketAddr = "10.0.0.3:5".parse().unwrap();
        assert_eq!(presence.here_for(boss, lan).len(), 1, "an admin who isn't here gets the card");
        assert!(presence.here_for(stranger, lan).is_empty());
    }

    /// (Friends) A domain for friends admits the invited, the admins, and whom this machine's player has added while
    /// they are an admin here: the join, the browse server's set and the machine-wide ask all say the same. Nobody is
    /// admitted as a friend of a player who isn't an admin, in an invite only domain, once taken off the list, or once
    /// removed for cause, until an admin invites them. No other card names its tag, and no status query gets its card.
    #[test]
    fn a_domain_for_friends_admits_whom_its_admin_here_has_added() {
        use crate::friends;
        let seed = [0x5c; 32];
        let me = MemberKey(Identity::from_seed(&seed).public());
        let (friend, invited, stranger) = (MemberKey([2; 32]), MemberKey([3; 32]), MemberKey([4; 32]));
        let dir = std::env::temp_dir().join(format!("pe-friends-domain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let list = Arc::new(Mutex::new(friends::Store::load(&dir, Some(me))));
        friends::OF.lock().unwrap().insert(me, list.clone());
        friends::add(&list, friend, None).expect("added");
        let mut o = Opener::new(seed, me, LineId::origin(), "Ann's cabin".into());
        let presence = Arc::new(Presence::default());
        o.set_presence(presence.clone(), [6; 4]);
        presence.set(Some([6; 4]));
        let lan: SocketAddr = "10.0.0.3:5".parse().unwrap();
        // Who gets in: the friend, the invited, a stranger. The three ways a key is judged agree.
        let mut now = 0;
        let mut admits = |o: &mut Opener, admins: Vec<MemberKey>| {
            now += 1;
            o.tick(s(now), 1_000 + now as u64, Facts { admins, ..facts(Visibility::Lan, vec![me]) });
            [friend, invited, stranger].map(|k| {
                let known = o.known();
                let ways = [o.admits_key(k), known.admitted().contains(&k), !presence.here_for(k, lan).is_empty()];
                assert!(ways == [ways[0]; 3], "{k:?}: {ways:?}");
                ways[0]
            })
        };
        o.note_who(Who::Friends, vec![invited]);
        assert!(!o.listed(), "no status query gets its card");
        assert_eq!(admits(&mut o, vec![me]), [true, true, false]);
        assert_eq!(presence.shown_tag(), None, "no other card names it");
        assert_eq!(admits(&mut o, vec![stranger]), [false, true, true], "this player isn't an admin: the admin only");
        o.note_who(Who::Invited, vec![invited]);
        assert_eq!(admits(&mut o, vec![me]), [false, true, false], "invite only");
        o.note_who(Who::Friends, vec![invited]);
        o.note_removed([friend].into());
        assert_eq!(admits(&mut o, vec![me]), [false, true, false], "removed for cause");
        o.note_who(Who::Friends, vec![invited, friend]);
        assert_eq!(admits(&mut o, vec![me]), [true, true, false], "and invited again");
        o.note_removed(Default::default());
        o.note_who(Who::Friends, vec![invited]);
        assert_eq!(admits(&mut o, vec![me]), [true, true, false]);
        friends::remove(&list, friend).expect("taken off the list");
        assert_eq!(admits(&mut o, vec![me]), [false, true, false], "no friend any more");
        friends::OF.lock().unwrap().remove(&me);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// (The Private item) The invited list as pe-api shows it: the first `count` member ids; nothing for anything else.
    #[test]
    fn the_invited_list_reads_its_first_count_keys() {
        let id = |b: u8| pe_seams::world_api::MemberId::from(MemberKey([b; 32])).to_string();
        let row = json!({"count": 2, "keys": [id(1), id(2), id(0)]});
        assert_eq!(invited_of(Some(&row)), [MemberKey([1; 32]), MemberKey([2; 32])]);
        assert!(invited_of(None).is_empty());
        assert!(invited_of(Some(&json!({"count": 1, "keys": ["not an id"]}))).is_empty());
    }

    #[test]
    fn a_visible_world_s_card_is_signed_and_names_a_ticket_it_then_takes() {
        let (mut o, me) = opener();
        o.set_presence(Arc::new(Presence::default()), [4, 3, 2, 1]);
        let card = o.tick(s(0), 1_000, facts(Visibility::Lan, vec![me])).flatten().expect("a card");
        let c = StatusCard::verify(&card).unwrap();
        assert_eq!((c.key, c.players, c.max_players, c.not_joinable.as_deref()), (me.0, 1, MAX_PLAYERS as u16, None));
        assert_eq!(c.visibility, CardVisibility::Lan);
        assert_eq!(c.label, "Sam's domain");
        assert_eq!(c.pin, Some(o.pin(0, &[me])));
        assert!(o.takes(&c.ticket, 1_000));
        assert!(o.takes(&c.ticket, 1_119));
        assert!(!o.takes(&c.ticket, 1_120), "2 minutes");
        assert!(!o.takes(&[0; 8], 1_000));
        assert!(not_joinable(&c, 1_000).is_none());
        let invite = c.invite("10.0.0.2:24642".parse().unwrap());
        assert_eq!((invite.id, invite.tag), (c.ticket, [4, 3, 2, 1]), "the invite names the session's tag");
        // (One endpoint, @design-reviewer's M2 on a7c55f9df) A card naming no tag can't be dialled, said at once.
        let untagged = StatusCard { tag: [0; 4], ..c };
        assert!(not_joinable(&untagged, 1_000).is_some_and(|w| w.contains("another version")));
    }

    /// (Remembered domains) The card names the world's lasting id the session was given (its genesis record's), and
    /// none before one is given.
    #[test]
    fn the_card_names_the_domain_s_lasting_id() {
        let (o, me) = opener();
        let mut named = o.with_domain([4; 16]);
        let c = StatusCard::verify(&named.tick(s(0), 1_000, facts(Visibility::Lan, vec![me])).flatten().unwrap());
        assert_eq!(c.unwrap().domain, Some([4; 16]));
        let (mut bare, me) = opener();
        let c = StatusCard::verify(&bare.tick(s(0), 1_000, facts(Visibility::Lan, vec![me])).flatten().unwrap());
        assert_eq!(c.unwrap().domain, None);
    }

    #[test]
    fn the_card_changes_only_when_its_facts_change_its_ticket_rotates_or_it_ages() {
        let (mut o, me) = opener();
        let first =
            StatusCard::verify(&o.tick(s(0), 1_000, facts(Visibility::Lan, vec![me])).flatten().unwrap()).unwrap();
        assert_eq!(o.tick(s(1), 1_001, facts(Visibility::Lan, vec![me])), None, "nothing changed");
        let lan_to_net = o.tick(s(2), 1_002, facts(Visibility::Internet, vec![me])).flatten().unwrap();
        assert_eq!(StatusCard::verify(&lan_to_net).unwrap().ticket, first.ticket, "same ticket");
        assert!(o.tick(s(33), 1_033, facts(Visibility::Internet, vec![me])).is_some(), "reissued after 30 s");
        let rotated =
            StatusCard::verify(&o.tick(s(60), 1_060, facts(Visibility::Internet, vec![me])).flatten().unwrap())
                .unwrap();
        assert_ne!(rotated.ticket, first.ticket);
        assert!(o.takes(&first.ticket, 1_061) && o.takes(&rotated.ticket, 1_061), "the last two are taken");
        assert_eq!(o.tick(s(61), 1_061, facts(Visibility::Closed, vec![me])), Some(None), "cleared");
        assert!(!o.takes(&rotated.ticket, 1_061));
    }

    #[test]
    fn eight_players_make_the_card_full() {
        let (mut o, me) = opener();
        let two = o.tick(s(0), 1_000, facts(Visibility::Lan, vec![me, MemberKey([9; 32])])).flatten().unwrap();
        assert_eq!(StatusCard::verify(&two).unwrap().not_joinable, None, "two players: joinable (n >= 3)");
        let mut eight = vec![me];
        eight.extend((1..MAX_PLAYERS as u8).map(|i| MemberKey([i; 32])));
        let full = o.tick(s(31), 1_031, facts(Visibility::Lan, eight)).flatten().unwrap();
        assert_eq!(StatusCard::verify(&full).unwrap().not_joinable.as_deref(), Some(FULL));
    }

    #[test]
    fn lan_admits_its_own_classes_only() {
        let a = |s: &str| Some(s.parse::<SocketAddr>().unwrap());
        assert!(admits(Visibility::Lan, a("192.168.1.5:1")));
        assert!(
            admits(Visibility::Lan, Some(SocketAddr::new(Ipv4Addr::new(100, 101, 1, 2).into(), 1))),
            "Tailscale (RFC 6598)"
        );
        assert!(!admits(Visibility::Lan, a("8.8.8.8:1")));
        assert!(admits(Visibility::Internet, a("8.8.8.8:1")));
        assert!(!admits(Visibility::Closed, a("192.168.1.5:1")));
        assert!(admits(Visibility::Internet, None), "at Internet the address doesn't matter");
        assert!(!admits(Visibility::Lan, None), "at LAN it must be a validated LAN address");
    }

    #[test]
    fn addresses_parse_with_the_default_port() {
        assert_eq!(parse_address("192.168.1.20").unwrap(), "192.168.1.20:24642".parse().unwrap());
        assert_eq!(parse_address(" 10.0.0.1:5000 ").unwrap(), "10.0.0.1:5000".parse().unwrap());
        assert_eq!(parse_address("::1").unwrap(), "[::1]:24642".parse().unwrap());
        assert_eq!(parse_address("[::1]").unwrap(), "[::1]:24642".parse().unwrap());
        assert_eq!(parse_address("[::1]:7").unwrap(), "[::1]:7".parse().unwrap());
        assert_eq!(parse_address("localhost:9").unwrap().port(), 9);
        assert!(parse_address("").is_err());
        assert!(parse_address("10.0.0.1:port").is_err());
    }

    /// The live v0.1.1 test's 1 fps (2026-11-29): the Sessions page checked what was typed every frame with a name
    /// lookup, and a half-typed address such as `2` took 5.3 s to fail. Checking is syntax only now: every prefix of
    /// a half-typed address (the keypad's, then; Paste's now) is checked without a lookup, and half-typed IPv4 is no
    /// address at all.
    #[test]
    fn typed_text_is_checked_without_a_lookup() {
        let at = |s: &str| Target::At(s.parse().unwrap());
        assert_eq!(parse_target("192.168.1.20"), Ok(at("192.168.1.20:24642")));
        assert_eq!(parse_target("[::1]:7"), Ok(at("[::1]:7")));
        assert_eq!(parse_target("sam-pc"), Ok(Target::Name("sam-pc:24642".into())));
        assert_eq!(parse_target("sam-pc.local:9"), Ok(Target::Name("sam-pc.local:9".into())));
        for s in ["2", "19", "192.", "192.168.", "192.168.1", "1.2.3.4.5", "[", "[::", "-a", "a b", "a..b", "a:"] {
            assert!(parse_target(s).is_err(), "{s}");
        }
        // Every prefix of an address, timed: none may wait on a lookup.
        let keys = "192.0.2.126:24642";
        let t = Instant::now();
        for n in 0..=keys.len() {
            let _ = parse_target(&keys[..n]);
        }
        assert!(t.elapsed() < Duration::from_millis(50), "{:?}", t.elapsed());
        assert_eq!(Target::Name("sam-pc:9".into()).to_string(), "sam-pc:9");
        // (One endpoint) A row's session: by its tag, shown as its address; an untagged card's row is the address.
        let ana: SocketAddr = "10.0.0.3:24642".parse().unwrap();
        let s = Target::session(ana, Some([1, 2, 3, 4]));
        assert_eq!((s.lookup(), s.tag(), s.to_string()), (Ok(ana), Some([1, 2, 3, 4]), "10.0.0.3:24642".into()));
        assert_eq!(Target::session(ana, Some([0; 4])), Target::At(ana));
        assert_eq!(Target::session(ana, None).tag(), None);
        assert_eq!(at("10.0.0.1:5").lookup(), Ok("10.0.0.1:5".parse().unwrap()));
    }

    #[test]
    fn labels_are_cut_on_a_character_boundary() {
        assert_eq!(truncated("é".repeat(40).as_str(), 7), "ééé");
        assert_eq!(truncated("a\nb", 10), "ab");
    }

    #[test]
    fn a_query_to_a_closed_port_says_nothing_answered() {
        let free = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let e = query(free, Duration::from_millis(300)).unwrap_err();
        assert!(e.starts_with("nothing answered"), "{e}");
        // A join says so by the player, if one is known, and never that they are online, or that they aren't.
        let says = |key| resolve(free, key).map(|(i, _)| i).unwrap_err();
        let typed = "No domain you can join answered at this address. It may be offline, or not open to you.";
        assert_eq!(says(None), Missed::Nobody(typed.into()));
        let sam = "You can't join player 1a1a1a1a now. They may be offline, or have no domain open to you.";
        assert_eq!(says(Some(MemberKey([0x1a; 32]))), Missed::Nobody(sam.into()));
    }
}
