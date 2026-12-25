//! (Regions: every player holds the whole domain) What others say of the places they are in goes in ([`pe_seams::far`], `pe_world::far`).
//!
//! - **Where this machine's player isn't, an answer goes in at the frame that is stepped next.** Nothing that runs here has anything to do with it, so no frame is
//!   stepped again for it: with an answer from each player every few seconds that would never end. It is kept beside the entries like what arrives
//!   ([`super::cells`]), so a roll-back to before it puts it in again at the same frame.
//! - **The edits since its own frame are judged again on it** each time it goes in, as they are then: a late one among them is on top of it too. The world keeps them
//!   ([`pe_world::far::Edit`]), so each line has its own.
//! - **If one comes out differently for something that runs here,** the answer goes in at that edit's frame instead, and the frames since are stepped again.
//! - **Where this machine's player is, but began with an old copy,** the answer comes in as a place does that is fetched: as of its own frame, exactly.
//! - What this machine has worked out itself all the while stays as it is ([`World::has_followed`]).
//! - **Several people are where somebody was whom nobody hears,** each with the copy that they had, and it runs as a guess ([`World::is_unheard`]). The copy counts that rests on the
//!   later word of the silent one; with the same word a lot decides. Whoever has the other one takes it as of a frame at which both were there, and from then on both work
//!   out the same. It stays a guess, and says of itself what it rests on: so it is as right as that word, and no more.

use std::sync::RwLock;

use pe_core::coords::CellKey;
use pe_seams::far::{Answer, PlaceIs, WentIn};
use pe_seams::presence::walking::{CellAsk, NotTaken, Zone};
use pe_seams::presence::{Centres, ORDINARY, Presences};
use pe_sim::{Component, ComponentId};
use pe_world::World;
use pe_world::components::{Collider, RigidBody};
use pe_world::far::{Again, Edit, Edits};
use pe_world::here::{CellState, Known};
use pe_world::open::CellHash;
use pe_world::places::Places;

use super::cells::{Arrival, ArriveError};
use super::*;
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
    /// The edits stamped from its frame on that are older than this world ([`ReplicaImpl::own_goes_in`]).
    log: Arc<Edits>,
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
    /// Of whose end, by the frame at which it began, this machine has said what it has.
    said_of: BTreeSet<(MemberKey, Frame)>,
    /// No frame before this one is ever stepped again.
    kept_from: Frame,
    /// Some line put one of them back to go in sooner: the live one has to step again from there.
    back_to: Option<Frame>,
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

    /// Whether something waits to go in at `f` or later.
    pub(super) fn any_from(&self, f: Frame) -> bool {
        self.with(|l| l.answers.range(f..).next().is_some())
    }

    /// What this machine has of `who`'s places is said with this end of theirs: nothing they had goes in after that.
    pub(super) fn is_said_of(&self, who: MemberKey, begun: Frame) {
        self.with(|l| l.said_of.insert((who, begun)));
    }

    /// No frame before `f` is ever stepped again.
    pub(super) fn forget_below(&self, f: Frame) {
        self.with(|l| {
            l.answers = l.answers.split_off(&f);
            l.kept_from = l.kept_from.max(f);
        });
    }

    /// `a`, which goes in at `f`, goes in at `back` instead, if that can still be stepped.
    fn sooner(&self, a: &Arc<GoesIn>, f: Frame, back: Frame) -> bool {
        self.with(|l| {
            if back >= f || back < l.kept_from {
                return false;
            }
            // Another line may have done that already.
            if let Some(all) = l.answers.get_mut(&f)
                && let Some(n) = all.iter().position(|b| Arc::ptr_eq(a, b))
            {
                let a = all.remove(n);
                l.answers.entry(back).or_default().push(a);
            }
            l.back_to = Some(l.back_to.map_or(back, |b| b.min(back)));
            true
        })
    }

    pub(super) fn take_back(&self) -> Option<Frame> {
        self.with(|l| l.back_to.take())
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
        let (oldest, me) = (self.oldest_answer(f), self.cells.arrivals.me());
        let Some(w) = self.world.part_world_mut() else { return };
        let made = w.made_since(&before);
        // What was brought back is as it was when it went, however old that was.
        let is_new = w.keep_edit(f, e, before);
        if let Some(me) = me {
            w.trim_edits(oldest, &me);
        }
        if is_new {
            self.telling.made.extend(made);
        }
    }

    /// No answer from before that is taken at `f`.
    fn oldest_answer(&self, f: Frame) -> Frame {
        Frame(f.0.saturating_sub(KEPT * u64::from(self.world.settings().rate.hz())))
    }

    /// Whether it is this machine's player's own presence that keeps `x` going now, with whatever it touches. A copy isn't worked out here, whatever runs into it, so what comes for
    /// it may always go in (@chunks-reviewer).
    fn is_ours(&self, w: &World, now: &Now, x: ObjectId) -> bool {
        let there = |c: CellKey| now.there.present(&now.me, &c).is_some();
        let ours = |x: ObjectId| now.places.cell(x).is_some_and(there) && !w.is_copy(x);
        !w.is_copy(x) && (ours(x) || self.physics.has_body(x) && self.physics.island_of(x).into_iter().any(ours))
    }

    /// Whether `giver` was in `c` themselves at the start of `at`, by the running world `w` and who was where before. If not, a guess of this machine's isn't put right by their not
    /// having it, or by how it was when they last heard of it ([`Self::knows_better`], [`Self::answer_goes_in`]).
    pub(super) fn was_there(&self, w: &World, giver: &MemberKey, c: &CellKey, at: Frame) -> bool {
        if at == self.frame {
            return w.presences().has(giver, c);
        }
        self.telling.near_now().is_none_or(|n| n.stays.was_there_at(giver, c, at))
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
        let mut here: BTreeSet<CellKey> = changed.filter(|c| was_in(c) && (w.is_old(c) || is_guess(c))).collect();
        let both_guess =
            |is: &PlaceIs, c: &CellKey| matches!(is, PlaceIs::Guess(_)) && there.has(me, c) && w.is_unheard(c);
        let of_both = a.places.iter().filter(|(c, is)| both_guess(is, c)).map(|(c, _)| *c);
        // From before this player came it would go in as of now, and be another one than the giver has.
        let less: BTreeSet<CellKey> = of_both.filter(|c| !was_in(c) || !self.rests_on_later(&a, c, me)).collect();
        here.retain(|c| !less.contains(c));
        let mut far = a;
        far.places.retain(|(c, _)| !here.contains(c) && !less.contains(c));
        Ok(Parted { here, far })
    }

    /// Whether what `a` brings of `c`, a guess for both, counts instead of what this machine has there.
    fn rests_on_later(&self, a: &GoesIn, c: &CellKey, me: &MemberKey) -> bool {
        let (Some(w), Some(b)) = (self.world.part_world(), &a.brings) else { return false };
        let Some(theirs) = b.right_as_of(c) else { return false };
        let had = w.right_up_to(c);
        if theirs != had {
            return theirs > had;
        }
        // As it is here already, it needn't come again.
        let is_same = || {
            let centres = Centres::of(Pos::ORIGIN, ORDINARY).expect("a place");
            let (ask, alone) = (CellAsk { cell: *c, within: false, have: None }, Zone { centres, cells: 0 });
            let then = self.sig_heads.get(&a.at).and_then(|h| Some(h.part.as_ref()?.asked(&ask, &alone)));
            a.places.iter().any(|(x, is)| x == c && then.is_some_and(|h| *is == PlaceIs::Guess(h)))
        };
        pe_seams::tie::whose(theirs, None, [a.from, *me]) == Some(a.from) && !is_same()
    }

    /// Something that somebody said goes in ([`pe_seams::presence::walking::Walks::take_answer`]).
    pub(super) fn take_far(&mut self, a: &Answer) -> Result<WentIn, NotTaken> {
        if self.world.part_world().is_none_or(|w| w.holds_all().is_none()) {
            return Err(NotTaken::Whole);
        }
        if a.at < self.oldest_answer(self.frame) {
            return Err(NotTaken::TooOld);
        }
        self.put_far(a, BTreeSet::new(), Edits::new())
    }

    /// What this player had to themselves in the world before this one goes in ([`pe_seams::presence::walking::Walks::take_own`]). This world began later than that, with
    /// everybody's edits up to then in it: whatever they did to these things is done again, each on the world that this player had, with the edits before it. That costs a look at
    /// each frame between the two, and applying those edits.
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
        let mut was = *self.cells.own_was.take().ok_or(NotTaken::TooOld)?;
        let mut log = Edits::new();
        for f in a.at.0..self.import_at.map_or(a.at.0, |began| began.0) {
            let f = Frame(f);
            let mut read = |all: &[SignedEntry]| {
                for e in all.iter().filter(|e| e.entry.class == pe_seams::Class::Edit) {
                    let e = Edit::from_log(f, e, &was);
                    was = e.after().expect("just made").clone();
                    log.entry(f).or_default().push(e);
                }
            };
            match source.entries_at(f) {
                Some(all) => read(all),
                None => read(&source.entries_spilled(f).ok_or(NotTaken::TooOld)?),
            }
        }
        let alone = a.places.iter().map(|(c, _)| *c).filter(|c| alone(c)).collect();
        self.put_far(a, alone, log)
    }

    /// `alone`: [`GoesIn::alone`]. `log`: [`GoesIn::log`].
    fn put_far(&mut self, a: &Answer, alone: BTreeSet<CellKey>, log: Edits) -> Result<WentIn, NotTaken> {
        let Some(w) = self.world.part_world() else { return Err(NotTaken::Whole) };
        let me = self.cells.arrivals.me().ok_or(NotTaken::Whole)?;
        if !a.is_well_formed() {
            return Err(NotTaken::Wrong("not the form of an answer"));
        }
        if a.at > self.frame {
            return Err(NotTaken::Ahead);
        }
        // The others have been told what this machine has of theirs: with more than that, it would keep another place than they do (@chunks-reviewer).
        let has_said = |begun| self.cells.arrivals.far().with(|l| l.said_of.contains(&(a.from, begun)));
        if a.from != me && w.is_too_late(&me, &a.from, a.at, has_said) {
            return Err(NotTaken::TooOld);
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
        let log = Arc::new(log);
        let whole = GoesIn { from: a.from, at: a.at, since: a.since, places, alone, log, also, brings };
        let Parted { here, far } = self.part(whole, &me)?;
        let mut out = WentIn::default();
        if !here.is_empty() {
            let Some(b) = &far.brings else { return Err(NotTaken::Wrong("said to be here, and not sent")) };
            let guesses = |c: &CellKey| a.places.iter().any(|(x, is)| x == c && matches!(is, PlaceIs::Guess(_)));
            // What rests on somebody's word is no more right than that.
            let w = self.world.part_world().ok_or(NotTaken::Whole)?;
            let as_of = |c: &CellKey| b.right_as_of(c).filter(|_| guesses(c) && w.is_unheard(c)).unwrap_or(a.at);
            let mut near = only_these(b, &here, &as_of).ok_or(NotTaken::Wrong("a part that can't be taken apart"))?;
            // What this machine knows better than they do stays ([`Self::knows_better`]).
            near.tellers = vec![a.from];
            out.things += near.ids.len();
            out.back_to = Some(a.at);
            self.measure_near(a, &here, &near);
            self.arrive(near).map_err(refused)?;
        }
        // Tried first, to know at which frame it has to go in.
        let now = self.frame;
        let tried = self.judge(&far).map_err(|_| NotTaken::Wrong("a part of another registry"))?;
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
        self.cells.arrivals.far().with(|l| l.answers.entry(at).or_default().push(Arc::new(far)));
        self.begin_again_at(at);
        Ok(out)
    }

    /// MEASURING: what comes in where this player is, against what was here at that frame.
    fn measure_near(&self, a: &Answer, here: &BTreeSet<CellKey>, near: &Arrival) {
        use pe_seams::measure::add;
        let Some(w) = self.world.part_world() else { return };
        let from = format!("{:02x}", a.from.0[0]);
        add(format!("2 near, frames old, from {from}"), self.frame.0 - a.at.0);
        add("2 near, places", here.len() as u64);
        add("2 near, things", near.ids.len() as u64);
        add("2 near, bytes", a.bytes.len() as u64);
        let is = |c: &CellKey| a.places.iter().find(|(x, _)| x == c).map(|(_, is)| matches!(is, PlaceIs::Guess(_)));
        let me = self.cells.arrivals.me();
        for c in here {
            let since = me.and_then(|me| w.presences().present(&me, c)).map_or(0, |f| f.0);
            let times = pe_seams::measure::again(format!("{c:?} since {since}"));
            let anew = pe_seams::measure::again(format!("{c:?}"));
            let what = if times > 1 { "the same stay again" } else if anew > 1 { "came there anew" } else { "first" };
            add(format!("3 near place, level {}, {what}, frames after they came", c.level), a.at.0.saturating_sub(since));
            let why = (w.is_old(c), w.open().cells.contains_key(c), is(c));
            add(
                format!("3 near place (old, guess here, guess there) {why:?}, frames behind"),
                a.at.0.saturating_sub(w.right_up_to(c).0),
            );
        }
        let Some(key) = self.ring.get(a.at) else {
            let known = here.iter().map(|c| w.right_up_to(c).0).min();
            pe_seams::measure::line(format!("NEAR at {} from {} as of {}: no state of that frame; {} things, {} places, right to {known:?}", self.frame.0, &from, a.at.0, near.ids.len(), here.len()));
            return add("4 near, no state of that frame", 0);
        };
        let (Some(then), Some(image)) = (W::saved_world(&key.world), super::by_group::groups_of(&key.image)) else {
            return;
        };
        let rows = near.ids.iter().filter(|x| !then.same_object(&near.world, **x)).count();
        let still = near.ids.iter().filter(|x| !then.same_but_motion(&near.world, **x)).count();
        let cells: Vec<_> = here.iter().map(|c| (*c, false)).collect();
        let gone = then.things_in(&cells).into_iter().filter(|x| !near.ids.contains(x)).count();
        let piles = near.image.groups.values().filter(|g| {
            let own = g.members.first().and_then(|x| image.group_of(*x));
            own.is_none_or(|own| own.digests() != g.digests())
        });
        let piles = piles.count();
        let guesses = near.ids.iter().filter(|x| then.open().things.contains_key(x)).count();
        add("4 near, things with other rows", rows as u64);
        add("4 near, things with other rows but for motion", still as u64);
        add("4 near, things here and not there", gone as u64);
        add("4 near, piles that move otherwise", piles as u64);
        add("4 near, things that were a guess here", guesses as u64);
        let places: Vec<String> = here.iter().map(|c| {
            let since = me.and_then(|me| w.presences().present(&me, c)).map_or(0, |f| f.0);
            format!("{}:{:?} since {since} right to {} guess {:?}", c.level, c.c, w.right_up_to(c).0, is(c))
        }).collect();
        pe_seams::measure::line(format!(
            "NEAR at {} from {} as of {}: {} things, other rows {rows}, other but for motion {still}, gone {gone}, other piles {piles}, guesses {guesses}; {} places: {}",
            self.frame.0, &from, a.at.0, near.ids.len(), places.len(), places.iter().take(4).cloned().collect::<Vec<_>>().join(", "),
        ));
        if still + gone + piles == 0 {
            add("5 near, nothing in it is another, frames old", self.frame.0 - a.at.0);
            if guesses == 0 {
                add("5 near, nor was any of it a guess, frames old", self.frame.0 - a.at.0);
            }
        }
    }

    /// What it names that runs here and is a guess: it doesn't go in at the current frame, since that would be another one for everybody (piece 2b).
    fn guesses_named(&self, a: &GoesIn) -> Vec<ObjectId> {
        let (Some(w), Some(me)) = (self.world.part_world(), self.cells.arrivals.me()) else { return Vec::new() };
        let Some(b) = a.brings.as_ref().filter(|_| !w.open().things.is_empty()) else { return Vec::new() };
        let now = Now::of(w, me);
        b.ids.iter().copied().filter(|x| w.open().things.contains_key(x) && self.is_ours(w, &now, *x)).collect()
    }

    /// What becomes of it and the edits since, if it goes in now.
    fn judge(&self, a: &GoesIn) -> Result<Again, PhysicsError> {
        let w = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let now = Now::of(w, self.cells.arrivals.me().ok_or(PhysicsError::InvalidValue("nobody's world"))?);
        let ours = |x: ObjectId| self.is_ours(w, &now, x);
        let named: BTreeSet<CellKey> = a.places.iter().map(|(c, _)| *c).collect();
        // What went by an edit goes by it again. What went in any other way, like the body of somebody who left, stays gone.
        let of_edits: BTreeSet<ObjectId> = Self::edits_since(a, w).flat_map(|e| e.wrote()).copied().collect();
        let went = |x: &ObjectId| !of_edits.contains(x) && w.deleted_since(*x, a.at);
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
                let waits = |x: &ObjectId| lies(*x).is_some_and(|c| w.waits_for(*x, &c));
                let is_newer = |x: &ObjectId| waits(x) || w.counts_instead(*x, &a.from, a.at, is_guess(x));
                // What this machine worked out all the while, but as a guess, others know better.
                let is_known = |x: ObjectId| w.has_followed(x, a.at) && !w.open().things.contains_key(&x);
                let ids = b.ids.iter().copied().filter(is_named).filter(is_newer).filter(|x| !went(x));
                (&b.world, ids.filter(|x| !is_known(*x) && !ours(*x)).collect())
            }
        };
        let mut out = w
            .judge_again(came, ids, a.at, &a.log, &ours)
            .map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        // Nothing may hang on something that is nowhere. If the answer has that, and it wasn't deleted since, it comes along, also from a place that isn't named. Else it
        // was deleted, and this went with it.
        let mut left: Vec<ObjectId> = out.ids.iter().copied().collect();
        while let Some(x) = left.pop() {
            let Some(p) = out.world.store().parent(x).filter(|_| out.ids.contains(&x)) else { continue };
            let is_there = match out.ids.contains(&p) {
                true => out.world.store().exists(p),
                false => w.store().exists(p),
            };
            if is_there {
                continue;
            }
            if out.world.store().exists(p) && !went(&p) {
                out.ids.insert(p);
                out.along.insert(p);
                left.push(p);
            } else {
                out.ids.remove(&x);
                out.edited.remove(&x);
                left.extend(out.world.with_all_below([x]).into_iter().filter(|y| *y != x && out.ids.contains(y)));
            }
        }
        Ok(out)
    }

    /// The edits stamped from `a`'s frame on that go on top of it in `w`, also those from before that world.
    fn edits_since<'a>(a: &'a GoesIn, w: &'a World) -> impl Iterator<Item = &'a Edit> {
        a.log.values().flatten().chain(w.edits_from(a.at))
    }

    /// `a` goes into the running world, which stands at the start of `f`. How many things are another now. If an edit comes out differently for something that runs
    /// here, also only now, because another one came late, `a` goes in at that edit's frame instead, and the live line steps again from there.
    pub(super) fn answer_goes_in(&mut self, a: &Arc<GoesIn>, f: Frame) -> Result<usize, PhysicsError> {
        let before = self.own_parts();
        let out = self.answer_goes_in_itself(a, f);
        let from = format!("{:02x}{:02x}", a.from.0[0], a.from.0[1]);
        self.own_after("an answer", (from, a.at), before, a.brings.as_ref().map(|b| (&b.world, &b.ids)));
        out
    }

    fn answer_goes_in_itself(&mut self, a: &Arc<GoesIn>, f: Frame) -> Result<usize, PhysicsError> {
        let again = self.judge(a)?;
        if again.back_to.is_some_and(|back| self.cells.arrivals.far().sooner(a, f, back)) {
            return Ok(0);
        }
        let me = self.cells.arrivals.me().ok_or(PhysicsError::InvalidValue("nobody's world"))?;
        let (handed, oldest) = (self.guesses_named(a), self.oldest_answer(f));
        let Again { world, mut ids, edited, along, back_to, ours, edits, .. } = again;
        let w = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let now = Now::of(w, me);
        // What is fixed and as it was stays, or all that stands on it would have to be made anew.
        let fixed = |x: ObjectId| !self.physics.has_body(x) || self.physics.is_static(x);
        let as_it_is: BTreeSet<ObjectId> =
            ids.iter().copied().filter(|&x| fixed(x) && w.same_object(&world, x)).collect();
        // Things here that the giver doesn't have where they are here, but for those that this machine or a later edit put there.
        let later: BTreeSet<ObjectId> = Self::edits_since(a, w).flat_map(|e| e.wrote()).copied().collect();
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
        // A throw that came against an old copy is a guess only this machine has. Whoever wasn't there lacks it only for that: it stays, and the lot says how it is (piece 2b).
        let is_thrown = |x: &ObjectId| {
            w.leans(*x).is_some() && now.places.cell(*x).is_some_and(|c| !self.was_there(w, &a.from, &c, a.at))
        };
        let mut astray = w.things_in(&whole);
        astray.retain(|x| {
            !theirs(x)
                && !is_last(x)
                && w.row_as_of(*x) < Some(a.at)
                && !later.contains(x)
                && !w.has_followed(*x, a.at)
                && !self.is_ours(w, &now, *x)
                && !is_thrown(x)
        });
        let named = ids.clone();
        ids.retain(|x| !as_it_is.contains(x));
        let guessed: BTreeSet<ObjectId> = match &a.brings {
            None => BTreeSet::new(),
            Some(b) => {
                let is_guess = |(c, is): &(CellKey, PlaceIs)| matches!(is, PlaceIs::Guess(_)).then_some((*c, false));
                let mut all = b.world.things_in(&a.places.iter().filter_map(is_guess).collect::<Vec<_>>());
                all.extend(a.also.iter().filter(|x| b.world.open().things.contains_key(x)));
                all
            }
        };
        let bodies = self.bodies_go_in(a, &world, &ids, &edited)?;
        let w = self.world.part_world_mut().expect("a part");
        w.keep_certain(ids.iter().copied().filter(|x| guessed.contains(x)));
        w.put_in(&world, &ids).map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        w.has_edits(edits);
        let mut here = w.here().clone();
        // The largest places are here in any world, and the map doesn't name them. What lies in them has gone in by itself.
        let small = here.all_from().unwrap_or(i32::MAX);
        for (c, is) in a.places.iter().filter(|(c, _)| c.level < small) {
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
        let of_answer = named.iter().copied().filter(|x| (!edited.contains(x) || theirs(x)) && !along.contains(x));
        w.rows_are_as_of(of_answer.collect::<Vec<_>>(), a.from, a.at);
        w.are_astray(astray, a.at);
        w.are_handed_on(&handed);
        // It is too late to step that edit again: whoever has these for certain says so, as with any guess.
        if let Some(back) = back_to {
            w.mark_open(ours, back);
        }
        w.came_certain(&named.difference(&guessed).copied().collect());
        if a.since.is_some() {
            w.word_is_in(a.from, a.at, &me);
        }
        w.end_settled();
        w.trim_edits(oldest, &me);
        w.follow_open();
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
    // With what the physics has of the bodies, as every statement hashes them: what comes has that beside its rows.
    let w = super::walking::hashed(b).ok_or("physics that can't be read")?;
    let now = w.cells_now();
    for (c, is) in &a.places {
        let (PlaceIs::Here(said) | PlaceIs::Guess(said)) = is else { continue };
        // Whoever was asked for the place says its hash as an answer to a question ([`pe_seams::Part::asked`]), whoever tells it by themselves as a statement has it.
        let is_said = |h: Hash| h == *said || now.hash_alone(c) == *said;
        // Whatever this machine has there itself: it may be waiting for that very place.
        match now.hash_sent(c) {
            CellHash::Is(h) if is_said(h) => {}
            CellHash::Empty if is_said(Hash::ZERO) => {}
            CellHash::Open(_) if matches!(is, PlaceIs::Guess(_)) => {}
            _ => return Err("another place than was said"),
        }
    }
    if a.also.iter().any(|x| !b.ids.contains(x)) {
        return Err("a thing that was named and not sent");
    }
    Ok(())
}

impl Arrival {
    /// As of which frame its giver has `c` right.
    fn right_as_of(&self, c: &CellKey) -> Option<Frame> {
        self.cells.iter().find(|(x, _)| x == c).and_then(|(_, known)| pe_world::walk::since(known))
    }
}

/// Of `b` only what lies in these places, to come in there whatever is there, each right as of the frame that `at` says.
fn only_these(b: &Arrival, cells: &BTreeSet<CellKey>, at: &dyn Fn(&CellKey) -> Frame) -> Option<Arrival> {
    let known = |c: &CellKey| Known { state: CellState::Whole { since: at(c) }, within: false };
    let all: BTreeSet<CellKey> = b.cells.iter().map(|(c, _)| *c).chain(cells.iter().copied()).collect();
    let others: BTreeSet<CellKey> = all.difference(cells).copied().collect();
    let mut a = b.clone();
    a.cells = all.into_iter().map(|c| (c, known(&c))).collect();
    let mut a = a.but(&others)?;
    (a.replaces, a.named) = (true, None);
    Some(a)
}
