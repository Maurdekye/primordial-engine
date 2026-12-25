//! Two players who can't reach each other directly, as both sit behind their own routers, reach each other through a third one who has a link to both (transport.md 3.8).
//!
//! [`Through`] lies right around the network, below everything else: whoever sends something to such a player sends it as ever, and it gets there. For the rest of the game that player is linked.
//!
//! - **Where everybody has a link to everybody it does nothing** and sends nothing. Only once a direct link has been missing for [`MISSING_S`] does a player ask those they are linked with whom they reach.
//! - **One hop.** Whom somebody reaches are only those with a direct link to them, and what was passed on is never passed on again.
//! - **Sealed** between the two ([`pe_net_crypto::sealed`]): whoever passes it on can't read, change or make up anything. They can keep it back; then another one who reaches both takes over.
//! - **Only for members.** Whoever passes something on and whoever gets it both look at who belongs to the session now. So nobody who was kicked comes back this way.
//! - **A change of the way looks like a link that goes down and comes up again** ([`Through::take_changes`]), since what was on its way may be lost, and whoever waits for it has to ask again. A direct link counts
//!   once it has been good for [`GOOD_S`]. Everything to one player takes one way at a time.
//! - **How much is under way** the other one says four times a second, so [`Transport::link`] can tell it like of any link. Of large messages at most [`AT_ONCE`] of each lane are; the rest waits with the sender.
//! - **Whoever passes it on goes first:** large messages of others wait with them until little of their own waits for the same player ([`Through::hands_on`]). If more comes than they keep, or their link to that player
//!   breaks, they say so ([`K_LOST`]), and the way begins anew: nothing goes missing in silence.
//!
//! Voice doesn't come this way: it goes past the simulation.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use bytes::Bytes;
use pe_net_crypto::sealed::{ADDS, Half, OFFER_LEN, Offer, Sealed};
use pe_seams::{
    HostTime, Lane, LineId, LinkState, LinkStats, MemberKey, NetEvent, PeerId, Received, Signer, Transport, Verifier,
};

/// The first bytes of what this layer sends for itself.
const TAG: &[u8] = b"pe.thru/";
/// For how long a direct link has to be missing before somebody else is asked, s.
const MISSING_S: f64 = 2.0;
/// For how long it has to be there before it is used again, s.
const GOOD_S: f64 = 3.0;
/// How often a player asks who reaches those they lack, and makes their offer again until it is answered, s.
const ASK_S: f64 = 1.0;
/// For how long somebody's word on whom they reach counts, s.
const WORD_S: f64 = 3.5;
/// How often each of the two says how much has come, s.
const GOT_S: f64 = 0.25;
/// Whoever hears nothing for so long on the way takes another one if there is one, s.
const QUIET_S: f64 = 1.5;
/// And has no link any more after so long, s.
const LOST_S: f64 = 6.0;
/// For how long a way that was quiet isn't taken again if there is another one, s.
const AVOID_S: f64 = 10.0;
/// A message of more than so many bytes is a large one, which may have to wait.
const LARGE: usize = 1024;
/// Of large messages at most so many bytes of each lane are under way to one player. One that is larger by itself goes alone.
const AT_ONCE: u64 = 1 << 20;
/// So much of one player's for another waits here in each lane at least, bytes; what the line carries in a second if that is more. Whoever keeps to [`AT_ONCE`] never has more here.
const KEPT: u64 = 2 * AT_ONCE;
/// Others' large messages go on while less than so many bytes of a lane are on their way to the same player, and one a second in any case.
const ROOM: u64 = 256 << 10;
/// More offers than so many a second that come from one player through another aren't looked at: each costs a check and a signature.
const OFFERS: u32 = 8;
/// The first bytes of a member's key, which stand for them in what is passed on.
const SHORT: usize = 8;

const K_ASK: u8 = 1;
const K_REACH: u8 = 2;
const K_OFFER: u8 = 3;
const K_SEALED: u8 = 4;
/// From whoever passes it on, to the sender: something under this mark didn't go on, as too much waits, or as there is no link.
const K_LOST: u8 = 5;
const NO_LINK: u8 = 0;
const TOO_MUCH: u8 = 1;

/// What a message gets longer by: the tag, the kind, both members, the mark, and with the seal what is in it.
const OVER: usize = TAG.len() + 1 + 2 * SHORT + 4 + ADDS + 1;

/// Inside the seal: a message, or how much of each lane has come.
const MESSAGE: u8 = 0;
const GOT: u8 = 1;

/// The way to one player without a direct link, or who had none a moment ago.
struct Way {
    /// Who passes it on.
    by: PeerId,
    /// This member's share. It stays as long as the way does, also if the other one begins anew.
    half: Half,
    theirs: Option<(u64, [u8; 32])>,
    keys: Option<Sealed>,
    /// They have this member's share too, so what is sealed now they can read.
    is_up: bool,
    heard: HostTime,
    offered: Option<HostTime>,
    said: HostTime,
    /// The bytes of large messages that had come when that was said last.
    told: u64,
    out: Flow,
    /// What came, by lane in bytes: of all messages, and of the large ones.
    came: [[u64; 5]; 2],
    /// When the other one last said that they have no direct link either. As long as they do, the way stays, though there may be a link by what is known here.
    needed: HostTime,
}

/// What goes out by a way.
#[derive(Default)]
struct Flow {
    /// What went out, and what of it they have: as in [`Way::came`].
    sent: [[u64; 5]; 2],
    have: [[u64; 5]; 2],
    /// Large messages that wait here, by lane, each with since when.
    waits: [VecDeque<(HostTime, Bytes)>; 5],
    /// The numbers of what is under way in the Protocol and in the Action lane, each with since when.
    owes: [VecDeque<(u64, HostTime)>; 2],
}

const ALL: usize = 0;
const OF_LARGE: usize = 1;

/// What of one player's waits here for another.
#[derive(Default)]
struct Held {
    waits: [VecDeque<Bytes>; 5],
    bytes: [u64; 5],
}

/// The pair that something goes from and to, by way of this member.
struct Passes {
    at: HostTime,
    mark: [u8; 4],
    /// Something under this mark was left out, and the sender knows.
    lost: Option<[u8; 4]>,
    /// The bytes of small messages since when: at most as many as [`KEPT`] a second.
    small: (HostTime, u64),
}

/// The line to somebody others' messages go on to.
#[derive(Clone, Copy)]
struct Line {
    at: HostTime,
    /// How many bytes of others' it takes now. Below 0 after a large message, until that is through.
    takes: f64,
    /// When the last one of others' went on.
    gave: HostTime,
}

/// How a direct link has been.
#[derive(Clone, Copy)]
struct Direct {
    is_up: bool,
    since: HostTime,
}

/// The network, with a way through a third player to whoever has no link to this one.
pub struct Through {
    inner: Box<dyn Transport + Send>,
    seals: Option<(Arc<dyn Signer>, Arc<dyn Verifier>)>,
    line: [u8; 32],
    me: MemberKey,
    now: HostTime,
    members: BTreeSet<MemberKey>,
    direct: BTreeMap<PeerId, Direct>,
    ways: BTreeMap<PeerId, Way>,
    /// Whom others reach, by their own word, and as of when.
    reach: BTreeMap<PeerId, (HostTime, BTreeSet<PeerId>)>,
    avoid: BTreeMap<(PeerId, PeerId), HostTime>,
    /// The keys of ways that a direct link took the place of just now: the other one still sends by it for a moment.
    late: BTreeMap<PeerId, (HostTime, Sealed)>,
    asked: Option<HostTime>,
    /// Whose messages went on to whom here a moment ago.
    passed: BTreeMap<(PeerId, PeerId), Passes>,
    /// Who said to have no link to whom, and when: whoever asks who reaches them says so to everybody they are linked with, not only to whoever passes it on.
    lacks: BTreeMap<(PeerId, PeerId), HostTime>,
    held: BTreeMap<(PeerId, PeerId), Held>,
    lines: BTreeMap<PeerId, Line>,
    /// [`KEPT`], but for tests.
    kept: u64,
    /// How many offers came since when, by who passed them on and whose they were.
    offers: (HostTime, BTreeMap<(PeerId, PeerId), u32>),
    /// When this member's last share was made: a later one takes its place with the others.
    last_half: u64,
    changes: Vec<(PeerId, bool)>,
    says: Vec<String>,
    /// What wasn't passed on, by why: for the console, each once.
    refused: BTreeSet<&'static str>,
}

fn short(k: &MemberKey) -> [u8; SHORT] {
    let mut out = [0; SHORT];
    out.copy_from_slice(&k.0[..SHORT]);
    out
}

/// How long what was sealed in `b` is: the sender goes by that, so whoever passes it on does too.
fn plain(b: &Bytes) -> usize {
    b.len().saturating_sub(OVER)
}

fn named(k: &MemberKey) -> String {
    k.0[..4].iter().map(|b| format!("{b:02x}")).collect()
}

impl Way {
    /// The other one's share is new: a new way as far as anything under way is concerned.
    fn begins_anew(&mut self, now: HostTime) {
        (self.is_up, self.offered, self.told) = (false, None, 0);
        (self.heard, self.said, self.needed) = (now, now, now);
        (self.out, self.came) = (Flow::default(), [[0; 5]; 2]);
    }

    /// Seals a message and gives it to whoever passes it on.
    fn gives(
        &mut self,
        net: &mut (dyn Transport + Send),
        two: (&PeerId, &PeerId),
        lane: Lane,
        b: &Bytes,
        at: HostTime,
    ) {
        let i = lane as usize;
        let Some(keys) = &mut self.keys else { return };
        let Some(sealed) = keys.seal(lane as u8, &[&[MESSAGE][..], &b[..]].concat()) else { return };
        if let Some(owes) = self.out.owes.get_mut(i) {
            owes.push_back((keys.last(lane as u8), at));
        }
        self.out.sent[ALL][i] += b.len() as u64;
        self.out.sent[OF_LARGE][i] += if b.len() > LARGE { b.len() as u64 } else { 0 };
        net.send(self.by, lane, passed(K_SEALED, two.0, two.1, &[&keys.mark()[..], &sealed[..]].concat()));
    }

    /// Of what waits, as much as may be under way now.
    fn goes_on(&mut self, net: &mut (dyn Transport + Send), two: (&PeerId, &PeerId)) {
        for lane in Lane::ALL {
            while let Some((at, b)) = self.out.waits[lane as usize].front().cloned() {
                let on_its_way = self.out.under_way(OF_LARGE, lane);
                if on_its_way > 0 && on_its_way + b.len() as u64 > AT_ONCE {
                    break;
                }
                self.out.waits[lane as usize].pop_front();
                self.gives(net, two, lane, &b, at);
            }
        }
    }
}

impl Flow {
    fn under_way(&self, of: usize, lane: Lane) -> u64 {
        self.sent[of][lane as usize].saturating_sub(self.have[of][lane as usize])
    }

    fn waiting(&self, lane: Lane) -> u64 {
        self.waits[lane as usize].iter().map(|(_, b)| b.len() as u64).sum()
    }

    /// Since when the oldest message of `lane` is owed.
    fn oldest(&self, lane: Lane) -> Option<HostTime> {
        let i = lane as usize;
        let waits = self.waits[i].front().map(|(at, _)| *at);
        self.owes.get(i).and_then(|o| o.front()).map(|(_, at)| *at).into_iter().chain(waits).min()
    }
}

/// The machine's clock, since a share made later takes the place of one made earlier, also of the player's last game.
fn began_at() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

impl Through {
    pub fn new(inner: Box<dyn Transport + Send>) -> Through {
        Through {
            inner,
            seals: None,
            line: [0; 32],
            me: MemberKey([0; 32]),
            now: HostTime(0),
            members: BTreeSet::new(),
            direct: BTreeMap::new(),
            ways: BTreeMap::new(),
            reach: BTreeMap::new(),
            avoid: BTreeMap::new(),
            late: BTreeMap::new(),
            asked: None,
            passed: BTreeMap::new(),
            lacks: BTreeMap::new(),
            held: BTreeMap::new(),
            lines: BTreeMap::new(),
            kept: KEPT,
            offers: (HostTime(0), BTreeMap::new()),
            last_half: 0,
            changes: Vec::new(),
            says: Vec::new(),
            refused: BTreeSet::new(),
        }
    }

    /// From here on it finds a way through others, in the session of `line`. Without this it only hands everything on to the network.
    pub fn seals(&mut self, by: Arc<dyn Signer>, checks: Arc<dyn Verifier>, line: LineId) {
        (self.me, self.line) = (by.key(), line.0.0);
        self.seals = Some((by, checks));
    }

    /// Whether `peer` is reached through somebody else now.
    pub fn is_through(&self, peer: &PeerId) -> bool {
        self.ways.get(peer).is_some_and(|w| w.is_up)
    }

    /// Whose messages this member passes on to whom: the two have no link to each other.
    pub fn passes_on(&self) -> Vec<(PeerId, PeerId)> {
        let late = |p: &Passes| self.now.secs_since(p.at) > WORD_S;
        self.passed.iter().filter(|(_, p)| !late(p)).map(|(two, _)| *two).collect()
    }

    /// Two who have no link to each other and both have one to this member, whoever passes on what they send each other: this member would, if that one left.
    pub fn without_a_link(&self) -> Vec<(PeerId, PeerId)> {
        let says = |(two, at): (&(PeerId, PeerId), &HostTime)| (self.now.secs_since(*at) <= WORD_S).then_some(*two);
        let both = |(a, b): &(PeerId, PeerId)| self.is_direct(a) && self.is_direct(b);
        self.lacks.iter().filter_map(says).chain(self.passes_on()).filter(both).collect()
    }

    /// Who is linked since the last call though there is no direct link, and who is so no longer. If the way changed, both in this order: down and up.
    pub fn take_changes(&mut self) -> Vec<(PeerId, bool)> {
        std::mem::take(&mut self.changes)
    }

    /// What the console is to say.
    pub fn take_says(&mut self) -> Vec<String> {
        std::mem::take(&mut self.says)
    }

    fn is_direct(&self, peer: &PeerId) -> bool {
        self.direct.get(peer).is_some_and(|d| d.is_up)
    }

    /// Once a tick, before anything is taken in: `members` are those of the session now, this one among them or not.
    pub fn tick(&mut self, now: HostTime, members: impl IntoIterator<Item = MemberKey>) {
        self.now = now;
        if self.seals.is_none() {
            return;
        }
        self.members = members.into_iter().filter(|m| *m != self.me).collect();
        let gone: Vec<PeerId> = self.ways.keys().filter(|m| !self.members.contains(m)).copied().collect();
        for m in gone {
            self.ends(m);
        }
        self.direct.retain(|m, _| self.members.contains(m));
        self.reach.retain(|m, _| self.members.contains(m));
        self.avoid.retain(|_, until| *until > now);
        self.late.retain(|m, (at, _)| self.members.contains(m) && now.secs_since(*at) <= WORD_S);
        let (held, members) = (&mut self.held, &self.members);
        held.retain(|(a, b), h| members.contains(a) && members.contains(b) && h.waits.iter().any(|w| !w.is_empty()));
        self.passed.retain(|two, p| now.secs_since(p.at) <= WORD_S || held.contains_key(two));
        self.lacks.retain(|_, at| now.secs_since(*at) <= WORD_S);
        self.lines.retain(|to, l| now.secs_since(l.at) <= WORD_S || held.keys().any(|(_, t)| t == to));
        if now.secs_since(self.offers.0) >= 1.0 {
            self.offers = (now, BTreeMap::new());
        }
        let mut broken = Vec::new();
        for m in &self.members {
            let is_up = self.inner.link(*m).state == LinkState::Up;
            let d = self.direct.entry(*m).or_insert(Direct { is_up, since: now });
            if d.is_up != is_up {
                *d = Direct { is_up, since: now };
                broken.extend((!is_up).then_some(*m));
            }
        }
        broken.into_iter().for_each(|m| self.breaks(m));
        self.hands_on();
        let long = |m: &PeerId, is_up: bool, s: f64| {
            self.direct.get(m).is_some_and(|d| d.is_up == is_up && now.secs_since(d.since) >= s)
        };
        let is_over = |(m, w): &(&PeerId, &Way)| long(m, true, GOOD_S) && now.secs_since(w.needed) >= GOOD_S;
        let good: Vec<PeerId> = self.ways.iter().filter(is_over).map(|(m, _)| *m).collect();
        let missing: Vec<PeerId> = self.members.iter().filter(|m| long(m, false, MISSING_S)).copied().collect();
        for m in good {
            let keys = self.ways.get_mut(&m).and_then(|w| w.keys.take());
            self.late.extend(keys.map(|k| (m, (now, k))));
            if self.ends(m) {
                self.changes.push((m, true));
                self.says.push(format!("net: player {} is reached directly again", named(&m)));
            }
        }
        if missing.is_empty() && self.ways.is_empty() {
            return;
        }
        if !missing.is_empty() && self.asked.is_none_or(|at| now.secs_since(at) >= ASK_S) {
            self.asked = Some(now);
            let b = keys(K_ASK, &missing);
            for m in self.members.iter().filter(|m| self.is_direct(m)).copied().collect::<Vec<_>>() {
                self.inner.send(m, Lane::Protocol, b.clone());
            }
        }
        for m in missing {
            self.looks_for_a_way(m);
        }
        for m in self.ways.keys().copied().collect::<Vec<_>>() {
            self.keeps_up(m);
        }
    }

    /// Whoever reaches `m` and this member, the best line first.
    fn who_reaches(&self, m: &PeerId) -> Vec<PeerId> {
        let says = |(p, (at, all)): (&PeerId, &(HostTime, BTreeSet<PeerId>))| {
            (self.now.secs_since(*at) <= WORD_S && all.contains(m) && self.is_direct(p)).then_some(*p)
        };
        let mut all: Vec<PeerId> = self.reach.iter().filter_map(says).collect();
        all.sort_by_key(|p| (self.avoid.contains_key(&(*m, *p)), self.inner.link(*p).srtt_ns, *p));
        all
    }

    fn looks_for_a_way(&mut self, m: PeerId) {
        let all = self.who_reaches(&m);
        let Some(w) = self.ways.get(&m) else {
            if let Some(by) = all.first() {
                self.begins(m, *by);
            }
            return;
        };
        let quiet = self.now.secs_since(w.heard);
        let by = w.by;
        let other = all.iter().find(|p| **p != by).copied();
        if quiet >= LOST_S || !self.is_direct(&by) && other.is_none() && quiet >= QUIET_S {
            self.ends(m);
        } else if let Some(other) = other.filter(|_| quiet >= QUIET_S || !self.is_direct(&by)) {
            self.avoid.insert((m, by), HostTime(self.now.0 + (AVOID_S * 1e9) as i64));
            self.ends(m);
            self.begins(m, other);
        }
    }

    fn begins(&mut self, m: PeerId, by: PeerId) {
        // A share made later takes the place of one made earlier, whatever the machine's clock does.
        let began = began_at().max(self.last_half + 1);
        let Some(half) = Half::new(began) else { return };
        self.last_half = began;
        let now = self.now;
        let w = Way {
            by,
            half,
            theirs: None,
            keys: None,
            is_up: false,
            heard: now,
            offered: None,
            said: now,
            told: 0,
            out: Flow::default(),
            came: [[0; 5]; 2],
            needed: now,
        };
        self.ways.insert(m, w);
    }

    /// Something on the way to `m` is lost: it begins anew, through somebody else if `by` can't.
    fn anew(&mut self, m: PeerId, by: Option<PeerId>) {
        self.ends(m);
        if let Some(by) = by.or_else(|| self.who_reaches(&m).first().copied()) {
            self.begins(m, by);
        }
    }

    /// The direct link to `peer` went down, so what was on it is lost: this member's own to and from others through them, and others' through this member.
    fn breaks(&mut self, peer: PeerId) {
        if let Some(d) = self.direct.get_mut(&peer).filter(|d| d.is_up) {
            *d = Direct { is_up: false, since: self.now };
        }
        for m in self.ways.iter().filter(|(_, w)| w.by == peer).map(|(m, _)| *m).collect::<Vec<_>>() {
            self.anew(m, None);
        }
        self.held.retain(|(a, b), _| *a != peer && *b != peer);
        for (from, to) in self.passed.keys().filter(|(_, to)| *to == peer).copied().collect::<Vec<_>>() {
            self.says_lost(from, to, NO_LINK);
        }
    }

    /// Tells `from`, once for each of their marks, that something of theirs for `to` was left out.
    fn says_lost(&mut self, from: PeerId, to: PeerId, why: u8) {
        self.held.remove(&(from, to));
        let Some(p) = self.passed.get_mut(&(from, to)).filter(|p| p.lost != Some(p.mark)) else { return };
        p.lost = Some(p.mark);
        self.inner.send(from, Lane::Protocol, lost(&to, why, p.mark));
    }

    /// `by` left something out that this member sent `to`.
    fn is_lost(&mut self, by: PeerId, b: &[u8]) -> Option<()> {
        let (why, b) = b.split_first()?;
        let (to, mark) = b.split_at_checked(SHORT)?;
        let to = self.member(to)?;
        let has_none = *why == NO_LINK;
        if let Some((_, whom)) = self.reach.get_mut(&by).filter(|_| has_none) {
            // Their word on whom they reach is over, until they give it again.
            whom.remove(&to);
        }
        let w = self.ways.get(&to).filter(|w| w.by == by)?;
        if w.is_up && w.keys.as_ref().is_some_and(|k| mark == k.mark()) {
            let why = if has_none { "has no link to them any more" } else { "had too much waiting for them" };
            self.says.push(format!("net: the way to player {} begins anew: player {} {why}", named(&to), named(&by)));
            self.anew(to, (!has_none).then_some(by));
        } else if !w.is_up && *mark == [0; 4] {
            // It was the offer.
            self.anew(to, None);
        }
        Some(())
    }

    /// Others' large messages go on: as much as the line takes, and only while little of this member's own waits for the same player. One a second does in any case, so that nobody waits without end.
    fn hands_on(&mut self) {
        let mut to: Vec<PeerId> = self.held.keys().map(|(_, to)| *to).collect();
        to.sort_unstable();
        to.dedup();
        for to in to {
            let is = self.inner.link(to);
            let new = Line { at: self.now, takes: ROOM as f64, gave: self.now };
            let line = self.lines.entry(to).or_insert(new);
            let more = self.now.secs_since(line.at) * is.budget_bps as f64;
            (line.at, line.takes) = (self.now, (line.takes + more).min(ROOM as f64));
            for lane in Lane::ALL {
                let i = lane as usize;
                let owed = [is.protocol_owed, is.answers_owed, 0, is.repair_owed, 0][i].max(is.queued[i]);
                let mut given = 0;
                loop {
                    // One of each player's after the other.
                    let mut any = false;
                    for (_, h) in self.held.iter_mut().filter(|((_, t), _)| *t == to) {
                        let has_room = owed + given < ROOM && (line.takes > 0.0 || is.budget_bps == 0);
                        if !has_room && self.now.secs_since(line.gave) < 1.0 {
                            break;
                        }
                        let Some(b) = h.waits[i].pop_front() else { continue };
                        h.bytes[i] -= plain(&b) as u64;
                        given += b.len() as u64;
                        (line.takes, line.gave) = (line.takes - b.len() as f64, self.now);
                        self.inner.send(to, lane, b);
                        any = true;
                    }
                    if !any {
                        break;
                    }
                }
            }
        }
    }

    /// Somebody else's message for `to`, sealed: on it goes, at once or when it is its turn.
    fn passes(&mut self, from: PeerId, to: PeerId, r: &Received, mark: [u8; 4]) {
        let now = self.now;
        if !self.passed.contains_key(&(from, to)) {
            self.says.push(format!(
                "net: messages of player {} go on to player {} from here: the two have no link",
                named(&from),
                named(&to)
            ));
        }
        let is_direct = self.is_direct(&to);
        let p = self.passed.entry((from, to)).or_insert(Passes { at: now, mark, lost: None, small: (now, 0) });
        p.at = now;
        if p.mark != mark {
            // They have begun anew, so nobody can read what waits any more.
            p.mark = mark;
            self.held.remove(&(from, to));
        }
        if p.lost == Some(mark) {
            return;
        }
        if !is_direct {
            self.isn_t_passed_on("there is no link to whom it is for");
            self.says_lost(from, to, NO_LINK);
            return;
        }
        let (i, len) = (r.lane as usize, plain(&r.bytes) as u64);
        let is_small = plain(&r.bytes) <= LARGE || r.lane == Lane::Pose;
        let most = self.kept.max(self.inner.link(to).budget_bps);
        let waits = if is_small {
            if now.secs_since(p.small.0) >= 1.0 {
                p.small = (now, 0);
            }
            p.small.1 += len;
            p.small.1 - len
        } else {
            self.held.get(&(from, to)).map_or(0, |h| h.bytes[i])
        };
        if waits > most {
            // A pose that doesn't get there is no loss.
            if r.lane != Lane::Pose {
                self.isn_t_passed_on("too much waits for whom it is for");
                self.says_lost(from, to, TOO_MUCH);
            }
        } else if is_small {
            self.inner.send(to, r.lane, r.bytes.clone());
        } else {
            let h = self.held.entry((from, to)).or_default();
            h.waits[i].push_back(r.bytes.clone());
            h.bytes[i] += len;
            self.hands_on();
        }
    }

    /// The way to `m` is no more. Whether it was up.
    fn ends(&mut self, m: PeerId) -> bool {
        let was = self.ways.remove(&m).is_some_and(|w| w.is_up);
        if was {
            self.changes.push((m, false));
        }
        was
    }

    /// What goes to `m` on its own: the offer until it is answered, and then how much has come.
    fn keeps_up(&mut self, m: PeerId) {
        let needs = !self.is_direct(&m);
        let Some((by, _)) = &self.seals else { return };
        let Some(w) = self.ways.get_mut(&m) else { return };
        if !w.is_up {
            if w.offered.is_none_or(|at| self.now.secs_since(at) >= ASK_S) {
                w.offered = Some(self.now);
                let offer = w.half.offer(&**by, &self.line, &m, w.theirs.map(|(_, s)| s));
                self.inner.send(w.by, Lane::Protocol, passed(K_OFFER, &self.me, &m, &offer));
            }
            return;
        }
        let large: u64 = w.came[OF_LARGE].iter().sum();
        if self.now.secs_since(w.said) >= GOT_S || large - w.told >= AT_ONCE / 4 {
            (w.said, w.told) = (self.now, large);
            let Some(keys) = &mut w.keys else { return };
            let mut b = vec![GOT, u8::from(needs)];
            let lacks = [Lane::Protocol, Lane::Action].map(|lane| keys.lacks(lane as u8));
            w.came.iter().flatten().chain(&lacks).for_each(|n| b.extend_from_slice(&n.to_le_bytes()));
            if let Some(sealed) = keys.seal(Lane::Protocol as u8, &b) {
                let b = [&keys.mark()[..], &sealed[..]].concat();
                self.inner.send(w.by, Lane::Protocol, passed(K_SEALED, &self.me, &m, &b));
            }
        }
        w.goes_on(&mut *self.inner, (&self.me, &m));
    }

    fn member(&self, is: &[u8]) -> Option<MemberKey> {
        let mut all = self.members.iter().filter(|m| m.0[..SHORT] == *is);
        all.next().copied().filter(|_| all.next().is_none())
    }

    /// Takes in what is this layer's own. Gives the message that was in it, if there was one for this member.
    fn takes(&mut self, r: &Received) -> Option<Received> {
        let (kind, b) = r.bytes[TAG.len()..].split_first()?;
        if !self.members.contains(&r.from) {
            self.isn_t_passed_on("whoever it came from is no member");
            return None;
        }
        match *kind {
            K_ASK => {
                let about = read_keys(b).into_iter().filter(|m| self.members.contains(m) && self.is_direct(m));
                let has: Vec<PeerId> = about.collect();
                self.lacks.extend(has.iter().map(|m| ((r.from, *m), self.now)));
                self.inner.send(r.from, Lane::Protocol, keys(K_REACH, &has));
                None
            }
            K_REACH => {
                self.reach.insert(r.from, (self.now, read_keys(b).into_iter().collect()));
                None
            }
            K_LOST => {
                self.is_lost(r.from, b);
                None
            }
            K_OFFER | K_SEALED => {
                let (from, b) = b.split_at_checked(SHORT)?;
                let (to, b) = b.split_at_checked(SHORT)?;
                if *to == short(&self.me) {
                    let from = self.member(from)?;
                    return match *kind {
                        K_OFFER => {
                            self.takes_offer(r.from, from, b);
                            None
                        }
                        _ => self.opens(from, r, b.get(4..)?),
                    };
                }
                let (Some(from), Some(to)) = (self.member(from), self.member(to)) else {
                    self.isn_t_passed_on("one of the two is no member");
                    return None;
                };
                // Never what somebody else has passed on already.
                if from != r.from {
                    self.isn_t_passed_on("it was passed on before");
                    return None;
                }
                if *kind == K_SEALED {
                    self.passes(from, to, r, *b.first_chunk::<4>()?);
                } else if self.is_direct(&to) {
                    self.inner.send(to, r.lane, r.bytes.clone());
                } else {
                    self.inner.send(from, Lane::Protocol, lost(&to, NO_LINK, [0; 4]));
                }
                None
            }
            _ => None,
        }
    }

    fn isn_t_passed_on(&mut self, why: &'static str) {
        if self.refused.insert(why) {
            self.says.push(format!("net: something to be passed on was left out (said once for each reason): {why}"));
        }
    }

    fn takes_offer(&mut self, by: PeerId, from: PeerId, bytes: &[u8]) {
        let Some((signs, checks)) = self.seals.clone() else { return };
        if bytes.len() != OFFER_LEN {
            return;
        }
        let many = self.offers.1.entry((by, from)).or_default();
        *many += 1;
        if *many > OFFERS {
            return;
        }
        let Some(offer) = Offer::read(&*checks, &self.line, &from, &self.me, bytes) else { return };
        if !self.ways.contains_key(&from) {
            // The other one has noticed first. It comes from whoever reaches both.
            self.begins(from, by);
        }
        let Some(w) = self.ways.get_mut(&from) else { return };
        let is_new = w.theirs.map(|(_, s)| s) != Some(offer.share);
        if is_new && w.theirs.is_some_and(|(began, _)| offer.began <= began) {
            // One from before, that was on its way for long.
            return;
        }
        if is_new {
            // They have begun anew, by another way maybe, so what was under way is lost. This member's share stays: if each of the two made a new one because of the other's, they would never end.
            if w.is_up {
                self.changes.push((from, false));
                self.says.push(format!("net: the way to player {} begins anew", named(&from)));
            }
            w.begins_anew(self.now);
            w.by = by;
            w.theirs = Some((offer.began, offer.share));
            w.keys = w.half.with(&self.line, &self.me, &from, &offer.share);
        }
        (w.heard, w.needed) = (self.now, self.now);
        let has_mine = offer.yours == Some(w.half.share());
        // They need this member's share, or don't know yet that theirs is here.
        if !has_mine || is_new {
            w.offered = Some(self.now);
            let answer = w.half.offer(&*signs, &self.line, &from, Some(offer.share));
            self.inner.send(w.by, Lane::Protocol, passed(K_OFFER, &self.me, &from, &answer));
        }
        if has_mine && w.keys.is_some() {
            self.comes_up(from);
        }
    }

    /// The other one has this member's share as well.
    fn comes_up(&mut self, m: PeerId) {
        let Some(w) = self.ways.get_mut(&m).filter(|w| !w.is_up) else { return };
        w.is_up = true;
        self.changes.push((m, true));
        self.says.push(format!(
            "net: no direct link to player {}: what the two send each other goes through player {}, sealed",
            named(&m),
            named(&w.by)
        ));
    }

    fn opens(&mut self, from: PeerId, r: &Received, b: &[u8]) -> Option<Received> {
        let late = |all: &mut BTreeMap<PeerId, (HostTime, Sealed)>| all.get_mut(&from)?.1.open(r.lane as u8, b);
        let inside = match self.ways.get_mut(&from).and_then(|w| w.keys.as_mut()?.open(r.lane as u8, b)) {
            Some(inside) => inside,
            // From just before a direct link took its place: only a message still counts.
            None => {
                let inside = late(&mut self.late)?;
                let (_, inside) = inside.split_first().filter(|(kind, _)| **kind == MESSAGE)?;
                return Some(Received { from, lane: r.lane, bytes: Bytes::copy_from_slice(inside), at: r.at });
            }
        };
        // Sealed with this member's share, so they have it, though their answer to the offer may still be on its way.
        self.comes_up(from);
        let w = self.ways.get_mut(&from)?;
        w.heard = self.now;
        let (kind, inside) = inside.split_first()?;
        if *kind == GOT {
            let (needs, inside) = inside.split_first()?;
            if *needs != 0 {
                w.needed = self.now;
            }
            let mut n = inside.chunks_exact(8).map(|n| n.try_into().map_or(0, u64::from_le_bytes));
            for (have, n) in w.out.have.iter_mut().flatten().zip(&mut n) {
                *have = (*have).max(n);
            }
            for (owes, lacks) in w.out.owes.iter_mut().zip(&mut n) {
                while owes.front().is_some_and(|(number, _)| *number < lacks) {
                    owes.pop_front();
                }
            }
            w.goes_on(&mut *self.inner, (&self.me, &from));
            return None;
        }
        w.came[ALL][r.lane as usize] += inside.len() as u64;
        w.came[OF_LARGE][r.lane as usize] += if inside.len() > LARGE { inside.len() as u64 } else { 0 };
        let bytes = Bytes::copy_from_slice(inside);
        Some(Received { from, lane: r.lane, bytes, at: r.at })
    }
}

/// A list of members under `kind`.
fn keys(kind: u8, all: &[PeerId]) -> Bytes {
    let mut b = [TAG, &[kind]].concat();
    all.iter().for_each(|k| b.extend_from_slice(&k.0));
    b.into()
}

fn read_keys(b: &[u8]) -> Vec<PeerId> {
    b.chunks_exact(32).filter_map(|k| Some(MemberKey(k.try_into().ok()?))).collect()
}

/// What goes from one member to another through a third.
fn passed(kind: u8, from: &MemberKey, to: &MemberKey, b: &[u8]) -> Bytes {
    [TAG, &[kind], &short(from)[..], &short(to)[..], b].concat().into()
}

/// Something for `to` under `mark` was left out. Without a mark it was an offer.
fn lost(to: &MemberKey, why: u8, mark: [u8; 4]) -> Bytes {
    [TAG, &[K_LOST, why], &short(to)[..], &mark[..]].concat().into()
}

impl Transport for Through {
    fn send(&mut self, to: PeerId, lane: Lane, bytes: Bytes) {
        let Some(w) = self.ways.get_mut(&to).filter(|w| w.is_up) else {
            self.inner.send(to, lane, bytes);
            return;
        };
        let two = (&self.me, &to);
        // A small one goes ahead of the large ones, and a pose never waits: no lane promises an order.
        if bytes.len() <= LARGE || lane == Lane::Pose {
            w.gives(&mut *self.inner, two, lane, &bytes, self.now);
        } else {
            w.out.waits[lane as usize].push_back((self.now, bytes));
            w.goes_on(&mut *self.inner, two);
        }
    }

    fn poll(&mut self) -> Option<Received> {
        loop {
            let r = self.inner.poll()?;
            if self.seals.is_none() || !r.bytes.starts_with(TAG) {
                return Some(r);
            }
            if let Some(inside) = self.takes(&r) {
                return Some(inside);
            }
        }
    }

    fn link(&self, peer: PeerId) -> LinkStats {
        let Some(w) = self.ways.get(&peer).filter(|w| w.is_up) else { return self.inner.link(peer) };
        let line = self.inner.link(w.by);
        // A pose that doesn't get there isn't sent again, so nobody owes it.
        let of = |of, lane| if lane == Lane::Pose { 0 } else { w.out.under_way(of, lane) + w.out.waiting(lane) };
        let since = |lane| w.out.oldest(lane).map_or(0, |at| u64::try_from(self.now.0 - at.0).unwrap_or(0));
        LinkStats {
            state: LinkState::Up,
            srtt_ns: line.srtt_ns * 2,
            min_rtt_ns: line.min_rtt_ns * 2,
            // The third one's line carries it twice.
            budget_bps: line.budget_bps / 2,
            loss: line.loss,
            queued: Lane::ALL.map(|lane| of(ALL, lane)),
            oldest_unacked_ns: [Lane::Protocol, Lane::Action].map(since),
            repair_in: w.came[ALL][Lane::Repair as usize],
            repair_out: w.out.have[ALL][Lane::Repair as usize],
            repair_owed: of(ALL, Lane::Repair),
            answers_owed: of(OF_LARGE, Lane::Action),
            protocol_owed: of(ALL, Lane::Protocol),
            line_in: w.came[ALL].iter().sum(),
            line_out: w.out.sent[ALL].iter().sum(),
        }
    }

    fn events(&mut self) -> Vec<NetEvent> {
        let all = self.inner.events();
        if self.seals.is_some() {
            for e in &all {
                if let NetEvent::LinkDown { peer } = e {
                    self.breaks(*peer);
                }
            }
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use pe_seams::test_util::TestKeys;

    use super::*;

    /// Everybody's boxes, and who has a link to whom.
    #[derive(Default)]
    struct Lines {
        links: BTreeSet<(PeerId, PeerId)>,
        boxes: BTreeMap<PeerId, VecDeque<(HostTime, Received)>>,
        now: HostTime,
        sent: u64,
        waits: u64,
    }

    struct End(PeerId, Arc<Mutex<Lines>>);

    impl Transport for End {
        fn send(&mut self, to: PeerId, lane: Lane, bytes: Bytes) {
            let mut l = self.1.lock().unwrap();
            l.sent += 1;
            if l.links.contains(&(self.0, to)) {
                let at = HostTime(l.now.0 + 20_000_000);
                l.boxes.entry(to).or_default().push_back((at, Received { from: self.0, lane, bytes, at }));
            }
        }
        fn poll(&mut self) -> Option<Received> {
            let mut l = self.1.lock().unwrap();
            let now = l.now;
            let all = l.boxes.get_mut(&self.0)?;
            if all.front()?.0 > now {
                return None;
            }
            all.pop_front().map(|(_, r)| r)
        }
        fn link(&self, peer: PeerId) -> LinkStats {
            let l = self.1.lock().unwrap();
            let state = if l.links.contains(&(self.0, peer)) { LinkState::Up } else { LinkState::Down };
            LinkStats { state, srtt_ns: 40_000_000, queued: [l.waits; 5], ..LinkStats::default() }
        }
        fn events(&mut self) -> Vec<NetEvent> {
            Vec::new()
        }
    }

    struct Some4 {
        keys: Vec<PeerId>,
        lines: Arc<Mutex<Lines>>,
        all: Vec<Through>,
        members: Vec<BTreeSet<PeerId>>,
        came: Vec<Vec<Received>>,
        changes: Vec<Vec<(PeerId, bool)>>,
        still: Option<usize>,
        ms: i64,
    }

    impl Some4 {
        /// `n` players, all linked but for these pairs.
        fn new(n: usize, without: &[(usize, usize)]) -> Some4 {
            let keys = TestKeys::new(31, n as u32);
            let ids: Vec<PeerId> = (0..n).map(|i| keys.key(i)).collect();
            let lines = Arc::new(Mutex::new(Lines::default()));
            let all = (0..n).map(|i| {
                let mut t = Through::new(Box::new(End(ids[i], lines.clone())));
                t.seals(Arc::new(keys.signer(i)), Arc::new(keys.clone()), LineId(pe_seams::Hash([7; 32])));
                t
            });
            let mut out = Some4 {
                all: all.collect(),
                members: vec![ids.iter().copied().collect(); n],
                came: vec![Vec::new(); n],
                changes: vec![Vec::new(); n],
                keys: ids,
                lines,
                still: None,
                ms: 0,
            };
            for a in 0..n {
                for b in (0..n).filter(|b| *b != a) {
                    out.link(a, b, !without.contains(&(a, b)) && !without.contains(&(b, a)));
                }
            }
            out
        }

        fn link(&mut self, a: usize, b: usize, up: bool) {
            let mut l = self.lines.lock().unwrap();
            for two in [(self.keys[a], self.keys[b]), (self.keys[b], self.keys[a])] {
                if up {
                    l.links.insert(two)
                } else {
                    l.links.remove(&two)
                };
            }
        }

        fn run(&mut self, ms: i64) {
            let end = self.ms + ms;
            while self.ms < end {
                self.ms += 10;
                let now = HostTime::from_millis(self.ms);
                self.lines.lock().unwrap().now = now;
                for i in (0..self.all.len()).filter(|i| Some(*i) != self.still) {
                    let t = &mut self.all[i];
                    t.tick(now, self.members[i].iter().copied());
                    self.came[i].extend(std::iter::from_fn(|| t.poll()));
                    self.changes[i].extend(t.take_changes());
                }
            }
        }

        fn says(&mut self, from: usize, to: usize, lane: Lane, what: &str) {
            let to = self.keys[to];
            self.all[from].send(to, lane, Bytes::copy_from_slice(what.as_bytes()));
        }

        /// What came to `i` from `of` since the last time, each with its lane.
        fn heard(&mut self, i: usize, of: usize) -> Vec<(Lane, String)> {
            let of = self.keys[of];
            let (theirs, rest) = std::mem::take(&mut self.came[i]).into_iter().partition(|r: &Received| r.from == of);
            self.came[i] = rest;
            theirs.into_iter().map(|r| (r.lane, String::from_utf8(r.bytes.to_vec()).unwrap())).collect()
        }

        fn up(&self, i: usize, of: usize) -> bool {
            self.all[i].is_through(&self.keys[of])
        }
    }

    #[test]
    fn where_everybody_has_a_link_nothing_is_sent() {
        let mut s = Some4::new(3, &[]);
        s.run(20_000);
        assert_eq!(s.lines.lock().unwrap().sent, 0);
        s.says(0, 1, Lane::Action, "hello");
        s.run(100);
        assert_eq!(s.heard(1, 0), [(Lane::Action, "hello".into())]);
        assert!(s.changes.iter().all(Vec::is_empty) && s.all[2].passes_on().is_empty());
    }

    /// Players 0 and 1 have no link, and both have one to player 2.
    #[test]
    fn two_without_a_link_reach_each_other_through_the_third() {
        let mut s = Some4::new(3, &[(0, 1)]);
        s.run(4_000);
        assert!(s.up(0, 1) && s.up(1, 0), "within four seconds");
        assert_eq!((&s.changes[0], &s.changes[1]), (&vec![(s.keys[1], true)], &vec![(s.keys[0], true)]));
        for (n, lane) in Lane::ALL.into_iter().enumerate() {
            s.says(0, 1, lane, &format!("to {n}"));
            s.says(1, 0, lane, &format!("back {n}"));
        }
        let owed = s.all[0].link(s.keys[1]);
        assert_eq!((owed.state, owed.protocol_owed, owed.repair_owed), (LinkState::Up, 4, 4), "it is under way");
        assert_eq!(owed.answers_owed, 0, "a small action is no answer");
        s.run(600);
        let all = |what: &str| -> Vec<_> {
            Lane::ALL.into_iter().enumerate().map(|(n, l)| (l, format!("{what} {n}"))).collect()
        };
        assert_eq!((s.heard(1, 0), s.heard(0, 1)), (all("to"), all("back")));
        let owed = s.all[0].link(s.keys[1]);
        assert_eq!((owed.protocol_owed, owed.repair_owed, owed.oldest_unacked_ns), (0, 0, [0; 2]), "it is there");
        // Player 2 passes it on, both ways, and gets none of it.
        assert_eq!(s.all[2].passes_on().len(), 2);
        assert!(s.came[2].is_empty());
        let says = s.all[2].take_says();
        assert!(says.len() == 2 && says[0].contains("go on to player"), "{says:?}");
        s.run(20_000);
        assert!(s.up(0, 1) && s.changes[0].len() == 1, "it stays, though nobody says anything");
    }

    /// Player 2 stands still for 5 s, as in a long tick: with nobody else the way ends and comes back, and with player 3 it goes on through them. Each change looks like a link that goes down and comes up.
    #[test]
    fn if_the_third_one_falls_silent_another_takes_over() {
        for n in [3, 4] {
            let mut s = Some4::new(n, &[(0, 1)]);
            s.run(4_000);
            let by = s.all[0].ways[&s.keys[1]].by;
            let silent = s.keys.iter().position(|k| *k == by).unwrap();
            s.still = Some(silent);
            s.run(if n == 4 { 4_000 } else { 8_000 });
            assert_eq!(s.up(0, 1) && s.up(1, 0), n == 4, "{n} players, while one is silent");
            s.still = None;
            s.run(5_000);
            assert!(s.up(0, 1) && s.up(1, 0), "{n} players, after that");
            for i in [0, 1] {
                let other = s.keys[1 - i];
                let ups: Vec<bool> = s.changes[i].iter().filter(|(k, _)| *k == other).map(|(_, up)| *up).collect();
                assert!(ups.len() >= 3 && ups.iter().enumerate().all(|(n, up)| *up == (n % 2 == 0)), "{n}: {ups:?}");
            }
            s.heard(1, 0);
            s.says(0, 1, Lane::Action, "again");
            s.run(200);
            assert_eq!(s.heard(1, 0), [(Lane::Action, "again".into())]);
        }
    }

    /// The direct link comes up: from three seconds later on they use that one, and nothing that they say all along is lost or comes twice.
    #[test]
    fn a_direct_link_takes_the_place_of_the_way() {
        let mut s = Some4::new(3, &[(0, 1)]);
        s.run(4_000);
        s.link(0, 1, true);
        let mut said = Vec::new();
        for n in 0..100 {
            said.push((Lane::Action, format!("{n}")));
            s.says(0, 1, Lane::Action, &format!("{n}"));
            s.run(100);
        }
        s.run(1_000);
        let mut heard = s.heard(1, 0);
        heard.sort_by_key(|(_, n)| n.parse::<u32>().unwrap());
        assert_eq!(heard, said);
        assert!(!s.up(0, 1) && !s.up(1, 0));
        assert_eq!(s.changes[0][1..], [(s.keys[1], false), (s.keys[1], true)]);
        s.all[2].take_says();
        s.run(5_000);
        assert!(s.all[2].passes_on().is_empty());
        let sent = s.lines.lock().unwrap().sent;
        s.run(5_000);
        assert_eq!(s.lines.lock().unwrap().sent, sent, "nothing more is sent for it");
    }

    /// Player 1 is kicked: for player 2, for player 0, or for both. They reach nobody any more through player 2, though the links are there still.
    #[test]
    fn whoever_was_kicked_gets_no_way() {
        for knows in [vec![0], vec![2], vec![0, 2]] {
            let mut s = Some4::new(3, &[(0, 1)]);
            s.run(4_000);
            let out = s.keys[1];
            for i in &knows {
                s.members[*i].remove(&out);
            }
            s.run(100);
            s.heard(0, 1);
            for _ in 0..150 {
                s.says(1, 0, Lane::Action, "let me in");
                s.run(100);
            }
            assert_eq!(s.heard(0, 1), [], "{knows:?}");
            assert!(!s.up(0, 1), "{knows:?}");
        }
    }

    /// What nobody signed, or what is sent once more, doesn't count, whoever passes it on.
    #[test]
    fn whoever_passes_it_on_can_t_make_anything_up() {
        let mut s = Some4::new(3, &[(0, 1)]);
        s.run(4_000);
        let (a, b) = (s.keys[0], s.keys[1]);
        s.says(0, 1, Lane::Action, "once");
        // As it passes player 2.
        let mut kept = None;
        for _ in 0..10 {
            s.ms += 10;
            let l = &mut *s.lines.lock().unwrap();
            l.now = HostTime::from_millis(s.ms);
            let at_two = l.boxes.get(&s.keys[2]).into_iter().flatten();
            kept = kept.or_else(|| at_two.map(|(_, r)| r).find(|r| r.lane == Lane::Action).cloned());
        }
        let kept = kept.expect("it goes through player 2");
        assert!(!kept.bytes.windows(4).any(|w| w == b"once"), "they can read it");
        s.run(500);
        assert_eq!(s.heard(1, 0).len(), 1);
        let mut other = kept.bytes.to_vec();
        *other.last_mut().unwrap() ^= 1;
        let forged = passed(K_OFFER, &a, &b, &[9; OFFER_LEN]);
        for bytes in [kept.bytes.clone(), other.into(), forged] {
            s.all[2].inner.send(b, Lane::Action, bytes);
        }
        s.run(500);
        assert_eq!(s.heard(1, 0), []);
        assert!(s.up(1, 0) && s.changes[1].len() == 1, "and the way is as it was");
    }

    /// (@chunks-reviewer) Both begin anew, and an offer of player 1's from before gets to player 0 only then. The two end with a way all the same, and not much is said for it. Red if each makes a new share because
    /// of the other's: they go on without end.
    #[test]
    fn an_offer_that_comes_late_doesn_t_keep_the_two_from_a_way() {
        let mut s = Some4::new(3, &[(0, 1)]);
        let (a, b) = (s.keys[0], s.keys[1]);
        let mut old = None;
        for _ in 0..400 {
            s.run(10);
            let l = s.lines.lock().unwrap();
            let is_offer = |r: &&Received| r.bytes.starts_with(&passed(K_OFFER, &b, &a, &[]));
            old = old.or_else(|| l.boxes.get(&a).into_iter().flatten().map(|(_, r)| r).find(is_offer).cloned());
            if old.is_some() {
                break;
            }
        }
        let old = old.expect("player 1's offer on its way");
        s.run(4_000);
        assert!(s.up(0, 1) && s.up(1, 0));
        s.all[0].anew(b, None);
        s.all[1].anew(a, None);
        s.lines.lock().unwrap().boxes.entry(a).or_default().push_front((HostTime(0), old));
        s.run(1_000);
        assert!(s.up(0, 1) && s.up(1, 0), "again");
        let sent = s.lines.lock().unwrap().sent;
        s.run(10_000);
        assert_eq!([0, 1].map(|i| s.changes[i].len()), [3, 3], "up, down and up: {:?}", s.changes);
        // How much has come, both ways and passed on, four times a second, and who reaches whom once a second.
        assert!(s.lines.lock().unwrap().sent - sent <= 230);
        s.says(0, 1, Lane::Action, "there");
        s.run(200);
        assert_eq!(s.heard(1, 0), [(Lane::Action, "there".into())]);
    }

    /// A large file waits with player 2, as a lot of their own waits for player 1 already, and 5,000 actions of player 0's overtake it. It gets there. Player 0 knows how long it takes.
    #[test]
    fn a_large_message_gets_there_however_many_overtake_it() {
        let mut s = Some4::new(3, &[(0, 1)]);
        s.run(4_000);
        s.lines.lock().unwrap().waits = 10 * ROOM;
        for lane in [Lane::Action, Lane::Bulk] {
            s.says(0, 1, lane, &"x".repeat(100_000));
        }
        s.run(20);
        for n in 0..5_000 {
            s.says(0, 1, Lane::Action, &n.to_string());
        }
        s.run(600);
        assert_eq!(s.heard(1, 0).len(), 5_000, "the small ones, first");
        let is = s.all[0].link(s.keys[1]);
        assert_eq!((is.answers_owed, is.queued[Lane::Bulk as usize]), (100_000, 100_000));
        assert!(is.oldest_unacked_ns[1] >= 500_000_000, "{is:?}");
        // One a second goes on in any case.
        s.run(3_000);
        assert_eq!(
            s.heard(1, 0).iter().map(|(lane, b)| (*lane, b.len())).collect::<Vec<_>>(),
            [(Lane::Action, 100_000), (Lane::Bulk, 100_000)]
        );
        assert_eq!(s.all[0].link(s.keys[1]).answers_owed, 0);
        assert_eq!(s.changes[0].len(), 1);
    }

    /// More comes than player 2 keeps for player 1. They leave it out and say so: for both the way goes down and up, so what is missing is asked for again, and nothing counts as under way. The same if player 2
    /// loses the link to player 1 for a moment.
    #[test]
    fn if_something_is_left_out_both_begin_anew() {
        for breaks in [false, true] {
            let mut s = Some4::new(3, &[(0, 1)]);
            s.run(4_000);
            s.lines.lock().unwrap().waits = 10 * ROOM;
            s.all[2].kept = 1_000;
            for _ in 0..if breaks { 1 } else { 3 } {
                s.says(0, 1, Lane::Repair, &"x".repeat(5_000));
            }
            s.run(50);
            if breaks {
                s.link(1, 2, false);
                s.run(20);
                s.link(1, 2, true);
            }
            s.lines.lock().unwrap().waits = 0;
            s.run(3_000);
            for (i, of) in [(0, 1), (1, 0)] {
                let of = s.keys[of];
                assert_eq!(s.changes[i], [(of, true), (of, false), (of, true)], "{breaks}: player {i}");
            }
            assert_eq!(s.all[0].link(s.keys[1]).repair_owed, 0, "{breaks}");
            assert!(s.all[2].take_says().iter().any(|l| l.contains("too much waits")) || breaks);
            s.heard(1, 0);
            s.all[2].kept = KEPT;
            for n in 0..3 {
                s.says(0, 1, Lane::Repair, &format!("{n}{}", "x".repeat(5_000)));
            }
            s.run(500);
            assert_eq!(s.heard(1, 0).len(), 3, "{breaks}: asked for again");
        }
    }

    /// Player 0 has far more for player 1 than may be under way: it all gets there, player 2 never has to leave anything out, and their own goes first.
    #[test]
    fn a_lot_goes_on_bit_by_bit() {
        let mut s = Some4::new(3, &[(0, 1)]);
        s.run(4_000);
        for n in 0..30 {
            s.says(0, 1, Lane::Bulk, &format!("{n:02}{}", "x".repeat(300_000)));
        }
        s.says(0, 1, Lane::Bulk, &"y".repeat(3_000_000));
        let owed = s.all[0].link(s.keys[1]).queued[Lane::Bulk as usize];
        assert_eq!(owed, 30 * 300_002 + 3_000_000);
        let under_way = s.all[0].ways[&s.keys[1]].out.under_way(OF_LARGE, Lane::Bulk);
        assert!(under_way > 0 && under_way <= AT_ONCE, "{under_way}");
        s.run(8_000);
        assert_eq!(s.heard(1, 0).len(), 31);
        assert_eq!(s.all[0].link(s.keys[1]).queued, [0; 5]);
        assert_eq!(s.changes[0].len(), 1);
    }

    /// (@chunks-reviewer) As many messages as may be under way, each hardly a large one, wait with player 2, whose line takes nothing: that is no more than player 2 keeps, though sealed each is longer.
    #[test]
    fn whoever_keeps_to_what_may_be_under_way_loses_nothing() {
        let mut s = Some4::new(3, &[(0, 1)]);
        s.run(4_000);
        s.lines.lock().unwrap().waits = 10 * ROOM;
        for _ in 0..1_500 {
            s.says(0, 1, Lane::Action, &"x".repeat(LARGE + 1));
        }
        s.says(0, 1, Lane::Action, &"x".repeat(LARGE));
        let kept = s.all[0].ways[&s.keys[1]].out.under_way(OF_LARGE, Lane::Action);
        assert!(kept > AT_ONCE - 2 * LARGE as u64 && kept <= AT_ONCE, "{kept}");
        s.run(600);
        assert_eq!(s.heard(1, 0).len(), 1, "the small one alone");
        let held = &s.all[2].held[&(s.keys[0], s.keys[1])];
        assert_eq!(held.bytes[Lane::Action as usize], kept, "both count the same");
        s.lines.lock().unwrap().waits = 0;
        s.run(3_000);
        assert_eq!(s.heard(1, 0).len(), 1_500);
        assert_eq!(s.changes[0].len(), 1, "nothing was lost");
    }

    /// Both who have a link to players 0 and 1 know that these two have none, not only the one who passes it on: whoever of the two leaves last is asked. Once there is a link again it is over.
    #[test]
    fn everybody_linked_with_both_knows_that_they_have_no_link() {
        let mut s = Some4::new(4, &[(0, 1)]);
        s.run(4_000);
        let (a, b) = (s.keys[0], s.keys[1]);
        let know = |s: &Some4| {
            [0, 1, 2, 3].map(|i: usize| {
                let all = s.all[i].without_a_link();
                all.contains(&(a, b)) || all.contains(&(b, a))
            })
        };
        assert_eq!(know(&s), [false, false, true, true]);
        assert_eq!([2, 3].map(|i: usize| s.all[i].passes_on().len()).iter().filter(|n| **n > 0).count(), 1);
        s.link(0, 1, true);
        s.run(8_000);
        assert_eq!(know(&s), [false; 4]);
    }
}
