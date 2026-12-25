//! (Regions, step 2; divergence.md 4.5f) A pull that takes one place first: what lies around the asker's body goes into the
//! replica as soon as it is there, and the rest follows in portions, up to the whole image.
//!
//! **One walk.** It is the descent of any image's pull, each node and record checked by what the one above names. Only its
//! order differs: a cube that isn't near yet is put on a list with the hash its parent names it by ([`Place::left`]), and
//! taken from there later. So the list is what is still missing, whoever said what, and the pull is over when it is empty.
//!
//! **Rings.** What is fetched next is the smallest ring around the body, where it is now, that something is missing in
//! ([`ring`]). Each goes by distance and size alike, so a hill is fetched long before the gravel beside it.
//!
//! **A portion** goes to the replica ([`Replica::take_portion`]) once a ring is in, and has to be as much as all before it,
//! since each is stepped up from the image's frame. What the body has come close to doesn't wait for that, whether it is only
//! fetched now or came with a wide ring long before, but goes at most every [`SOON`]. While the replica steps one up, which takes the longer the more time has passed since, the next isn't given
//! yet, and what it will hold is fetched on: the ground ahead is asked for all along. Only the last one waits for the one
//! before it with nothing left to fetch.
//!
//! **A body's physics** are many times as long as its record, and a portion can't go without those of all its bodies. So they are
//! fetched along the way, a second's worth of the line behind the records at most: else a large portion would wait minutes for them, and
//! whatever the body comes close to with it.

use super::*;

use pe_seams::placed::{GROUPS, STATICS, read_record};
use pe_seams::{CellKey, Portion, Pos};

/// How often what lies close to the body may go in, however little it is.
const SOON: Duration = Duration::from_secs(2);

/// How often the source is asked for something small while the replica works on what was fetched: it lets the image go
/// when nothing is asked for ([`Config::t_join`]).
const NUDGE: Duration = Duration::from_secs(8);

/// How long an answer by a place is at first, before the line's speed is known, and at least: a second's worth of a line that
/// carries half a megabit.
const ANSWER_FIRST: usize = 256 << 10;
const ANSWER_LEAST: usize = 64 << 10;

/// What a body's physics take at first, before any came.
const BODY_GUESS: usize = 2_500;

/// The rings around the body, from 0: all that can reach to within 16 m of it, then twice as far and by size four times as
/// far each time, and in the end everything. The third has what is in range by default: a thing's own cell and two more on
/// each side (regions' frame, 3).
fn ring(at: Pos, n: u32) -> Near {
    match n {
        0..=8 => Near { at, metres: 16 << n, eighths: if n == 0 { 1 } else { 1 << (2 * n) } },
        _ => Near { at, metres: 0, eighths: Near::ALL },
    }
}
const RINGS: u32 = 9;

/// The cube that what is at `path` lies in; `None` for what belongs to no place and for what is in a thing.
fn cube_of(path: &TreePath) -> Option<CellKey> {
    let TreePath::Placed { at, .. } = path else { return None };
    match at {
        Placed::Cubes(c) | Placed::Cell(c) | Placed::Things { cell: c, .. } | Placed::Gone { cell: c, .. } => Some(*c),
        Placed::Root | Placed::Thing(_) | Placed::Parts { .. } | Placed::Nowhere(_) | Placed::Left { .. } => None,
    }
}

/// The cell or cube that `w` lies in, which is at `path`: a thing in the cell it was found in, with all that belongs to it.
pub(super) fn lies(path: &TreePath, w: &Want) -> Option<(DomainId, CellKey)> {
    let own = match path {
        TreePath::Placed { domain, .. } => cube_of(path).map(|c| (*domain, c)),
        _ => None,
    };
    own.or(w.lies)
}

/// Whether what is at `path` may be near: whatever isn't in a cube is, and a cube by its size and distance.
pub(super) fn is_near(path: &TreePath, near: &Near) -> bool {
    cube_of(path).is_none_or(|c| near.has(&c))
}

/// Where a pull is with its place.
pub(super) struct Place {
    /// Where the asker's body is now ([`Diverge::stands_at`]).
    at: Pos,
    /// Somebody but the giver confirmed the image's root ([`Diverge::may_enter`]): until then nothing goes to the replica.
    may: bool,
    /// The ring that is being fetched, and what the paths under way ask for.
    ring: u32,
    pub(super) near: Near,
    /// What was seen to be there and wasn't asked for, by its path.
    pub(super) left: BTreeMap<TreePath, Want>,
    /// The body came close to something that is missing: nothing else is asked for until that is here.
    urgent: bool,
    /// Such things are in hand.
    close: bool,
    /// The cubes that something was missing from when the last portion went.
    lacked: Vec<CellKey>,
    /// Nothing more is asked for until what is in hand has gone: the body has come close to some of it.
    hold: bool,
    /// Objects that the last portion turned out to rest on, not asked for yet.
    pub(super) things: BTreeSet<ObjectId>,
    /// Bodies whose physics go with the records in hand, the static ones first, since groups lean on those.
    bodies: BTreeSet<(bool, ObjectId)>,
    asked: usize,
    parts: Vec<Bytes>,
    /// How many of the records in hand were looked through for bodies, and what one body took in the last answers.
    noted: usize,
    a_body: usize,
    /// The bytes that came for records and for bodies.
    came: [u64; 2],
    /// The portion in hand is going: nothing is fetched but what it needs.
    goes: bool,
    /// How often this portion turned out to rest on more, and on what: bodies, and objects that aren't.
    needs: u32,
    named: BTreeSet<(bool, ObjectId)>,
    /// The pull's bytes when the last portion went.
    gone: u64,
    given: Option<HostTime>,
    /// The first portion is in: the live world runs.
    pub(super) entered: bool,
    nudged: HostTime,
    /// What the line carries, in bytes a second, by the last answers, and when the last one was all here.
    speed: Option<usize>,
    last: HostTime,
}

impl Place {
    fn new(at: Pos) -> Place {
        Place {
            at,
            may: false,
            ring: 0,
            near: ring(at, 0),
            left: BTreeMap::new(),
            urgent: false,
            close: false,
            lacked: Vec::new(),
            hold: false,
            things: BTreeSet::new(),
            bodies: BTreeSet::new(),
            asked: 0,
            parts: Vec::new(),
            noted: 0,
            a_body: BODY_GUESS,
            came: [0; 2],
            goes: false,
            needs: 0,
            named: BTreeSet::new(),
            gone: 0,
            given: None,
            entered: false,
            nudged: HostTime(0),
            speed: None,
            last: HostTime(0),
        }
    }

    /// How long an answer may be: what the line carries in a second, so that what the body comes close to waits no longer for
    /// what was asked before. `cap` is the donor's own limit.
    pub(super) fn most(&self, cap: usize) -> usize {
        self.speed.unwrap_or(ANSWER_FIRST).max(ANSWER_LEAST).min(cap)
    }

    /// The same for an answer of records, with room for the physics of their bodies.
    pub(super) fn most_records(&self, cap: usize) -> usize {
        // Four times the records' bytes, until it shows.
        let [records, bodies] = if self.came[1] > 0 { self.came } else { [1, 3] };
        let part = self.most(cap) as u64 * records / (records + bodies);
        (part as usize).max(ANSWER_LEAST / 4)
    }

    /// An answer of `came` bytes, asked for at `asked`, is all here: the line had nothing else since then, or since the answer
    /// before it. A short one says nothing: most of its time is the way there and back.
    pub(super) fn measure(&mut self, came: usize, asked: HostTime, now: HostTime) {
        let took = now.0.saturating_sub(asked.max(self.last).0).max(1_000_000);
        self.last = now;
        self.came[0] += came as u64;
        if came < ANSWER_LEAST / 2 {
            return;
        }
        let speed = (came as i128 * 1_000_000_000 / i128::from(took)) as usize;
        self.speed = Some(self.speed.map_or(speed, |was| was / 2 + speed / 2));
    }

    /// Keeps `w` for later if it isn't near; else gives it back.
    pub(super) fn sort(&mut self, w: Want) -> Option<Want> {
        match &w.what {
            Wanted::Path { path, .. } if !is_near(path, &self.near) => {
                self.left.insert(path.clone(), w);
                None
            }
            _ => Some(w),
        }
    }

    /// Puts what a request left open back: what lies in a cube to the list, since the body may be elsewhere by now.
    pub(super) fn put_back(&mut self, w: Want) -> Option<Want> {
        match &w.what {
            Wanted::Path { path, .. } if cube_of(path).is_some() => {
                self.left.insert(path.clone(), w);
                None
            }
            _ => Some(w),
        }
    }

    /// Puts what isn't asked for yet on the list, unless it is close to the body: also a thing of which nothing is here, or only its
    /// node, as what is wanted of it. A wide ring has thousands of those, and all would go before what the body has come close to.
    pub(super) fn put_aside(&mut self, w: Want) -> Option<Want> {
        let w = self.put_back(w)?;
        // What a portion rests on is wanted wherever it lies.
        if self.needs > 0 {
            return Some(w);
        }
        let near = ring(self.at, 0);
        let Some((domain, _)) = w.lies.filter(|(_, c)| !near.has(c)) else { return Some(w) };
        let id = match (&w.what, w.above.last().map(|n| &**n)) {
            (Wanted::Path { path: TreePath::Placed { at: Placed::Thing(id), .. }, .. }, _) => *id,
            // A thing alone. One with parts stays whole.
            (Wanted::Key(LeafKey::Placed(id)), Some(Node::Thing { id: of, parts, .. }))
                if id == of && Some(*parts) == Node::Empty.hash() =>
            {
                *id
            }
            _ => return Some(w),
        };
        self.left.insert(TreePath::Placed { domain, at: Placed::Thing(id) }, w);
        None
    }

    /// The smallest ring, up to the one being fetched, in which something is missing, with that.
    fn next(&self) -> Option<(u32, Near, Vec<TreePath>)> {
        // A portion that rests on more waits for that alone.
        if self.needs > 0 {
            return None;
        }
        let most = if self.urgent { 0 } else { self.ring };
        (0..=most).find_map(|n| {
            let near = ring(self.at, n);
            let paths: Vec<TreePath> = self
                .left
                .iter()
                .filter(|(p, w)| lies(p, w).is_none_or(|(_, c)| near.has(&c)))
                .map(|(p, _)| p.clone())
                .collect();
            (!paths.is_empty()).then_some((n, near, paths))
        })
    }

    /// Whether something is still to be asked for before a portion may go.
    pub(super) fn open(&self) -> bool {
        !self.things.is_empty() || !self.hold && self.next().is_some_and(|(n, ..)| n == 0 || !self.owes())
    }

    /// Whether the bodies come first: more of their physics is owed than the line carries in a second. Before the first portion nothing
    /// is, since all of it may yet go in as one.
    fn owes(&self) -> bool {
        self.entered && self.bodies.len() * self.a_body >= self.speed.unwrap_or(ANSWER_FIRST).max(ANSWER_LEAST)
    }

    /// Whether something else goes before what is asked for now: what the body has come close to, or its bodies.
    pub(super) fn turns(&self) -> bool {
        self.hold || self.owes() || self.entered && !self.urgent && self.turns_to_place()
    }

    /// Whether the replica lacks something that the body has come close to, and all of that is in hand.
    fn holds_what_is_close(&self) -> bool {
        let near = ring(self.at, 0);
        self.entered && self.lacked.iter().any(|c| near.has(c)) && !self.turns_to_place()
    }

    /// Looks at that anew, where `room` says whether the replica has room for a portion.
    pub(super) fn look_close(&mut self, now: HostTime, room: impl FnOnce() -> bool) {
        let may = self.needs == 0 && self.given.is_some_and(|t| now >= t.plus(SOON));
        self.hold = may && self.holds_what_is_close() && room();
    }

    /// Whether something the body has come close to isn't here.
    fn turns_to_place(&self) -> bool {
        self.next().is_some_and(|(n, ..)| n == 0)
    }

    /// Looks through the records that came since it was last asked, for the bodies among them.
    pub(super) fn note_new(&mut self, records: &[Record]) {
        let new = records.get(self.noted..).unwrap_or_default();
        self.note_bodies(new.iter().map(|r| (&r.key, &r.bytes)));
        self.noted = records.len();
    }

    /// What to ask for next, taken off the list.
    pub(super) fn pick(&mut self) -> Vec<Want> {
        let Some((n, near, paths)) = self.next() else { return Vec::new() };
        self.urgent |= n == 0 && self.entered;
        self.near = near;
        paths.iter().filter_map(|p| self.left.remove(p)).collect()
    }

    /// The bodies among these records: the physics of each has its hash in the record of its object, a group in that of its
    /// least member.
    fn note_bodies<'a>(&mut self, records: impl IntoIterator<Item = (&'a LeafKey, &'a Bytes)>) {
        for (key, bytes) in records {
            match key {
                LeafKey::Placed(id) => {
                    let rows = read_record(bytes).map(|(_, rows)| rows).unwrap_or_default();
                    for (t, moves) in [(STATICS, false), (GROUPS, true)] {
                        if rows.iter().any(|(table, _)| *table == t) {
                            self.bodies.insert((moves, *id));
                        }
                    }
                }
                LeafKey::Rows { table: t @ (STATICS | GROUPS), id } => drop(self.bodies.insert((*t == GROUPS, *id))),
                _ => {}
            }
        }
    }

    /// The bodies to ask for next: their physics come whole, however long that is.
    pub(super) fn ask_bodies(&mut self, cap: usize) -> Vec<ObjectId> {
        let some = (self.most(cap) / self.a_body.max(1)).clamp(16, MAX_ITEMS);
        let ids: Vec<ObjectId> = self.bodies.iter().take(some).map(|(_, id)| *id).collect();
        self.asked = ids.len();
        ids
    }

    /// The cubes that something is missing from.
    fn missing(&self) -> Vec<CellKey> {
        let cubes: BTreeSet<CellKey> = self.left.iter().filter_map(|(p, w)| Some(lies(p, w)?.1)).collect();
        cubes.into_iter().collect()
    }
}

impl Diverge {
    /// The pull just started takes what lies around `stands` first. Without a place it is a whole image's.
    pub(crate) fn pull_near(&mut self, stands: Option<Pos>) {
        if let Some(rep) = &mut self.repair {
            rep.place = stands.map(|at| Box::new(Place::new(at)));
        }
    }

    /// The root of the image accepted with [`Diverge::accept_near`] is more than its giver's word: from now on what lies around my
    /// body may go in before all of it is here. Never said, it goes in as a whole.
    pub fn may_enter(&mut self) {
        if let Some(p) = self.repair.as_mut().and_then(|r| r.place.as_mut()) {
            p.may = true;
        }
    }

    /// Where my body is now, each tick: what the pull under way fetches next goes by that ([`Diverge::accept_near`]).
    pub fn stands_at(&mut self, at: Pos) {
        if let Some(p) = self.repair.as_mut().and_then(|r| r.place.as_mut()) {
            p.at = at;
        }
    }

    /// Around which place the pull under way fetches first, if it does: the one its giver named, until this player has a body.
    pub fn pulls_near(&self) -> Option<Pos> {
        Some(self.repair.as_ref()?.place.as_ref()?.at)
    }

    /// The descent has everything it asked for. `true` if that is a whole image after all, which goes in as one: all of it
    /// came before anything went to the replica.
    pub(super) fn ring_done(&mut self, replica: &mut dyn Replica, source: &mut dyn EntrySource, now: HostTime) -> bool {
        let Some(rep) = &mut self.repair else { return false };
        let Some(p) = &mut rep.place else { return true };
        if p.given.is_none() && p.left.is_empty() {
            rep.place = None;
            rep.physics = Some(replica.domain());
            return true;
        }
        p.note_new(&rep.records);
        let fresh = rep.bytes - p.gone;
        p.close |= std::mem::take(&mut p.urgent) | std::mem::take(&mut p.hold);
        // Nothing is, where it was turned away and the body has gone on since.
        let some = !rep.records.is_empty() || !rep.large.is_empty();
        let soon = p.close && some && p.given.is_some_and(|t| now >= t.plus(SOON));
        // One that turned out to rest on more goes as soon as that is here, and the last one once nothing else is to be fetched.
        // Any other waits for room, and the first until it may, with more fetched meanwhile; if that one never may, all of it goes
        // in as one.
        let goes = match p.given {
            None => p.may,
            Some(_) if p.needs > 0 || p.left.is_empty() => true,
            Some(_) => match replica.portion(source) {
                PortionState::Refused(e) => {
                    self.portion_refused(e);
                    return false;
                }
                state => state == PortionState::Idle && (soon || fresh >= p.gone),
            },
        };
        if goes {
            self.portion_parts(replica, source, now);
            return false;
        }
        if p.owes() {
            rep.phase = Phase::Bodies { asked: false };
            self.ask(now);
            return false;
        }
        while p.ring < RINGS && p.next().is_none() {
            p.ring += 1;
        }
        self.ask(now);
        false
    }

    /// Fetches what the portion's records need besides: what was named and not carried, then the physics of its bodies. Then it
    /// waits for the replica.
    pub(super) fn portion_parts(&mut self, replica: &mut dyn Replica, source: &mut dyn EntrySource, now: HostTime) {
        let Some(rep) = &mut self.repair else { return };
        let Some(p) = &mut rep.place else { return };
        p.goes = true;
        if rep.parts_left() {
            rep.phase = Phase::Parts { asked: Pull::None };
            return self.ask(now);
        }
        let Some(p) = &mut rep.place else { return };
        // Those that came in pieces are whole now.
        let large = rep.large.iter().filter_map(|(k, l)| l.whole(*k)).collect::<Vec<_>>();
        p.note_bodies(large.iter().map(|r| (&r.key, &r.bytes)));
        rep.records.extend(large);
        p.noted = rep.records.len();
        rep.large.clear();
        if p.bodies.is_empty() {
            rep.phase = Phase::Portion { given: false };
            p.nudged = now;
            self.portion_tick(replica, source, now);
        } else {
            rep.phase = Phase::Bodies { asked: false };
            self.ask(now);
        }
    }

    /// Physics that were asked for. Unchecked here: the replica holds each against the hash in its record.
    pub(super) fn on_bodies(
        &mut self,
        part: Bytes,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
    ) {
        let Some(rep) = &mut self.repair else { return };
        let (Phase::Bodies { asked: asked @ true }, Some(p)) = (&mut rep.phase, &mut rep.place) else {
            self.counters.stale_replies += 1;
            return;
        };
        *asked = false;
        (rep.sent_at, rep.busy) = (now, 0);
        rep.bytes += part.len() as u64;
        p.came[1] += part.len() as u64;
        let asked = std::mem::take(&mut p.asked);
        p.a_body = p.a_body / 2 + part.len() / asked.max(1) / 2;
        for _ in 0..asked {
            p.bodies.pop_first();
        }
        p.parts.push(part);
        if p.goes {
            return self.portion_parts(replica, source, now);
        }
        // Along the way: the tree again once none is left, or something has come close.
        if p.bodies.is_empty() || p.turns_to_place() {
            rep.phase = Phase::Tree(Descent::default());
            if !p.open() {
                self.ring_done(replica, source, now);
                return;
            }
        }
        self.ask(now);
    }

    /// Hands the portion in hand to the replica once it has room, and goes on by what it says of the last one.
    pub(super) fn portion_tick(&mut self, replica: &mut dyn Replica, source: &mut dyn EntrySource, now: HostTime) {
        let Some(rep) = &mut self.repair else { return };
        let (Phase::Portion { given }, Some(p)) = (&mut rep.phase, &mut rep.place) else { return };
        // Of a pull's first portion nothing was said yet: whatever the replica has is of an earlier pull, and goes with that.
        let starts = p.given.is_none();
        let state = if starts { PortionState::Idle } else { replica.portion(source) };
        // One that rests on more waits for it; any other for the one before it.
        let takes = state == PortionState::Idle || p.needs > 0 && matches!(state, PortionState::Needs { .. });
        if !*given {
            if takes {
                (*given, p.close) = (true, false);
                (p.goes, p.noted) = (false, 0);
                p.gone = rep.bytes;
                p.given = Some(now);
                p.lacked = p.missing();
                self.counters.portions_given += 1;
                let at = CutRef { line: rep.at.line, height: SIGNED_HEIGHT, frame: rep.at.frame };
                let portion = Portion {
                    starts,
                    cut: Cut { at, heads: rep.heads.clone() },
                    target_root: rep.target,
                    records: std::mem::take(&mut rep.records),
                    blobs: std::mem::take(&mut rep.blobs).into_values().collect(),
                    bodies: std::mem::take(&mut p.parts),
                    missing: p.lacked.clone(),
                };
                return replica.take_portion(portion, source);
            }
            // The one before it failed where the live world would have taken its place.
            if let PortionState::Refused(e) = state {
                return self.portion_refused(e);
            }
            return self.nudge(now);
        }
        match state {
            PortionState::Making => self.nudge(now),
            PortionState::Needs { objects, bodies } => {
                p.needs += 1;
                // Things hang under one another as deep as somebody built them, and each try shows one more of them. What was
                // asked for already and still isn't here is what the source leaves out.
                let named = objects.iter().map(|id| (false, *id)).chain(bodies.iter().map(|id| (true, *id)));
                if named.filter(|n| p.named.insert(*n)).count() == 0 {
                    self.notes.push(format!(
                        "an image's source left out what its own parts rest on: {} objects and {} bodies after {} tries",
                        objects.len(),
                        bodies.len(),
                        p.needs
                    ));
                    self.counters.source_faults += 1;
                    self.repair = None;
                    return self.image_ended(|donor| ImageEvent::Lost { donor, why: LostWhy::BadParts });
                }
                p.things.extend(objects);
                p.bodies.extend(bodies.into_iter().map(|id| (true, id)));
                if p.things.is_empty() {
                    return self.portion_parts(replica, source, now);
                }
                rep.phase = Phase::Tree(Descent::default());
                self.ask(now);
            }
            PortionState::Refused(e) => self.portion_refused(e),
            // It is right. The last one ends the pull once it is the live world.
            PortionState::Stepping if p.left.is_empty() => {}
            PortionState::Idle if p.left.is_empty() => {
                let (frame, root) = (rep.at.frame, rep.target);
                self.repair = None;
                self.drop_blob_cache();
                self.image_ended(|donor| ImageEvent::Imported { donor, frame, root });
            }
            PortionState::Stepping | PortionState::Idle => {
                p.needs = 0;
                p.named.clear();
                let first = !std::mem::replace(&mut p.entered, true);
                while p.ring < RINGS && p.next().is_none() {
                    p.ring += 1;
                }
                rep.phase = Phase::Tree(Descent::default());
                let frame = rep.at.frame;
                if first {
                    self.image_entered(frame);
                }
                self.ask(now);
            }
        }
    }

    /// Asks for something small now and then, while nothing else is asked for: the source lets the image go otherwise.
    fn nudge(&mut self, now: HostTime) {
        let Some(rep) = &mut self.repair else { return };
        let Some(p) = rep.place.as_mut().filter(|p| now >= p.nudged.plus(NUDGE)) else { return };
        p.nudged = now;
        let (to, paths) = (rep.sources[rep.src], vec![(TreePath::World, Reach::Bare)]);
        let m = Msg::NodeRequest { at: rep.at, root: rep.target, re: 0, paths };
        self.send(to, m);
    }

    /// A portion can't go in: its parts are no good or its root isn't the signed one, or a local error. What is in stays.
    fn portion_refused(&mut self, error: ImportError) {
        self.repair = None;
        let parts = matches!(
            error,
            ImportError::BadProof(_)
                | ImportError::PhysicsCheck
                | ImportError::BadBlob(_)
                | ImportError::MissingBlob(_)
        );
        self.counters.source_faults += u64::from(parts);
        self.image_ended(|donor| match parts {
            true => ImageEvent::Lost { donor, why: LostWhy::BadParts },
            false => ImageEvent::ImportFailed { donor, error },
        });
    }
}
