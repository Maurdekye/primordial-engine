//! (Regions: every player holds the whole domain) What others say of the places they are in goes in ([`pe_seams::far`], `pe_world::far`).
//!
//! - **Where this machine's player isn't, an answer goes in at the frame that is stepped next.** Nothing that runs here has anything to do with it, so no frame is
//!   stepped again for it: with an answer from each player every few seconds that would never end. It is kept beside the entries like what arrives
//!   ([`super::cells`]), so a roll-back to before it puts it in again at the same frame.
//! - **The edits since its own frame are judged again on it** each time it goes in, as they are then: a late one among them is on top of it too. The world keeps them
//!   ([`pe_world::far::Edit`]), so each line has its own.
//! - **If one comes out differently for something that runs here,** the answer goes in at that edit's frame instead, and the frames since are stepped again.
//! - **Where this machine's player is, but began with an old copy,** the answer comes in as a place does that is fetched: as of its own frame, exactly.
//! - **Somebody was too slow, and their part has ended.** Of what they had to themselves they tell the state of their last frame, and it has stood still since. So their answer goes in as of
//!   the frame at which the first one came there after that, whoever that was and whether they are still there: then the place wakes with it for everybody alike. If that frame can't be stepped
//!   again any more, what has become of the place here counts, and only what is nowhere here, or still lies elsewhere, goes in where they had it.
//! - What this machine has worked out itself all the while stays as it is ([`World::has_followed`]).
//! - **Several people are where somebody was whom nobody hears,** each with the copy that they had, and it runs as a guess ([`World::is_unheard`]). The copy counts that rests on the
//!   later word of the silent one; with the same word a lot decides. Whoever has the other one takes it as of a frame at which both were there, and from then on both work
//!   out the same. It stays a guess, and says of itself what it rests on: so it is as right as that word, and no more. However many they are, and in whatever order the
//!   answers come, the same one is left at the end: it is remembered whose copy is here ([`Took`]), and the next one is compared with that. What came in from one that counts
//!   less goes out again, also if it was as of a later frame (@chunks-reviewer).

use std::sync::RwLock;

use pe_core::coords::CellKey;
use pe_seams::far::{Answer, PlaceIs, WentIn};
use pe_seams::presence::walking::{CellAsk, NotTaken, Zone};
use pe_seams::presence::{Centres, ORDINARY, Presences};
use pe_seams::statement::{Ends, Gap};
use pe_sim::{Component, ComponentId};
use pe_world::World;
use pe_world::components::{Collider, RigidBody, body_kind};
use pe_world::far::{Again, Edit, EditedApart, Edits};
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
    /// Those of `places` that this machine has wrong, whatever it is as of ([`ReplicaImpl::right_goes_in`]).
    wrong: BTreeSet<CellKey>,
    /// The edits stamped from its frame on that are older than this world ([`ReplicaImpl::own_goes_in`]).
    log: Arc<Edits>,
    also: BTreeSet<ObjectId>,
    /// What it brings; `None` if it only says that something is the same.
    brings: Option<Arrival>,
    /// Those of `places` that came too late: somebody has been there since, and what has become of them here counts ([`ReplicaImpl::where_slow`]).
    late: BTreeSet<CellKey>,
    /// Those of `places` in which this player is, and somebody else came first since: what is there is only a guess until that one has said how it is ([`ReplicaImpl::where_slow`]).
    guess: BTreeSet<CellKey>,
}

/// Another player's copy of a place that is here instead of this machine's own.
#[derive(Clone, Copy, Debug)]
pub(super) struct Took {
    from: MemberKey,
    /// The word that it rests on.
    word: Frame,
}

#[derive(Debug, Default)]
struct Lists {
    /// By the frame at which they go in.
    answers: BTreeMap<Frame, Vec<Arc<GoesIn>>>,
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
        if !pe_world::far::is_judged_again(e) {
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
        // One that was taken just now isn't in the stepped world yet. Of a later word nothing was taken.
        let own = Took { from: *me, word: w.right_up_to(c) };
        let had = self.cells.shared.get(c).filter(|t| t.word >= own.word).copied().unwrap_or(own);
        if theirs != had.word {
            return theirs > had.word;
        }
        if had.from == a.from {
            return false;
        }
        // As it is here already, it needn't come again. That goes for this machine's own copy: one that was taken may not be in the stepped world yet, and then the world still has
        // what counted before (@chunks-reviewer).
        let is_same = || {
            let centres = Centres::of(Pos::ORIGIN, ORDINARY).expect("a place");
            let (ask, alone) = (CellAsk { cell: *c, within: false, have: None }, Zone { centres, cells: 0 });
            let then = self.sig_heads.get(&a.at).and_then(|h| Some(h.part.as_ref()?.asked(&ask, &alone)));
            a.places.iter().any(|(x, is)| x == c && then.is_some_and(|h| *is == PlaceIs::Guess(h)))
        };
        pe_seams::tie::whose(theirs, None, [a.from, had.from]) == Some(a.from) && (had.from != *me || !is_same())
    }

    /// Something that somebody said goes in ([`pe_seams::presence::walking::Walks::take_answer`]).
    pub(super) fn take_far(&mut self, a: &Answer) -> Result<WentIn, NotTaken> {
        if self.world.part_world().is_none_or(|w| w.holds_all().is_none()) {
            return Err(NotTaken::Whole);
        }
        if a.at < self.oldest_answer(self.frame) {
            return Err(NotTaken::TooOld);
        }
        self.put_far(a, [BTreeSet::new(), BTreeSet::new()], Edits::new())
    }

    /// The same for places that this machine has `wrong` ([`pe_seams::presence::walking::Walks::take_right`]).
    pub(super) fn right_goes_in(&mut self, a: &Answer, wrong: &BTreeSet<CellKey>) -> Result<WentIn, NotTaken> {
        if self.world.part_world().is_none_or(|w| w.holds_all().is_none()) {
            return Err(NotTaken::Whole);
        }
        if a.at < self.oldest_answer(self.frame) {
            return Err(NotTaken::TooOld);
        }
        let wrong = a.places.iter().filter(|(c, is)| wrong.contains(c) && matches!(is, PlaceIs::Here(_)));
        let wrong = wrong.map(|(c, _)| *c).collect();
        self.put_far(a, [BTreeSet::new(), wrong], Edits::new())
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
            // This world has the roles of today, and the one that this player had those of their end.
            let mut read = |all: &[SignedEntry]| was.log_goes_by(f, all, &|e| source.roles_before(e));
            let edits = match source.entries_at(f) {
                Some(all) => read(all),
                None => read(&source.entries_spilled(f).ok_or(NotTaken::TooOld)?),
            };
            if !edits.is_empty() {
                log.insert(f, edits);
            }
        }
        let alone = a.places.iter().map(|(c, _)| *c).filter(|c| alone(c)).collect();
        self.put_far(a, [alone, BTreeSet::new()], log)
    }

    /// `alone`: [`GoesIn::alone`]. `wrong`: [`GoesIn::wrong`]. `log`: [`GoesIn::log`].
    fn put_far(&mut self, a: &Answer, [alone, wrong]: [BTreeSet<CellKey>; 2], log: Edits) -> Result<WentIn, NotTaken> {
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
        let whole = GoesIn {
            from: a.from,
            at: a.at,
            since: a.since,
            places,
            alone,
            wrong,
            log,
            also,
            brings,
            late: BTreeSet::new(),
            guess: BTreeSet::new(),
        };
        let Parted { here, mut far } = self.part(whole, &me)?;
        let mut out = WentIn::default();
        // At which frames of the live line something of it goes in, but for the present one.
        let earlier = self.where_slow(&mut far);
        if !here.is_empty() {
            let Some(b) = &far.brings else { return Err(NotTaken::Wrong("said to be here, and not sent")) };
            let guesses = |c: &CellKey| a.places.iter().any(|(x, is)| x == c && matches!(is, PlaceIs::Guess(_)));
            // What rests on somebody's word is no more right than that, also if they are heard again by now.
            let as_of = |c: &CellKey| b.right_as_of(c).filter(|_| guesses(c)).map_or(a.at, |f| f.min(a.at));
            let w = self.world.part_world().ok_or(NotTaken::Whole)?;
            let shared: BTreeSet<CellKey> = here.iter().filter(|c| guesses(c) && w.is_unheard(c)).copied().collect();
            let took: Vec<(CellKey, Took)> =
                shared.iter().map(|c| (*c, Took { from: a.from, word: as_of(c) })).collect();
            let near = only_these(b, &here, &as_of).ok_or(NotTaken::Wrong("a part that can't be taken apart"))?;
            self.may_begin_at(a.at).map_err(refused)?;
            if !shared.is_empty() {
                // One that counts less may have come as of a later frame, and would go in on top of this one.
                let has = |c: &CellKey| self.world.part_world().is_some_and(|w| w.here().has(c));
                self.cells.arrivals.leave_out(a.at, &shared, has);
                let w = self.world.part_world().ok_or(NotTaken::Whole)?;
                self.cells.shared.retain(|c, _| w.is_unheard(c));
                self.cells.shared.extend(took);
                out.shared = shared.into_iter().collect();
            }
            out.things += near.ids.len();
            out.back_to = Some(a.at);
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
        for (f, part) in earlier {
            out.things += part.brings.as_ref().map_or(0, |b| b.ids.len());
            out.back_to = Some(out.back_to.map_or(f, |b| b.min(f)));
            self.cells.arrivals.far().with(|l| l.answers.entry(f).or_default().push(Arc::new(part)));
            self.begin_again_at(f);
        }
        Ok(out)
    }

    /// `a` may be the last word of somebody whose part has ended. The places of it to which somebody has come since then are taken out, each with the frame at which it wakes: the same for
    /// everybody, by the signed presences. Of those for which that is too long ago it is noted that they are ([`GoesIn::late`]).
    ///
    /// Of several who are there one may be in time and another one not. So only the version of whoever has been there longest is certain, whichever it is, and the others have theirs as a guess
    /// until they have been told (@chunks-reviewer). A pile that lies in several of these places goes in at once, at the earliest frame of them.
    fn where_slow(&self, a: &mut GoesIn) -> BTreeMap<Frame, GoesIn> {
        let mut out: BTreeMap<Frame, GoesIn> = BTreeMap::new();
        let (Some(w), Some(near)) = (self.world.part_world(), self.telling.near_now()) else { return out };
        if !a.wrong.is_empty() || !is_last_word(&w.ends(), a) {
            return out;
        }
        let mut first: BTreeMap<CellKey, Option<Frame>> =
            a.places.iter().map(|(c, _)| (*c, near.stays.first_after(&a.from, c, a.at))).collect();
        if let Some(b) = &a.brings {
            let places = b.world.places();
            let piles: Vec<BTreeSet<CellKey>> = b.image.islands().into_iter().map(|p| cells_of(&places, &p)).collect();
            let piles: Vec<BTreeSet<CellKey>> = piles.into_iter().filter(|p| p.len() > 1).collect();
            // One may join two others, so until nothing changes any more.
            let mut again = true;
            while std::mem::take(&mut again) {
                for pile in &piles {
                    let least = pile.iter().filter_map(|c| *first.get(c)?).min();
                    for c in pile {
                        if let Some(f) = first.get_mut(c).filter(|f| least.is_some() && **f != least) {
                            (*f, again) = (least, true);
                        }
                    }
                }
            }
        }
        let there = w.presences();
        let me = self.cells.arrivals.me();
        let is_second = |c: &CellKey| {
            let longest = there.in_cell(c).map(|(m, since)| (since, *m)).min().map(|(_, m)| m);
            me.is_some_and(|me| there.present(&me, c).is_some() && longest != Some(me))
        };
        a.guess = first.iter().filter(|(c, f)| f.is_some() && is_second(c)).map(|(c, _)| *c).collect();
        let mut wakes: BTreeMap<Frame, Vec<(CellKey, PlaceIs)>> = BTreeMap::new();
        let mut late = BTreeSet::new();
        a.places.retain(|(c, is)| match first.get(c).copied().flatten() {
            None => true,
            Some(f) if self.may_begin_at(f).is_ok() => {
                wakes.entry(f).or_default().push((*c, *is));
                false
            }
            Some(_) => {
                late.insert(*c);
                true
            }
        });
        a.late = late;
        for (f, places) in wakes {
            out.insert(f, GoesIn { since: None, places, also: BTreeSet::new(), late: BTreeSet::new(), ..a.clone() });
        }
        out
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
        let is_wrong = |c: Option<CellKey>| c.is_some_and(|c| a.wrong.contains(&c));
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
                let is_newer = |x: &ObjectId| is_wrong(lies(*x)) || w.counts_instead(*x, &a.from, a.at, is_guess(x));
                // What this machine worked out all the while, but as a guess, others know better.
                let is_known =
                    |x: ObjectId| !is_wrong(lies(x)) && w.has_followed(x, a.at) && !w.open().things.contains_key(&x);
                // Where it came too late nobody loses anything all the same: what they had there, and isn't there here, goes in unless it has come elsewhere since.
                let now_at = &now.places;
                let near = self.telling.near_now();
                let is_lost = |x: &ObjectId| {
                    let is_there = lies(*x) == now_at.cell(*x) && w.store().exists(*x);
                    // Somebody has put it there since, whether they are still beside it or not (@engine-architect).
                    let ran = near.and_then(|n| n.right_as_of(*x));
                    let went_since = ran.max(w.open().things.get(x).copied()) > Some(a.at);
                    // Where that is too late as well, what is there is theirs who are there.
                    let is_in_late = || now_at.cell(*x).is_some_and(|c| a.late.contains(&c));
                    !is_there && !went_since && !is_in_late()
                };
                let is_free = |x: &ObjectId| lies(*x).is_none_or(|c| !a.late.contains(&c)) || is_lost(x);
                let ids = b.ids.iter().copied().filter(is_named).filter(is_newer).filter(|x| !went(x) && is_free(x));
                (&b.world, ids.filter(|x| !is_known(*x) && !ours(*x)).collect::<BTreeSet<_>>())
            }
        };
        // Something new may hang on something new that lies in a place which isn't named. That comes along before the edits are judged, or one that deleted it since
        // would find nothing to delete (@chunks-reviewer).
        let (mut ids, mut along) = (ids, BTreeSet::new());
        let s = came.store();
        for x in ids.clone() {
            let above = std::iter::successors(s.parent(x), |p| s.parent(*p));
            along.extend(above.take_while(|p| !ids.contains(p) && !w.store().exists(*p) && !went(p)));
        }
        ids.extend(&along);
        if !a.wrong.is_empty() {
            // What lies there only here was never there, with all that hangs on it.
            let there: Vec<(CellKey, bool)> = a.wrong.iter().map(|c| (*c, false)).collect();
            let theirs = |x: &ObjectId| a.brings.as_ref().is_some_and(|b| b.ids.contains(x));
            let only_here = w.with_all_below(w.things_in(&there)).into_iter();
            ids.extend(only_here.filter(|x| !theirs(x) && !of_edits.contains(x) && !ours(*x)));
        }
        let mut out = w
            .judge_again(came, ids, a.at, &a.log, &ours)
            .map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        out.along = along.intersection(&out.ids).copied().collect();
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
        let is_whole = |(c, is): &&(CellKey, PlaceIs)| *is != PlaceIs::Same && !a.late.contains(c);
        let whole: Vec<(CellKey, bool)> = a.places.iter().filter(is_whole).map(|(c, _)| (*c, false)).collect();
        let theirs = |x: &ObjectId| a.brings.as_ref().is_some_and(|b| b.ids.contains(x));
        let mut astray = w.things_in(&whole);
        astray.retain(|x| {
            !theirs(x)
                && !ids.contains(x)
                && !is_last(x)
                && w.row_as_of(*x) < Some(a.at)
                && !later.contains(x)
                && !w.has_followed(*x, a.at)
                && !self.is_ours(w, &now, *x)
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
        let bodies = self.bodies_go_in(a.brings.as_ref(), &world, &ids, &edited)?;
        let w = self.world.part_world_mut().expect("a part");
        w.keep_certain(ids.iter().copied().filter(|x| guessed.contains(x)));
        w.put_in(&world, &ids).map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        w.has_edits(edits);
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
        let over = end_of(&ends, a).filter(|g| ends.word(&a.from, g.begun).is_some() || is_last_word(&ends, a));
        if let Some(g) = over {
            let cells: Vec<CellKey> = a.places.iter().map(|(c, _)| *c).collect();
            w.stand_since_the_end(&cells, g.last);
        }
        let of_answer = named.iter().copied().filter(|x| (!edited.contains(x) || theirs(x)) && !along.contains(x));
        w.rows_are_as_of(of_answer.collect::<Vec<_>>(), a.from, a.at);
        w.are_astray(astray, a.at);
        let second: Vec<(CellKey, bool)> =
            a.places.iter().filter(|(c, _)| a.guess.contains(c)).map(|(c, _)| (*c, false)).collect();
        let theirs_to_say: Vec<ObjectId> = match second.is_empty() {
            true => Vec::new(),
            false => w
                .things_in(&second)
                .into_iter()
                .filter(|x| RigidBody::on(w.store(), *x).is_some_and(|b| b.kind == body_kind::DYNAMIC))
                .collect(),
        };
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
        w.mark_open(theirs_to_say, f);
        w.trim_edits(oldest, &me);
        w.follow_open();
        let stand: BTreeSet<ObjectId> =
            ids.iter().copied().filter(|x| self.world.part_world().is_some_and(|w| w.store().exists(*x))).collect();
        self.faults += u64::from(self.reconcile(f, &bodies).faults);
        self.stand_as_came(&stand)?;
        Ok(ids.len())
    }

    /// What both sides' edits made of places that neither of them was in goes in, at the start of `f` ([`World::edited_apart`], [`World::put_edited`]). `right`: those of these
    /// places that this machine has right.
    pub(super) fn edits_go_in(
        &mut self,
        done: &EditedApart,
        right: &BTreeSet<CellKey>,
        f: Frame,
    ) -> Result<(), PhysicsError> {
        let another = |_| PhysicsError::InvalidValue("a part of another registry");
        let w = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let others = |to: &World| -> BTreeSet<ObjectId> {
            done.ids.iter().copied().filter(|x| !w.same_object(to, *x)).collect()
        };
        let ids: BTreeSet<ObjectId> = done.world.as_ref().map(others).unwrap_or_default();
        let bodies = match &done.world {
            Some(to) => self.bodies_go_in(None, to, &ids, &ids)?,
            None => Vec::new(),
        };
        self.world.part_world_mut().expect("a part").put_edited(done, right, f).map_err(another)?;
        let stand: BTreeSet<ObjectId> =
            ids.into_iter().filter(|x| self.world.part_world().is_some_and(|w| w.store().exists(*x))).collect();
        self.faults += u64::from(self.reconcile(f, &bodies).faults);
        self.stand_as_came(&stand)
    }

    /// The bodies of `ids` go, and those that the answer has as they are to be come in with all that the physics has of them. Gives what is still to be done by
    /// the rows, once those are in: for what an edit changed since, and what came without its whole group.
    fn bodies_go_in(
        &mut self,
        brings: Option<&Arrival>,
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
        if let Some(b) = brings {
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
            let other = |c| brings.is_none_or(|b| of(&b.world, c) != of(to, c));
            let rebuilt = self.physics.is_static(x) || other(RigidBody::ID) || other(Collider::ID);
            out.insert(x, if rebuilt { Change::Created } else { Change::Teleported });
        }
        Ok(out.into_iter().collect())
    }
}

/// The places in which these lie.
fn cells_of(places: &Places, things: &[ObjectId]) -> BTreeSet<CellKey> {
    things.iter().filter_map(|x| places.cell(*x)).collect()
}

/// The end of its giver's part that `a` is from before: the first one that is no earlier. They may have been taken out since as well, which is another one (@chunks-reviewer).
fn end_of<'a>(ends: &'a Ends, a: &GoesIn) -> Option<&'a Gap> {
    ends.of(&a.from).iter().find(|g| a.at <= g.last)
}

/// Whether `a` is what somebody whose part has ended had at their last frame, and they haven't gone on yet.
fn is_last_word(ends: &Ends, a: &GoesIn) -> bool {
    end_of(ends, a).is_some_and(|g| g.again.is_none() && g.last == a.at)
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
