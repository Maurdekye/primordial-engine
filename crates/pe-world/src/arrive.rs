//! A player's body comes into a domain (world-model.md 8.2a): the member's own `Input::Arrive`, at the arrival spot or, for an
//! admin, wherever they choose.
//!
//! - **The newest one counts.** It ends every earlier body of its author's, also where nobody sees that now: the table
//!   ([`Arrivals`]) names the one that counts, and a place that stood still loses any other as its time goes on
//!   ([`World::take_out_old_bodies`]). So nobody has to know whether there is a body elsewhere, and nobody has two.
//! - **An away body is woken** by a form that names it. It keeps its id, moves at most 1 m, and can't fail for lack of room.
//! - **What everybody can check** decides whether it counts: a member, present wherever the check looks, and not twice within
//!   10 s. Where the body then stands is worked out by those who have the place. The others are told as of anything else.
//! - **The physics is asked before it is applied** ([`World::arrival_asks`]): whether the body fits, and whether it gets there
//!   from the arrival spot without going through a wall.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL};
use pe_core::{EntryRef, Frame, Hash, LineId, MemberKey, ObjectId, Offset, Pos};
use pe_seams::presence::{ORDINARY, Range};
use pe_seams::{Class, Note, Reason, SignedEntry, Version};
use pe_sim::Transform;

use crate::apply::Footprint;
use crate::components::{Hand, Player, ids};
use crate::here::CellState;
use crate::leave::LeaveReport;
use crate::world::{World, perm};

/// How far from the arrival spot whoever isn't an admin may choose to come in, and how far an away body may be moved as it
/// wakes, m.
pub const NEAR: f64 = 1.0;
/// How long after one arrival the next one of the same player is refused, s.
pub const APART_S: u64 = 10;
/// How long somebody has to have been away for their body to be moved as it wakes, s: or going away and coming back in turn would
/// carry it 1 m a frame.
pub const AWAY_S: u64 = 1;

/// Where a body is put instead if it doesn't fit where it was meant to go: that far from there along x and z, m, the nearest first.
const BESIDE: [[f64; 2]; 24] = beside();
/// What the check looks at around each place for the feet, m: to each side, below and above.
const ROUND: f64 = 0.5;
const UNDER: f64 = 0.5;
const OVER: f64 = 2.0;
/// How far around a place for a new body the check may look: at those beside it, and at the arrival spot.
const LOOKS: f64 = 1.8 + NEAR;

/// The smallest level that counts where somebody comes in, with cells of 8 m: those of what is larger than 12.5 cm. On smaller ones a
/// range goes only a few centimetres, and nobody could come in anywhere. Nor could anybody say whether there is room among what lies
/// on those: few have it. So it is no obstacle, and once the body is there the two meet as anything does.
pub const LEAST: i32 = ORDINARY - 2;

const fn beside() -> [[f64; 2]; 24] {
    const S: f64 = std::f64::consts::FRAC_1_SQRT_2;
    const WAYS: [[f64; 2]; 8] = [[1.0, 0.0], [0.0, 1.0], [-1.0, 0.0], [0.0, -1.0], [S, S], [-S, S], [-S, -S], [S, -S]];
    let mut out = [[0.0; 2]; 24];
    let mut i = 0;
    while i < 24 {
        let far = 0.6 * (i / 8 + 1) as f64;
        out[i] = [WAYS[i % 8][0] * far, WAYS[i % 8][1] * far];
        i += 1;
    }
    out
}

/// An `Input::Arrive`. A heading as [`Player::heading`] has it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arrive {
    /// A new body, and every earlier one of the author's goes: at the arrival spot, or with `place` as near it as may be. An
    /// admin's may be anywhere, anybody else's at most [`NEAR`] the arrival spot. At a chosen place it isn't made if there is no
    /// room; at the arrival spot it always is.
    Anew { place: Option<Pos>, heading: u32 },
    /// The author's away `body` is here again: at `place`, at most [`NEAR`] where it stands, if it gets there, or else where it
    /// stands. If it isn't away nothing happens.
    Wakes { body: ObjectId, place: Option<Pos>, heading: u32 },
}

/// The arrival of a member that counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrived {
    /// Its frame; 0 for a body that came by no `Arrive`.
    pub at: Frame,
    /// The body it made, or would have if there had been room.
    pub body: ObjectId,
    /// Whether it was at the arrival spot.
    pub at_spot: bool,
}

/// The newest arrival of each member. It follows from the entries alone, so everybody has the same.
pub type Arrivals = BTreeMap<MemberKey, Arrived>;

/// The table's entries (6.6): the member's key, and `frame u64 ‖ body u128 ‖ at the arrival spot u8`.
pub(crate) fn entries(t: &Arrivals) -> Vec<(Vec<u8>, Vec<u8>)> {
    let value = |a: &Arrived| {
        let mut v = a.at.0.to_le_bytes().to_vec();
        v.extend_from_slice(&a.body.to_u128().to_le_bytes());
        v.push(u8::from(a.at_spot));
        v
    };
    t.iter().map(|(k, a)| (k.0.to_vec(), value(a))).collect()
}

/// The table from its entries; `None` for any [`entries`] wouldn't write.
pub(crate) fn from_entries(entries: &[(&[u8], &[u8])]) -> Option<Arrivals> {
    let mut out = Arrivals::new();
    for (k, v) in entries {
        let key = MemberKey((*k).try_into().ok()?);
        let (at, v) = v.split_first_chunk::<8>()?;
        let (body, v) = v.split_first_chunk::<16>()?;
        let at_spot = match v {
            [0] => false,
            [1] => true,
            _ => return None,
        };
        let a = Arrived {
            at: Frame(u64::from_le_bytes(*at)),
            body: ObjectId::from_u128(u128::from_le_bytes(*body)),
            at_spot,
        };
        if key.is_logic() || out.insert(key, a).is_some() {
            return None;
        }
    }
    Some(out)
}

/// What the physics is asked before an arrival is applied: the first of `places`, each for the feet, in which a player fits and
/// which it gets to in a straight line from `from`. Then it is given to [`World::apply_arrival`] by its number.
#[derive(Clone, Debug, PartialEq)]
pub struct ArrivalAsk {
    pub from: Pos,
    pub places: Vec<Pos>,
    /// The bodies that go with this arrival, or the one that moves: as if they weren't there.
    pub own: Vec<ObjectId>,
    /// Every other player's: nobody comes to stand in one, but they are no wall on the way.
    pub others: Vec<ObjectId>,
    /// What is too small to count: as if it weren't there, since not everybody who is asked has it.
    pub small: Vec<ObjectId>,
}

/// Where somebody may come in.
enum Way {
    /// This machine can't say: something it takes isn't here, or is a guess.
    Unknown,
    /// Nowhere: farther from the arrival spot than they may choose, or where they aren't present.
    TooFar,
    Ask(ArrivalAsk),
}

fn off(p: Pos, by: [f64; 3]) -> Option<Pos> {
    p.checked_add(Offset(by)).ok()
}

/// The box around `places` with all that a check of them looks at. `None` past the end of the space.
fn around(places: &[Pos], more: f64) -> Option<(Pos, Pos)> {
    let first = *places.first()?;
    let (mut lo, mut hi) = ([0.0f64; 3], [0.0f64; 3]);
    for p in places {
        let d = (*p - first).0;
        for a in 0..3 {
            (lo[a], hi[a]) = (lo[a].min(d[a]), hi[a].max(d[a]));
        }
    }
    let side = ROUND + more;
    Some((
        off(first, [lo[0] - side, lo[1] - UNDER, lo[2] - side])?,
        off(first, [hi[0] + side, hi[1] + OVER, hi[2] + side])?,
    ))
}

/// Whether `range` holds every cell that meets the box, on every level they take part in from [`LEAST`] up. Whoever has no part in
/// ordinary cells holds no box.
fn holds_box(range: &Range, lo: &Pos, hi: &Pos) -> bool {
    range.is_everywhere()
        || range.floor() <= ORDINARY
            && (range.floor().max(LEAST)..=MAX_LEVEL).all(|level| {
                match (range.span(level), lo.cell(level), hi.cell(level)) {
                    (Some((from, to)), Some(lo), Some(hi)) => (0..3).all(|a| from[a] <= lo.c[a] && hi.c[a] <= to[a]),
                    _ => false,
                }
            })
}

impl World {
    /// The newest arrival of each member, as far as one is known: in a domain that is there whole for everybody only of those who
    /// came by an `Arrive`.
    pub fn arrivals(&self) -> &Arrivals {
        &self.arrivals
    }

    /// Where `member`, who has just been let in or back in, is to be: at their body, or, as an admission makes none, where members arrive.
    /// Nothing for somebody who came in before and has no body here: it may be elsewhere. Nor where this machine can't say where members
    /// arrive ([`Self::arrival_spot`]), or whether they came in before: that is known where nothing of it is a guess. A world that is only being
    /// fetched ([`Self::is_part`]) doesn't know what it lacks: whoever asks it has to compare the place with the one they were given.
    pub fn comes_in_at(&self, member: MemberKey) -> Option<Pos> {
        if let Some(body) = self.body_of(member) {
            return self.store.world_transform(body).map(|t| t.pos);
        }
        let bodies = self.store.registry().get(ids::PLAYER).is_some();
        let spot = self.arrival_spot().filter(|_| bodies)?;
        (!self.arrivals.contains_key(&member)).then_some(spot)
    }

    /// What the physics has to say before `entry`, stamped `frame`, is applied. `None` if it is no arrival or there is nothing to
    /// ask.
    pub fn arrival_asks(&self, frame: Frame, entry: &SignedEntry) -> Option<ArrivalAsk> {
        let e = &entry.entry;
        let Some(crate::Input::Arrive(a)) = crate::Input::decode(&e.payload).filter(|_| e.class == Class::Input) else {
            return None;
        };
        self.store.unrecorded(|| match a {
            Arrive::Anew { place, .. } => {
                self.may_arrive(frame, e.author, place).ok()?;
                match self.way_in(e.author, place) {
                    Way::Ask(ask) => Some(ask),
                    Way::Unknown | Way::TooFar => None,
                }
            }
            Arrive::Wakes { body, place, .. } => self.way_beside(frame, e.author, body, place?).ok(),
        })
    }

    /// The box that has to be here with all that lies in it for this machine to say where `entry` puts a body: every slot up to a free one, and where it may go beside that. `None` if it is no
    /// arrival. For a world that is worked out from the histories of two others: what lies there is brought in from them ([`crate::here::Here::with_around`]).
    /// Whatever place somebody chose, it stays as small as what the verdict looks at: one that is too far off is refused without a look around it (@chunks-reviewer).
    pub fn arrival_looks(&self, entry: &SignedEntry) -> Option<(Pos, Pos)> {
        let e = &entry.entry;
        let Some(crate::Input::Arrive(a)) = crate::Input::decode(&e.payload).filter(|_| e.class == Class::Input) else {
            return None;
        };
        self.store.unrecorded(|| match a {
            Arrive::Anew { place, .. } => {
                if let Some(p) = place.filter(|_| self.permits(e.author, perm::ADMIN)) {
                    return around(&[p], LOOKS);
                }
                let spot = self.join_spawn();
                let near = place.filter(|p| (*p - spot).length() <= NEAR);
                let all: Vec<Pos> = [self.first_slot(), spot].into_iter().chain(near).collect();
                let (lo, hi) = around(&all, LOOKS)?;
                // Whose hands are up to that high above or below a slot takes it.
                Some((
                    off(lo, [0.0, -crate::preset::SLOT_HEIGHT, 0.0])?,
                    off(hi, [0.0, crate::preset::SLOT_HEIGHT, 0.0])?,
                ))
            }
            Arrive::Wakes { body, place, .. } => {
                let (at, place) = (self.store.world_transform(body)?.pos, place?);
                ((place - at).length() <= NEAR).then(|| around(&[at, place], 0.0))?
            }
        })
    }

    /// What everybody can check of an arrival, by the entries alone: that its author may act here and is present wherever the
    /// check of a chosen `place` looks, and that they didn't arrive just now. After one at a chosen place, where there may have
    /// been no room, one at the arrival spot goes at once.
    fn may_arrive(&self, frame: Frame, author: MemberKey, place: Option<Pos>) -> Result<(), Reason> {
        let invalid = Reason::Invalid { field: None };
        if !self.permits(author, 0) {
            return Err(Reason::NoPermission);
        }
        if self.store.registry().get(ids::PLAYER).is_none() {
            return Err(invalid);
        }
        if let Some(p) = place {
            let (lo, hi) = around(&[p], LOOKS).ok_or(Reason::OutOfRange)?;
            if !self.is_present(&author, &lo, &hi) {
                return Err(invalid);
            }
        }
        let Some(last) = self.arrivals.get(&author).filter(|a| a.at.0 > 0) else { return Ok(()) };
        let until = Frame(last.at.0.saturating_add(APART_S * u64::from(self.rate.hz())));
        let at_once = place.is_none() && !last.at_spot && frame > last.at;
        if frame < until && !at_once {
            return Err(Reason::Cooldown { until });
        }
        Ok(())
    }

    /// Whether `who` is present wherever the box looks.
    fn is_present(&self, who: &MemberKey, lo: &Pos, hi: &Pos) -> bool {
        !self.has_ranges() || self.presences().range(who).is_some_and(|r| holds_box(r, lo, hi))
    }

    /// Whether `who` is present all around `place`, so that a body of theirs can come in there.
    pub fn may_come_in_at(&self, who: &MemberKey, place: Pos) -> bool {
        around(&[place], LOOKS).is_some_and(|(lo, hi)| self.is_present(who, &lo, &hi))
    }

    /// What would come of an arrival of `who` at the arrival spot in this state: for the log of a player who has no body.
    pub fn says_of_arriving(&self, who: MemberKey) -> String {
        let why = match self.way_in(who, None) {
            Way::Ask(_) => return "a body may come in".into(),
            Way::TooFar => return "not present around the spot".into(),
            Way::Unknown => "this machine can't say",
        };
        let coming = around(&[self.join_spawn()], LOOKS).map(|(lo, hi)| self.here().coming_around(lo, hi));
        let open = self.open();
        // In a part: only for the log, of the hands that are here.
        format!(
            "{why}; the spot is a guess since {:?}, {} hands are; on their way around it: {coming:?}",
            open.arrivals,
            self.store.iter::<Hand>().filter(|(h, _)| open.things.contains_key(h)).count()
        )
    }

    fn way_in(&self, author: MemberKey, place: Option<Pos>) -> Way {
        let from = match place {
            Some(p) if self.permits(author, perm::ADMIN) => p,
            // Everybody holds the whole domain: each puts them where it is as far as they know, and it is a guess ([`Self::arrive_input`]). A place that nobody can
            // vouch for just then would be without them for whoever stands beside them, for as long as it is one.
            _ => match self.arrival_spot().or_else(|| self.holds_all().map(|_| self.join_spawn())) {
                Some(spot) => spot,
                None => return Way::Unknown,
            },
        };
        let first = place.unwrap_or(from);
        if (first - from).length() > NEAR || !self.may_come_in_at(&author, first) {
            return Way::TooFar;
        }
        let beside = BESIDE.iter().filter_map(|[x, z]| off(first, [*x, 0.0, *z]));
        let places: Vec<Pos> = [first].into_iter().chain(beside).collect();
        let (_, own) = self.bodies_of(author);
        // Whoever comes in where nobody was wakes that place, and it is on its way for as long as its minute isn't in. In a game that works these frames out again that may be so at the very
        // frame at which they arrive, though they waited for it the first time. What lies there is here to be seen, so they come in as a guess; with the minute this is stepped once more.
        self.asks_of(from, places, own, self.holds_all().is_some())
    }

    /// `Err`: whether what it takes to say isn't here, rather than that there is nothing to ask.
    fn way_beside(&self, frame: Frame, author: MemberKey, body: ObjectId, place: Pos) -> Result<ArrivalAsk, bool> {
        let row = self.store.get::<Player>(body).filter(|p| p.owner == author && p.away != 0).ok_or(false)?;
        let at = self.store.world_transform(body).ok_or(false)?.pos;
        let long = row.stamp.saturating_add(AWAY_S * u64::from(self.rate.hz())) <= frame.0;
        if !long || (place - at).length() > NEAR {
            return Err(false);
        }
        let (lo, hi) = around(&[at, place], 0.0).ok_or(false)?;
        if !self.is_present(&author, &lo, &hi) {
            return Err(false);
        }
        let own = std::iter::once(body).chain(self.hands_on(body, author)).collect();
        match self.asks_of(at, vec![place], own, false) {
            Way::Ask(ask) => Ok(ask),
            Way::Unknown | Way::TooFar => Err(true),
        }
    }

    /// `waking`: whether a place that is on its way will do as it is here.
    fn asks_of(&self, from: Pos, places: Vec<Pos>, own: Vec<ObjectId>, waking: bool) -> Way {
        let all: Vec<Pos> = places.iter().copied().chain([from]).collect();
        let Some((lo, hi)) = around(&all, 0.0) else { return Way::Unknown };
        let least = self.least_for_arrivals();
        let here = self.here();
        let comes = |c: &CellKey| waking && here.cell(c) == Some(CellState::Coming);
        if !here.around_but(lo, hi, &|c| c.level >= least, &comes).is_here() {
            return Way::Unknown;
        }
        // In a part: those here. Any other is too far off to stand in the way.
        let players = self.store.iter::<Player>().map(|(b, _)| b).chain(self.store.iter::<Hand>().map(|(h, _)| h));
        let mine: BTreeSet<ObjectId> = own.iter().copied().collect();
        let others: BTreeSet<ObjectId> = players.filter(|x| !mine.contains(x)).collect();
        let small = match least {
            MIN_LEVEL => Vec::new(),
            _ => {
                let at = self.places();
                let near = self.things_in(&crate::here::cells_around(lo, hi)).into_iter();
                near.filter(|x| at.cell(*x).is_some_and(|c| c.level < least)).collect()
            }
        };
        Way::Ask(ArrivalAsk { from, places, own, others: others.into_iter().collect(), small })
    }

    /// The smallest level that counts where somebody comes in. All do in a domain that everybody has whole, and where players have only
    /// hands, which are small.
    pub(crate) fn least_for_arrivals(&self) -> i32 {
        let bodies = self.store.registry().get(ids::PLAYER).is_some();
        if self.has_ranges() && bodies { LEAST } else { MIN_LEVEL }
    }

    /// `member`'s player bodies here, and those with their hands: all that goes when a new one comes.
    fn bodies_of(&self, member: MemberKey) -> (Vec<ObjectId>, Vec<ObjectId>) {
        if self.store.registry().get(ids::PLAYER).is_none() {
            return (Vec::new(), Vec::new());
        }
        // In a part: those here go, the others where they are.
        let bodies: Vec<ObjectId> =
            self.store.iter::<Player>().filter(|(_, p)| p.owner == member).map(|(b, _)| b).collect();
        let all = bodies.iter().flat_map(|&b| std::iter::once(b).chain(self.hands_on(b, member))).collect();
        (bodies, all)
    }

    /// `member`'s bodies and hands here, what those hold, and all that hangs on any of it.
    pub fn on_player(&self, member: MemberKey) -> BTreeSet<ObjectId> {
        let mut all: BTreeSet<ObjectId> = self.bodies_of(member).0.into_iter().collect();
        // In a part: what of theirs is here.
        all.extend(self.store.iter::<Hand>().filter(|(_, h)| h.owner == member).map(|(x, _)| x));
        let held: Vec<ObjectId> = self.claims().filter(|(_, c)| all.contains(&c.hand)).map(|(x, _)| x).collect();
        self.with_all_below(all.into_iter().chain(held))
    }

    /// `member`'s bodies and hands here, without what they hold.
    pub fn body_and_hands(&self, member: MemberKey) -> Vec<ObjectId> {
        self.bodies_of(member).1
    }

    /// Whether `other`, a state of the same frame, was made with the same last action of `member` for each of their bodies and hands here.
    pub fn has_same_inputs(&self, other: &World, member: MemberKey) -> bool {
        let of = |w: &World, x: ObjectId| {
            let body = w.store.get::<Player>(x).map(|p| (p.stamp, p.span, p.jumps, p.away));
            let hand = w.store.get::<Hand>(x).map(|h| (h.stamp, h.span, h.prev_stamp, h.prev_span));
            (body, hand)
        };
        self.body_and_hands(member).into_iter().all(|x| of(self, x) == of(other, x))
    }

    /// [`Self::on_player`] of everybody who is present anywhere: where these are their own movements say, whoever is in which place.
    pub fn on_those_about(&self) -> BTreeSet<ObjectId> {
        self.presences().ranges().flat_map(|(m, _)| self.on_player(*m)).collect()
    }

    /// The same as [`Self::on_player`], of all players.
    pub fn on_players(&self) -> BTreeSet<ObjectId> {
        // In a part: what of theirs is here.
        let hands = self.store.iter::<Hand>().map(|(x, _)| x);
        let all: BTreeSet<ObjectId> = match self.store.registry().get(ids::PLAYER) {
            Some(_) => self.store.iter::<Player>().map(|(x, _)| x).chain(hands).collect(),
            None => hands.collect(),
        };
        let held: Vec<ObjectId> = self.claims().filter(|(_, c)| all.contains(&c.hand)).map(|(x, _)| x).collect();
        self.with_all_below(all.into_iter().chain(held))
    }

    /// The hands of `member` on their `body`.
    fn hands_on(&self, body: ObjectId, member: MemberKey) -> Vec<ObjectId> {
        let theirs = |h: &ObjectId| self.store.get::<Hand>(*h).is_some_and(|r| r.owner == member);
        self.store.children(body).filter(theirs).collect()
    }

    /// Applies an `Arrive`, for which `found` is what the physics said: which of the places it was asked for
    /// ([`Self::arrival_asks`]), `None` if none does.
    pub fn apply_arrival(
        &mut self,
        frame: Frame,
        entry: &SignedEntry,
        found: Option<usize>,
    ) -> (pe_seams::Outcome, Footprint) {
        self.found = Some(found);
        let done = self.apply_input(frame, entry);
        self.found = None;
        done
    }

    /// Which place it is to be. Without the physics, as in a world that is stepped by itself: the first.
    fn found_of<'a>(&self, ask: &'a ArrivalAsk) -> Option<&'a Pos> {
        self.found.unwrap_or(Some(0)).and_then(|n| ask.places.get(n))
    }

    pub(crate) fn arrive_input(
        &mut self,
        frame: Frame,
        (author, line, entry): (MemberKey, LineId, EntryRef),
        a: Arrive,
        notes: &mut Vec<Note>,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        match a {
            Arrive::Anew { place, heading } => {
                self.may_arrive(frame, author, place)?;
                // Before anything goes, as the physics was asked.
                let way = self.way_in(author, place);
                // Anybody but an admin comes in near that spot, also at a chosen place.
                let chose = place.is_some() && self.permits(author, perm::ADMIN);
                let is_sure = chose || self.arrival_spot().is_some();
                let (bodies, _) = self.bodies_of(author);
                self.take_bodies(&bodies, &[], Version { entry, op: 0 }, fp);
                let body = ObjectId::body(line, author, 0, frame);
                Arc::make_mut(&mut self.arrivals).insert(author, Arrived { at: frame, body, at_spot: place.is_none() });
                let feet = match &way {
                    Way::Ask(ask) => {
                        // At the arrival spot whatever is in the way.
                        self.found_of(ask).or(ask.places.first().filter(|_| place.is_none())).copied()
                    }
                    Way::TooFar if is_sure => None,
                    // Too far from where that spot is as far as this machine knows.
                    Way::TooFar | Way::Unknown => {
                        self.open_place(place.unwrap_or_else(|| self.first_slot()), frame);
                        return Ok(());
                    }
                };
                let made = feet.and_then(|feet| Some((feet, self.make_body(line, author, frame, feet, heading)?)));
                let Some((feet, made)) = made else {
                    notes.push(Note::SpawnFailed { key: author });
                    return Ok(());
                };
                let least = self.least_for_arrivals();
                let is_guess = |(lo, hi): (Pos, Pos)| {
                    self.open_around(&lo, &hi, least) || !self.here().around_from(lo, hi, least).is_here()
                };
                if !is_sure || around(&[feet], LOOKS).is_none_or(is_guess) {
                    self.mark_open(made.iter().copied(), frame);
                }
                fp.created.extend(made);
                Ok(())
            }
            Arrive::Wakes { body, place, heading } => {
                let old = self.own_body(author, body)?;
                if old.away == 0 {
                    notes.push(Note::NoEffect { op: 0 });
                    return Ok(());
                }
                let way = place.map(|p| self.store.unrecorded(|| self.way_beside(frame, author, body, p)));
                let to = way.as_ref().and_then(|w| w.as_ref().ok()).and_then(|ask| self.found_of(ask)).copied();
                let mut row = Player { stamp: frame.0, away: 0, heading, prev_heading: heading, ..old };
                let bad = |_| Reason::Invalid { field: None };
                if let Some(to) = to {
                    let was = self.store.get::<Transform>(body).copied().unwrap_or_default();
                    let at = Transform::at(to);
                    self.store.insert(body, Transform { chunk: at.chunk, pos: at.pos, ..was }).map_err(bad)?;
                    row.prev_feet = (to - Pos::ORIGIN).0;
                    fp.placed.push(body);
                }
                self.store.insert(body, row).map_err(bad)?;
                fp.players.push(body);
                // Whether it could go there is for others to say.
                if way == Some(Err(true)) {
                    let all = self.with_below([body].into());
                    self.mark_open(all, frame);
                }
                Ok(())
            }
        }
    }

    /// The body, its drawn shape and its hands, at `feet`; `None` if an id is taken or the space ends there.
    fn make_body(
        &mut self,
        line: LineId,
        member: MemberKey,
        frame: Frame,
        feet: Pos,
        heading: u32,
    ) -> Option<Vec<ObjectId>> {
        let (w, _) = self.store.unrecorded(|| self.spawn_member(line, member, 0, frame, feet)).ok()?;
        *self = w?;
        let body = ObjectId::body(line, member, 0, frame);
        let row = *self.store.get::<Player>(body)?;
        self.store.insert(body, Player { heading, prev_heading: heading, ..row }).ok()?;
        Some(self.store.unrecorded(|| self.store.subtree(body)))
    }

    /// Somebody may have come in around `feet`, or not: what lies there is a guess, as far as this machine has it.
    fn open_place(&mut self, feet: Pos, since: Frame) {
        let cell = crate::places::level_of(1.0).and_then(|level| feet.cell(level));
        if let Some(cell) = cell.filter(|c| self.here().has(c)) {
            crate::open::earlier(&mut Arc::make_mut(&mut self.open).cells, cell, since);
        }
    }

    /// Takes `bodies`, their owners' player bodies, out with their hands: what they held is let go, and what somebody put under them
    /// stays where it is. `loose` are hands that are on none of them, and go too.
    fn take_bodies(&mut self, bodies: &[ObjectId], loose: &[ObjectId], v: Version, fp: &mut Footprint) {
        if bodies.is_empty() && loose.is_empty() {
            return;
        }
        let owned = |b: &ObjectId| self.store.get::<Player>(*b).map(|p| (p.owner, *b));
        let mut hands: BTreeMap<MemberKey, Vec<ObjectId>> = BTreeMap::new();
        for (m, b) in bodies.iter().filter_map(owned) {
            hands.entry(m).or_default().extend(self.hands_on(b, m));
        }
        for h in loose {
            let m = self.store.get::<Hand>(*h).map(|r| r.owner);
            hands.entry(m.expect("a hand")).or_default().push(*h);
        }
        let mut report = LeaveReport::default();
        let before = self.store.clone();
        self.store.begin_node_log();
        for (m, mut hands) in hands {
            hands.sort_unstable();
            let theirs = |b: &&ObjectId| self.store.get::<Player>(**b).is_some_and(|p| p.owner == m);
            let theirs: Vec<ObjectId> = bodies.iter().filter(theirs).copied().collect();
            self.take_hands_and_bodies(m, hands, theirs, v, &mut report);
        }
        // What hung on them came along with them, and may come by itself from now on.
        self.settle_apart(&before);
        report.touched = self.store.take_node_log();
        fp.removed.extend(report.hands.into_iter().chain(report.bodies));
        fp.reparented.extend(report.moved.into_iter().map(|x| (x, true)));
        fp.touched.extend(report.touched);
    }

    /// Takes out of `ids`, which come from a place where time stood still, each player body that isn't the one its owner's
    /// newest arrival names, with its hands. Whoever left has none, so no body of theirs counts, and no hand that came without
    /// one. In a domain that is there whole for everybody there is none to be found.
    pub fn take_out_old_bodies(&mut self, ids: &[ObjectId]) -> Footprint {
        let mut fp = Footprint::default();
        if !self.has_ranges() || self.store.registry().get(ids::PLAYER).is_none() {
            return fp;
        }
        let old = |b: &ObjectId| {
            let counts = |p: &Player| self.arrivals.get(&p.owner).is_some_and(|a| a.body == *b);
            self.store.get::<Player>(*b).is_some_and(|p| !counts(p))
        };
        let loose = |h: &ObjectId| {
            let on = self.store.parent(*h).filter(|p| self.store.get::<Player>(*p).is_some());
            on.is_none() && self.store.get::<Hand>(*h).is_some_and(|r| !self.arrivals.contains_key(&r.owner))
        };
        let loose: Vec<ObjectId> = ids.iter().copied().filter(loose).collect();
        let old: Vec<ObjectId> = ids.iter().copied().filter(old).collect();
        self.take_bodies(&old, &loose, Version { entry: EntryRef(Hash([0; 32])), op: 0 }, &mut fp);
        fp
    }

    /// `came`, of which `ids` are to go into this world as they were at an earlier frame, without the player bodies that don't count here
    /// any more ([`Self::take_out_old_bodies`]), and what went with them. `None` if there are none. A leaving leaves no mark, so nothing else would say that they went.
    ///
    /// It goes by this world's arrivals as they are now, and they are the same for everybody at the same frame. So whoever takes something in from before
    /// a leaving has the place as those have it who went through that leaving with it: without the body.
    pub fn without_old_bodies(&self, came: &World, ids: &BTreeSet<ObjectId>) -> Option<(World, BTreeSet<ObjectId>)> {
        if !self.has_ranges() {
            return None;
        }
        let mut w = came.clone();
        w.arrivals = Arc::clone(&self.arrivals);
        // Also one that is only what something of them hangs on.
        let above = |x: &ObjectId| std::iter::successors(came.store.parent(*x), |p| came.store.parent(*p));
        let all: BTreeSet<ObjectId> = ids.iter().copied().chain(ids.iter().flat_map(above)).collect();
        let gone = w.take_out_old_bodies(&all.into_iter().collect::<Vec<_>>()).removed;
        w.arrivals = Arc::clone(&came.arrivals);
        (!gone.is_empty()).then(|| (w, gone.into_iter().collect()))
    }

    /// A body that came by no `Arrive` is the one that counts for `member`, unless another is named already. Only in a domain of
    /// which everybody has a part: in one that is there whole, everybody sees every body.
    pub(crate) fn note_body(&mut self, member: MemberKey, body: ObjectId) {
        if self.has_ranges() && self.store.registry().get(ids::PLAYER).is_some() && !self.arrivals.contains_key(&member)
        {
            Arc::make_mut(&mut self.arrivals).insert(member, Arrived { at: Frame(0), body, at_spot: true });
        }
    }

    /// From now on everybody has only a part: each player's body that is here is the one that counts.
    pub(crate) fn note_bodies(&mut self) {
        if self.store.registry().get(ids::PLAYER).is_none() {
            return;
        }
        // In a part: nobody has one yet.
        let mut all: Vec<(ObjectId, MemberKey)> = self.store.iter::<Player>().map(|(b, p)| (b, p.owner)).collect();
        all.sort_unstable();
        all.into_iter().for_each(|(b, m)| self.note_body(m, b));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_core::coords::cell_size;

    /// The table comes back from its rows, and nothing else does.
    #[test]
    fn the_table_comes_back_from_its_rows() {
        let row = |at: u64, n: u128, at_spot| Arrived { at: Frame(at), body: ObjectId::from_u128(n), at_spot };
        let t: Arrivals = [(MemberKey([3; 32]), row(700, 9, true)), (MemberKey([4; 32]), row(0, 8, false))].into();
        let rows = entries(&t);
        let read =
            |rows: &[(Vec<u8>, Vec<u8>)]| from_entries(&rows.iter().map(|(k, v)| (&k[..], &v[..])).collect::<Vec<_>>());
        assert_eq!(read(&rows), Some(t));
        #[allow(clippy::type_complexity)]
        let spoilt = |f: &dyn Fn(&mut (Vec<u8>, Vec<u8>))| {
            let mut rows = rows.clone();
            f(&mut rows[0]);
            read(&rows)
        };
        assert_eq!(spoilt(&|r| r.1[24] = 2), None);
        assert_eq!(spoilt(&|r| r.1.push(0)), None);
        assert_eq!(spoilt(&|r| _ = r.1.pop()), None);
        assert_eq!(spoilt(&|r| r.0 = vec![0; 32]), None, "world logic has no body");
    }

    /// The places beside: the nearer first, none twice, and all within 2 m.
    #[test]
    fn the_places_beside_are_near() {
        let far = |p: &[f64; 2]| (p[0] * p[0] + p[1] * p[1]).sqrt();
        assert!(BESIDE.windows(2).all(|w| far(&w[0]) < far(&w[1]) + 1e-9));
        assert!(BESIDE.iter().all(|p| (0.59..2.0).contains(&far(p))));
        let apart = |a: &[f64; 2], b: &[f64; 2]| (a[0] - b[0]).abs() + (a[1] - b[1]).abs() > 0.3;
        assert!(BESIDE.iter().enumerate().all(|(i, a)| BESIDE[..i].iter().all(|b| apart(a, b))));
    }

    /// A box is held only if every cell it meets is in range, a small one at its edge included.
    #[test]
    fn a_box_is_held_whole_or_not_at_all() {
        use pe_seams::presence::{Centres, Event, Presences, Reach, Trail};
        let at = |x: f64| off(Pos::ORIGIN, [x, 16.0, 16.0]).expect("in range");
        let me = MemberKey([1; 32]);
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::NEAR, members: vec![me] });
        let centres = Centres::of(at(16.0), -5).expect("a cell");
        t.add(Frame(1), 1, Event::Signed { who: me, centres, jumps: false });
        let now = t.at(Frame(1));
        let range = now.range(&me).expect("present");
        let (from, to) = range.span(-5).expect("a level of theirs");
        let wide = cell_size(-5).expect("a level");
        let last = (to[0] + 1) as f64 * wide;
        let holds = |x: f64| around(&[at(x)], 0.0).is_some_and(|(lo, hi)| holds_box(range, &lo, &hi));
        assert!(holds(16.0) && holds(last - 0.6) && holds(from[0] as f64 * wide + 0.6));
        assert!(!holds(last - 0.4) && !holds(last + 5.0));
    }

    /// Whoever signs where they are as a game does comes in, at the arrival spot and where they choose, and their away body moves as
    /// it wakes: standing still, when they take part in the smallest cells too, and at any speed. Not somebody so large that they have no
    /// part in ordinary cells. They stand at the edge of a cell, and the place is a metre further out. Red with every level of theirs
    /// asked, and with cells of 4 m, for whoever stands still.
    #[test]
    fn whoever_stands_still_comes_in_as_anybody_does() {
        use pe_seams::presence::Going;
        let keys = TestKeys::new(3, 2);
        let who = keys.key(0);
        for n in [1, 2] {
            for (speed, scale, comes) in
                [(0.0, 1.0, true), (1.5, 1.0, true), (12.0, 1.0, true), (500.0, 1.0, true), (0.0, 1_000.0, false)]
            {
                let how = format!("range {n}, {speed} m/s, {scale} times as large");
                let mut w = parts(&keys);
                w.present.at.set_reach(Reach::Cells(n), [who, keys.key(1)], Frame(1));
                let old = w.body_of(who).expect("a body");
                let centres = Going { at: at(0.0), speed, scale }.signs(None, Frame(2), 60).expect("a place");
                let small = centres.floor();
                assert_eq!((small < ORDINARY, small > ORDINARY), (comes && speed < 30.0, !comes), "{how}: {small}");
                w.present_input(Frame(2), who, centres, false).expect("present");

                let mut away = w.clone();
                let mut b = EntryBuilder::on_line(&keys, 0, LINE);
                let e = b.next(Class::Input, Frame(3), Bytes::from(Input::Away { body: old }.encode()));
                assert!(matches!(away.apply_input(Frame(3), &e).0, Outcome::Applied { .. }), "{how}");
                let wakes = Arrive::Wakes { body: old, place: Some(at(-0.95)), heading: 9 };
                let done = arrives(&mut away, &mut b, 103, wakes, Some(0));
                assert!(matches!(done, Outcome::Applied { .. }), "{how}: {done:?}");
                let feet = away.store.world_transform(old).expect("placed").pos;
                assert_eq!((feet - at(-0.95)).length() < 1e-6, comes, "{how}: woke at {feet:?}");
                assert_eq!(away.store.get::<Player>(old).expect("a row").away, 0, "{how}");

                for place in [None, Some(at(-0.95))] {
                    let (mut w, mut b) = (w.clone(), EntryBuilder::on_line(&keys, 0, LINE));
                    let done = arrives(&mut w, &mut b, 3, anew(place), Some(0));
                    assert_eq!(made(&done), comes, "{how}, {place:?}: {done:?}");
                }
            }
        }
    }

    /// Something of 10 cm lies 2 m from the arrival spot, or right on it. Somebody who doesn't have it, nor knows whether there is
    /// anything that small, asks the physics the same as somebody who does, and makes the same body in the same place, sure of it.
    /// What is half a metre large counts for everybody. Red with every cell asked for, and with small things not named.
    #[test]
    fn what_is_too_small_to_have_keeps_nobody_out() {
        let keys = TestKeys::new(3, 2);
        for (half, counts) in [(0.05f32, false), (0.25, true)] {
            for beside in [2.0, 0.0] {
                let how = format!("{half}, {beside} m away");
                let mut w = parts(&keys);
                let spot = w.join_spawn();
                let thing = ObjectId::from_u128(0x5a11);
                w.create(thing, None, keys.key(1), crate::GENESIS).expect("made");
                w.insert(thing, Transform::at(off(spot, [beside, 1.0, 0.0]).expect("a place"))).expect("placed");
                let kind = crate::components::body_kind::STATIC;
                w.insert(thing, crate::components::RigidBody { kind, ..crate::components::RigidBody::STATIC_DEFAULT })
                    .expect("a body");
                let kind = crate::components::shape_kind::BOX;
                w.insert(thing, crate::components::Collider { kind, size: [half; 3], ..Default::default() })
                    .expect("a shape");
                // Without this it counts as a metre large.
                w.insert(thing, crate::components::SimSize { metres: 2.0 * f64::from(half) }).expect("a size");
                assert_eq!(w.places().cell(thing).expect("a cell").level >= LEAST, counts, "{how}");
                let all: Vec<ObjectId> = w.store.objects().filter(|x| *x != thing).collect();
                let mut lacks = w.part(all).expect("a part");
                lacks.set_here(crate::here::Here::only_from(LEAST));
                let centres = Centres::of(spot, -12).expect("a place");
                let mut b = EntryBuilder::on_line(&keys, 0, LINE);
                let e = b.next(Class::Input, Frame(3), Bytes::from(Input::Arrive(anew(None)).encode()));
                let mut made_by = [&mut w, &mut lacks].map(|w| {
                    w.present_input(Frame(2), keys.key(0), centres.clone(), false).expect("present");
                    let ask = w.arrival_asks(Frame(3), &e).unwrap_or_else(|| panic!("{how}: no question"));
                    let done = w.apply_arrival(Frame(3), &e, Some(0)).0;
                    assert!(made(&done), "{how}: {done:?}");
                    let body = w.body_of(keys.key(0)).expect("a body");
                    let sure = !w.open().things.contains_key(&body);
                    (ask, body, w.store.world_transform(body).expect("placed").pos, sure)
                });
                assert_eq!(made_by[0].0.small, if counts { vec![] } else { vec![thing] }, "{how}");
                made_by[0].0.small.clear();
                assert_eq!(made_by[0], made_by[1], "{how}");
                assert!(made_by[0].3, "{how}: a guess");
            }
        }
    }

    use crate::preset::{Preset, Session, m1_session};
    use crate::{BlobStore, Input};
    use bytes::Bytes;
    use pe_seams::Outcome;
    use pe_seams::presence::{Centres, Reach};
    use pe_seams::test_util::{EntryBuilder, TestKeys};

    const LINE: LineId = LineId(Hash([7; 32]));

    fn at(x: f64) -> Pos {
        off(Pos::ORIGIN, [x, 0.0, 1.5]).expect("in range")
    }

    /// The plane with an admin and an editor, each with a body, of which everybody has only what is near them. Both stand at the
    /// arrival spot.
    fn parts(keys: &TestKeys) -> World {
        let session = Session {
            seed: 5,
            origin: Pos::ORIGIN,
            preset: Preset::Plane,
            line: LINE,
            rate: pe_seams::SimRate::DEFAULT,
            gravity: crate::GRAVITY,
            agree: b"none".to_vec(),
            members: vec![(keys.key(0), perm::ADMIN | perm::EDITOR), (keys.key(1), perm::EDITOR)],
        };
        let mut w = m1_session(&session, BlobStore::default()).expect("the plane");
        w.present.at.set_reach(Reach::NEAR, [keys.key(0), keys.key(1)], Frame(0));
        w.note_bodies();
        (0..2).for_each(|m| stands(&mut w, keys.key(m), 0.0, 1));
        w
    }

    fn stands(w: &mut World, who: MemberKey, x: f64, f: u64) {
        let centres = Centres::of(at(x), -5).expect("a place");
        w.present_input(Frame(f), who, centres, true).expect("present");
    }

    fn arrives(w: &mut World, b: &mut EntryBuilder, f: u64, a: Arrive, found: Option<usize>) -> Outcome {
        let e = b.next(Class::Input, Frame(f), Bytes::from(Input::Arrive(a).encode()));
        w.apply_arrival(Frame(f), &e, found).0
    }

    fn anew(place: Option<Pos>) -> Arrive {
        Arrive::Anew { place, heading: 9 }
    }

    fn made(o: &Outcome) -> bool {
        matches!(o, Outcome::Applied { created, .. } if !created.is_empty())
    }

    /// Somebody left, and their body lies on in a place where nobody has been since. They are back: that body isn't theirs, and the new one is, as soon as it's
    /// there. Red with any body taken that names them.
    #[test]
    fn a_body_of_an_earlier_visit_is_not_one_s_own() {
        let keys = TestKeys::new(3, 2);
        let mut w = parts(&keys);
        let seen = |w: &World| w.snapshot(Frame(0));
        let who = keys.key(0);
        let old = w.body_of(who).expect("a body");
        let mine = |w: &World| seen(w).body_of_this_visit(who, Frame(2));
        // They were let in at 2, and here they are from before that still: the end of that visit hasn't come yet. The arrivals name that body.
        assert_eq!((seen(&w).is_from_before(who, Frame(2)), mine(&w)), (true, None));
        assert_eq!((seen(&w).is_from_before(who, Frame(0)), w.arrivals()[&who].body), (false, old));
        assert_eq!(seen(&w).body_of_this_visit(who, Frame(0)), Some(old), "it is theirs in that visit");
        // As it is where the body was out of reach as they left.
        Arc::make_mut(&mut w.arrivals).remove(&who);
        w.set_member(who, 0);
        assert_eq!((seen(&w).member_since(who), seen(&w).is_from_before(who, Frame(2))), (None, false));
        w.set_member_since(who, perm::ADMIN | perm::EDITOR, Frame(2));
        assert_eq!((seen(&w).body_of(who), mine(&w)), (Some(old), None));
        assert!(!seen(&w).is_from_before(who, Frame(2)));
        let mut b = EntryBuilder::on_line(&keys, 0, LINE);
        assert!(made(&arrives(&mut w, &mut b, 3, anew(None), Some(0))));
        let new = mine(&w).expect("a body");
        assert_ne!(new, old);
    }

    /// The newest arrival names the body that counts, whether there was room for it or not. An old one that lay in a place where
    /// time stood still goes as its time goes on, with its hands and with what it held let go; so does that of somebody who
    /// left and came back. The one that counts stays.
    #[test]
    fn an_old_body_goes_when_its_place_goes_on() {
        let keys = TestKeys::new(3, 2);
        for found in [Some(0), None] {
            let (mut w, mut b) = (parts(&keys), EntryBuilder::on_line(&keys, 0, LINE));
            let (who, other) = (keys.key(0), keys.key(1));
            let stood = w.clone();
            let (old, theirs) = (w.body_of(who).expect("a body"), w.body_of(other).expect("a body"));
            let ids =
                |w: &World| -> BTreeSet<ObjectId> { [old, theirs].iter().flat_map(|b| w.store.subtree(*b)).collect() };
            let lay = ids(&stood);
            let far = at(40.0);
            stands(&mut w, who, 40.0, 700);
            let done = arrives(&mut w, &mut b, 701, anew(Some(far)), found);
            assert_eq!(made(&done), found.is_some(), "{done:?}");
            let new = ObjectId::body(LINE, who, 0, Frame(701));
            assert_eq!(w.arrivals().get(&who), Some(&Arrived { at: Frame(701), body: new, at_spot: false }));
            assert_eq!(w.body_of(who), found.map(|_| new), "the old one is gone either way");

            // Whoever has only the old place, where time stood still since frame 1.
            let elsewhere = w.part([]).expect("a part");
            let woken =
                elsewhere.woken(&stood, &lay, crate::here::Here::default(), Frame(800), &[]).expect("the same scripts");
            assert_eq!((woken.world.body_of(who), woken.world.body_of(other)), (None, Some(theirs)));
            let went = lay.iter().filter(|x| woken.went.contains(x)).count();
            assert_eq!(went, 4, "the body, its shape and its hands");
            assert!(woken.world.store.iter::<Hand>().all(|(_, h)| h.owner == other));

            // They leave and come back.
            w.set_frame(Frame(900));
            w.leave(who, EntryRef(Hash([5; 32]))).expect("a member");
            assert_eq!(w.arrivals().get(&who), None);
            w.arrive(LINE, who, Some(gov_with(&w, who)), Frame(901)).expect("a member");
            assert_eq!((w.arrivals().get(&who), w.body_of(who)), (None, None), "an admission only records them");
            let woken = w.part([]).expect("a part").woken(&stood, &lay, crate::here::Here::default(), Frame(950), &[]);
            assert_eq!(woken.expect("the same scripts").world.body_of(who), None);
        }
    }

    /// (Case 31, @provenance-eng, @engine-architect) What lies where members arrive is a guess here, as with a player who stands there and lacks something. Whoever comes in has their body here at once, as a
    /// guess, if everybody holds the whole domain; it isn't one where all is known. A machine with only a part waits for the place. Red with a body only where nothing is a
    /// guess: whoever stood there never saw them.
    #[test]
    fn whoever_comes_in_where_something_is_a_guess_is_there_at_once() {
        let keys = TestKeys::new(3, 2);
        for (holds, guess) in [(true, true), (true, false), (false, true)] {
            let (mut w, mut b) = (parts(&keys), EntryBuilder::on_line(&keys, 0, LINE));
            if holds {
                w.hold_all(Frame(0));
            }
            let who = keys.key(0);
            // Those who were there from the start go, so that this is about the place alone.
            let old = w.body_of(who).expect("a body");
            let spot = w.join_spawn();
            if guess {
                w.open_place(spot, Frame(2));
                assert!(w.arrival_spot().is_none(), "it tests nothing");
            }
            let done = arrives(&mut w, &mut b, 700, anew(None), Some(0));
            let new = w.body_of(who);
            let what = format!("holds {holds}, guess {guess}: {done:?}");
            assert_eq!(new.is_some(), holds, "{what}");
            let Some(new) = new else { continue };
            assert_ne!(new, old, "{what}");
            assert_eq!(w.arrivals()[&who].body, new, "{what}");
            let on = w.store.subtree(new);
            assert!(on.len() >= 4 && on.iter().all(|x| w.open().things.contains_key(x) == guess), "{what}");
        }
    }

    /// (Case 4, 659 to 700; found by @engine-architect) The place where members arrive is on its way, as nobody was there before whoever comes in now. They have their body at once, as a guess, wherever
    /// everybody holds the whole domain, also at a place that an admin chose. Red with no body made while the place is on its way: nobody else is there who could say that they have one, and the next one may come
    /// ten seconds later at the earliest.
    #[test]
    fn whoever_comes_in_where_a_place_is_on_its_way_is_there_at_once() {
        let keys = TestKeys::new(3, 2);
        for (holds, chosen) in [(true, false), (true, true), (false, false)] {
            let (mut w, mut b) = (parts(&keys), EntryBuilder::on_line(&keys, 0, LINE));
            if holds {
                w.hold_all(Frame(0));
            }
            let who = keys.key(0);
            let old = w.body_of(who).expect("a body");
            let spot = w.join_spawn();
            let mut here = crate::here::Here::only_from(crate::walk::ALL_FROM).with_beyond([-9; 3], [9; 3], Frame(0));
            let cell = spot.cell(ORDINARY).expect("a cell");
            here.set(cell, crate::here::Known { state: CellState::Coming, within: false });
            w.set_here(here);
            assert!(w.arrival_spot().is_none() && w.open().is_empty(), "it tests nothing");
            let done = arrives(&mut w, &mut b, 700, anew(chosen.then_some(spot)), Some(0));
            let new = w.body_of(who);
            let what = format!("holds {holds}, chosen {chosen}: {done:?}");
            assert_eq!(new.is_some(), holds, "{what}");
            let Some(new) = new else { continue };
            assert_ne!(new, old, "{what}");
            let on = w.store.subtree(new);
            assert!(on.len() >= 4 && on.iter().all(|x| w.open().things.contains_key(x)), "{what}: a guess");
        }
    }

    /// (@chunks-reviewer) Somebody who is no admin chooses where they come in, near where members arrive, while something there is a guess. Their body is one, too; and if the place is too far from that spot
    /// as far as this machine knows, it is a guess whether they are there. An admin's place doesn't go by the spot. Red with every chosen place taken for certain.
    #[test]
    fn a_chosen_place_is_as_certain_as_the_spot_it_goes_by() {
        let keys = TestKeys::new(3, 2);
        for (who, by, sure, comes) in [(1, 0.5, false, true), (1, -12.0, false, false), (0, 40.0, true, true)] {
            let (mut w, mut b) = (parts(&keys), EntryBuilder::on_line(&keys, who, LINE));
            w.hold_all(Frame(0));
            let spot = w.join_spawn();
            let place = off(spot, [by, 0.0, 0.0]).expect("in range");
            w.open_place(spot, Frame(2));
            let done = arrives(&mut w, &mut b, 700, anew(Some(place)), Some(0));
            let what = format!("{who}, {by} m off: {done:?}");
            let new = w.arrivals()[&keys.key(who)].body;
            assert_eq!(w.store.exists(new), comes, "{what}");
            match comes {
                true => assert_eq!(!w.open().things.contains_key(&new), sure, "{what}"),
                false => {
                    assert!(!matches!(done, Outcome::Applied { ref notes, .. } if !notes.is_empty()), "{what}");
                    let cell = crate::places::level_of(1.0).and_then(|level| place.cell(level)).expect("a cell");
                    assert_eq!(w.open().cells.get(&cell), Some(&Frame(700)), "{what}: the place is a guess");
                }
            }
        }
    }

    /// (@chunks-reviewer) An arrival names a place ten kilometres off, in any direction. What it has to look at stays a few metres wide: around the place for an admin, around where members arrive for
    /// anybody else, and nothing where a body is to be moved that far. Every machine that works out a return asks for what lies in that box, down to cells of 8 m. Red with the place and the
    /// arrival spot in one box.
    #[test]
    fn an_arrival_far_off_looks_no_further_than_a_near_one() {
        let keys = TestKeys::new(3, 2);
        let w = parts(&keys);
        let spot = w.join_spawn();
        let far = off(spot, [10_000.0; 3]).expect("in range");
        let near = off(spot, [0.5, 0.0, 0.0]).expect("in range");
        for (who, place, by) in [
            (0, None, spot),
            (0, Some(near), near),
            (0, Some(far), far),
            (1, None, spot),
            (1, Some(near), near),
            (1, Some(far), spot),
        ] {
            let mut b = EntryBuilder::on_line(&keys, who, LINE);
            let e = b.next(Class::Input, Frame(9), Bytes::from(Input::Arrive(anew(place)).encode()));
            let (lo, hi) = w.arrival_looks(&e).expect("an arrival");
            let what = format!("{who} at {place:?}: {lo:?} to {hi:?}");
            assert!((hi - lo).0.iter().all(|m| *m < 15.0), "{what}");
            assert!((by - lo).0.iter().zip((hi - by).0).all(|(a, b)| *a > 0.0 && b > 0.0), "{what}");
        }
        for (who, place) in [(0, far), (1, far), (0, near)] {
            let body = w.body_of(keys.key(who)).expect("a body");
            let wakes = Arrive::Wakes { body, place: Some(place), heading: 9 };
            let mut b = EntryBuilder::on_line(&keys, who, LINE);
            let e = b.next(Class::Input, Frame(9), Bytes::from(Input::Arrive(wakes).encode()));
            let at = w.store.world_transform(body).expect("placed").pos;
            assert_eq!(w.arrival_looks(&e).is_some(), (place - at).length() <= NEAR, "{who} at {place:?}");
            assert!(place != far || w.arrival_looks(&e).is_none(), "{who}");
        }
    }

    /// Whoever was just let in has no body yet, and is to be where members arrive; anybody with a body is at that. Whoever came in before
    /// and has none here isn't taken to be there, nor anybody by a machine that lacks the place. Red with the arrival spot given to
    /// everybody without a body, and with it worked out from what is here.
    #[test]
    fn whoever_was_just_let_in_is_to_be_where_members_arrive() {
        let keys = TestKeys::new(3, 3);
        let session = Session {
            seed: 5,
            origin: Pos::ORIGIN,
            preset: Preset::Plane,
            line: LINE,
            rate: pe_seams::SimRate::DEFAULT,
            gravity: crate::GRAVITY,
            agree: b"none".to_vec(),
            members: vec![(keys.key(0), perm::ADMIN | perm::EDITOR), (keys.key(1), perm::EDITOR)],
        };
        let mut w = m1_session(&session, BlobStore::default()).expect("the plane");
        let (old, new) = (keys.key(0), keys.key(2));
        w.arrive(LINE, new, Some(gov_with(&w, new)), Frame(5)).expect("let in");
        let body = w.body_of(old).expect("a body");
        assert_eq!(w.comes_in_at(old), w.store.world_transform(body).map(|t| t.pos));
        assert_eq!((w.body_of(new), w.comes_in_at(new)), (None, Some(w.join_spawn())));
        let mut nowhere = w.part([]).expect("a part");
        nowhere.set_here(crate::here::Here::only_from(-4));
        assert_eq!((nowhere.comes_in_at(old), nowhere.comes_in_at(new)), (None, None), "it lacks the place");
        // They came in where there was no room, so there is a row and no body.
        let mut b = EntryBuilder::on_line(&keys, 0, LINE);
        let _ = arrives(&mut w, &mut b, 700, anew(Some(at(40.0))), None);
        assert_eq!((w.body_of(old), w.arrivals().contains_key(&old)), (None, true));
        assert_eq!((w.comes_in_at(old), w.comes_in_at(new).is_some()), (None, true));
    }

    fn gov_with(w: &World, who: MemberKey) -> pe_seams::GovTable {
        let mut gov = w.gov_for(who, None).clone();
        gov.set_rights(who, perm::EDITOR, Frame(901));
        gov
    }

    /// Whoever isn't present where they choose to come in is refused, and it doesn't count. At the arrival spot, which not
    /// everybody can place, it counts, and there is no body.
    #[test]
    fn whoever_is_not_there_does_not_come_in_there() {
        let keys = TestKeys::new(3, 2);
        let (mut w, mut b) = (parts(&keys), EntryBuilder::on_line(&keys, 0, LINE));
        let who = keys.key(0);
        let before = w.arrivals().get(&who).copied();
        // Two cells of 32 m on every side are theirs.
        let border = 96.0;
        for x in [border - 2.0, border + 1.0, 500.0] {
            let done = arrives(&mut w, &mut b, 700, anew(Some(at(x))), Some(0));
            assert!(matches!(done, Outcome::Refused { reason: Reason::Invalid { .. }, .. }), "{x}: {done:?}");
        }
        assert_eq!(w.arrivals().get(&who).copied(), before);
        assert!(made(&arrives(&mut w.clone(), &mut b, 700, anew(Some(at(border - 4.0))), Some(0))));
        stands(&mut w, who, 500.0, 700);
        let done = arrives(&mut w, &mut b, 701, anew(None), Some(0));
        assert!(
            matches!(&done, Outcome::Applied { created, notes, .. }
            if created.is_empty() && notes[..] == [Note::SpawnFailed { key: who }]),
            "{done:?}"
        );
        assert_eq!((w.body_of(who), w.arrivals()[&who].at), (None, Frame(701)));
    }

    /// Whoever lacks the place knows as well as the others which body counts now, and that they don't know where it is.
    #[test]
    fn whoever_lacks_the_place_knows_that_it_counts() {
        let keys = TestKeys::new(3, 2);
        let (mut w, mut b) = (parts(&keys), EntryBuilder::on_line(&keys, 1, LINE));
        let mut far = w.part([]).expect("a part");
        let mut here = crate::here::Here::only_from(-4);
        let level = crate::places::level_of(1.0).expect("a level");
        let cell = at(0.0).cell(level).expect("a cell");
        far.set_here(here.clone());
        let mut lacks_beside = far.clone();
        here.set(cell, crate::here::Known { state: crate::here::CellState::Whole { since: Frame(1) }, within: true });
        lacks_beside.set_here(here);
        let e = b.next(Class::Input, Frame(700), Bytes::from(Input::Arrive(anew(None)).encode()));
        assert!(w.arrival_asks(Frame(700), &e).is_some() && far.arrival_asks(Frame(700), &e).is_none());
        assert!(made(&w.apply_arrival(Frame(700), &e, Some(0)).0));
        for (m, open) in [(&mut far, false), (&mut lacks_beside, true)] {
            assert!(matches!(m.apply_input(Frame(700), &e).0, Outcome::Applied { .. }));
            assert_eq!((m.arrivals(), m.body_of(keys.key(1))), (w.arrivals(), None));
            assert_eq!(m.open().cells.contains_key(&cell), open);
        }
    }

    /// (Case 45, `l45-899a`; @provenance-eng, @engine-architect, @chunks-reviewer) Somebody's body, its shape and its hands were a guess here, in two places. They leave, come in anew without having left, or do
    /// both: nobody can ever say how these really are, but that they are gone is certain, so neither they nor the places they were in are a guess any more. A crate elsewhere that is one stays one, with
    /// its place, and so does a new body that comes in where something is a guess. What an edit deleted as a guess stays one too: whoever has it for real may still say so. Red with the marks left where
    /// they were.
    #[test]
    fn the_marks_of_a_body_that_is_gone_go_with_it() {
        use crate::components::{Collider, shape_kind};
        use crate::edit::{Actor, Op, Target, Transaction};
        let keys = TestKeys::new(3, 2);
        let [crate_, box_] = [0xc0u128, 0xb0].map(ObjectId::from_u128);
        for holds in [false, true] {
            for (leaves, comes) in [(true, false), (false, true), (true, true)] {
                let what = format!("holds {holds}, leaves {leaves}, comes {comes}");
                let (who, other) = (keys.key(1), keys.key(0));
                let mut w = parts(&keys);
                if holds {
                    w.hold_all(Frame(0));
                }
                for (id, x) in [(crate_, 400.0), (box_, 600.0)] {
                    w.create(id, None, other, crate::GENESIS).expect("made");
                    w.insert(id, pe_sim::Transform::at(at(x))).expect("placed");
                    let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
                    w.insert(id, shape).expect("a shape");
                }
                let old = w.body_of(who).expect("a body");
                let theirs = w.store.subtree(old);
                assert!(theirs.len() >= 4, "{what}: the body, its shape and its hands");
                w.mark_open(theirs.iter().copied().chain([crate_, box_]), Frame(3));
                w.follow_open();
                w.insert(old, pe_sim::Transform::at(at(200.0))).expect("moved");
                w.follow_open();
                let place = |w: &World, x| w.places().cell(x).expect("a cell");
                let kept = BTreeSet::from([place(&w, crate_), place(&w, box_)]);
                let been = w.open().cells.keys().filter(|c| !kept.contains(c)).count();
                assert!(been >= 2, "{what}: {been} places, it tests nothing");

                let mut admin = EntryBuilder::on_line(&keys, 0, LINE);
                let t = Transaction {
                    inline: vec![],
                    actor: Actor::Person,
                    label: None,
                    preconditions: vec![],
                    ops: vec![Op::Delete { id: Target::Existing(box_) }],
                    blobs: vec![],
                };
                let e = admin.next(Class::Edit, Frame(890), Bytes::from(t.encode()));
                let done = w.apply_edit(Frame(890), &e).0;
                assert!(matches!(done, Outcome::Applied { .. }) && !w.store.exists(box_), "{what}: {done:?}");
                w.set_frame(Frame(900));
                if leaves {
                    w.leave(who, EntryRef(Hash([5; 32]))).expect("a member");
                }
                if leaves && comes {
                    w.arrive(LINE, who, Some(gov_with(&w, who)), Frame(901)).expect("a member");
                    // As once it is known how their last time ended.
                    let (centres, hz) = (Centres::of(at(0.0), -5).expect("a place"), w.rate.hz());
                    w.present.at.sign(who, centres, true, Frame(901), hz).expect("present");
                }
                let mut new = Vec::new();
                if comes {
                    let mut b = EntryBuilder::on_line(&keys, 1, LINE);
                    let done = arrives(&mut w, &mut b, 902, anew(None), Some(0));
                    if holds {
                        assert!(made(&done), "{what}: {done:?}");
                        new = w.store.subtree(w.body_of(who).expect("a new one"));
                    }
                }
                w.follow_open();
                assert!(theirs.iter().all(|x| !w.store.exists(*x)), "{what}: gone");
                let open = w.open();
                assert!(theirs.iter().all(|x| !open.things.contains_key(x) && !open.been.contains_key(x)), "{what}");
                let guesses: BTreeSet<ObjectId> = open.things.keys().copied().collect();
                assert!(guesses.contains(&crate_) && guesses.contains(&box_), "{what}: {guesses:?}");
                assert!(guesses.iter().all(|x| [crate_, box_].contains(x) || new.contains(x)), "{what}: {guesses:?}");
                let stay: BTreeSet<CellKey> = open.cells.keys().copied().collect();
                assert!(kept.is_subset(&stay), "{what}: {stay:?}");
                if !comes {
                    assert_eq!(stay, kept, "{what}");
                }
            }
        }
    }
}
