//! (Regions: every player holds the whole domain) What others say of the places they are in goes in ([`pe_seams::far`], `pe_world::far`).
//!
//! - **Where this machine's player isn't, an answer goes in at the frame that is stepped next.** Nothing that runs here has anything to do with it, so no frame is
//!   stepped again for it: with an answer from each player every few seconds that would never end. It is kept beside the entries like what arrives
//!   ([`super::cells`]), so a roll-back to before it puts it in again at the same frame.
//! - **The edits since its own frame are judged again on it** each time it goes in, as they are then: a late one among them is on top of it too.
//! - **If one comes out differently for something that runs here,** the answer goes in at that edit's frame instead, and the frames since are stepped again.
//! - **Where this machine's player is, but began with an old copy,** the answer comes in as a place does that is fetched: as of its own frame, exactly.
//! - What this machine has worked out itself all the while stays as it is ([`World::has_followed`]).

use std::sync::RwLock;

use pe_sim::{Component, ComponentId};
use pe_core::coords::CellKey;
use pe_seams::far::{Answer, PlaceIs, WentIn};
use pe_seams::presence::Presences;
use pe_seams::presence::walking::NotTaken;
use pe_world::World;
use pe_world::components::{Collider, RigidBody};
use pe_world::far::{Again, Edit};
use pe_world::here::{CellState, Known};
use pe_world::open::CellHash;
use pe_world::places::Places;

use super::cells::{Arrival, ArriveError};
use super::*;
use crate::by_place::Before;
use crate::world::Change;

/// For how long an edit is kept to be judged again, in seconds. An answer from before that is thrown away: whoever has it is asked for a newer one.
const KEPT: u64 = 90;

/// An answer, as it goes in at some frame.
#[derive(Clone, Debug)]
pub(super) struct GoesIn {
    from: MemberKey,
    at: Frame,
    since: Option<Frame>,
    places: Vec<(CellKey, PlaceIs)>,
    /// Those of `places` that are right as of the frame at which it goes in, since nobody has been there ([`ReplicaImpl::own_goes_in`]).
    alone: BTreeSet<CellKey>,
    /// What an edit from before this world began deleted by name: that stays gone, and all that hung below it.
    gone: BTreeSet<ObjectId>,
    also: BTreeSet<ObjectId>,
    /// What it brings; `None` if it only says that something is the same.
    brings: Option<Arrival>,
}

#[derive(Debug, Default)]
struct Lists {
    /// By the frame at which they go in.
    answers: BTreeMap<Frame, Vec<Arc<GoesIn>>>,
    /// Those of the live line, by the frame they are stamped with, in the order they were applied.
    edits: BTreeMap<Frame, Vec<Edit>>,
}

/// One list for the live line and all copies that step beside it.
#[derive(Clone, Debug, Default)]
pub(super) struct Shared(Arc<RwLock<Lists>>);

impl Shared {
    fn with<T>(&self, f: impl FnOnce(&mut Lists) -> T) -> T {
        f(&mut self.0.write().unwrap_or_else(|e| e.into_inner()))
    }

    pub(super) fn at(&self, f: Frame) -> Vec<Arc<GoesIn>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).answers.get(&f).cloned().unwrap_or_default()
    }

    /// No frame before `f` is ever stepped again.
    pub(super) fn forget_below(&self, f: Frame, kept: u64) {
        self.with(|l| {
            l.answers = l.answers.split_off(&f);
            // One that is older than that, this player's own, goes in again after a roll-back like any other.
            let least = l.answers.values().flatten().map(|a| a.at).min();
            let from = Frame(f.0.saturating_sub(kept));
            l.edits = l.edits.split_off(&least.map_or(from, |least| least.min(from)));
        });
    }
}

/// A copy's own edits, from the frame on at which it began; before that they are the live line's.
#[derive(Clone, Debug, Default)]
pub(super) struct Own {
    began: Option<Frame>,
    edits: BTreeMap<Frame, Vec<Edit>>,
}

impl Own {
    pub(super) fn of_copy(began: Frame) -> Own {
        Own { began: Some(began), edits: BTreeMap::new() }
    }
}

/// Where everything lies and who is where, looked up once.
struct Now {
    places: Places,
    there: Presences,
    me: MemberKey,
}

impl Now {
    fn of(w: &World, me: MemberKey) -> Now {
        Now { places: w.places(), there: w.presences(), me }
    }
}

/// What of an answer goes in where.
struct Parted {
    /// Where this player is and hasn't followed: as of its own frame.
    here: BTreeSet<CellKey>,
    /// Everything else.
    far: GoesIn,
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// What stays of an edit's frame if it is stepped (again): nothing of it or later.
    pub(super) fn forget_edits_from(&mut self, f: Frame) {
        match self.cells.far.began {
            None => self.cells.arrivals.far().with(|l| drop(l.edits.split_off(&f))),
            Some(_) => drop(self.cells.far.edits.split_off(&f)),
        }
    }

    /// The world before `e`, if it is an edit that an answer may have to be judged with again.
    pub(super) fn before_edit(&mut self, e: &SignedEntry) -> Option<World> {
        if e.entry.class != pe_seams::Class::Edit {
            return None;
        }
        let w = self.world.part_world_mut().filter(|w| w.holds_all().is_some())?;
        w.begin_edit();
        Some(w.clone())
    }

    /// `e` was applied at `f` to `before`.
    pub(super) fn keep_edit(&mut self, f: Frame, e: &SignedEntry, before: World) {
        let Some(after) = self.world.part_world() else { return };
        let kept = Edit::new(f, e, before, after);
        match self.cells.far.began {
            None => self.cells.arrivals.far().with(|l| l.edits.entry(f).or_default().push(kept)),
            Some(_) => self.cells.far.edits.entry(f).or_default().push(kept),
        }
    }

    /// The edits stamped from `at` on and before `to`, in the order they were applied.
    fn edits_between(&self, at: Frame, to: Frame) -> Vec<Edit> {
        let shared = self.cells.far.began.map_or(to, |began| began.min(to));
        let mut out: Vec<Edit> = self.cells.arrivals.far().with(|l| match at < shared {
            true => l.edits.range(at..shared).flat_map(|(_, all)| all.iter().cloned()).collect(),
            false => Vec::new(),
        });
        if at < to {
            out.extend(self.cells.far.edits.range(at..to).flat_map(|(_, all)| all.iter().cloned()));
        }
        out
    }

    /// Whether it is this machine's player's own presence that keeps `x` going now, with whatever it touches.
    fn is_ours(&self, w: &World, now: &Now, x: ObjectId) -> bool {
        let there = |c: CellKey| now.there.present(&now.me, &c).is_some();
        let ours = |x: ObjectId| now.places.cell(x).is_some_and(there) && !w.is_copy(x);
        ours(x) || self.physics.has_body(x) && self.physics.island_of(x).into_iter().any(ours)
    }

    /// Which of the places in `a` this machine's player was in at its frame already without having followed what goes on there. Whatever comes of these has to
    /// come as of that very frame, since they run here from then on.
    fn part(&self, a: GoesIn, me: &MemberKey) -> Result<Parted, NotTaken> {
        let w = self.world.part_world().ok_or(NotTaken::Whole)?;
        let there = w.presences();
        let was_in = |c: &CellKey| there.present(me, c).is_some_and(|since| since <= a.at);
        let changed = a.places.iter().filter(|(_, is)| *is != PlaceIs::Same).map(|(c, _)| *c);
        // Also where something that runs here is a guess: only the frame itself puts that right.
        let is_guess = |c: &CellKey| w.open().cells.contains_key(c);
        let here: BTreeSet<CellKey> = changed.filter(|c| was_in(c) && (w.is_old(c) || is_guess(c))).collect();
        let mut far = a;
        far.places.retain(|(c, _)| !here.contains(c));
        Ok(Parted { here, far })
    }

    /// Something that somebody said goes in ([`pe_seams::presence::walking::Walks::take_answer`]).
    pub(super) fn take_far(&mut self, a: &Answer) -> Result<WentIn, NotTaken> {
        if self.world.part_world().is_none_or(|w| w.holds_all().is_none()) {
            return Err(NotTaken::Whole);
        }
        if a.at.0 + self.frames_kept() < self.frame.0 {
            return Err(NotTaken::TooOld);
        }
        self.put_far(a, BTreeSet::new(), BTreeSet::new())
    }

    /// What this player had to themselves in the world before this one goes in ([`pe_seams::presence::walking::Walks::take_own`]). This world began later than that, with
    /// everybody's edits up to then in it: whatever they did to these things is done again. That costs a look at each frame between the two.
    pub(super) fn own_goes_in(
        &mut self,
        a: &Answer,
        alone: &dyn Fn(&CellKey) -> bool,
        source: &dyn EntrySource,
    ) -> Result<WentIn, NotTaken> {
        if self.world.part_world().is_none_or(|w| w.holds_all().is_none()) {
            return Err(NotTaken::Whole);
        }
        if a.places.is_empty() && a.also.is_empty() {
            return Ok(WentIn::default());
        }
        let is_edit = |e: &&SignedEntry| e.entry.class == pe_seams::Class::Edit;
        let (mut edits, mut deleted) = (BTreeMap::<Frame, Vec<Edit>>::new(), BTreeSet::new());
        for f in a.at.0..self.import_at.map_or(a.at.0, |began| began.0) {
            let f = Frame(f);
            let read =
                |all: &[SignedEntry]| all.iter().filter(is_edit).map(|e| Edit::from_log(f, e)).collect::<Vec<_>>();
            let of = match source.entries_at(f) {
                Some(all) => read(all),
                None => read(&source.entries_spilled(f).ok_or(NotTaken::TooOld)?),
            };
            deleted.extend(of.iter().flat_map(Edit::deletes));
            if !of.is_empty() {
                edits.insert(f, of);
            }
        }
        self.cells.arrivals.far().with(|l| l.edits.append(&mut edits));
        let alone = a.places.iter().map(|(c, _)| *c).filter(|c| alone(c)).collect();
        self.put_far(a, alone, deleted)
    }

    /// `alone`: [`GoesIn::alone`]. `deleted`: what edits from before this world began deleted by name.
    fn put_far(
        &mut self,
        a: &Answer,
        alone: BTreeSet<CellKey>,
        deleted: BTreeSet<ObjectId>,
    ) -> Result<WentIn, NotTaken> {
        let Some(w) = self.world.part_world() else { return Err(NotTaken::Whole) };
        let me = self.cells.arrivals.me().ok_or(NotTaken::Whole)?;
        if !a.is_well_formed() {
            return Err(NotTaken::Wrong("not the form of an answer"));
        }
        if a.at > self.frame {
            return Err(NotTaken::Ahead);
        }
        // What was said before counts only as what it is: older.
        if a.since.is_some() && w.has_word_of(&a.from) >= Some(a.at) {
            return Ok(WentIn::default());
        }
        let brings = match a.bytes.is_empty() {
            true => None,
            false => Some(self.read_arrival(&a.bytes).map_err(|_| NotTaken::Wrong("bytes that can't be read"))?),
        };
        if let Some(b) = &brings {
            holds_its_word(a, b).map_err(NotTaken::Wrong)?;
        }
        let (places, also) = (a.places.clone(), a.also.iter().copied().collect());
        // Whatever is here all the same was brought back since, or the edit didn't count.
        let gone = deleted.into_iter().filter(|x| !w.store().exists(*x)).collect();
        let whole = GoesIn { from: a.from, at: a.at, since: a.since, places, alone, gone, also, brings };
        let Parted { here, far } = self.part(whole, &me)?;
        let mut out = WentIn::default();
        if !here.is_empty() {
            let Some(b) = &far.brings else { return Err(NotTaken::Wrong("said to be here, and not sent")) };
            let near = only_these(b, &here, a.at).ok_or(NotTaken::Wrong("a part that can't be taken apart"))?;
            out.things += near.ids.len();
            out.back_to = Some(a.at);
            self.arrive(near).map_err(refused)?;
        }
        // Tried first, to know at which frame it has to go in.
        let now = self.frame;
        let tried = self.judge(&far, now).map_err(|_| NotTaken::Wrong("a part of another registry"))?;
        (out.judged, out.differed) = (tried.judged, tried.differed);
        out.things += tried.ids.len();
        out.guesses = self.guesses_named(&far);
        let at = match tried.back_to {
            Some(back) => {
                self.may_begin_at(back).map_err(refused)?;
                out.back_to = Some(out.back_to.map_or(back, |b| b.min(back)));
                back
            }
            None => now,
        };
        if let Some(b) = &far.brings {
            self.by_place.arrives(b.ids.iter().copied(), now);
        }
        self.cells.arrivals.far().with(|l| l.answers.entry(at).or_default().push(Arc::new(far)));
        self.begin_again_at(at);
        Ok(out)
    }

    /// What it names that runs here and is a guess: it doesn't go in at the current frame, since that would be another one for everybody (piece 2b).
    fn guesses_named(&self, a: &GoesIn) -> Vec<ObjectId> {
        let (Some(w), Some(me)) = (self.world.part_world(), self.cells.arrivals.me()) else { return Vec::new() };
        let Some(b) = a.brings.as_ref().filter(|_| !w.open().things.is_empty()) else { return Vec::new() };
        let now = Now::of(w, me);
        b.ids.iter().copied().filter(|x| w.open().things.contains_key(x) && self.is_ours(w, &now, *x)).collect()
    }

    pub(super) fn frames_kept(&self) -> u64 {
        KEPT * u64::from(self.world.settings().rate.hz())
    }

    /// What becomes of it and the edits since, if it goes in at `f`.
    fn judge(&self, a: &GoesIn, f: Frame) -> Result<Again, PhysicsError> {
        let w = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let now = Now::of(w, self.cells.arrivals.me().ok_or(PhysicsError::InvalidValue("nobody's world"))?);
        let ours = |x: ObjectId| self.is_ours(w, &now, x);
        let named: BTreeSet<CellKey> = a.places.iter().map(|(c, _)| *c).collect();
        let bare;
        let (came, ids) = match &a.brings {
            None => {
                bare = w.part([]).map_err(|_| PhysicsError::InvalidValue("no part"))?;
                (&bare, BTreeSet::new())
            }
            Some(b) => {
                // The rest came along only for others to lean on: nobody vouches for it.
                let places = b.world.places();
                let lies = |x: ObjectId| places.cell(x).or_else(|| b.world.went_from(x));
                let is_named = |x: &ObjectId| a.also.contains(x) || lies(*x).is_some_and(|c| named.contains(&c));
                let is_guess = |x: &ObjectId| b.world.open().things.contains_key(x);
                let is_newer = |x: &ObjectId| w.counts_instead(*x, &a.from, a.at, is_guess(x));
                // What this machine worked out all the while, but as a guess, others know better.
                let is_known = |x: ObjectId| w.has_followed(x, a.at) && !w.open().things.contains_key(&x);
                let went = |x: &ObjectId| a.gone.contains(x) || w.deleted_since(*x, a.at);
                let ids = b.ids.iter().copied().filter(is_named).filter(is_newer).filter(|x| !went(x));
                let mut ids: BTreeSet<ObjectId> = ids.filter(|x| !is_known(*x) && !ours(*x)).collect();
                // An answer may bring only what lay in something that was deleted since. The edit can't delete that again, for what it names isn't here any more. But
                // the whole domain is here: what would hang on something that is nowhere went along with it.
                loop {
                    let nowhere = |p: ObjectId| !ids.contains(&p) && !w.store().exists(p);
                    let lost =
                        |x: &ObjectId| b.world.store().exists(*x) && b.world.store().parent(*x).is_some_and(nowhere);
                    let lost: Vec<ObjectId> = ids.iter().copied().filter(lost).collect();
                    if lost.is_empty() {
                        break;
                    }
                    lost.iter().for_each(|x| _ = ids.remove(x));
                }
                (&b.world, ids)
            }
        };
        w.judge_again(came, ids, &self.edits_between(a.at, f), &ours)
            .map_err(|_| PhysicsError::InvalidValue("a part of another registry"))
    }

    /// `a` goes into the running world, which stands at the start of `f`. How many things are another now.
    pub(super) fn answer_goes_in(&mut self, a: &GoesIn, f: Frame) -> Result<usize, PhysicsError> {
        let again = self.judge(a, f)?;
        let me = self.cells.arrivals.me().ok_or(PhysicsError::InvalidValue("nobody's world"))?;
        let edits = self.edits_between(Frame(f.0.saturating_sub(self.frames_kept())).min(a.at), f);
        let Again { world, mut ids, edited, .. } = again;
        let w = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let now = Now::of(w, me);
        // What is fixed and as it was stays, or all that stands on it would have to be made anew.
        let fixed = |x: ObjectId| !self.physics.has_body(x) || self.physics.is_static(x);
        let as_it_is: BTreeSet<ObjectId> =
            ids.iter().copied().filter(|&x| fixed(x) && w.same_object(&world, x)).collect();
        // Things here that the giver doesn't have where they are here, but for those that this machine or a later edit put there.
        let later = |x: &ObjectId| edits.iter().any(|e| e.at >= a.at && e.wrote().contains(x));
        // Nobody else can know of what this machine worked out last where somebody was who is gone: what they had taken along stays where it was then.
        let ends = w.ends();
        let last = self.telling.near_now();
        let is_last = |x: &ObjectId| {
            let at = now.places.cell(*x).filter(|c| now.there.in_cell(c).next().is_none());
            at.zip(last.and_then(|n| n.right_as_of(*x))).is_some_and(|(c, f)| ends.is_last_of(&c, f))
        };
        let whole: Vec<(CellKey, bool)> =
            a.places.iter().filter(|(_, is)| *is != PlaceIs::Same).map(|(c, _)| (*c, false)).collect();
        let theirs = |x: &ObjectId| a.brings.as_ref().is_some_and(|b| b.ids.contains(x));
        let mut astray = w.things_in(&whole);
        astray.retain(|x| {
            !theirs(x)
                && !is_last(x)
                && w.row_as_of(*x) < Some(a.at)
                && !later(x)
                && !w.has_followed(*x, a.at)
                && !self.is_ours(w, &now, *x)
        });
        let named = ids.clone();
        ids.retain(|x| !as_it_is.contains(x));
        let guessed: BTreeSet<ObjectId> = match &a.brings {
            None => BTreeSet::new(),
            Some(b) => {
                let is_guess = |(c, is): &(CellKey, PlaceIs)| matches!(is, PlaceIs::Guess(_)).then_some((*c, false));
                b.world.things_in(&a.places.iter().filter_map(is_guess).collect::<Vec<_>>())
            }
        };
        let bodies = self.bodies_go_in(a, &world, &ids, &edited)?;
        let before = Before::of(self.world.part_world().expect("a part"));
        let w = self.world.part_world_mut().expect("a part");
        w.keep_certain(ids.iter().copied().filter(|x| guessed.contains(x)));
        let went: BTreeSet<ObjectId> =
            ids.iter().copied().filter(|x| w.store().exists(*x) && !world.store().exists(*x)).collect();
        w.put_in(&world, &ids).map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        let mut here = w.here().clone();
        for (c, is) in &a.places {
            // An older copy that is a guess stays old, however new it is.
            if !matches!(is, PlaceIs::Guess(_)) && w.as_of(c) < Some(a.at) {
                let since = if a.alone.contains(c) { f } else { a.at };
                here.set(*c, Known { state: CellState::Whole { since }, within: false });
            }
        }
        w.set_here(here);
        // Somebody who is gone couldn't say any more that time stands there.
        let over = ends.of(&a.from).last().filter(|g| a.at <= g.last && ends.word(&a.from, g.begun).is_some());
        if let Some(g) = over {
            let cells: Vec<CellKey> = a.places.iter().map(|(c, _)| *c).collect();
            w.stand_since_the_end(&cells, g.last);
        }
        let of_answer = named.iter().copied().filter(|x| !edited.contains(x) || theirs(x));
        w.rows_are_as_of(of_answer.collect::<Vec<_>>(), a.from, a.at);
        w.are_astray(astray, a.at);
        w.came_certain(&named.difference(&guessed).copied().collect());
        if a.since.is_some() {
            w.word_is_in(a.from, a.at, &me);
        }
        // What an edit made of something old is right once everybody who knew better has had their say.
        let settled: Vec<&Edit> = edits.iter().filter(|e| e.went_by_old() && e.is_settled(w)).collect();
        for e in settled {
            let since_then = |x: &ObjectId| w.open().things.get(x) == Some(&e.at);
            let sure: Vec<ObjectId> = e.wrote().iter().copied().filter(since_then).collect();
            w.are_certain(sure);
        }
        w.follow_open();
        self.by_place.leaves(before, went);
        let stand: BTreeSet<ObjectId> =
            ids.iter().copied().filter(|x| self.world.part_world().is_some_and(|w| w.store().exists(*x))).collect();
        self.faults += u64::from(self.reconcile(f, &bodies).faults);
        self.stand_as_came(&stand)?;
        Ok(ids.len())
    }

    /// The bodies of `ids` go, and those that the answer has as they are to be come in with all that the physics has of them. Gives what is still to be done by
    /// the rows, once those are in: for what an edit changed since, and what came without its whole group.
    fn bodies_go_in(
        &mut self,
        a: &GoesIn,
        to: &World,
        ids: &BTreeSet<ObjectId>,
        edited: &BTreeSet<ObjectId>,
    ) -> Result<Vec<(ObjectId, Change)>, PhysicsError> {
        let mut out: BTreeMap<ObjectId, Change> = BTreeMap::new();
        let w = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        // What hangs below something that an edit moved is elsewhere, though its own row is as it was.
        let below = to.with_all_below(edited.iter().copied());
        let hang = w.with_all_below(edited.iter().copied()).into_iter().chain(below);
        let hang: BTreeSet<ObjectId> = hang.filter(|x| self.physics.has_body(*x) || edited.contains(x)).collect();
        let gone: Vec<ObjectId> = ids.iter().copied().filter(|&x| self.physics.has_body(x)).collect();
        gone.iter().try_for_each(|&x| self.physics.remove_body(x))?;
        if let Some(b) = &a.brings {
            let mut comes: BTreeSet<ObjectId> = b.image.objects().filter(|x| ids.contains(x)).collect();
            // A group goes in whole or not at all: one of which something stays here is built from its rows.
            let part = loop {
                let named: Vec<ObjectId> = comes.iter().copied().collect();
                let (part, more) = b.image.only(&named)?;
                let more: Vec<ObjectId> = more.into_iter().filter(|x| !b.image.has_static(*x)).collect();
                if more.is_empty() {
                    break part;
                }
                let groups = b.image.only(&more)?.0;
                let of_groups: BTreeSet<ObjectId> =
                    groups.objects().filter(|x| !b.image.has_static(*x)).chain(more).collect();
                comes.retain(|x| !of_groups.contains(x));
            };
            let part = part.without_fixed(part.objects().filter(|x| part.has_static(*x) && self.physics.has_body(*x)));
            let part = self.physics.as_of_now(&part)?;
            let put = self.physics.put_in(&part)?;
            self.cell_counts.missed += put.missed.len() as u64;
        }
        for &x in ids {
            if !self.physics.has_body(x) {
                out.insert(x, Change::Created);
            }
        }
        for x in hang {
            if !self.physics.has_body(x) {
                out.insert(x, Change::Created);
                continue;
            }
            // As when the edit was applied: a body that only moved keeps what it has.
            let of = |w: &World, c: ComponentId| w.store().get_raw(c, x).map(<[u8]>::to_vec);
            let other = |c| a.brings.as_ref().is_none_or(|b| of(&b.world, c) != of(to, c));
            let rebuilt = self.physics.is_static(x) || other(RigidBody::ID) || other(Collider::ID);
            out.insert(x, if rebuilt { Change::Created } else { Change::Teleported });
        }
        Ok(out.into_iter().collect())
    }
}

fn refused(e: ArriveError) -> NotTaken {
    match e {
        ArriveError::Whole => NotTaken::Whole,
        ArriveError::Ahead => NotTaken::Ahead,
        ArriveError::TooOld { .. } => NotTaken::TooOld,
    }
}

/// Whether `b` has what `a` says it brings.
fn holds_its_word(a: &Answer, b: &Arrival) -> Result<(), &'static str> {
    if b.at != a.at {
        return Err("a state of another frame");
    }
    let now = b.world.cells_now();
    for (c, is) in &a.places {
        let (PlaceIs::Here(said) | PlaceIs::Guess(said)) = is else { continue };
        match now.hash(c) {
            CellHash::Is(h) if h == *said => {}
            CellHash::Empty if *said == Hash::ZERO => {}
            CellHash::Open(_) if matches!(is, PlaceIs::Guess(_)) => {}
            _ => return Err("another place than was said"),
        }
    }
    if a.also.iter().any(|x| !b.ids.contains(x)) {
        return Err("a thing that was named and not sent");
    }
    Ok(())
}

/// Of `b` only what lies in these places, to come in there as of `at` whatever is there.
fn only_these(b: &Arrival, cells: &BTreeSet<CellKey>, at: Frame) -> Option<Arrival> {
    let known = Known { state: CellState::Whole { since: at }, within: false };
    let all: BTreeSet<CellKey> = b.cells.iter().map(|(c, _)| *c).chain(cells.iter().copied()).collect();
    let others: BTreeSet<CellKey> = all.difference(cells).copied().collect();
    let mut a = b.clone();
    a.cells = all.into_iter().map(|c| (c, known)).collect();
    let mut a = a.but(&others)?;
    (a.replaces, a.named) = (true, None);
    Some(a)
}
