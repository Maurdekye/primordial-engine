//! (Regions: every player holds the whole domain) What others say of the places they are in goes in ([`pe_seams::far`], `pe_world::far`).
//!
//! - **Where this machine's player isn't, an answer goes in at the frame that is stepped next.** Nothing that runs here has anything to do with it, so no frame is
//!   stepped again for it: with an answer from each player every few seconds that would never end. It is kept beside the entries like what arrives
//!   ([`super::cells`]), so a roll-back to before it puts it in again at the same frame.
//! - **The edits since its own frame are judged again on it** each time it goes in, as they are then: a late one among them is on top of it too. The world keeps them
//!   ([`pe_world::far::Edit`]), so each line has its own.
//! - **If one comes out differently for something that runs here,** the answer goes in at that edit's frame instead, and the frames since are stepped again.
//! - **Where this machine's player is, but began with an old copy,** the answer comes in as a place does that is fetched: as of its own frame, exactly.
//! - What this machine has worked out itself all the while stays as it is ([`World::has_followed`]). But beside its player's places others may know better: where it isn't sure of the place itself, and somebody
//!   is, theirs counts if the two had it otherwise at the answer's frame ([`ReplicaImpl::knows_itself`]).
//! - **Several people are where somebody was whom nobody hears,** each with the copy that they had, and it runs as a guess ([`World::is_unheard`]). The copy counts that rests on the
//!   later word of the silent one; with the same word a lot decides. Whoever has the other one takes it as of a frame at which both were there, and from then on both work
//!   out the same. It stays a guess, and says of itself what it rests on: so it is as right as that word, and no more.

use std::sync::{Mutex, RwLock};

use pe_core::coords::CellKey;
use pe_seams::far::{Answer, PlaceIs, WentIn};
use pe_seams::presence::walking::{CellAsk, NotTaken, Zone};
use pe_seams::presence::{Centres, ORDINARY, Presences};
use pe_seams::told::{StoodThere, Then};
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
    /// Places in which time stands by it, and that nobody has woken though somebody is there: they are on their way from the frame at which it goes in, and wake then.
    stood: BTreeSet<CellKey>,
    /// Of which things in places of theirs it counted instead of what this machine had worked out, when that was compared last ([`ReplicaImpl::knows_itself`]). One set for the live line and all copies that step beside it.
    counted: Arc<Mutex<BTreeSet<ObjectId>>>,
    /// Of the places that are the same, what lay in each here as it was taken, hashed. The two were compared then, and it goes in again each time its frame is stepped again: if the place isn't as it was by
    /// then, it says nothing of what is there (point 30). The hash costs next to nothing, but goes by the bodies' digests too, which are written only where a root is taken. So if it is another, the two
    /// worlds are compared without them ([`World::places_that_differ`]): else a machine that often steps again would ask for places that are right (@chunks-reviewer).
    same: Option<Same>,
}

/// How the places were here that somebody said to be the same ([`GoesIn::same`]).
#[derive(Clone, Debug)]
struct Same {
    /// The world then, which shares all that hasn't changed since.
    was: World,
    /// What lay in each, hashed.
    cells: BTreeMap<CellKey, Hash>,
}

#[derive(Debug, Default)]
struct Lists {
    /// By the frame at which they go in.
    answers: BTreeMap<Frame, Vec<Arc<GoesIn>>>,
    /// Of whose end, by the frame at which it began, this machine has said what it has.
    said_of: BTreeSet<(MemberKey, Frame)>,
    /// The live line never steps a frame before this one again.
    kept_from: Frame,
    /// Some line put one of them back to go in sooner: the live one has to step again from there.
    back_to: Option<Frame>,
    /// Marks of places in which time runs by now, that an answer still had ([`World::marks_of_awake`]), and whether the log has it.
    marks: BTreeMap<(CellKey, MemberKey, Frame, u8), (StoodThere, bool)>,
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

    /// No frame before `f` is ever stepped again, and none before `live` by the live line: an answer goes in no sooner than that.
    pub(super) fn forget_below(&self, f: Frame, live: Frame) {
        self.with(|l| {
            l.answers = l.answers.split_off(&f);
            l.kept_from = l.kept_from.max(live);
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

    /// What goes in at `from` or later says nothing of `cells` any more, and nobody's word from then on counts: a return goes in as of `from`, and whoever said it had only their own side's world. A word
    /// says that all of somebody's places are in as of a frame, and with these taken out they aren't.
    ///
    /// What was told of single things (`also`) that are `known` to the return goes with them, wherever whoever told it had them.
    pub(super) fn leave_out(&self, from: Frame, cells: &BTreeSet<CellKey>, known: &dyn Fn(ObjectId) -> bool) {
        self.with(|l| {
            for all in l.answers.range_mut(from..).map(|(_, all)| all) {
                let was = std::mem::take(all);
                all.extend(was.into_iter().filter_map(|a| {
                    let told = a.places.is_empty() && a.also.iter().any(|x| known(*x));
                    match told || a.names_one(cells) || a.since.is_some() {
                        true if told && a.since.is_none() => None,
                        true => GoesIn::clone(&a).but(cells).map(Arc::new),
                        false => Some(a),
                    }
                }));
            }
            l.answers.retain(|_, all| !all.is_empty());
        });
    }

    pub(super) fn note_stood(&self, all: impl IntoIterator<Item = StoodThere>) {
        self.with(|l| {
            for s in all {
                // Why something stays as it is here is said once in a while: an answer about it comes every second.
                let kind = s.then.kind();
                let [first, last] = [0, u8::MAX].map(|k| (s.place, MemberKey([k; 32])));
                let mut said =
                    l.marks.range((first.0, first.1, Frame(0), 0)..=(last.0, last.1, Frame(u64::MAX), u8::MAX));
                if kind == 2 && said.any(|((.., at, k), _)| *k == kind && at.0.abs_diff(s.as_of.0) < SAID_EVERY) {
                    continue;
                }
                l.marks.entry((s.place, s.who, s.as_of, kind)).or_insert((s, false));
            }
            while l.marks.len() > 1_024 {
                l.marks.pop_first();
            }
        });
    }

    /// Those since the last call. For the log.
    pub(super) fn stood_there(&self) -> Vec<StoodThere> {
        self.with(|l| {
            let new = l.marks.values_mut().filter(|(_, said)| !*said);
            new.map(|(s, said)| {
                *said = true;
                *s
            })
            .collect()
        })
    }

    pub(super) fn take_back(&self) -> Option<Frame> {
        self.with(|l| l.back_to.take())
    }
}

impl GoesIn {
    /// Where `x` lies by it, or lay as it went.
    fn lies(&self, x: ObjectId) -> Option<CellKey> {
        let w = &self.brings.as_ref()?.world;
        w.places().cell(x).or_else(|| w.went_from(x))
    }

    fn names_one(&self, cells: &BTreeSet<CellKey>) -> bool {
        self.places.iter().any(|(c, _)| cells.contains(c))
            || self.also.iter().any(|x| self.lies(*x).is_some_and(|c| cells.contains(&c)))
    }

    /// It without these places and what it names in them, though it is somebody's word: what is here stays, and that they have it otherwise is no news.
    fn but_for(&mut self, cells: &BTreeSet<CellKey>) {
        let gone: BTreeSet<ObjectId> =
            self.also.iter().copied().filter(|x| self.lies(*x).is_some_and(|c| cells.contains(&c))).collect();
        self.also.retain(|x| !gone.contains(x));
        self.places.retain(|(c, _)| !cells.contains(c));
        self.same.iter_mut().for_each(|s| s.cells.retain(|c, _| !cells.contains(c)));
    }

    /// It without these cells, and without what else it names in them. `None` if nothing is left, or if it is somebody's word. What it brings stays: of that only what it names counts.
    fn but(mut self, cells: &BTreeSet<CellKey>) -> Option<GoesIn> {
        if self.since.is_some() {
            return None;
        }
        let in_one = |x: &ObjectId| self.lies(*x).is_some_and(|c| cells.contains(&c));
        let gone: BTreeSet<ObjectId> = self.also.iter().copied().filter(in_one).collect();
        self.also.retain(|x| !gone.contains(x));
        self.places.retain(|(c, _)| !cells.contains(c));
        self.same.iter_mut().for_each(|s| s.cells.retain(|c, _| !cells.contains(c)));
        self.alone.retain(|c| !cells.contains(c));
        self.stood.retain(|c| !cells.contains(c));
        (!self.places.is_empty() || !self.also.is_empty()).then_some(self)
    }
}

/// Where everything lies and who is where, looked up once.
struct Now {
    places: Places,
    there: Presences,
    me: MemberKey,
    /// What is this machine's player's own ([`World::on_player`]).
    own: BTreeSet<ObjectId>,
}

impl Now {
    fn of(w: &World, me: MemberKey) -> Now {
        Now { places: w.places(), there: w.presences(), me, own: w.on_player(me) }
    }
}

/// How many frames lie between two lines about the same place that stays as it is here ([`Then::Moves`]).
const SAID_EVERY: u64 = 600;

/// Whether nothing moved `x` in `a` as of its frame, if it has it.
fn lay_still(a: &Arrival, x: ObjectId) -> bool {
    [x, a.world.unit_of(x)].into_iter().all(|x| a.image.group_of(x).is_none_or(|g| g.asleep))
}

/// What the edits of `who` that are still kept had to do with.
fn edited_by(w: &World, who: &MemberKey) -> BTreeSet<ObjectId> {
    w.edits_from(Frame(0)).filter(|e| e.author() == *who).flat_map(Edit::wrote).copied().collect()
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
    ///
    /// The player's own body and hands and what they hold are, whatever is known of the place they are in.
    fn is_ours(&self, w: &World, now: &Now, x: ObjectId) -> bool {
        if now.own.contains(&x) {
            return true;
        }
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
            let then = self.asked_as_of(a.at, c);
            a.places.iter().any(|(x, is)| x == c && then.is_some_and(|h| *is == PlaceIs::Guess(h)))
        };
        pe_seams::tie::whose(theirs, None, [a.from, *me]) == Some(a.from) && !is_same()
    }

    /// The hash with which this machine would give `c` alone as of `at`, if it still has that state.
    pub(super) fn asked_as_of(&self, at: Frame, c: &CellKey) -> Option<Hash> {
        let centres = Centres::of(Pos::ORIGIN, ORDINARY).expect("a place");
        let (ask, alone) = (CellAsk { cell: *c, within: false, have: None }, Zone { centres, cells: 0 });
        self.sig_heads.get(&at).and_then(|h| Some(h.part.as_ref()?.asked(&ask, &alone)))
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
        // What was said before all began anew is of a version that may not count any more.
        let anew = self.cells.arrivals.anew().upto(self.frame);
        if a.from != me && anew.as_ref().is_some_and(|n| a.at < n.at) {
            return Err(NotTaken::TooOld);
        }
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
        // Edits that it lacks can't be done again on top of it any more: as of a later frame it has them.
        // Not only a place: a thing may be told of by itself, too (@chunks-reviewer).
        if a.from != me && w.has_let_go_since(a.at) && !a.bytes.is_empty() {
            return Err(NotTaken::TooOld);
        }
        let brings = match a.bytes.is_empty() {
            true => None,
            false => Some(self.read_arrival(&a.bytes).map_err(|_| NotTaken::Wrong("bytes that can't be read"))?),
        };
        if let Some(b) = &brings {
            holds_its_word(a, b).map_err(NotTaken::Wrong)?;
        }
        // "The same" as what only stands in for a place says nothing of the place: whoever says so may have a stand-in themselves, and the two would have it for certain.
        let is_word = |(c, is): &&(CellKey, PlaceIs)| *is != PlaceIs::Same || !w.only_stands_in(c);
        let places = a.places.iter().filter(is_word).copied().collect();
        let also = a.also.iter().copied().collect();
        let log = Arc::new(log);
        let stood = BTreeSet::new();
        let (from, at, since, counted) = (a.from, a.at, a.since, Arc::default());
        let mut whole = GoesIn { from, at, since, places, alone, log, also, brings, stood, counted, same: None };
        // As in [`Self::arrive`]: what somebody says who has the world of before goes over nothing that is certain. Nor does it make that any newer if it is the same.
        let mut stayed = BTreeSet::new();
        if a.from != me && self.is_behind(&a.from) {
            let is_certain = |c: &CellKey| w.here().has(c) && !w.open().cells.contains_key(c);
            let certain: BTreeSet<CellKey> = whole.places.iter().map(|(c, _)| *c).filter(is_certain).collect();
            if !certain.is_empty() {
                let is_other = |(c, is): &&(CellKey, PlaceIs)| *is != PlaceIs::Same && certain.contains(c);
                stayed = whole.places.iter().filter(is_other).map(|(c, _)| *c).collect();
                whole.but_for(&certain);
                if whole.since.is_none() && whole.places.is_empty() && whole.also.is_empty() {
                    return Ok(WentIn { stayed, ..WentIn::default() });
                }
            }
        }
        // A return is being put in ([`Self::leaves_out_now`]). Whoever asked for this asks again once it is.
        if let Some(out) = self.leaves_out_now() {
            let Some(rest) = whole.but(&out) else { return Ok(WentIn::default()) };
            whole = rest;
        }
        if let Some(anew) = anew.filter(|_| whole.from != me) {
            if let Some(b) = &whole.brings {
                self.note_twice(&anew, &whole.from, b, &|c| {
                    whole.places.iter().any(|(x, is)| x == c && *is != PlaceIs::Same)
                });
            }
            let said = |(c, is): &(CellKey, PlaceIs)| match is {
                PlaceIs::Here(h) | PlaceIs::Guess(h) => Some((*c, *h)),
                PlaceIs::Same => None,
            };
            let out = self.stands_back(&anew, whole.at, whole.places.iter().filter_map(said), whole.brings.as_ref());
            if !out.is_empty() {
                let Some(rest) = whole.but(&out) else { return Ok(WentIn::default()) };
                whole = rest;
            }
        }
        let Parted { here, mut far } = self.part(whole, &me)?;
        let mut out = WentIn { stayed, ..WentIn::default() };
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
            self.arrive(near).map_err(refused)?;
        }
        // Tried first, to know at which frame it has to go in.
        let now = self.frame;
        let wakes = self.never_woken(&mut far, &me);
        let (tried, _) = self.judge(&far).map_err(|_| NotTaken::Wrong("a part of another registry"))?;
        (out.judged, out.differed) = (tried.judged, tried.differed);
        out.things += tried.ids.len();
        out.guesses = self.guesses_named(&far);
        let ties = self.ties_with(&far);
        self.cells.ties.extend(ties);
        let at = match tried.back_to.into_iter().chain(wakes).min() {
            Some(back) => {
                self.may_begin_at(back).map_err(refused)?;
                out.back_to = Some(out.back_to.map_or(back, |b| b.min(back)));
                back
            }
            None => now,
        };
        let same: BTreeSet<CellKey> = far.places.iter().filter(|p| p.1 == PlaceIs::Same).map(|p| p.0).collect();
        if let Some(w) = self.world.part_world().filter(|_| !same.is_empty()) {
            far.same = Some(Same { was: w.clone(), cells: w.hash_of_each(&same) });
        }
        self.note_from_before(a, &far, at, out.things);
        self.cells.arrivals.far().with(|l| l.answers.entry(at).or_default().push(Arc::new(far)));
        self.begin_again_at(at);
        Ok(out)
    }

    /// What of `a` is as old as what is here, and another, with nothing to say which of the two counts ([`World::is_undecided`]). A few of them are enough for the log.
    fn ties_with(&self, a: &GoesIn) -> Vec<pe_seams::far::Tie> {
        const MOST: usize = 16;
        let Some((w, b)) = self.world.part_world().zip(a.brings.as_ref()) else { return Vec::new() };
        let (places, here) = (b.world.places(), w.places());
        let tie = |&x: &ObjectId| {
            let place = places.cell(x).or_else(|| b.world.went_from(x))?;
            let at = a.right_as_of(x, Some(place));
            let named = a.places.iter().any(|(c, _)| *c == place) && !w.waits_for(x, &place);
            let is_tie = named && !w.has_followed(x, a.at) && w.is_undecided(&here, x, at, &b.world);
            let (here, theirs) = (w.store().exists(x), b.world.store().exists(x));
            is_tie.then(|| {
                let differs = w.what_is_otherwise(&b.world, x);
                pe_seams::far::Tie { from: a.from, thing: x, place, at, here, theirs, differs }
            })
        };
        b.ids.iter().filter_map(tie).take(MOST.saturating_sub(self.cells.ties.len())).collect()
    }

    /// (@chunks-reviewer) For the log: `a`, of which `far` goes in at `goes_in`, with so many `things`, is as of a frame before this world began. The edits from between the two aren't kept here, and nobody
    /// knows yet whether it ever happens that they lack one.
    fn note_from_before(&self, a: &Answer, far: &GoesIn, goes_in: Frame, things: usize) {
        let begun = self.world.part_world().and_then(World::holds_all).filter(|f| a.at < *f);
        let Some(begun) = begun.filter(|_| things > 0 && self.cells.arrivals.me() != Some(a.from)) else { return };
        let first = a.places.iter().find(|(_, is)| *is != PlaceIs::Same).map(|(c, _)| *c);
        let Some(place) = first.or_else(|| a.also.iter().find_map(|x| far.lies(*x))) else { return };
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let places = count(a.places.iter().filter(|(_, is)| *is != PlaceIs::Same).count());
        let then = Then::FromBefore { earlier: count((begun.0 - a.at.0) as usize), places, things: count(things) };
        self.cells.arrivals.far().note_stood([StoodThere { place, who: a.from, as_of: a.at, goes_in, then }]);
    }

    /// How it is with `c`, in which time runs by now, if `a` goes in at `goes_in`.
    pub(super) fn runs_since(
        &self,
        now: &Presences,
        me: &MemberKey,
        (who, as_of): (MemberKey, Frame),
        c: CellKey,
        goes_in: Frame,
    ) -> Option<StoodThere> {
        let since = super::wakes::since(now, &c)?;
        let others = now.present(me, &c).is_none_or(|mine| mine > since);
        Some(StoodThere { place: c, who, as_of, goes_in, then: Then::Runs { since, others } })
    }

    /// (@engine-architect) Time stands by `a` in a place that nothing lay in here as somebody came: something had slid in there, say, and only whoever worked that out knew. So nobody has woken
    /// it, and all its times would still be from when it was left. It wakes as any other place does: as of the frame from which somebody is there without a gap. For that `a` has to
    /// go in at that frame, which is given, the first of them if there are several.
    ///
    /// If that one can't be stepped again, it wakes now ([`GoesIn::stood`]). Only where this player was the first and has nothing there but what is on them: else somebody may have woken it who
    /// knew more, or it was awake already when this world began.
    fn never_woken(&self, a: &mut GoesIn, me: &MemberKey) -> Option<Frame> {
        let (w, b) = (self.world.part_world()?, a.brings.as_ref()?);
        let awake = w.marks_of_awake(&b.world, &b.ids);
        if awake.is_empty() {
            return None;
        }
        let now = w.presences();
        let own = w.on_player(*me);
        let (mut first, mut late, mut notes): (Option<Frame>, BTreeSet<CellKey>, Vec<StoodThere>) = Default::default();
        for c in awake.into_values().filter(|c| a.places.iter().any(|(x, _)| x == c)) {
            // By then it ran already, or this machine has woken it.
            let since = super::wakes::since(&now, &c).filter(|f| *f >= a.at && !self.cells.wakes.has(*f, &c));
            let Some(since) = since else { continue };
            let note = |goes_in, then| StoodThere { place: c, who: a.from, as_of: a.at, goes_in, then };
            if self.may_begin_at(since).is_ok() {
                first = Some(first.map_or(since, |f| f.min(since)));
                notes.push(note(since, Then::Wakes));
            } else if now.present(me, &c) == Some(since) && w.things_in(&[(c, false)]).is_subset(&own) {
                late.insert(c);
                notes.push(note(self.frame, Then::WakesLate));
            }
        }
        a.stood = late;
        self.cells.arrivals.far().note_stood(notes);
        first
    }

    /// What it names that runs here and is a guess: it doesn't go in at the current frame, since that would be another one for everybody (piece 2b).
    fn guesses_named(&self, a: &GoesIn) -> Vec<ObjectId> {
        let (Some(w), Some(me)) = (self.world.part_world(), self.cells.arrivals.me()) else { return Vec::new() };
        let Some(b) = a.brings.as_ref().filter(|_| !w.open().things.is_empty()) else { return Vec::new() };
        let now = Now::of(w, me);
        b.ids.iter().copied().filter(|x| w.open().things.contains_key(x) && self.is_ours(w, &now, *x)).collect()
    }

    /// Of `ids`, which `came` with `a` and would go in, those that it says nothing new of: they were the same here at its frame, and all that became of them since was worked out
    /// here. Whoever says so can't know of it yet: something that this player pushed there would be put back to where it was then, with every answer until there is a newer one.
    ///
    /// What hangs together or lies against each other stays only if all of it was the same, or a pile would come apart. Nothing if that state isn't kept any more.
    ///
    /// A guess that was one at that frame already and rests on nothing later was right, if they have it for certain just like that. So it is certain now, but it stays where it has got to since then:
    /// two crates of a pile that was still being pushed were put back 9 m, and lay there against the box that pushed them, at one player only (the game with the 2 km box). If it lies against
    /// something that is still a guess, the next step makes it one again, for that reason and as of then, as after any answer: if it just stayed one, a pile that waits for it would never end.
    ///
    /// (@design-reviewer) The same goes for what a kept edit has deleted since: whoever says how it was before that says nothing new, and the edit comes out as it did. If it went in all the same, each
    /// edit since would be judged on all of them again, and with 1,000 things deleted in 100 edits everybody far away stood still for seconds. Only what nobody has or had as a guess, and not what
    /// goes in with something that is news ([`Self::goes_with`]): then the edits are judged with it.
    fn no_news(&self, a: &GoesIn, came: &World, w: &World, ids: &BTreeSet<ObjectId>) -> NoNews {
        let Some((then, _)) = self.state_of(a.at) else { return NoNews::default() };
        let (places, theirs) = (w.places(), came.places());
        let is_same = |x: &ObjectId| {
            (w.store().exists(*x) && then.store().exists(*x) && !w.was_put_in_since(*x, a.at))
                && !self.came_as_of(a.at, places.cell(*x))
                && came.same_but_digest(then, *x)
        };
        let gone = self.gone_as_then(a, came, (w, then), ids);
        // What says nothing new by itself, and what does.
        let mut same: BTreeSet<ObjectId> = ids.iter().copied().filter(is_same).chain(gone).collect();
        let mut news: BTreeSet<ObjectId> = ids.difference(&same).copied().collect();
        while !same.is_empty() && !news.is_empty() {
            let more: BTreeSet<ObjectId> = {
                let with = self.goes_with((w, then, came), &news);
                same.iter().copied().filter(|x| with(*x)).collect()
            };
            if more.is_empty() {
                break;
            }
            same.retain(|x| !more.contains(x));
            news.extend(more);
        }
        let was_right = |x: &ObjectId| {
            let since = w.open().things.get(x);
            since.is_some_and(|f| *f <= a.at)
                && w.leans(*x).is_none_or(|on| on.last() <= a.at)
                && !came.open().things.contains_key(x)
                && a.right_as_of(*x, theirs.cell(*x)) == a.at
        };
        // Not what was deleted: this says only how it was before.
        let certain = same.iter().copied().filter(|x| w.store().exists(*x)).filter(was_right).collect();
        NoNews { same, certain, below: BTreeMap::new(), rings: BTreeMap::new() }
    }

    /// What of `ids` an edit has deleted here since `a`'s frame that is still kept, and that was here `then` as `came` has it ([`Self::no_news`]).
    fn gone_as_then(
        &self,
        a: &GoesIn,
        came: &World,
        (w, then): (&World, &World),
        ids: &BTreeSet<ObjectId>,
    ) -> BTreeSet<ObjectId> {
        let mut gone: BTreeSet<ObjectId> =
            Self::edits_since(a, w).flat_map(Edit::deleted).filter(|x| ids.contains(x)).collect();
        if gone.is_empty() {
            return gone;
        }
        let lay = then.places();
        let is_sure = |w: &World, x: &ObjectId| !w.open().things.contains_key(x) && !w.open().been.contains_key(x);
        gone.retain(|x| {
            (!w.store().exists(*x) && then.store().exists(*x) && !w.was_put_in_since(*x, a.at))
                && !self.came_as_of(a.at, lay.cell(*x))
                && [w, then, came].into_iter().all(|w| is_sure(w, x))
                && came.same_but_digest(then, *x)
        });
        gone
    }

    /// Whether something goes in with `news`, though it says nothing new by itself ([`Self::no_news`]):
    /// - it lies against one of them;
    /// - it comes and goes together with one of them ([`World::unit_of`]): a cart and its load;
    /// - or it hangs below one of them, or did `then`: where it is goes by that.
    ///
    /// Not what only hangs on the same plain group: all that is built hangs on the world's own, and a single box that was elsewhere would bring along everything there. What was deleted here counts by how it hung then,
    /// and brings nothing along that is still here. But it goes in itself if they have something news hanging on it: that would hang on nothing here, and what it hung on would be brought back for it (@design-reviewer).
    fn goes_with<'a>(
        &'a self,
        (w, then, came): (&'a World, &'a World, &'a World),
        news: &'a BTreeSet<ObjectId>,
    ) -> impl Fn(ObjectId) -> bool + 'a {
        let has = |w: &World, x: ObjectId| w.store().exists(x);
        let bodies = news.iter().filter(|x| self.physics.has_body(**x));
        let beside: BTreeSet<ObjectId> = bodies.flat_map(|x| self.physics.island_of(*x)).collect();
        let here: BTreeSet<ObjectId> = news.iter().filter(|x| has(w, **x)).map(|x| w.unit_of(*x)).collect();
        let of_here = news.iter().filter(|x| has(w, **x) && has(then, **x));
        let here_then: BTreeSet<ObjectId> = of_here.map(|x| then.unit_of(*x)).collect();
        let of_then = |x: ObjectId| if has(then, x) { Some(then) } else { Some(came).filter(|w| has(w, x)) };
        let all_then: BTreeSet<ObjectId> = news.iter().filter_map(|x| Some(of_then(*x)?.unit_of(*x))).collect();
        let above = |x: &ObjectId| std::iter::successors(came.store().parent(*x), |p| came.store().parent(*p));
        let holds_news: BTreeSet<ObjectId> = news.iter().flat_map(above).collect();
        let is_below = move |w: &World, x: ObjectId| {
            std::iter::successors(w.store().parent(x), |p| w.store().parent(*p)).any(|p| news.contains(&p))
        };
        move |x| {
            if !has(w, x) {
                return holds_news.contains(&x) || all_then.contains(&then.unit_of(x)) || is_below(then, x);
            }
            (beside.contains(&x) || here.contains(&w.unit_of(x)) || here_then.contains(&then.unit_of(x)))
                || is_below(w, x)
                || is_below(then, x)
        }
    }

    /// Whether nothing moves `x` here now, if it is there. By the physics itself: the rows that say so in the world are written only where a whole root is taken, or a script may read them.
    fn lies_still(&self, w: &World, x: ObjectId) -> bool {
        [x, w.unit_of(x)].into_iter().all(|x| !self.physics.is_awake(x).unwrap_or(false))
    }

    /// Whether this machine has worked out `x` itself since `a`'s frame and is sure of it, so that `a` says nothing new of it.
    ///
    /// (Case 46, `l46-1052b`) Not of what lay at that frame in a place that is old here and that whoever gave it has for certain: beside their own places a player works out what is near, but only whoever is there is sure of it. A tower had
    /// fallen beside somebody, and whoever stood in it had it 3 mm elsewhere, since a guess of theirs ended afterwards. They said so each second for eleven minutes, and each time it stayed here as it was.
    ///
    /// It stays as it is here all the same (@chunks-reviewer, @engine-architect):
    /// - if both had it alike at that frame, where it has got to since ([`Self::no_news`]);
    /// - if that state isn't kept any more: nothing says then whether it was another one. The log hears of it, if it is another one now. But if this very answer counted before, it does again: these frames are only
    ///   stepped again, beside the game, where fewer states are kept. Red without that (`1363p14`): each time the crates were back where they had been, 8 mm off, that world took the place of the running one, and nothing
    ///   settled. Not if all began anew since its frame;
    /// - while it moves, here or for them: an answer goes in some frames after its own, so each one would put it back a little;
    /// - for as long as an edit of this player's on it is kept: whoever is there may not have that yet, and counts as sure without it.
    fn knows_itself<'a>(&'a self, a: &'a GoesIn, w: &'a World, now: &'a Now) -> impl Fn(ObjectId) -> bool + 'a {
        let sure = |(c, is): &(CellKey, PlaceIs)| matches!(is, PlaceIs::Here(_)).then_some(*c);
        let better: BTreeSet<CellKey> = a.places.iter().filter_map(sure).filter(|c| w.is_old(c)).collect();
        let kept = self.state_of(a.at).map(|(then, _)| then);
        let then = kept.filter(|_| !better.is_empty()).map(World::places);
        let edited = if better.is_empty() { BTreeSet::new() } else { edited_by(w, &now.me) };
        let theirs = a.brings.as_ref().map(|b| &b.world);
        let lies_still = move |x| self.lies_still(w, x) && a.brings.as_ref().is_none_or(|b| lay_still(b, x));
        let counted = || a.counted.lock().unwrap_or_else(|e| e.into_inner());
        let is_from_before = self.cells.arrivals.anew().upto(self.frame).is_some_and(|n| a.at < n.at);
        move |x| {
            if !w.has_followed(x, a.at) {
                return false;
            }
            let lay = then.as_ref().map_or_else(|| now.places.cell(x), |then| then.cell(x));
            let Some(c) = lay.filter(|c| better.contains(c)) else { return true };
            let was_edited = edited.contains(&x);
            let stays = was_edited || !lies_still(x);
            // Of what they have as it was here then there is nothing to say.
            let is_other = theirs.is_none_or(|b| !b.same_but_digest(kept.unwrap_or(w), x));
            let counts = match kept {
                Some(_) => {
                    let counts = is_other && !stays;
                    if counts {
                        counted().insert(x)
                    } else {
                        counted().remove(&x)
                    };
                    true
                }
                None => !is_from_before && counted().contains(&x),
            };
            if is_other {
                let then = match (stays, was_edited) {
                    (true, true) => Some(Then::Edited),
                    (true, false) => Some(Then::Moves { here: !self.lies_still(w, x) }),
                    (false, _) => (!counts).then_some(Then::NotKept),
                };
                let note = |then| StoodThere { place: c, who: a.from, as_of: a.at, goes_in: self.frame, then };
                self.cells.arrivals.far().note_stood(then.map(note));
            }
            stays || !counts
        }
    }

    /// For the log: what goes in of `a`, or is somewhere else by it, though this machine has worked it out all the while ([`Self::knows_itself`]). Without this nobody would know whether that ever happens.
    fn note_theirs(
        &self,
        a: &GoesIn,
        (w, now): (&World, &Now),
        ids: &BTreeSet<ObjectId>,
        gone: &[(ObjectId, Option<Frame>)],
    ) {
        let is_ours = |x: &ObjectId| w.has_followed(*x, a.at) && !w.open().things.contains_key(x);
        let mut by: BTreeMap<CellKey, (u32, u32, u64)> = BTreeMap::new();
        if let Some(b) = &a.brings {
            let places = b.world.places();
            for x in ids.iter().filter(|x| b.ids.contains(x) && is_ours(x)) {
                let Some(c) = places.cell(*x) else { continue };
                let [here, there] = [w, &b.world].map(|w| w.store().world_transform(*x).map(|t| t.pos));
                let far = here.zip(there).map_or(0.0, |(a, b)| (a - b).0.iter().map(|d| d * d).sum::<f64>().sqrt());
                let of = by.entry(c).or_default();
                (of.0, of.2) = (of.0 + 1, of.2.max((far * 1e6).round() as u64));
            }
        }
        for c in gone.iter().filter(|(x, _)| is_ours(x)).filter_map(|(x, _)| now.places.cell(*x)) {
            by.entry(c).or_default().1 += 1;
        }
        let note = |(place, (elsewhere, gone, farthest))| {
            let then = Then::TheirsCounts { elsewhere, gone, farthest };
            StoodThere { place, who: a.from, as_of: a.at, goes_in: self.frame, then }
        };
        self.cells.arrivals.far().note_stood(by.into_iter().map(note));
    }

    /// What becomes of it and the edits since, if it goes in now, and what it says nothing new of ([`Self::no_news`]).
    fn judge(&self, a: &GoesIn) -> Result<(Again, NoNews), PhysicsError> {
        let w = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let now = Now::of(w, self.cells.arrivals.me().ok_or(PhysicsError::InvalidValue("nobody's world"))?);
        let ours = |x: ObjectId| self.is_ours(w, &now, x);
        let named: BTreeSet<CellKey> = a.places.iter().map(|(c, _)| *c).collect();
        // What went by an edit goes by it again. What went in any other way stays gone.
        let of_edits: BTreeSet<ObjectId> = Self::edits_since(a, w).flat_map(|e| e.wrote()).copied().collect();
        // Nor does what this player deleted before that come back: whoever still has it may not have that edit yet (@chunks-reviewer).
        let edited = edited_by(w, &now.me);
        let deleted = |x: &ObjectId| edited.contains(x) && !w.store().exists(*x);
        let went = |x: &ObjectId| !of_edits.contains(x) && w.deleted_since(*x, a.at) || deleted(x);
        let other;
        let (came, ids): (_, BTreeSet<ObjectId>) = match &a.brings {
            None => {
                other = w.part([]).map_err(|_| PhysicsError::InvalidValue("no part"))?;
                (&other, BTreeSet::new())
            }
            Some(b) => {
                // The rest came along only for others to lean on: nobody vouches for it.
                let places = b.world.places();
                let lies = |x: ObjectId| places.cell(x).or_else(|| b.world.went_from(x));
                let is_named = |x: &ObjectId| a.also.contains(x) || lies(*x).is_some_and(|c| named.contains(&c));
                let waits = |x: &ObjectId| lies(*x).is_some_and(|c| w.waits_for(*x, &c));
                let at = |x: &ObjectId| a.right_as_of(*x, lies(*x));
                // The places of both are looked up once, not for each thing.
                let theirs = (&b.world, &places);
                let is_newer = |x: &ObjectId| waits(x) || w.counts_instead_in(&now.places, *x, &a.from, at(x), theirs);
                // What this machine worked out all the while, but as a guess, others know better.
                let knows_itself = self.knows_itself(a, w, &now);
                let is_known = |x: ObjectId| knows_itself(x) && !w.open().things.contains_key(&x);
                // A mark from before the thing came here again, with something newer that hangs on it.
                let is_late = |x: &ObjectId| !b.world.store().exists(*x) && w.has_newer_below(&now.places, *x, at(x));
                let ids = b.ids.iter().copied().filter(is_named).filter(is_newer).filter(|x| !went(x) && !is_late(x));
                let mut ids: BTreeSet<ObjectId> = ids.filter(|x| !is_known(*x) && !ours(*x)).collect();
                // Nor does time stand still again where somebody is by now.
                let awake = w.marks_of_awake(&b.world, &ids);
                ids.retain(|x| awake.get(x).is_none_or(|c| a.stood.contains(c)));
                // Nor does the body of somebody who left since then, or came in anew, come back.
                match w.without_old_bodies(&b.world, &b.ids) {
                    None => (&b.world, ids),
                    Some((without, gone)) => {
                        other = without;
                        ids.retain(|x| !gone.contains(x));
                        (&other, ids)
                    }
                }
            }
        };
        let mut no_news = self.no_news(a, came, w, &ids);
        let ids = ids.difference(&no_news.same).copied().collect();
        let mut out = w
            .judge_again(came, ids, a.at, &a.log, &ours)
            .map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        // An edit from before they left had it still. What it hung on that body lies by itself since.
        if out.judged > 0
            && let Some((without, gone)) = w.without_old_bodies(&out.world, &out.ids)
        {
            out.world = without;
            out.ids.retain(|x| !gone.contains(x));
            out.edited.retain(|x| !gone.contains(x));
        }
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
        // With what was deleted goes all that hangs on it here, whether or not anything is left that says so. Nobody vouches for that: if one of them lies elsewhere by now, whoever is there
        // says so, also as of an earlier frame than this.
        no_news.below = w.below_gone(&out.world, &out.ids);
        no_news.below.retain(|x, _| !out.ids.contains(x) && !ours(*x));
        out.ids.extend(no_news.below.keys());
        out.along.extend(no_news.below.keys());
        // An edit since then may have changed one of them all the same, and what that makes of it goes in.
        no_news.same.retain(|x| !out.ids.contains(x));
        no_news.certain.retain(|x| !out.ids.contains(x));
        no_news.rings = w.rings_with(&out.world, &out.ids);
        for x in no_news.rings.keys() {
            out.ids.remove(x);
            out.edited.remove(x);
            out.along.remove(x);
        }
        Ok((out, no_news))
    }

    /// The edits stamped from `a`'s frame on that go on top of it in `w`, also those from before that world.
    fn edits_since<'a>(a: &'a GoesIn, w: &'a World) -> impl Iterator<Item = &'a Edit> {
        a.log.values().flatten().chain(w.edits_from(a.at))
    }

    /// `a` goes into the running world, which stands at the start of `f`. How many things are another now. If an edit comes out differently for something that runs
    /// here, also only now, because another one came late, `a` goes in at that edit's frame instead, and the live line steps again from there.
    pub(super) fn answer_goes_in(&mut self, a: &Arc<GoesIn>, f: Frame) -> Result<usize, PhysicsError> {
        let (again, no_news) = self.judge(a)?;
        if again.back_to.is_some_and(|back| self.cells.arrivals.far().sooner(a, f, back)) {
            return Ok(0);
        }
        let me = self.cells.arrivals.me().ok_or(PhysicsError::InvalidValue("nobody's world"))?;
        let (handed, oldest) = (self.guesses_named(a), self.oldest_answer(f));
        let Again { world, mut ids, edited, along, back_to, ours, edits, .. } = again;
        let w = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let now = Now::of(w, me);
        // A place that is waking stays on its way: what comes of its minute is of what lay there with its mark. If something here changed that, it is woken anew.
        let waking: BTreeSet<CellKey> =
            a.places.iter().map(|(c, _)| *c).filter(|c| w.is_waking(&now.there, c)).collect();
        let others = self.not_the_same_now(a, w);
        if let Some(b) = &a.brings {
            let awake = w.marks_of_awake(&b.world, &b.ids);
            let awake = awake.into_values().filter(|c| !a.stood.contains(c) && a.places.iter().any(|(x, _)| x == c));
            let runs = awake.filter_map(|c| self.runs_since(&now.there, &me, (a.from, a.at), c, f));
            self.cells.arrivals.far().note_stood(runs);
        }
        let comes: BTreeSet<CellKey> = a.stood.iter().filter(|c| now.there.runs([**c])).copied().collect();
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
        let knows_itself = self.knows_itself(a, w, &now);
        // A throw that came against an old copy is a guess only this machine has. Whoever wasn't there lacks it only for that: it stays, and the lot says how it is (piece 2b).
        let is_thrown = |x: &ObjectId| {
            w.leans(*x).is_some() && now.places.cell(*x).is_some_and(|c| !self.was_there(w, &a.from, &c, a.at))
        };
        let mut astray = w.things_in(&whole);
        astray.retain(|x| {
            !theirs(x)
                && !is_last(x)
                && w.row_as_of_in(&now.places, *x) < Some(a.right_as_of(*x, now.places.cell(*x)))
                && !later.contains(x)
                && !knows_itself(*x)
                && !self.is_ours(w, &now, *x)
                && !is_thrown(x)
        });
        drop(knows_itself);
        // Before that place counts as right up to the answer's frame.
        let astray: Vec<(ObjectId, Option<Frame>)> =
            astray.into_iter().map(|x| (x, w.row_as_of_in(&now.places, x))).collect();
        let named = ids.clone();
        ids.retain(|x| !as_it_is.contains(x));
        self.note_theirs(a, (w, &now), &ids, &astray);
        let guessed: BTreeSet<ObjectId> = match &a.brings {
            None => BTreeSet::new(),
            Some(b) => {
                let is_guess = |(c, is): &(CellKey, PlaceIs)| matches!(is, PlaceIs::Guess(_)).then_some((*c, false));
                let mut all = b.world.things_in(&a.places.iter().filter_map(is_guess).collect::<Vec<_>>());
                all.extend(a.also.iter().filter(|x| b.world.open().things.contains_key(x)));
                all
            }
        };
        let (bodies, along_here) = self.bodies_go_in(a, &world, &ids, &edited)?;
        // Each as of the frame that it's right for ([`GoesIn::right_as_of`]).
        let mut rows: BTreeMap<Frame, Vec<ObjectId>> = BTreeMap::new();
        let came = a.brings.as_ref().map(|b| (b.world.places(), &b.world));
        let of_answer = named.iter().filter(|x| (!edited.contains(x) || theirs(x)) && !along.contains(x));
        for x in of_answer.chain(&no_news.same) {
            let lies = came.as_ref().and_then(|(places, w)| places.cell(*x).or_else(|| w.went_from(*x)));
            rows.entry(a.right_as_of(*x, lies)).or_default().push(*x);
        }
        let w = self.world.part_world_mut().expect("a part");
        w.keep_certain(ids.iter().copied().filter(|x| guessed.contains(x)));
        w.put_in(&world, &ids).map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        w.went_along(&no_news.below, &world);
        w.has_edits(edits);
        let mut here = w.here().clone();
        // The largest places are here in any world, and the map doesn't name them. What lies in them has gone in by itself.
        let small = here.all_from().unwrap_or(i32::MAX);
        for (c, is) in a.places.iter().filter(|(c, _)| c.level < small && !waking.contains(c)) {
            // An older copy that is a guess stays old, however new it is.
            if comes.contains(c) {
                here.set(*c, Known { state: CellState::Coming, within: false });
            } else if !matches!(is, PlaceIs::Guess(_)) && w.as_of(c) < Some(a.at) {
                let since = if a.alone.contains(c) { f } else { a.at };
                here.set(*c, Known { state: CellState::Whole { since }, within: false });
            }
        }
        // Before that: these are as right as they were. They count as before all the same, or whatever waits for a word on them would wait on.
        let certain = |c: &CellKey| {
            !others.contains(c) && a.places.iter().any(|(x, is)| x == c && !matches!(is, PlaceIs::Guess(_)))
        };
        w.are_as_said(|c, n| n.at <= a.at && certain(c));
        w.arent_as_said(others, a.at);
        w.set_here(here);
        // A place that this player came to and left again while it was a guess ends as one with this. Where they are themselves it comes otherwise ([`super::cells`]).
        let is_over = |(c, is): &(CellKey, PlaceIs)| {
            let since = w.open().cells.get(c).filter(|since| **since <= a.at);
            let elsewhere = !comes.contains(c) && !waking.contains(c) && now.there.present(&me, c).is_none();
            (since.is_some() && elsewhere && !matches!(is, PlaceIs::Guess(_))).then_some((*c, false))
        };
        let closed: BTreeMap<CellKey, bool> = a.places.iter().filter_map(is_over).collect();
        if !closed.is_empty() {
            w.close_cells(&closed);
        }
        // Somebody who is gone couldn't say any more that time stands there.
        let over = ends.of(&a.from).last().filter(|g| a.at <= g.last && ends.word(&a.from, g.begun).is_some());
        if let Some(g) = over {
            let cells: Vec<CellKey> = a.places.iter().map(|(c, _)| *c).collect();
            w.stand_since_the_end(&cells, g.last);
        }
        if let Some(b) = &a.brings {
            rows.into_iter().for_each(|(at, all)| w.rows_are_as_of(all, a.from, at, &b.world));
        }
        w.are_astray(astray, a.at);
        // It is asked for like any guess, with all that it hangs on. What hangs on it lies where it does by that.
        no_news.rings.iter().for_each(|(x, since)| w.mark_open(w.with_all_below([*x]), (*since).min(a.at)));
        self.cells.wakes_swapped |= !waking.is_empty() || !comes.is_empty();
        self.telling.just_came.extend(&named);
        w.are_certain(no_news.certain.iter().copied());
        w.are_handed_on(&handed.into_iter().filter(|x| !no_news.certain.contains(x)).collect::<Vec<_>>());
        // It is too late to step that edit again: whoever has these for certain says so, as with any guess.
        if let Some(back) = back_to {
            w.mark_open(ours.iter().copied(), back);
            w.were_changed_late(ours);
        }
        w.came_certain(&named.difference(&guessed).chain(&no_news.certain).copied().collect());
        if a.since.is_some() {
            w.word_is_in(a.from, a.at, &me);
        }
        w.end_settled();
        w.trim_edits(oldest, &me);
        w.follow_open();
        let came = ids.iter().chain(&along_here).copied();
        let stand: BTreeSet<ObjectId> =
            came.filter(|x| self.world.part_world().is_some_and(|w| w.store().exists(*x))).collect();
        self.faults += u64::from(self.reconcile(f, &bodies).faults);
        self.stand_as_came(&stand)?;
        Ok(ids.len())
    }

    /// [`pe_seams::presence::walking::Walks::loses_what_came`].
    pub(super) fn lose_what_came(&mut self, really: bool) -> usize {
        let (mut first, mut lost) = (None, 0);
        // What went in before that stays: it can't be stepped again without it.
        let oldest = self.oldest_to_begin_at();
        self.cells.arrivals.far().with(|l| {
            for (f, all) in l.answers.range_mut(oldest..) {
                let brings = all.iter().filter(|a| a.brings.is_some()).count();
                if brings > 0 {
                    first = first.or(Some(*f));
                    lost += brings;
                }
                if really {
                    all.retain(|a| a.brings.is_none());
                }
            }
        });
        if let Some(f) = first.filter(|f| self.may_begin_at(*f).is_ok()) {
            self.begin_again_at(f);
            return lost;
        }
        0
    }

    /// Which of the places that `a` says are the same aren't as they were when that was compared, though what is here of them is no newer. Mostly something that had gone in before is missing, as these frames
    /// are stepped again. If it's only an edit that came late, the place is right, and asking for it once more costs a question. It costs these places, and nothing without any.
    fn not_the_same_now(&self, a: &GoesIn, w: &World) -> BTreeSet<CellKey> {
        let Some(same) = &a.same else { return BTreeSet::new() };
        // One that is noted already counts as right as of then by now, and a second one who says the same as of the same frame would take the note away unseen (@chunks-reviewer).
        let old = |c: &CellKey| w.as_of(c) < Some(a.at) || w.not_as_said().contains_key(c);
        let looks: BTreeSet<CellKey> = same.cells.keys().filter(|c| old(c)).copied().collect();
        if looks.is_empty() {
            return looks;
        }
        let is = w.hash_of_each(&looks);
        w.places_that_differ(&same.was, looks.into_iter().filter(|c| is.get(c) != same.cells.get(c)))
    }

    /// The bodies of `ids` go, and those that the answer has as they are to be come in with all that the physics has of them. Gives what is still to be done by
    /// the rows, once those are in: for what an edit changed since, and what the physics there had nothing of. And what stays here and went in along with its group.
    fn bodies_go_in(
        &mut self,
        a: &GoesIn,
        to: &World,
        ids: &BTreeSet<ObjectId>,
        edited: &BTreeSet<ObjectId>,
    ) -> Result<BodiesWentIn, PhysicsError> {
        let mut out: BTreeMap<ObjectId, Vec<Change>> = BTreeMap::new();
        let w = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let came = a.brings.as_ref().map(|b| &b.world);
        // What hangs below something that an edit moved is elsewhere, though its own row is as it was: what stays here if it is another place than it was here, what comes if it is another one than they had.
        // Not what hangs below something that is where it was: with a new thing below it the domain's own group counts as edited, and all there is hangs on that.
        let is_at = |w: &World, x: ObjectId| w.store().world_transform(x);
        let moved = |from: &World| -> Vec<ObjectId> {
            edited.iter().copied().filter(|&x| is_at(from, x) != is_at(to, x)).collect()
        };
        let here = moved(w);
        let mut hang: BTreeSet<ObjectId> = w.with_all_below(here.iter().copied());
        hang.extend(to.with_all_below(here));
        hang.retain(|x| !ids.contains(x) && self.physics.has_body(*x));
        hang.extend(edited.intersection(ids));
        if let Some(came) = came {
            hang.extend(to.with_all_below(moved(came)).into_iter().filter(|x| ids.contains(x)));
        }
        // A group is all that is close to each other, also without a touch. What of one stays here because it is the same goes in with it, as they have it: so nothing loses a contact, and what is at
        // rest stays so. That is looked at before anything goes, for whoever loses what they lie against wakes. Where something of it is another one here, the rest comes without that, as fast as it is and
        // with what else it touches. The only joints are those of what a hand holds, and the next step makes them anew.
        let mut along: Vec<ObjectId> = Vec::new();
        let part = match &a.brings {
            None => None,
            Some(b) => {
                let comes: Vec<ObjectId> = b.image.objects().filter(|x| ids.contains(x)).collect();
                let (part, more) = b.image.only(&comes)?;
                let mut stays: Vec<ObjectId> = more.into_iter().filter(|x| !b.image.has_static(*x)).collect();
                if !stays.is_empty() {
                    along = self.physics.alike_in(&part, &stays)?;
                    // Not where something lies in its group that runs here and isn't in theirs: a ball that came to rest against it since, say. That would wake if this went for a moment.
                    let mut other = self.physics.group_of(&along, false)?.0;
                    other.retain(|y| !part.holds(*y) && !ids.contains(y) && !w.is_copy(*y));
                    let with_other = self.physics.group_of(&other, false)?.0;
                    along.retain(|x| !with_other.contains(x));
                    stays.retain(|x| !along.contains(x));
                }
                let part = match stays.is_empty() {
                    true => part,
                    false => (self.physics.without_joined(&part, &stays)?)
                        .ok_or(PhysicsError::InvalidValue("no state by group"))?,
                };
                Some((part, stays))
            }
        };
        let gone: Vec<ObjectId> = ids.iter().chain(&along).copied().filter(|&x| self.physics.has_body(x)).collect();
        gone.iter().try_for_each(|&x| self.physics.remove_body(x))?;
        if let Some((part, stays)) = part {
            let part = part.without_fixed(part.objects().filter(|x| part.has_static(*x) && self.physics.has_body(*x)));
            let part = self.physics.as_of_now(&part)?;
            let put = self.physics.put_in(&part)?;
            self.cell_counts.missed += put.missed.len() as u64;
            if !put.missed.is_empty() {
                // What lies beside something of its group that is another one here, that an edit put there since, or that runs here and got there since without one, has no contact with it, and at rest it
                // would find none. Nobody is woken for it: in the whole world a box at rest sleeps on when something flies past it, and it was awake for one player only. Not beside what they have somewhere
                // else: that is only an older copy here, which comes by itself.
                let since: BTreeSet<ObjectId> = Self::edits_since(a, w).flat_map(|e| e.wrote()).copied().collect();
                let beside = |y: &ObjectId| stays.contains(y) || since.contains(y) || !w.is_copy(*y);
                let looks: BTreeSet<ObjectId> =
                    put.missed.into_iter().filter(|(_, y)| beside(y)).map(|(x, _)| x).collect();
                self.physics.look_beside(looks)?;
            }
        }
        for &x in ids {
            if !self.physics.has_body(x) {
                out.insert(x, vec![Change::Created]);
            }
        }
        for x in hang.into_iter().filter(|x| self.physics.has_body(*x)) {
            // As when the edit was applied: a body keeps how fast it is, whatever becomes of it, and one that nothing changed has all that it had. (Case 19, `l19-1068a`) What stays here was held against the answer, too: that
            // had none of three balls that were made since its frame, so they were built anew where they were, at rest, and rolled on 6 cm behind everybody else's.
            let from = if ids.contains(&x) { came.unwrap_or(w) } else { w };
            let of = |w: &World, c: ComponentId| w.store().get_raw(c, x).map(<[u8]>::to_vec);
            let other = |c| ids.contains(&x) && of(from, c) != of(to, c);
            let [was, is] = [from, to].map(|w| is_at(w, x));
            let scale = was.map(|t| t.scale) != is.map(|t| t.scale);
            let mut changes = Vec::new();
            if self.physics.is_static(x) || scale || other(RigidBody::ID) || other(Collider::ID) {
                changes.push(Change::Rebuilt);
            }
            if !self.physics.is_static(x) && was != is {
                changes.push(Change::Teleported);
            }
            out.insert(x, changes);
        }
        let changes = out.into_iter().flat_map(|(x, all)| all.into_iter().map(move |c| (x, c))).collect();
        Ok((changes, along))
    }
}

/// What is still to be done by the rows, and what went in along with its group.
type BodiesWentIn = (Vec<(ObjectId, Change)>, Vec<ObjectId>);

/// What an answer says nothing new of: it stays as it is here.
#[derive(Default)]
struct NoNews {
    same: BTreeSet<ObjectId>,
    /// Those of them that were a guess and are none any more: how they were at its frame was right.
    certain: BTreeSet<ObjectId>,
    /// And what goes with something it hung on that was deleted ([`World::below_gone`]).
    below: BTreeMap<ObjectId, ObjectId>,
    /// And what would come to hang on itself if it went in: only a part of what hangs together goes in now. Since when that is a guess ([`World::rings_with`]).
    rings: BTreeMap<ObjectId, Frame>,
}

impl GoesIn {
    /// As of which frame this says how `x` is, which lies in `c` for whoever says so, or did here: the answer's own, but for what lies in a place that it only guesses. That is no more right
    /// than what the place rests on, however new the answer is: a guess that was decided here since then would be undone by it (@chunks-reviewer, @vdw-physics). And what is a guess itself is right
    /// up to when it became one, and says a little more than the state of that frame.
    fn right_as_of(&self, x: ObjectId, c: Option<CellKey>) -> Frame {
        let guess = |c: &CellKey| self.places.iter().any(|(p, is)| p == c && matches!(is, PlaceIs::Guess(_)));
        let c = c.filter(|c| !self.also.contains(&x) && guess(c));
        let place = c.zip(self.brings.as_ref()).and_then(|(c, b)| b.right_as_of(&c));
        let since = self.brings.as_ref().and_then(|b| b.world.open().things.get(&x)).map(|since| since.next());
        place.into_iter().chain(since).fold(self.at, Frame::min)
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

#[cfg(test)]
mod tests {
    use pe_seams::test_util::TestKeys;

    use super::super::joined::tests::{BOX, and_boxes, boxes_and, given, lies, part, two_boxes, with_people};
    use super::*;
    use crate::PeWorld;

    /// Nobody is near anything, and nothing is old.
    struct NobodyNear;

    impl pe_world::stage_part::Others for NobodyNear {
        fn thing(&self, _: ObjectId) -> bool {
            false
        }
        fn runs_elsewhere(&self, _: ObjectId) -> bool {
            false
        }
        fn place(&self, _: &CellKey) -> bool {
            false
        }
        fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
            false
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            false
        }
    }

    /// (Point 21) Somebody holds the whole domain, and has a map of what is right as of when since frame 30. Whatever is stepped again from a state of before that has it from the same frame on, too, and what somebody
    /// said of a place far away goes in there as it did the first time. Before that frame nothing has one. Red without: then it goes by a whole world, which takes in nothing.
    #[test]
    fn what_is_stepped_from_before_the_map_has_it_from_the_same_frame_on() {
        let keys = TestKeys::new(5, 2);
        let at = Frame(50);
        let scene = |x: f64| {
            let mut r = with_people((-12.3, 0.25), (x, 0.25), &[], &since_ever(&keys, -200.0, 10.0));
            r.step(&[&is_away(&keys)], false);
            (31..at.0).for_each(|_| _ = r.step(&[], false));
            r.keyframe(at);
            assert!(r.count_as_stated(at), "it is kept");
            r
        };
        let giver = scene(19.3);
        let x_of = |r: &ReplicaImpl<PeWorld>| {
            let w = r.world.pe_world().expect("a world");
            w.store().get::<pe_sim::Transform>(BOX).expect("the box").pos[0]
        };
        for (since, goes_in) in [(30, true), (60, false)] {
            let mut r = scene(18.3);
            assert_eq!(r.cells.laid, Some(Frame(30)), "since when it has its map");
            // As it comes from a state of before that.
            r.world.set_here(pe_world::here::Here::default());
            r.cells.laid = Some(Frame(since));
            assert!(r.world.part_world().is_none() && r.world.in_parts(), "it tests nothing");
            r.tell_others(keys.key(0), 60);
            r.world.pe_world_mut().expect("a world").set_others(Some(Arc::new(NobodyNear)));
            let brings = Some(Arrival { cells: Vec::new(), ..giver.things_at(at, [BOX]).expect("it is kept") });
            let (places, stood, also) = (Vec::new(), BTreeSet::new(), BTreeSet::from([BOX]));
            let (alone, log, counted, from) = (BTreeSet::new(), Arc::default(), Arc::default(), keys.key(1));
            let a = GoesIn { from, at, since: None, places, alone, log, also, brings, stood, counted, same: None };
            r.cells.arrivals.far().with(|l| l.answers.insert(at, vec![Arc::new(a)]));
            r.step(&[], false);
            assert_eq!(r.world.part_world().is_some(), goes_in, "since {since}: whether it has a map at 50");
            let x = x_of(&r);
            assert_eq!((x - x_of(&giver)).abs() < 0.01, goes_in, "since {since}: whether the box went in, {x}");
            (at.next().0..=60).for_each(|_| _ = r.step(&[], false));
            let holds = r.world.pe_world().expect("a world").holds_all();
            assert_eq!(holds, Some(Frame(since)), "since when all of it is held");
        }
    }

    /// (Point 30) Somebody has the box 1 m elsewhere as of 50, and that goes in. Later somebody says as of 52 that the place is the same as here. All is stepped again since 50, with the first answer or
    /// without it. Without, the box lies where it did before, and the place isn't taken for the one that they said:
    /// - for whatever waits for a word on it nothing changes, so nobody waits;
    /// - it is noted, up to when it's right by itself;
    /// - an answer as of that very frame counts instead, and then the note is gone. So it is once this player is there, or nobody has it.
    ///
    /// Two say so as of the same frame, and the second one takes nothing back (@chunks-reviewer).
    ///
    /// Red without the comparison: then nothing is noted, and the wrong place counts as right for good. And red if a place isn't compared any more once it's noted.
    #[test]
    fn what_is_said_to_be_the_same_is_looked_at_again_as_it_goes_in_again() {
        let keys = TestKeys::new(5, 3);
        let scene = |x: f64| {
            let mut r = with_people((-12.3, 0.25), (x, 0.25), &[], &since_ever(&keys, -200.0, 10.0));
            r.step(&[&is_away(&keys)], false);
            (31..50).for_each(|_| _ = r.step(&[], false));
            r.keyframe(Frame(50));
            assert!(r.count_as_stated(Frame(50)), "it is kept");
            r
        };
        for (lost, then) in [(false, "nothing"), (true, "an answer"), (true, "nobody has it")] {
            let what = format!("lost {lost}, then {then}");
            let (mut r, mut giver) = (scene(18.3), scene(19.3));
            let c = part(&giver).places().cell(BOX).expect("a place");
            for r in [&mut r, &mut giver] {
                r.tell_others(keys.key(0), 60);
                r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(NobodyNear)));
            }
            let vector = r.vector.clone();
            let (world, image) = r.save_state().expect("a state");
            let first = says(&giver, keys.key(1), Frame(50), None, c);
            r.take_far(&first).expect("it is taken");
            (50..52).for_each(|_| _ = r.step(&[], false));
            (50..52).for_each(|_| _ = giver.step(&[], false));
            giver.keyframe(Frame(52));
            assert!(giver.count_as_stated(Frame(52)), "it is kept");
            assert_eq!(lies(&r, BOX), lies(&giver, BOX), "{what}: it is in");
            (52..55).for_each(|_| _ = r.step(&[], false));
            let (from, at, since) = (keys.key(1), Frame(52), None);
            let same = Answer { from, at, since, places: vec![(c, PlaceIs::Same)], also: vec![], bytes: vec![] };
            r.take_far(&same).expect("it is taken");
            // And a third one says so of the same frame, right after.
            r.take_far(&Answer { from: keys.key(2), ..same.clone() }).expect("it is taken");
            (55..60).for_each(|_| _ = r.step(&[], false));
            assert!(part(&r).not_as_said().is_empty(), "{what}: it is the same");
            let right = part(&r).right_up_to(&c);
            if lost {
                r.cells.arrivals.far().with(|l| l.answers.retain(|f, _| f.0 > 50));
            }
            r.restore_state(Frame(50), &world, &image, &vector).expect("it is one of its own");
            (50..60).for_each(|_| _ = r.step(&[], false));
            assert_eq!(lies(&r, BOX) == lies(&giver, BOX), !lost, "{what}: it tests nothing");
            let noted = |r: &ReplicaImpl<PeWorld>| part(r).not_as_said().get(&c).map(|n| n.at);
            assert_eq!(noted(&r), lost.then_some(at), "{what}: whether it is noted");
            assert_eq!(part(&r).right_up_to(&c), right, "{what}: nobody waits for it");
            assert_eq!(part(&r).row_as_of(BOX) < Some(at), lost, "{what}: as of when the box is right");
            match then {
                "an answer" => {
                    let again = says(&giver, keys.key(1), at, None, c);
                    r.take_far(&again).expect("it is taken");
                    r.step(&[], false);
                    assert_eq!(lies(&r, BOX), lies(&giver, BOX), "{what}: it is right again");
                    assert_eq!(noted(&r), None, "{what}: nobody asks for it any more");
                }
                "nobody has it" => {
                    let had = lies(&r, BOX);
                    pe_seams::presence::walking::Walks::stay_as_they_are(&mut r, &[c].into());
                    assert_eq!((noted(&r), lies(&r, BOX)), (None, had), "{what}: it stays");
                }
                _ => {}
            }
        }
    }

    /// (Point 21) A copy steps on another thread while the live line lets go of what is behind it: it still finds what others said of places far away. Red if only the live line counts.
    #[test]
    fn no_answer_is_forgotten_that_a_copy_still_steps_past() {
        let live = super::super::cells::Arrivals::default();
        let keys = TestKeys::new(1, 2);
        let says = |at: u64| GoesIn {
            from: keys.key(1),
            at: Frame(at),
            since: None,
            places: Vec::new(),
            alone: BTreeSet::new(),
            log: Arc::default(),
            also: BTreeSet::new(),
            brings: None,
            stood: BTreeSet::new(),
            counted: Arc::default(),
            same: None,
        };
        live.far().with(|l| [2, 5].into_iter().for_each(|f| _ = l.answers.insert(Frame(f), vec![Arc::new(says(f))])));
        let copy = live.held_from(Frame(3));
        live.forget_below(Frame(10));
        assert_eq!([2, 5].map(|f| copy.far().at(Frame(f)).len()), [0, 1], "it begins only after the first one");
        let to = Arc::clone(&copy.far().at(Frame(5))[0]);
        assert!(!copy.far().sooner(&to, Frame(5), Frame(4)), "the live line can't put it in there any more");
        drop(copy);
        live.forget_below(Frame(10));
        assert!(live.far().at(Frame(5)).is_empty(), "nobody needs it any more");
    }

    /// (The game with the 2 km box; @light-bounce, @vdw-physics) Where nobody is, a box and a crate lie against each other, and something that runs here has pushed both 30 cm since frame 50. Then somebody says
    /// for the first time how they were at 50:
    /// - just as they were here at that frame: that says nothing new, and what was worked out here since stays;
    /// - the box elsewhere, or only the crate: both go in as they say, since a pile would come apart;
    /// - as they were here, but by now an older answer of somebody else has put them elsewhere: then it does count;
    /// - the same, but what was put in was just as they are here by now: that changed nothing, so they stay. Red with all that was put in counted.
    ///
    /// Both were a guess since 40, and somebody has them for certain. If it is as it was here, they stay where they have got to and are certain. If only the box was one, the same. If the crate is a guess
    /// since 55, it says nothing of that, so only the box is certain, until the next step. Red with a guess put in as of the answer's frame: it goes back 30 cm, and the crate it lies against stays.
    ///
    /// The rows are as of 50 each time, or it would be asked for again and again. Red with everything put in that an answer has, with each thing looked at by itself, and with what was put in since
    /// passed over.
    #[test]
    fn an_answer_undoes_nothing_that_was_worked_out_since_its_frame() {
        let keys = TestKeys::new(5, 2);
        let crate_ = ObjectId::from_u128((1 << 90) + 1);
        let both = [BOX, crate_];
        // The body and its row, as a step leaves them.
        let push = |r: &mut ReplicaImpl<PeWorld>, x: ObjectId, by: f64| {
            let mut pose = r.physics.pose(x).expect("a body");
            pose.position[0] += by;
            r.physics.set_pose(x, pose).expect("within the world");
            let w = r.world.world_mut();
            let mut row = *w.store().get::<pe_sim::Transform>(x).expect("placed");
            row.pos[0] += by;
            w.insert(x, row).expect("written");
        };
        // Both at frame 50, each so far from where they came to rest, and that state kept.
        let scene = |off: [f64; 2]| {
            let mut r = and_boxes((-12.3, 0.25), (18.3, 0.25), &[(crate_, (18.799, 16.3))]);
            (30..50).for_each(|_| {
                r.step(&[], false);
            });
            both.into_iter().zip(off).filter(|(_, by)| *by != 0.0).for_each(|(x, by)| push(&mut r, x, by));
            r.keyframe(Frame(50));
            assert!(r.frame == Frame(50) && r.count_as_stated(Frame(50)), "it is kept");
            r
        };
        let is = |r: &ReplicaImpl<PeWorld>| both.map(|x| lies(r, x));
        for (what, off, put_in, counts, guess, left) in [
            ("as it was here", [0.0, 0.0], None, false, [None, None], [false, false]),
            ("the box elsewhere", [-0.05, 0.0], None, true, [None, None], [false, false]),
            ("only the crate elsewhere", [0.0, 0.1], None, true, [None, None], [false, false]),
            ("put in since", [0.0, 0.0], Some([0.6, 0.6]), true, [None, None], [false, false]),
            ("both a guess", [0.0, 0.0], None, false, [Some(40), Some(40)], [false, false]),
            ("only the box a guess", [0.0, 0.0], None, false, [Some(40), None], [false, false]),
            ("a guess, and elsewhere", [-0.05, 0.0], None, true, [Some(40), Some(40)], [false, false]),
            ("the crate a guess since then", [0.0, 0.0], None, false, [Some(40), Some(55)], [false, true]),
            ("the same put in since", [0.0, 0.0], Some([0.3, 0.3]), false, [None, None], [false, false]),
        ] {
            let (mut r, giver) = (scene([0.0, 0.0]), scene(off));
            let (was, theirs) = (is(&r), is(&giver));
            assert_eq!(
                [was[0] == theirs[0], was[1] == theirs[1]],
                off.map(|by| by == 0.0),
                "{what}: {was:?}, {theirs:?}"
            );
            let c = part(&giver).places().cell(BOX).expect("a place");
            assert_eq!(part(&giver).places().cell(crate_), Some(c), "{what}");
            let cells = vec![(c, Known { state: CellState::Whole { since: Frame(50) }, within: false })];
            let brings = Some(Arrival { cells, ..giver.things_at(Frame(50), both).expect("it is kept") });
            let (alone, log, also) = (BTreeSet::new(), Arc::default(), BTreeSet::new());
            let (places, stood) = (vec![(c, PlaceIs::Here(Hash::ZERO))], BTreeSet::new());
            let a = GoesIn {
                from: keys.key(1),
                at: Frame(50),
                since: None,
                places,
                alone,
                log,
                also,
                brings,
                stood,
                counted: Arc::default(),
                same: None,
            };

            both.into_iter().for_each(|x| push(&mut r, x, 0.3));
            assert!(r.physics.island_of(BOX).contains(&crate_), "{what}: they don't touch: {:?}", is(&r));
            r.tell_others(keys.key(0), 60);
            assert!(r.state_of(Frame(50)).is_some(), "{what}: the state is gone");
            r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(NobodyNear)));
            if let Some(by) = put_in {
                // As an older answer of somebody else does.
                let mut other = scene([0.0, 0.0]);
                both.into_iter().zip(by).for_each(|(x, by)| push(&mut other, x, by));
                let came = part(&other).clone();
                r.world.part_world_mut().expect("a part").put_in(&came, &both.into()).expect("the same registry");
                assert_eq!(is(&r), is(&other), "{what}: it is in");
            }
            for (x, since) in both.into_iter().zip(guess).filter_map(|(x, f)| Some((x, f?))) {
                r.world.part_world_mut().expect("a part").mark_open([x], Frame(since));
            }
            let had = is(&r);
            assert!(had[0] != theirs[0] && had[1] != theirs[1], "{what}: it tests nothing: {had:?}, {theirs:?}");
            r.answer_goes_in(&Arc::new(a), Frame(50)).expect("it goes in");
            assert_eq!(is(&r), if counts { theirs } else { had }, "{what}");
            assert_eq!(both.map(|x| part(&r).open().things.contains_key(&x)), left, "{what}: a guess");
            assert_eq!(both.map(|x| part(&r).row_as_of(x)), [Some(Frame(50)); 2], "{what}");
        }
    }

    /// The table hangs on the lamp here, as of 60, and somebody has the lamp on the table as of 50. With only that, each would hang on the other. So it doesn't go in, and it isn't right as it is
    /// either: it's a guess and is asked for, and with the next answer, which has both, they are as the other one has them. Red with that not marked: two who stand still would have it otherwise for
    /// good, and nobody would ask.
    #[test]
    fn what_would_hang_on_itself_is_a_guess_until_all_of_it_comes() {
        let keys = TestKeys::new(5, 2);
        let [lamp, table] = [1, 2].map(|n| ObjectId::from_u128((1 << 90) + n));
        let scene = |hangs: ObjectId, on: ObjectId| {
            let mut r = boxes_and((-12.3, 0.25), (18.3, 0.25), &[], &[], |w: &mut World| {
                for (x, on) in [(on, None), (hangs, Some(on))] {
                    w.create(x, on, keys.key(0), pe_world::GENESIS).expect("made");
                    let at = Pos::ORIGIN.checked_add(Offset([40.0, 1.0, 16.3])).expect("in range");
                    let t = match on {
                        Some(_) => pe_sim::Transform::local([0.0, 0.5, 0.0]),
                        None => pe_sim::Transform::at(at),
                    };
                    w.insert(x, t).expect("placed");
                }
            });
            for f in [50, 60] {
                while r.frame < Frame(f) {
                    r.step(&[], false);
                }
                r.keyframe(Frame(f));
            }
            r
        };
        let (mut r, giver) = (scene(table, lamp), scene(lamp, table));
        let c = part(&giver).places().cell(table).expect("a place");
        let answer = |f: u64| {
            let f = Frame(f);
            let cells = vec![(c, Known { state: CellState::Whole { since: f }, within: false })];
            let brings = Some(Arrival { cells, ..giver.things_at(f, [lamp, table]).expect("it is kept") });
            let (alone, log, also) = (BTreeSet::new(), Arc::default(), BTreeSet::new());
            let (places, stood) = (vec![(c, PlaceIs::Here(Hash::ZERO))], BTreeSet::new());
            let (from, counted) = (keys.key(1), Arc::default());
            Arc::new(GoesIn { from, at: f, since: None, places, alone, log, also, brings, stood, counted, same: None })
        };
        r.tell_others(keys.key(0), 60);
        let w = r.world.part_world_mut().expect("a part");
        w.set_others(Some(Arc::new(NobodyNear)));
        let now = w.clone();
        w.rows_are_as_of([table], keys.key(1), Frame(60), &now);
        let up = |r: &ReplicaImpl<PeWorld>| [lamp, table].map(|x| part(r).store().parent(x));
        let is_guess = |r: &ReplicaImpl<PeWorld>| [lamp, table].map(|x| part(r).open().things.contains_key(&x));
        r.answer_goes_in(&answer(50), Frame(60)).expect("it goes in");
        assert_eq!((up(&r), is_guess(&r)), ([None, Some(lamp)], [true, true]));
        r.answer_goes_in(&answer(60), Frame(60)).expect("it goes in");
        assert_eq!((up(&r), is_guess(&r)), ([Some(table), None], [false, false]));
        assert!(part(&r).same_object(part(&giver), lamp) && part(&r).same_object(part(&giver), table));
    }

    /// This player has been beside everything all the while, and all places are old for them, or none.
    struct Beside(bool);

    impl pe_world::stage_part::Others for Beside {
        fn thing(&self, _: ObjectId) -> bool {
            false
        }
        fn runs_elsewhere(&self, _: ObjectId) -> bool {
            false
        }
        fn place(&self, _: &CellKey) -> bool {
            self.0
        }
        fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
            true
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            false
        }
    }

    /// (Case 46, `l46-1052b`; @provenance-eng) A box lies beside this player's places, and they have worked it out all the while. Somebody who is where it lies has it 3 mm elsewhere as of 50, or doesn't have it:
    /// that counts if they are sure of the place and this player isn't. Red with whatever was worked out here left as it is: then the two had it otherwise for good.
    ///
    /// It stays where it is:
    /// - if this player is sure of the place, or the other one only guesses it;
    /// - if both had it alike at 50, and it was pushed here since;
    /// - if the state of 50 isn't kept any more, and then the log hears of it;
    /// - if it lay elsewhere at 50 and was pushed in only since: whoever doesn't have it there says nothing of that. Red with where it lies by now asked for;
    /// - while it moves, for them or here. Red without: each answer puts it back by as much as it is late.
    #[test]
    fn whoever_is_where_it_lies_knows_better_than_whoever_is_beside_it() {
        let keys = TestKeys::new(5, 2);
        let other = ObjectId::from_u128((1 << 90) + 1);
        let push = |r: &mut ReplicaImpl<PeWorld>, by: f64| {
            let mut pose = r.physics.pose(BOX).expect("a body");
            pose.position[0] += by;
            r.physics.set_pose(BOX, pose).expect("within the world");
            let w = r.world.world_mut();
            let mut row = *w.store().get::<pe_sim::Transform>(BOX).expect("placed");
            row.pos[0] += by;
            w.insert(BOX, row).expect("written");
        };
        let moves = |r: &mut ReplicaImpl<PeWorld>, moves: bool| {
            if moves {
                r.physics.set_velocity(BOX, [0.1, 0.0, 0.0], [0.0; 3]).expect("a body");
            }
            assert_eq!(r.physics.is_awake(BOX), Ok(moves), "it lies still but for that");
        };
        // The box lies at 18.3 at frame 50, and `by` farther.
        let scene = |by: f64, awake: bool, kept: bool| {
            let mut r = and_boxes((-12.3, 0.25), (18.3, 0.25), &[(other, (18.3, 14.3))]);
            (30..50).for_each(|_| _ = r.step(&[], false));
            push(&mut r, by);
            moves(&mut r, awake);
            if kept {
                r.keyframe(Frame(50));
                assert!(r.count_as_stated(Frame(50)), "it is kept");
            }
            r
        };
        struct Is {
            /// How far off the other one has it, if they do, whether they only guess it, and whether it moves there.
            theirs: Option<f64>,
            guess: bool,
            goes: bool,
            /// Whether the place is old here, how far off it was here then, and that state is kept.
            old: bool,
            then: f64,
            kept: bool,
            /// How far it was pushed here since, and whether it moves now.
            since: f64,
            runs: bool,
        }
        let is = || Is {
            theirs: Some(0.003),
            guess: false,
            goes: false,
            old: true,
            then: 0.0,
            kept: true,
            since: 0.0,
            runs: false,
        };
        for (what, i, counts) in [
            ("elsewhere", is(), true),
            ("gone", Is { theirs: None, ..is() }, true),
            ("this player is sure", Is { old: false, ..is() }, false),
            ("this player is sure, and it is gone", Is { old: false, theirs: None, ..is() }, false),
            ("they guess", Is { guess: true, ..is() }, false),
            ("alike, and pushed since", Is { theirs: Some(0.0), since: 0.05, ..is() }, false),
            ("elsewhere, and pushed since", Is { since: 0.05, ..is() }, true),
            ("not kept", Is { kept: false, ..is() }, false),
            ("pushed in since", Is { theirs: None, then: 40.0, since: -40.0, ..is() }, false),
            ("it moves for them", Is { goes: true, ..is() }, false),
            ("it moves here", Is { runs: true, ..is() }, false),
            ("it moves here, and is gone", Is { theirs: None, runs: true, ..is() }, false),
        ] {
            let (mut r, giver) = (scene(i.then, false, i.kept), scene(i.theirs.unwrap_or_default(), i.goes, true));
            let c = part(&giver).places().cell(BOX).expect("a place");
            let lay = part(&r).places().cell(BOX);
            assert_eq!(lay == Some(c), i.then == 0.0, "{what}");
            let cells = vec![(c, Known { state: CellState::Whole { since: Frame(50) }, within: false })];
            // All that is there, or what they don't name would be gone for them too.
            let all = part(&giver).things_in(&[(c, false)]).into_iter().filter(|x| i.theirs.is_some() || *x != BOX);
            let brings = Arrival { cells, ..giver.things_at(Frame(50), all).expect("it is kept") };
            assert_eq!(brings.ids.contains(&BOX), i.theirs.is_some(), "{what}: it tests nothing");
            let brings = Some(brings);
            let is = if i.guess { PlaceIs::Guess(Hash::ZERO) } else { PlaceIs::Here(Hash::ZERO) };
            let (alone, log, also) = (BTreeSet::new(), Arc::default(), BTreeSet::new());
            let (places, stood) = (vec![(c, is)], BTreeSet::new());
            let a = GoesIn {
                from: keys.key(1),
                at: Frame(50),
                since: None,
                places,
                alone,
                log,
                also,
                brings,
                stood,
                counted: Arc::default(),
                same: None,
            };

            if i.since != 0.0 {
                push(&mut r, i.since);
            }
            moves(&mut r, i.runs);
            r.tell_others(keys.key(0), 60);
            assert_eq!(r.state_of(Frame(50)).is_some(), i.kept, "{what}");
            r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(Beside(i.old))));
            let (had, said) = (lies(&r, BOX), lies(&giver, BOX));
            r.answer_goes_in(&Arc::new(a), Frame(50)).expect("it goes in");
            let w = part(&r);
            if i.theirs.is_some() {
                assert_eq!(lies(&r, BOX), if counts { said } else { had }, "{what}");
                assert!(!w.is_astray(BOX), "{what}");
            } else {
                assert_eq!((lies(&r, BOX), w.is_astray(BOX)), (had, counts), "{what}");
            }
            let notes = r.cells.arrivals.far().stood_there();
            let notes: Vec<_> = notes.iter().map(|s| (s.place, s.as_of, s.then)).collect();
            // And the log says what became of it, and why.
            let farthest = if i.since == 0.0 { 3_000 } else { 47_000 };
            let then = match i.theirs {
                Some(_) if counts => Some(Then::TheirsCounts { elsewhere: 1, gone: 0, farthest }),
                None if counts => Some(Then::TheirsCounts { elsewhere: 0, gone: 1, farthest: 0 }),
                _ if !i.kept => Some(Then::NotKept),
                _ if i.goes || i.runs => Some(Then::Moves { here: i.runs }),
                _ => None,
            };
            assert_eq!(notes, then.map(|then| (c, Frame(50), then)).into_iter().collect::<Vec<_>>(), "{what}");
        }
    }

    /// (`1363p14`; @engine-architect) The same box, and what the other one said counted: 3 mm elsewhere. Then these frames are stepped again beside the game, where the state of 50 isn't kept: it counts again. So it does if
    /// the box was pushed here meanwhile in both. Red without that: it stayed where it had been, that world took the place of the running one, and nothing ever settled.
    ///
    /// It stays where it is:
    /// - if it never counted, since that state wasn't kept the first time either;
    /// - if both had it alike the first time, and it was pushed here since;
    /// - while it moves here;
    /// - if all began anew since then.
    #[test]
    fn what_counted_once_counts_again_as_its_frames_are_stepped_again() {
        let keys = TestKeys::new(5, 2);
        // The box lies at 18.3 at frame 50, and `by` farther. Two steps later all have begun anew, or not.
        let scene = |by: f64, kept: bool, anew: bool| {
            let mut r = and_boxes((-12.3, 0.25), (18.3 + by, 0.25), &[]);
            (30..50).for_each(|_| _ = r.step(&[], false));
            r.keyframe(Frame(50));
            assert!(r.count_as_stated(Frame(50)), "it is kept");
            (0..2).for_each(|_| _ = r.step(&[], false));
            if !kept {
                r.given.remove(&Frame(50));
            }
            r.tell_others(keys.key(0), 60);
            if anew {
                let (there, says) = (Arc::default(), (Arc::default(), Arc::default()));
                r.cells.arrivals.anew().put(Arc::new(super::super::anew::Anew::new(Frame(51), there, says)));
            }
            assert_eq!(r.state_of(Frame(50)).is_some(), kept);
            assert_eq!(r.cells.arrivals.anew().upto(r.frame).is_some(), anew, "it tests nothing");
            r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(Beside(true))));
            r
        };
        let push = |r: &mut ReplicaImpl<PeWorld>, by: f64| {
            let mut pose = r.physics.pose(BOX).expect("a body");
            pose.position[0] += by;
            r.physics.set_pose(BOX, pose).expect("within the world");
            let w = r.world.world_mut();
            let mut row = *w.store().get::<pe_sim::Transform>(BOX).expect("placed");
            row.pos[0] += by;
            w.insert(BOX, row).expect("written");
        };
        // How far off the other one has it, whether the state is kept the first time, how far it was pushed here since, whether it moves here the second time, and whether all began anew before that.
        for (what, theirs, kept, since, runs, anew, counts) in [
            ("it counted", 0.003, true, 0.0, false, false, true),
            ("it counted, and was pushed", 0.003, true, 0.05, false, false, true),
            ("not kept", 0.003, false, 0.0, false, false, false),
            ("alike, and pushed since", 0.0, true, 0.05, false, false, false),
            ("it moves here", 0.003, true, 0.0, true, false, false),
            ("all began anew", 0.003, true, 0.0, false, true, false),
        ] {
            let giver = scene(theirs, true, false);
            let c = part(&giver).places().cell(BOX).expect("a place");
            let cells = vec![(c, Known { state: CellState::Whole { since: Frame(50) }, within: false })];
            let all = part(&giver).things_in(&[(c, false)]);
            let brings = Some(Arrival { cells, ..giver.things_at(Frame(50), all).expect("it is kept") });
            let (alone, log, also) = (BTreeSet::new(), Arc::default(), BTreeSet::new());
            let (from, at, counted) = (keys.key(1), Frame(50), Arc::default());
            let (places, stood) = (vec![(c, PlaceIs::Here(Hash::ZERO))], BTreeSet::new());
            let a = Arc::new(GoesIn {
                from,
                at,
                since: None,
                places,
                alone,
                log,
                also,
                brings,
                stood,
                counted,
                same: None,
            });
            let said = lies(&giver, BOX);
            // The running game, and then the copy beside it.
            for (again, kept, runs, anew) in [(false, kept, false, false), (true, false, runs, anew)] {
                let what = format!("{what}, again {again}");
                let mut r = scene(0.0, kept, anew);
                push(&mut r, since);
                if runs {
                    r.physics.set_velocity(BOX, [0.1, 0.0, 0.0], [0.0; 3]).expect("a body");
                }
                assert_eq!(r.physics.is_awake(BOX), Ok(runs), "{what}: it lies still but for that");
                let had = lies(&r, BOX);
                assert_eq!(had != said, theirs != since, "{what}: it tests nothing");
                r.answer_goes_in(&a, r.frame).expect("it goes in");
                let counts = if again { counts } else { kept && theirs != 0.0 };
                assert_eq!(lies(&r, BOX), if counts { said } else { had }, "{what}");
            }
        }
    }

    /// (@engine-architect, @chunks-reviewer) This player stands beside a place that is old for them. They put something down in it and delete a crate. Then somebody who is there says how they have it as of 170, the box
    /// 3 mm elsewhere: that goes in, what was built stays, and what was deleted stays gone. Both have the same in the end, once the other one has the edits too.
    ///
    /// So it is whether the edits are from after 170, or from just before it and the other one didn't have them yet. Red with only the edits since the answer's frame looked at: the crate is back, and what was built
    /// is taken for something that lies elsewhere.
    #[test]
    fn what_was_built_or_deleted_beside_it_stays_so() {
        use pe_seams::test_util::EntryBuilder;
        use pe_world::edit::{Actor, Op, Row, Target, Transaction};
        let keys = TestKeys::new(5, 2);
        let crate_ = ObjectId::from_u128((1 << 90) + 1);
        // By then the box lies still.
        let (at, up_to) = (Frame(170), 176);
        for early in [false, true] {
            let does = if early { 166 } else { 172 };
            let spot = Pos::ORIGIN.checked_add(Offset([18.9, 1.0, 16.3])).expect("in range");
            let rows = vec![Row::of(&pe_sim::Transform::at(spot))];
            let ops = vec![
                Op::Create { new: 0, parent: Target::Root, index: None, rows },
                Op::Delete { id: Target::Existing(crate_) },
            ];
            let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
            let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs };
            let e = EntryBuilder::new(&keys, 0).next(pe_seams::Class::Edit, Frame(does), t.encode().into());
            // The box lies `by` farther. `has`: from which frame on the edits are in.
            let scene = |by: f64, has: Option<u64>, until: u64| {
                let mut r = and_boxes((-12.3, 0.25), (18.3 + by, 0.25), &[(crate_, (18.3, 14.3))]);
                let w = r.world.part_world_mut().expect("a part");
                (0..2).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDITOR | pe_world::perm::ADMIN));
                w.hold_all(Frame(0));
                // The other one has told of it before that. Edits from before the last word of everybody aren't kept.
                w.word_is_in(keys.key(1), Frame(100), &keys.key(0));
                r.tell_others(keys.key(0), 60);
                for f in 30..until {
                    if f == at.0 {
                        r.keyframe(at);
                        assert!(r.count_as_stated(at), "it is kept");
                    }
                    let acts = if has == Some(f) { vec![&e] } else { vec![] };
                    r.step(&acts, true);
                }
                r
            };
            let mut r = scene(0.0, Some(does), up_to);
            let (giver, later) = (scene(0.003, None, up_to), scene(0.003, Some(does), up_to));
            let made: Vec<ObjectId> = part(&r).store().objects().filter(|x| !part(&giver).store().exists(*x)).collect();
            let [made] = made[..] else { panic!("early {early}: it made {made:?}") };
            let c = part(&giver).places().cell(BOX).expect("a place");
            assert_eq!(
                [part(&giver).places().cell(crate_), part(&r).places().cell(made)],
                [Some(c); 2],
                "early {early}"
            );
            assert!(!part(&r).store().exists(crate_), "early {early}: it isn't deleted");
            let cells = vec![(c, Known { state: CellState::Whole { since: at }, within: false })];
            let brings = Some(Arrival { cells, ..giver.things_at(at, [BOX, crate_]).expect("it is kept") });
            let (alone, log, also) = (BTreeSet::new(), Arc::default(), BTreeSet::new());
            let (places, stood) = (vec![(c, PlaceIs::Here(Hash::ZERO))], BTreeSet::new());
            let a = GoesIn {
                from: keys.key(1),
                at,
                since: None,
                places,
                alone,
                log,
                also,
                brings,
                stood,
                counted: Arc::default(),
                same: None,
            };
            assert!(r.state_of(at).is_some(), "early {early}: it isn't kept");
            for r in [&r, &giver] {
                assert_eq!(r.physics.is_awake(BOX), Ok(false), "early {early}: it tests nothing");
            }
            r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(Beside(true))));
            assert!(edited_by(part(&r), &keys.key(0)).contains(&made), "early {early}: the edit isn't kept");
            let had = lies(&r, made);
            assert_ne!(lies(&r, BOX), lies(&giver, BOX), "early {early}: it tests nothing");
            r.answer_goes_in(&Arc::new(a), Frame(up_to)).expect("it goes in");
            assert_eq!((lies(&r, made), part(&r).is_astray(made)), (had, false), "early {early}: what was built");
            assert!(!part(&r).store().exists(crate_), "early {early}: what was deleted");
            let all = [BOX, crate_, made];
            assert_eq!(all.map(|x| lies(&r, x)), all.map(|x| lies(&later, x)), "early {early}: both have the same");
        }
    }

    /// This player stands 36 m from where it happens, and the other one right there. So time runs there, this machine works it out too, and yet it's none of its player's own places: what comes for it may go in.
    fn beside_it(keys: &TestKeys) -> [pe_seams::SignedEntry; 2] {
        let spot = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 1.0, 16.3])).expect("in range");
        [is_at(keys, 0, spot(-4.3)), is_at(keys, 1, spot(40.0))]
    }

    /// `who` says that they are there. Without that they are nowhere, and nothing moves where nobody is.
    fn is_at(keys: &TestKeys, who: usize, at: Pos) -> pe_seams::SignedEntry {
        is_at_from(Frame(30), keys, who, at)
    }

    fn is_at_from(f: Frame, keys: &TestKeys, who: usize, at: Pos) -> pe_seams::SignedEntry {
        let centres = pe_seams::presence::Centres::of(at, pe_seams::presence::ORDINARY).expect("a place");
        let input = pe_world::Input::Present { centres, jumps: false, angle: None };
        pe_seams::test_util::EntryBuilder::new(keys, who).next(pe_seams::Class::Input, f, input.encode().into())
    }

    /// Both players are where they are from the first frame on ([`with_people`]): this one at `me`, the other one at `other`. The floor reaches 32 m from the middle to each side. What lies on it from 0 on is none of
    /// this player's own places if they are far away, at -200, and it runs since the other one is there. Only from when they sign that in a part of a world on ([`is_away`]): what is
    /// signed in the first frame leaves everybody everywhere, and no answer goes in for one's own places.
    fn since_ever(keys: &TestKeys, me: f64, other: f64) -> [pe_seams::SignedEntry; 2] {
        let spot = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 1.0, 16.3])).expect("in range");
        [is_at_from(Frame(0), keys, 0, spot(me)), is_at_from(Frame(0), keys, 1, spot(other))]
    }

    /// This player says once more that they are far away, for frame 30, the first one after [`with_people`].
    fn is_away(keys: &TestKeys) -> pe_seams::SignedEntry {
        is_at(keys, 0, Pos::ORIGIN.checked_add(Offset([-200.0, 1.0, 16.3])).expect("in range"))
    }

    /// A third one who stands at 10 from the first frame on, too, and what they sign after that. Whoever is nowhere can't push anything.
    fn pushes_there(keys: &TestKeys) -> (pe_seams::test_util::EntryBuilder, pe_seams::SignedEntry) {
        let spot = Pos::ORIGIN.checked_add(Offset([10.0, 1.0, 16.3])).expect("in range");
        let centres = Centres::of(spot, ORDINARY).expect("a place");
        let stands = pe_world::Input::Present { centres, jumps: false, angle: None };
        let mut by = pe_seams::test_util::EntryBuilder::new(keys, 2);
        let there = by.next(pe_seams::Class::Input, Frame(0), stands.encode().into());
        (by, there)
    }

    /// (Case 19, `l19-1068a`) Somebody puts a ball into a group, and it falls. Then an answer goes in that is from before that: it has the group otherwise, and doesn't have the ball. The ball goes on falling as
    /// it did, also if they have the group elsewhere: then it falls there.
    ///
    /// Red with what stays here held against the answer: the ball is built anew where it is, and is at rest.
    #[test]
    fn what_was_made_since_an_answer_s_frame_keeps_its_speed() {
        use pe_seams::test_util::EntryBuilder;
        use pe_world::components::{body_kind, shape_kind};
        use pe_world::edit::{Actor, Op, Row, Target, Transaction};
        let keys = TestKeys::new(5, 2);
        let group = ObjectId::from_u128((1 << 90) + 2);
        let (at, does, up_to) = (Frame(50), 52, 70);
        let spot = |x: f64, y: f64, z: f64| Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range");
        let rows = vec![
            Row::of(&pe_sim::Transform::at(spot(0.0, 8.0, 0.0))),
            Row::of(&RigidBody {
                kind: body_kind::DYNAMIC,
                gravity_scale: 1.0,
                density: 500.0,
                ..RigidBody::DYNAMIC_DEFAULT
            }),
            Row::of(&Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() }),
        ];
        let ops = vec![Op::Create { new: 0, parent: Target::Existing(group), index: None, rows }];
        let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
        let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs };
        let e = EntryBuilder::new(&keys, 1).next(pe_seams::Class::Edit, Frame(does), t.encode().into());
        let stands = beside_it(&keys);
        // The group is `by` farther, and somebody else's.
        let scene = |whose: usize, by: f64, edited: bool, until: u64| {
            let mut r = two_boxes((-4.3, 0.25), (18.3, 0.25));
            let w = r.world.part_world_mut().expect("a part");
            w.create(group, None, keys.key(whose), pe_world::GENESIS).expect("made");
            w.insert(group, pe_sim::Transform::at(spot(40.0 + by, 0.0, 16.3))).expect("placed");
            (0..2).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDITOR | pe_world::perm::ADMIN));
            w.hold_all(Frame(0));
            w.word_is_in(keys.key(1), Frame(40), &keys.key(0));
            r.tell_others(keys.key(0), 60);
            for f in 30..until {
                if f == at.0 {
                    r.keyframe(at);
                    assert!(r.count_as_stated(at), "it is kept");
                }
                let mut acts = if edited && f == does { vec![&e] } else { vec![] };
                acts.extend(stands.iter().filter(|_| f == 30));
                r.step(&acts, true);
            }
            r
        };
        for by in [0.0, 0.1] {
            let (mut r, mut alone) = (scene(0, 0.0, true, up_to), scene(0, 0.0, true, up_to));
            let giver = scene(1, by, false, up_to);
            let made = part(&r).store().objects().filter(|x| !part(&giver).store().exists(*x)).collect::<Vec<_>>();
            let [ball] = made[..] else { panic!("{by}: it made {made:?}") };
            let c = part(&giver).places().cell(group).expect("a place");
            let cells = vec![(c, Known { state: CellState::Whole { since: at }, within: false })];
            let brings = Some(Arrival { cells, ..giver.things_at(at, [group]).expect("it is kept") });
            let (places, stood) = (vec![(c, PlaceIs::Here(Hash::ZERO))], BTreeSet::new());
            let (none, log) = (BTreeSet::new(), Arc::default());
            let also = [group].into();
            let a = GoesIn {
                from: keys.key(1),
                at,
                since: None,
                places,
                alone: none,
                log,
                also,
                brings,
                stood,
                counted: Arc::default(),
                same: None,
            };
            r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(Beside(true))));
            let had = r.physics.velocity(ball).expect("a body");
            let is = |r: &ReplicaImpl<PeWorld>| {
                let (w, c) = (part(r), part(r).places().cell(ball));
                (
                    c,
                    c.map(|c| (w.here().known(&c), w.cell_stands(&c), w.presences().runs([c]))),
                    r.physics.is_awake(ball),
                )
            };
            assert!(had.0[1] < -2.0, "{by}: it tests nothing, {had:?}, {:?}", is(&r));
            let of = |r: &ReplicaImpl<PeWorld>| part(r).store().world_transform(ball).expect("it is there").pos;
            assert_eq!(of(&r), of(&alone), "{by}");
            r.answer_goes_in(&Arc::new(a), Frame(up_to)).expect("it goes in");
            assert_eq!(
                part(&r).store().node(group).creator,
                part(&giver).store().node(group).creator,
                "{by}: nothing went in"
            );
            assert_eq!(r.physics.velocity(ball).expect("a body"), had, "{by}: how fast it is");
            (0..10).for_each(|_| {
                r.step(&[], true);
                alone.step(&[], true);
            });
            let off = (of(&r) - of(&alone)).0;
            assert!(off[0] == by || by != 0.0 && (off[0] - by).abs() < 1e-6, "{by}: {off:?}");
            assert_eq!([off[1], off[2]], [0.0; 2], "{by}: it is where it would be");
        }
    }

    /// The edit of the player `keys.key(0)` that puts a thing without a body down `right` of x 18, and deletes `gone`.
    fn builds(b: &mut pe_seams::test_util::EntryBuilder, f: u64, right: f64, gone: Option<ObjectId>) -> SignedEntry {
        use pe_world::edit::{Actor, Op, Row, Target, Transaction};
        let spot = Pos::ORIGIN.checked_add(Offset([18.0 + right, 1.0, 16.3])).expect("in range");
        let rows = vec![Row::of(&pe_sim::Transform::at(spot))];
        let made = Op::Create { new: 0, parent: Target::Root, index: None, rows };
        let ops = [made].into_iter().chain(gone.map(|x| Op::Delete { id: Target::Existing(x) })).collect();
        let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
        let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs };
        b.next(pe_seams::Class::Edit, Frame(f), t.encode().into())
    }

    /// What `who` says of `c` as of `at`, as a game does it: by the bytes and the hash.
    fn says(m: &ReplicaImpl<PeWorld>, who: MemberKey, at: Frame, since: Option<Frame>, c: CellKey) -> Answer {
        let its = [(c, Known { state: CellState::Whole { since: at }, within: false })];
        let bytes = m.cells_at(at, &its).and_then(|a| a.to_bytes()).expect("the state is kept");
        let is = PlaceIs::Here(pe_seams::Places::copy_hash(m, &c, &bytes).expect("a hash"));
        Answer { from: who, at, since, places: vec![(c, is)], also: vec![], bytes }
    }

    const CRATE: ObjectId = ObjectId::from_u128((1 << 90) + 1);
    const LAMP: ObjectId = ObjectId::from_u128((1 << 90) + 2);

    /// A crate, and a lamp `by` farther, up to frame 176, with the state of 170 kept. `heard`: whether the other player had their say before. `edit`: with the frame it is of.
    ///
    /// The lamp is what the two have otherwise. It has no body: nobody is there, so time stands still, and a box would be stopped while it still moves.
    fn lamp_and_crate(
        keys: &TestKeys,
        by: f64,
        heard: bool,
        edit: Option<(u64, &SignedEntry)>,
    ) -> ReplicaImpl<PeWorld> {
        let mut r = and_boxes((-12.3, 0.25), (18.3, 0.25), &[(CRATE, (18.3, 14.3))]);
        let w = r.world.part_world_mut().expect("a part");
        w.create(LAMP, None, keys.key(0), pe_world::GENESIS).expect("made");
        w.insert(LAMP, lamp_at(17.3 + by)).expect("placed");
        (0..2).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDITOR | pe_world::perm::ADMIN));
        w.hold_all(Frame(0));
        if heard {
            w.word_is_in(keys.key(1), Frame(100), &keys.key(0));
        }
        r.tell_others(keys.key(0), 60);
        for f in 30..176 {
            if f == 170 {
                r.keyframe(Frame(f));
                assert!(r.count_as_stated(Frame(f)), "it is kept");
            }
            let acts: Vec<_> = edit.iter().filter(|(does, _)| *does == f).map(|(_, e)| *e).collect();
            r.step(&acts, true);
        }
        r
    }

    /// `LAMP` and 29 more beside it, each 1 cm farther, the last one with `HUNG` on it, and two that hang on `GROUP`, up to frame 176 with the state of 170 kept. `other`: what is otherwise from the beginning. `edits`:
    /// each with the frame it is of.
    fn many_lamps(keys: &TestKeys, other: impl Fn(&mut World), edits: &[(u64, SignedEntry)]) -> ReplicaImpl<PeWorld> {
        let mut r = and_boxes((-12.3, 0.25), (18.3, 0.25), &[]);
        let w = r.world.part_world_mut().expect("a part");
        for n in 0..30 {
            w.create(lamp(n), None, keys.key(0), pe_world::GENESIS).expect("made");
            w.insert(lamp(n), lamp_at(17.3 + 0.01 * n as f64)).expect("placed");
        }
        w.create(GROUP, None, keys.key(0), pe_world::GENESIS).expect("made");
        w.insert(GROUP, lamp_at(17.8)).expect("placed");
        // With something to see of its own, it and what hangs on it are one thing.
        w.insert(GROUP, pe_world::components::Renderer::default()).expect("one thing");
        // A plain one only groups what hangs on it.
        for (n, x) in PLAIN.into_iter().enumerate() {
            w.create(x, None, keys.key(0), pe_world::GENESIS).expect("made");
            w.insert(x, lamp_at(18.2 + 0.3 * n as f64)).expect("placed");
        }
        for (n, x) in ON.into_iter().enumerate() {
            w.create(x, Some(PLAIN[0]), keys.key(0), pe_world::GENESIS).expect("made");
            w.insert(x, pe_sim::Transform::local([0.05 * n as f64, 0.1, 0.0])).expect("placed");
        }
        for (x, on, by) in [(HUNG, lamp(29), 0.0), (PARTS[0], GROUP, 0.1), (PARTS[1], GROUP, 0.2)] {
            w.create(x, Some(on), keys.key(0), pe_world::GENESIS).expect("made");
            w.insert(x, pe_sim::Transform::local([by, 0.1, 0.0])).expect("placed");
        }
        other(w);
        (0..2).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDITOR | pe_world::perm::ADMIN));
        w.hold_all(Frame(0));
        w.word_is_in(keys.key(1), Frame(100), &keys.key(0));
        r.tell_others(keys.key(0), 60);
        for f in 30..176 {
            if f == 170 {
                r.keyframe(Frame(f));
                assert!(r.count_as_stated(Frame(f)), "it is kept");
            }
            let acts: Vec<_> = edits.iter().filter(|(does, _)| *does == f).map(|(_, e)| e).collect();
            r.step(&acts, true);
        }
        r
    }

    const GROUP: ObjectId = ObjectId::from_u128((1 << 90) + 100);
    const PARTS: [ObjectId; 2] = [ObjectId::from_u128((1 << 90) + 101), ObjectId::from_u128((1 << 90) + 102)];
    const HUNG: ObjectId = ObjectId::from_u128((1 << 90) + 103);
    /// Two plain groups, and three lamps on the first one.
    const PLAIN: [ObjectId; 2] = [ObjectId::from_u128((1 << 90) + 104), ObjectId::from_u128((1 << 90) + 105)];
    const ON: [ObjectId; 3] = [
        ObjectId::from_u128((1 << 90) + 106),
        ObjectId::from_u128((1 << 90) + 107),
        ObjectId::from_u128((1 << 90) + 108),
    ];

    fn lamp(n: u32) -> ObjectId {
        ObjectId::from_u128(LAMP.to_u128() + u128::from(n))
    }

    fn does(b: &mut pe_seams::test_util::EntryBuilder, f: u64, ops: Vec<pe_world::edit::Op>) -> (u64, SignedEntry) {
        let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
        let actor = pe_world::edit::Actor::Person;
        let t = pe_world::edit::Transaction { inline, actor, label: None, preconditions, ops, blobs };
        (f, b.next(pe_seams::Class::Edit, Frame(f), t.encode().into()))
    }

    /// `giver`'s word as of 170 goes into `r`. The edits have to be somebody else's: what this player deleted themselves never comes back. How many edits were judged for it, and what of it said nothing new.
    fn hears_of_170(
        keys: &TestKeys,
        r: &mut ReplicaImpl<PeWorld>,
        giver: &ReplicaImpl<PeWorld>,
    ) -> (usize, BTreeSet<ObjectId>) {
        let c = part(giver).places().cell(LAMP).expect("a place");
        for x in PARTS.into_iter().chain(ON).chain(PLAIN).chain([HUNG, lamp(29)]) {
            assert_eq!(part(giver).places().cell(x), Some(c), "{x:?} lies elsewhere: it tests nothing");
        }
        r.take_far(&says(giver, keys.key(1), Frame(170), Some(Frame(0)), c)).expect("it is taken");
        let waits = r.cells.arrivals.far().with(|l| std::mem::take(&mut l.answers));
        let (mut judged, mut same) = (0, BTreeSet::new());
        for a in waits.into_values().flatten() {
            let (again, no_news) = r.judge(&a).expect("it can be judged");
            judged += again.judged;
            same.extend(no_news.same);
            r.answer_goes_in(&a, r.frame).expect("it goes in");
        }
        (judged, same)
    }

    /// (Isolation Invariance; @design-reviewer) Somebody deletes many things in many edits, and a word of somebody else from before that comes, who has them as they were here then. It says nothing new, no edit is
    /// judged for it, and all is as it was, which is as whoever gave it has it once they have the edits too. Red with what was deleted judged again: ten edits, and with 1,000 things in 100 of them it took seconds.
    #[test]
    fn what_was_deleted_since_is_no_news_if_it_was_the_same() {
        use pe_world::edit::{Op, Target};
        let keys = TestKeys::new(5, 2);
        let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 1);
        let gone = |n: u32| (3 * n..3 * n + 3).map(|x| Op::Delete { id: Target::Existing(lamp(x)) }).collect();
        // The last of them goes with what hangs on it.
        let edits: Vec<_> = (0..10).map(|n| does(&mut b, 171 + u64::from(n / 2), gone(n))).collect();
        let (mut r, giver) = (many_lamps(&keys, |_| (), &edits), many_lamps(&keys, |_| (), &[]));
        let later = many_lamps(&keys, |_| (), &edits);
        assert!((0..30).all(|n| !part(&r).store().exists(lamp(n)) && part(&giver).store().exists(lamp(n))));
        let had = part(&r).store().state_hash();
        let (judged, same) = hears_of_170(&keys, &mut r, &giver);
        assert_eq!(judged, 0, "edits judged again");
        assert!((0..30).map(lamp).chain([HUNG]).all(|x| same.contains(&x)), "{same:?}");
        assert_eq!(part(&r).store().state_hash(), had, "nothing is another");
        assert_eq!(part(&r).store().state_hash(), part(&later).store().state_hash(), "both have the same");
        // Nor is anything left a guess, and all is right as of the word: a deleted thing that goes in ends its guess, and one that is left out was none.
        for m in [&r, &later] {
            assert!(part(m).open().is_empty(), "a guess is left: {:?}", part(m).open());
        }
        assert_eq!(part(&r).is_all_right_as_of(), Frame(170));
    }

    /// One of them was elsewhere for whoever says so, and right before it was deleted something was taken off it: that lies where it was for them. So what was deleted and brings something new is judged with what was
    /// done to it, and no more than that. Red with all that was deleted since taken for no news.
    #[test]
    fn what_was_deleted_since_is_news_if_it_was_elsewhere() {
        use pe_world::edit::{Op, Target};
        let keys = TestKeys::new(5, 2);
        let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 1);
        let gone = |ns: std::ops::Range<u32>| ns.map(|x| Op::Delete { id: Target::Existing(lamp(x)) }).collect();
        let (id, parent) = (Target::Existing(HUNG), Target::Root);
        let off = Op::Reparent { id, parent, index: None, keep_world: true };
        let edits = [
            does(&mut b, 171, gone(0..10)),
            does(&mut b, 171, vec![off]),
            does(&mut b, 172, gone(10..20)),
            does(&mut b, 173, gone(20..30)),
        ];
        let elsewhere = |w: &mut World| w.insert(lamp(29), lamp_at(17.3 + 0.5)).expect("placed");
        let (mut r, giver) = (many_lamps(&keys, |_| (), &edits), many_lamps(&keys, elsewhere, &[]));
        let later = many_lamps(&keys, elsewhere, &edits);
        assert_ne!(lies(&r, HUNG), lies(&later, HUNG), "it tests nothing");
        let (judged, same) = hears_of_170(&keys, &mut r, &giver);
        assert_eq!(judged, 2, "the one that took it off, and the one that deleted what it hung on");
        assert!((0..29).all(|n| same.contains(&lamp(n))) && !same.contains(&lamp(29)), "{same:?}");
        assert_eq!(lies(&r, HUNG), lies(&later, HUNG), "it is where it was for them");
        assert!((0..30).all(|n| !part(&r).store().exists(lamp(n))));
    }

    /// Of a group one part was deleted, and the other one was elsewhere for whoever says so. The two hung together then, so both are news, and the edit is judged: the part is gone, and the other one is where they say. If
    /// the other one was the same, neither is news. Red with what was deleted looked at by itself, since it hangs on nothing here any more.
    #[test]
    fn a_part_that_was_deleted_is_news_with_the_rest_of_its_group() {
        use pe_world::edit::{Op, Target};
        let keys = TestKeys::new(5, 2);
        for by in [0.0, 0.5] {
            let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 1);
            let edits = [does(&mut b, 172, vec![Op::Delete { id: Target::Existing(PARTS[0]) }])];
            let has = |w: &mut World| {
                w.insert(PARTS[1], pe_sim::Transform::local([0.2 + by, 0.1, 0.0])).expect("placed");
            };
            let (mut r, giver) = (many_lamps(&keys, |_| (), &edits), many_lamps(&keys, has, &[]));
            let (judged, same) = hears_of_170(&keys, &mut r, &giver);
            assert_eq!((judged, same.contains(&PARTS[0])), if by == 0.0 { (0, true) } else { (1, false) }, "{by}");
            assert!(!part(&r).store().exists(PARTS[0]), "{by}: the part is gone");
            assert_eq!(lies(&r, PARTS[1]), lies(&giver, PARTS[1]), "{by}: the other one is where they say");
        }
    }

    /// (B in the game with 1,000 boxes, @design-reviewer) What only hangs on the same plain group doesn't go in with something that was elsewhere: neither what is still here nor what was deleted since, and no edit is judged. All
    /// that players build hangs on the world's own group, so one box brought along all of them. Red with the uppermost parent.
    #[test]
    fn a_plain_group_keeps_nothing_together() {
        use pe_world::edit::{Op, Target};
        let keys = TestKeys::new(5, 2);
        let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 1);
        let edits = [does(&mut b, 172, vec![Op::Delete { id: Target::Existing(ON[0]) }])];
        let elsewhere = |w: &mut World| w.insert(ON[1], pe_sim::Transform::local([0.5, 0.1, 0.0])).expect("placed");
        let (mut r, giver) = (many_lamps(&keys, |_| (), &edits), many_lamps(&keys, elsewhere, &[]));
        let (judged, same) = hears_of_170(&keys, &mut r, &giver);
        assert_eq!(ON.map(|x| same.contains(&x)), [true, false, true]);
        assert_eq!(judged, 0, "it is judged for something that has nothing to do with it");
        assert_eq!([ON[1], ON[2]].map(|x| lies(&r, x)), [ON[1], ON[2]].map(|x| lies(&giver, x)));
        assert_eq!(lies(&r, ON[0]), None, "it is deleted");
    }

    /// Of one thing with several parts only one was elsewhere: all of it goes in together, as they have it. Red with each looked at by itself.
    #[test]
    fn one_thing_goes_in_whole() {
        let keys = TestKeys::new(5, 2);
        let elsewhere = |w: &mut World| w.insert(PARTS[1], pe_sim::Transform::local([0.6, 0.1, 0.0])).expect("placed");
        let (mut r, giver) = (many_lamps(&keys, |_| (), &[]), many_lamps(&keys, elsewhere, &[]));
        let (_, same) = hears_of_170(&keys, &mut r, &giver);
        assert!([GROUP, PARTS[0], PARTS[1]].iter().all(|x| !same.contains(x)), "{same:?}");
        assert!(ON.iter().all(|x| same.contains(x)), "{same:?}");
        assert_eq!(lies(&r, PARTS[1]), lies(&giver, PARTS[1]));
    }

    /// A plain group was elsewhere: whatever hangs on it goes in with it, though each row of its own is as it was. Red without looking at what is above.
    #[test]
    fn what_hangs_on_a_group_that_was_elsewhere_goes_in() {
        let keys = TestKeys::new(5, 2);
        let elsewhere = |w: &mut World| w.insert(PLAIN[0], lamp_at(18.7)).expect("placed");
        let (mut r, giver) = (many_lamps(&keys, |_| (), &[]), many_lamps(&keys, elsewhere, &[]));
        let (_, same) = hears_of_170(&keys, &mut r, &giver);
        assert!(ON.iter().chain([&PLAIN[0]]).all(|x| !same.contains(x)), "{same:?}");
        assert!(same.contains(&PLAIN[1]), "{same:?}");
        assert_eq!(lies(&r, PLAIN[0]), lies(&giver, PLAIN[0]));
    }

    /// (@engine-architect) A lamp hung on that group then, and an edit has put it on another one since, right where it was. For whoever says so the first group was elsewhere, so the lamp was too: it goes in, and lies where it
    /// was for them, on its new group. That comes from the edit, which is judged with the group. If no edit put it there, but a script, say, it goes in as they have it. Red with only what it hangs on now looked at.
    #[test]
    fn what_hung_on_another_group_then_goes_in_with_that() {
        use pe_world::edit::{Op, Target};
        let keys = TestKeys::new(5, 2);
        let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 1);
        let (id, parent) = (Target::Existing(ON[0]), Target::Existing(PLAIN[1]));
        let edits = [does(&mut b, 172, vec![Op::Reparent { id, parent, index: None, keep_world: true }])];
        let elsewhere = |w: &mut World| w.insert(PLAIN[0], lamp_at(18.2 + 0.1)).expect("placed");
        let (mut r, giver) = (many_lamps(&keys, |_| (), &edits), many_lamps(&keys, elsewhere, &[]));
        let later = many_lamps(&keys, elsewhere, &edits);
        assert_eq!(part(&r).store().parent(ON[0]), Some(PLAIN[1]), "it tests nothing");
        assert_ne!(lies(&r, ON[0]), lies(&later, ON[0]), "it tests nothing");
        let (judged, same) = hears_of_170(&keys, &mut r, &giver);
        assert!(!same.contains(&ON[0]), "{same:?}");
        assert_eq!(judged, 1);
        assert_eq!((lies(&r, ON[0]), part(&r).store().parent(ON[0])), (lies(&later, ON[0]), Some(PLAIN[1])));

        let mut r = many_lamps(&keys, |_| (), &[]);
        assert!(r.world.part_world_mut().expect("a part").reparent_for_test(ON[0], Some(PLAIN[1])));
        let (_, same) = hears_of_170(&keys, &mut r, &giver);
        assert!(!same.contains(&ON[0]) && same.contains(&PLAIN[1]), "{same:?}");
        assert_eq!(part(&r).store().parent(ON[0]), Some(PLAIN[0]), "as they have it");
    }

    /// (@design-reviewer) A plain group was deleted with all that hung on it. For whoever says how it was before that, one more lamp hangs on it, which this machine has never heard of, or has on another group. So the group goes in with
    /// it, the edit is judged, and in the end neither is there, as for them once they have the edit. Red with the group left out: the lamp hangs on nothing here, so the group is brought back for it.
    #[test]
    fn what_was_deleted_goes_in_with_what_hung_on_it_for_others() {
        use pe_world::edit::{Op, Target};
        let keys = TestKeys::new(5, 2);
        for is_new in [true, false] {
            let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 1);
            let edits = [does(&mut b, 172, vec![Op::Delete { id: Target::Existing(PLAIN[0]) }])];
            let more = ObjectId::from_u128((1 << 90) + 109);
            let has = |on: ObjectId| {
                move |w: &mut World| {
                    w.create(more, Some(on), TestKeys::new(5, 2).key(0), pe_world::GENESIS).expect("made");
                    w.insert(more, pe_sim::Transform::local([0.02, 0.1, 0.0])).expect("placed");
                }
            };
            let mut r = match is_new {
                true => many_lamps(&keys, |_| (), &edits),
                false => many_lamps(&keys, has(PLAIN[1]), &edits),
            };
            let (giver, later) = (many_lamps(&keys, has(PLAIN[0]), &[]), many_lamps(&keys, has(PLAIN[0]), &edits));
            assert_eq!(part(&r).store().exists(more), !is_new, "it tests nothing");
            assert!(!part(&later).store().exists(more), "new {is_new}: it goes with its group");
            let (judged, same) = hears_of_170(&keys, &mut r, &giver);
            assert_eq!((judged, same.contains(&PLAIN[0])), (1, false), "new {is_new}");
            let left = [PLAIN[0], more].map(|x| part(&r).store().exists(x));
            assert_eq!(left, [false; 2], "new {is_new}: the group and the lamp");
        }
    }

    /// (@design-reviewer) Something that was a guess here was deleted. Somebody has it for certain from before that, and just as it was here: that isn't nothing new, since it ends the guess. Red with what is a guess left out like all the rest: it
    /// stays one, though it is long gone.
    #[test]
    fn a_word_ends_the_guess_that_something_deleted_was() {
        use pe_world::edit::{Op, Target};
        let keys = TestKeys::new(5, 2);
        let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 1);
        let edits = [does(&mut b, 172, vec![Op::Delete { id: Target::Existing(lamp(3)) }])];
        let guess = |w: &mut World| w.mark_open([lamp(3)], Frame(29));
        let (mut r, giver) = (many_lamps(&keys, guess, &edits), many_lamps(&keys, |_| (), &[]));
        let is_guess = |r: &ReplicaImpl<PeWorld>| {
            let open = part(r).open();
            open.things.contains_key(&lamp(3)) || open.been.contains_key(&lamp(3))
        };
        assert!(!part(&r).store().exists(lamp(3)) && is_guess(&r), "it tests nothing");
        let (_, same) = hears_of_170(&keys, &mut r, &giver);
        assert!(!same.contains(&lamp(3)) && same.contains(&lamp(4)), "{same:?}");
        assert!(!is_guess(&r), "it is still a guess: {:?}", part(&r).open());
        assert!(!part(&r).store().exists(lamp(3)), "it is deleted");
    }

    fn lamp_at(x: f64) -> pe_sim::Transform {
        pe_sim::Transform::at(Pos::ORIGIN.checked_add(Offset([x, 2.0, 12.3])).expect("in range"))
    }

    /// (@chunks-reviewer, @engine-architect) While this player is alone, nobody's answer is waited for, and each edit is let go at once. Then somebody comes, and their first word is from before
    /// the last edit: it is turned down, what was built stays, and what was deleted stays gone. As of a later frame it goes in, and so does one that says that all is the same. If they were
    /// there and had their say before, the edit is still kept, and nothing is turned down. Red without the frame of what was let go: what was built lies elsewhere, and the crate is back.
    #[test]
    fn an_answer_from_before_an_edit_that_was_let_go_is_turned_down() {
        let keys = TestKeys::new(5, 2);
        let (at, crate_, lamp) = (Frame(170), CRATE, LAMP);
        for (does, heard, goes) in
            [(150, false, true), (170, false, false), (172, false, false), (150, true, true), (172, true, true)]
        {
            let what = format!("edited at {does}, heard before {heard}");
            let e = builds(&mut pe_seams::test_util::EntryBuilder::new(&keys, 0), does, 0.9, Some(crate_));
            let scene = |by: f64, has: bool| lamp_and_crate(&keys, by, heard, has.then_some((does, &e)));
            // The giver's state of 170 is what counts, so whatever was done from then on they lack.
            let (mut r, giver) = (scene(0.0, true), scene(0.003, does < at.0));
            let made = built_in(part(&r), crate_, &[lamp]);
            let c = part(&giver).places().cell(lamp).expect("a place");
            assert_eq!(
                [crate_, made].map(|x| part(&r).places().cell(x).or_else(|| part(&r).went_from(x))),
                [Some(c); 2],
                "{what}: all in one place"
            );
            r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(Beside(true))));
            let had = [lamp, made].map(|x| lies(&r, x));
            assert_ne!(had[0], lies(&giver, lamp), "{what}: it tests nothing");
            let let_go = [Frame(does), Frame(does).next()].map(|f| part(&r).has_let_go_since(f));
            assert_eq!(let_go, [!heard, false], "{what}: which answers lack an edit that was let go");
            let same = Answer {
                since: Some(Frame(0)),
                places: vec![(c, PlaceIs::Same)],
                bytes: vec![],
                ..says(&giver, keys.key(1), at, None, c)
            };
            assert!(r.take_far(&same).is_ok(), "{what}: nothing is another");
            let went = r.take_far(&says(&giver, keys.key(1), at, None, c));
            assert_eq!(went.as_ref().err(), if goes { None } else { Some(&NotTaken::TooOld) }, "{what}");
            // A step would say anew who else is there, and here that is nobody: so it goes in as the place is now.
            let waits = r.cells.arrivals.far().with(|l| std::mem::take(&mut l.answers));
            let brings: Vec<_> = waits.into_values().flatten().filter(|a| a.brings.is_some()).collect();
            assert_eq!(brings.len(), usize::from(goes), "{what}: what waits to go in");
            for a in brings {
                r.answer_goes_in(&a, r.frame).expect("it goes in");
            }
            let lies_at = if goes { lies(&giver, lamp) } else { had[0] };
            assert_eq!([lamp, made].map(|x| lies(&r, x)), [lies_at, had[1]], "{what}: where they lie");
            assert!(!part(&r).is_astray(made), "{what}: what was built");
            assert!(!part(&r).store().exists(crate_), "{what}: what was deleted");
        }
    }

    /// (`farrun4`, @engine-architect) Somebody says how a far place was at 170, and a script's new version started here after that. The answer goes in as of now, so nothing makes that start again for what it
    /// brings: its data goes on under the version that runs all the same. Without a new version it goes in as it was given. Red without `follow_versions`: the lamp's data stays under the version that no
    /// longer runs, and where nobody is no later answer counts.
    #[test]
    fn an_answer_from_before_a_script_s_new_version_goes_on_under_it() {
        use pe_seams::Class;
        use pe_world::edit::{Actor, AssetTarget, Op, Target, Transaction};
        use pe_world::script::{Author, Kind, pack_source, tag_desc};
        let keys = TestKeys::new(5, 3);
        let asset = [7; 32];
        let archives = [b"// one".as_slice(), b"// two"].map(|text| pack_source(&[("src/lib.rs", text)]).expect("one"));
        let versions = archives.each_ref().map(|a| Hash(pe_world::BlobRef::of(a).hash));
        let tags = versions.each_ref().map(tag_desc);
        let edit = |who: usize, ops| {
            let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
            let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs };
            pe_seams::test_util::EntryBuilder::new(&keys, who).next(Class::Edit, Frame(30), t.encode().into())
        };
        let applied = |w: &mut World, e: &SignedEntry| {
            let is = w.apply_edit(Frame(30), e).0;
            assert!(matches!(is, pe_seams::Outcome::Applied { .. }), "{is:?}");
        };
        // The second version waits for its votes for both.
        let scene = |me: usize, by: f64| {
            scene_with(&keys, me, |w| {
                w.create(LAMP, None, keys.key(0), pe_world::GENESIS).expect("made");
                w.insert(LAMP, lamp_at(17.3 + by)).expect("placed");
                let source = w.blobs().put(&archives[0]);
                let author = Author { key: keys.key(0), guest: false };
                let types = std::slice::from_ref(&tags[0]);
                w.add_idle_script(asset, source, Kind::Shared, types, &[], None, author).expect("a saved one");
                let row = pe_world::edit::Row { component: tags[0].id(), instance: 0, bytes: vec![] };
                applied(w, &edit(0, vec![Op::SetRow { id: Target::Existing(LAMP), row }]));
                let (script, [a, b, module]) = (AssetTarget::Existing(asset), [1, 2, 3].map(|n| Hash([n; 32])));
                let commit = Op::commit_script(script, None, archives[1].clone().into(), a, b, module, 30);
                applied(w, &edit(0, vec![Op::Register { components: vec![tags[1].clone()], modes: vec![] }, commit]));
            })
        };
        for starts in [true, false] {
            let (mut r, giver) = (scene(0, 0.0), scene(1, 0.003));
            let w = r.world.part_world_mut().expect("a part");
            w.set_others(Some(Arc::new(Beside(true))));
            if starts {
                let vote = Op::AttestBuild { script: asset, version: versions[1], module: Hash([3; 32]) };
                // Whoever was never anywhere since they were let in may be left out, and the version's author has voted by it.
                let voters = w.pending()[&asset].voters.clone();
                let others = (1..3).filter(|who| voters.contains(&keys.key(*who)));
                others.for_each(|who| applied(w, &edit(who, vec![vote.clone()])));
                assert_eq!(w.end_frame(Frame(170)).activated.len(), 1, "it starts");
            }
            let has =
                |r: &ReplicaImpl<PeWorld>| tags.each_ref().map(|t| part(r).store().get_raw(t.id(), LAMP).is_some());
            let runs = [!starts, starts];
            assert_eq!((has(&r), has(&giver)), (runs, [true, false]), "starts {starts}: it tests nothing");
            let c = part(&giver).places().cell(LAMP).expect("a place");
            r.take_far(&says(&giver, keys.key(1), Frame(170), None, c)).expect("it is taken");
            let waits = r.cells.arrivals.far().with(|l| std::mem::take(&mut l.answers));
            for a in waits.into_values().flatten().filter(|a| a.brings.is_some()) {
                r.answer_goes_in(&a, r.frame).expect("it goes in");
            }
            assert_eq!((lies(&r, LAMP), has(&r)), (lies(&giver, LAMP), runs), "starts {starts}");
            if !starts {
                assert!(part(&r).same_but_digest(part(&giver), LAMP), "as it was given");
            }
        }
    }

    /// (@chunks-reviewer) The same for a thing that is told of by itself, without any place, as each word about a single thing goes in: the player has moved the lamp, and whoever tells of it has it where
    /// it was. Red with only the places looked at: the word is taken.
    #[test]
    fn a_word_on_one_thing_from_before_an_edit_that_was_let_go_is_turned_down() {
        use pe_world::edit::{Actor, Op, Row, Target, Transaction};
        let (keys, at) = (TestKeys::new(5, 2), Frame(170));
        for (does, goes) in [(150, true), (170, false), (172, false)] {
            let ops = vec![Op::SetRow { id: Target::Existing(LAMP), row: Row::of(&lamp_at(19.3)) }];
            let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
            let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs };
            let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 0);
            let e = b.next(pe_seams::Class::Edit, Frame(does), t.encode().into());
            let mut r = lamp_and_crate(&keys, 0.0, false, Some((does, &e)));
            let giver = lamp_and_crate(&keys, 0.0, false, (does < at.0).then_some((does, &e)));
            r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(Beside(true))));
            let had = lies(&r, LAMP);
            assert_eq!(had == lies(&giver, LAMP), goes, "edited at {does}: it tests nothing");
            let its = giver.things_at(at, [LAMP]).expect("it is kept");
            let also = its.ids.iter().copied().collect();
            let bytes = its.to_bytes().expect("it can be sent");
            let word = Answer { from: keys.key(1), at, since: None, places: vec![], also, bytes };
            let went = r.take_far(&word);
            assert_eq!(went.as_ref().err(), if goes { None } else { Some(&NotTaken::TooOld) }, "edited at {does}");
            r.step(&[], true);
            assert_eq!(lies(&r, LAMP), had, "edited at {does}: where it was put");
        }
    }

    /// (@chunks-reviewer, @engine-architect) An answer that goes in though it is from before this world began is said once, with who gave it and how much earlier it is. Not one from later, nor one that says
    /// that all is the same.
    #[test]
    fn what_goes_in_from_before_this_world_began_is_said() {
        let (keys, at) = (TestKeys::new(5, 2), Frame(170));
        for (begun, said) in [(175, true), (170, false), (0, false)] {
            let (mut r, giver) = (lamp_and_crate(&keys, 0.0, false, None), lamp_and_crate(&keys, 0.003, false, None));
            let c = part(&giver).places().cell(LAMP).expect("a place");
            let w = r.world.part_world_mut().expect("a part");
            w.hold_all(Frame(begun));
            w.set_others(Some(Arc::new(Beside(true))));
            let a = says(&giver, keys.key(1), at, None, c);
            let same = Answer { since: Some(Frame(0)), places: vec![(c, PlaceIs::Same)], bytes: vec![], ..a.clone() };
            let is_said = |r: &ReplicaImpl<PeWorld>| -> Vec<StoodThere> {
                let all = r.cells.arrivals.far().stood_there().into_iter();
                all.filter(|s| matches!(s.then, Then::FromBefore { .. })).collect()
            };
            assert!(r.take_far(&same).is_ok(), "{begun}: nothing is another");
            assert_eq!(is_said(&r), [], "{begun}: nothing went in");
            assert!(r.take_far(&a).is_ok(), "{begun}: it is taken");
            let all = is_said(&r);
            assert_eq!(all.len(), usize::from(said), "{begun}: {all:?}");
            for s in all {
                assert_eq!((s.place, s.who, s.as_of, s.goes_in), (c, keys.key(1), at, r.frame));
                let Then::FromBefore { earlier: 5, places: 1, things: 1.. } = s.then else { panic!("{s:?}") };
            }
            assert_eq!(is_said(&r), [], "{begun}: once");
        }
    }

    /// The one thing that was built in `w`, of whose scene `gone` was deleted, and which began with `more` beside the boxes.
    fn built_in(w: &World, gone: ObjectId, more: &[ObjectId]) -> ObjectId {
        assert!(!w.store().exists(gone), "it isn't deleted");
        let before = and_boxes((-12.3, 0.25), (18.3, 0.25), &[(gone, (18.3, 14.3))]);
        let new: Vec<ObjectId> =
            w.store().objects().filter(|x| !part(&before).store().exists(*x) && !more.contains(x)).collect();
        let [made] = new[..] else { panic!("it made {new:?}") };
        made
    }

    /// (@engine-architect) Somebody who was alone goes on building, a thing every second. Whoever comes is turned down for as long as their word is from before the last edit from when the other
    /// one was alone, and never after that: from then on the edits are kept until they have had their say. In the end both have all of it.
    #[test]
    fn whoever_comes_while_somebody_builds_without_a_break_is_heard() {
        let keys = TestKeys::new(5, 2);
        let (comes, until) = (330u64, 900u64);
        let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 0);
        let edits: BTreeMap<u64, SignedEntry> =
            (1..15).map(|n| (n * 60, builds(&mut b, n * 60, n as f64 * 0.1, None))).collect();
        let new = || {
            let mut r = and_boxes((-12.3, 0.25), (18.3, 0.25), &[]);
            let c = part(&r).places().cell(BOX).expect("a place");
            let w = r.world.part_world_mut().expect("a part");
            (0..2).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDITOR | pe_world::perm::ADMIN));
            w.hold_all(Frame(0));
            // Time runs there already.
            w.wake_cells([&c]);
            r
        };
        // The newcomer signs that they are where the box lies: from then on their word is waited for.
        let there = Pos::ORIGIN.checked_add(Offset([16.0, 1.0, 16.0])).expect("in range");
        let centres = pe_seams::presence::Centres::of(there, pe_seams::presence::ORDINARY).expect("a place");
        let present = pe_world::Input::Present { centres, jumps: false, angle: None }.encode();
        let present =
            pe_seams::test_util::EntryBuilder::new(&keys, 1).next(pe_seams::Class::Input, Frame(comes), present.into());
        let (mut r, mut giver) = (new(), new());
        r.tell_others(keys.key(0), 60);
        let (mut went, mut heard) = (Vec::new(), None);
        for f in 30..until {
            for m in [&mut r, &mut giver] {
                if f.is_multiple_of(30) {
                    m.keyframe(Frame(f));
                    assert!(m.count_as_stated(Frame(f)), "{f}: it is kept");
                }
                let acts: Vec<&SignedEntry> =
                    edits.get(&f).into_iter().chain((f == comes).then_some(&present)).collect();
                m.step(&acts, true);
            }
            if f == comes {
                assert!(part(&r).presences().range(&keys.key(1)).is_some(), "nobody came: it tests nothing");
            }
            // Twice a second, and 1.6 s late.
            if f > comes && f % 30 == 6 {
                let at = Frame(f - 96);
                let c = part(&giver).places().cell(BOX).expect("a place");
                let a = says(&giver, keys.key(1), at, Some(heard.unwrap_or(Frame(0))), c);
                let is_in = r.take_far(&a).is_ok();
                heard = if is_in { Some(at) } else { heard };
                went.push((at.0, is_in));
            }
        }
        r.step(&[], true);
        giver.step(&[], true);
        assert!(went.first().is_some_and(|w| !w.1) && went.len() > 15, "it tests nothing: {went:?}");
        // The last edit from when they were alone is of 300.
        assert!(went.iter().all(|(at, is_in)| *is_in == (*at > 300)), "{went:?}");
        let all = |m: &ReplicaImpl<PeWorld>| -> Vec<_> { part(m).store().objects().map(|x| (x, lies(m, x))).collect() };
        assert_eq!(all(&r), all(&giver), "both have the same");
        assert!(part(&r).store().objects().all(|x| !part(&r).is_astray(x)), "something lies elsewhere");
    }

    /// (@world-model, @engine-architect) Somebody made a lamp far away and went. Two players lack the place, nobody could give it, and with each of them nothing stands in for it. Each hears from the other that
    /// it is the same there: that makes nobody certain. Then whoever has the lamp is back, and says how it is as of that very frame: both have it, for certain.
    ///
    /// A third player for whom the place is still on its way takes the word of somebody who is sure that it is empty. Red with "the same" counted for a stand-in: it is certain, and empty.
    #[test]
    fn two_for_whom_nothing_stands_in_dont_make_each_other_certain() {
        let keys = TestKeys::new(5, 3);
        let lamp = ObjectId::from_u128((1 << 90) + 7);
        let (first, then) = (Frame(170), Frame(230));
        let spot = Pos::ORIGIN.checked_add(Offset([40.3, 2.0, 12.3])).expect("in range");
        let mut owner = scene_with(&keys, 2, |w| {
            w.create(lamp, None, keys.key(2), pe_world::GENESIS).expect("made");
            w.insert(lamp, pe_sim::Transform::at(spot)).expect("placed");
        });
        let c = part(&owner).places().cell(lamp).expect("a place");
        let lacks = |who: usize| {
            scene_with(&keys, who, |w| {
                let mut here = w.here().clone();
                here.set(c, Known { state: CellState::Coming, within: false });
                w.set_here(here);
            })
        };
        let (mut two, mut third) = ([lacks(0), lacks(1)], lacks(1));
        for r in &mut two {
            assert!(pe_seams::presence::walking::Walks::stands_empty(r, &[c], first), "it stands in");
        }
        for r in two.iter_mut().chain([&mut owner, &mut third]) {
            (first.0..then.0).for_each(|_| _ = r.step(&[], true));
            r.keyframe(then);
            assert!(r.count_as_stated(then), "it is kept");
            (0..6).for_each(|_| _ = r.step(&[], true));
        }
        let state = |r: &ReplicaImpl<PeWorld>| part(r).here().known(&c).map(|k| k.state);
        let hears = |r: &mut ReplicaImpl<PeWorld>, a: &Answer| {
            r.take_far(a).expect("it is taken");
            let waits = r.cells.arrivals.far().with(|l| std::mem::take(&mut l.answers));
            for a in waits.into_values().flatten() {
                r.answer_goes_in(&a, r.frame).expect("it goes in");
            }
        };
        let stands = Some(CellState::Started { since: first });
        for (n, r) in two.iter_mut().enumerate() {
            assert_eq!(state(r), stands, "{n}: it tests nothing");
            let places = vec![(c, PlaceIs::Same)];
            let from = keys.key(1 - n);
            hears(r, &Answer { from, at: then, since: None, places, also: vec![], bytes: vec![] });
            assert_eq!(state(r), stands, "{n}: it only stands in, and that is no state of the place");
            assert_eq!(part(r).as_of(&c), Some(first), "{n}: nor is it any newer");
        }
        // Whoever is sure that a place is empty is right about it.
        let places = vec![(c, PlaceIs::Same)];
        hears(&mut third, &Answer { from: keys.key(0), at: then, since: None, places, also: vec![], bytes: vec![] });
        assert_eq!(state(&third), Some(CellState::Whole { since: then }), "on its way until then");

        let its = [(c, Known { state: CellState::Whole { since: then }, within: false })];
        let bytes = owner.cells_at(then, &its).and_then(|a| a.to_bytes()).expect("the state is kept");
        let is = PlaceIs::Here(pe_seams::Places::copy_hash(&owner, &c, &bytes).expect("a hash"));
        let real = Answer { from: keys.key(2), at: then, since: None, places: vec![(c, is)], also: vec![], bytes };
        for (n, r) in two.iter_mut().enumerate() {
            assert_eq!(lies(r, lamp), None, "{n}: it tests nothing");
            hears(r, &real);
            assert_eq!((lies(r, lamp), state(r)), (lies(&owner, lamp), Some(CellState::Whole { since: then })), "{n}");
        }
    }

    /// Two boxes, and what `makes` makes of the world, for the player `keys.key(me)`: at frame 170, and that state is kept.
    fn scene_with(keys: &TestKeys, me: usize, makes: impl Fn(&mut World)) -> ReplicaImpl<PeWorld> {
        let mut r = and_boxes((-12.3, 0.25), (18.3, 0.25), &[]);
        let w = r.world.part_world_mut().expect("a part");
        (0..3).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDITOR | pe_world::perm::ADMIN));
        w.hold_all(Frame(0));
        makes(w);
        r.tell_others(keys.key(me), 60);
        (30..170).for_each(|_| _ = r.step(&[], true));
        r.keyframe(Frame(170));
        assert!(r.count_as_stated(Frame(170)), "it is kept");
        r
    }

    /// How somebody has a lamp where nobody is: at this x, or deleted from there.
    #[derive(Clone, Copy, Debug)]
    enum Has {
        At(f64),
        Deleted(f64),
        /// It isn't there, and nothing says that it ever was.
        Nothing(f64),
    }

    /// Two have a place with nobody in it otherwise. All begin anew at `anew`, and then each is told of all places that the other one names, as of the same frame. Gives where each has the lamp then.
    fn after_anew(keys: &TestKeys, has: [Has; 2], anew: u64) -> [Option<f64>; 2] {
        let what = format!("{has:?}, anew at {anew}");
        let spot = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 2.0, 12.3])).expect("in range");
        let puts = |w: &mut World, x: f64| {
            w.create(LAMP, None, keys.key(0), pe_world::GENESIS).expect("made");
            w.insert(LAMP, pe_sim::Transform::at(spot(x))).expect("placed");
        };
        let place = |x: f64| {
            let mut w = part(&two_boxes((-12.3, 0.25), (18.3, 0.25))).clone();
            puts(&mut w, x);
            w.places().cell(LAMP).expect("a place")
        };
        let mut both = [0, 1].map(|me: usize| {
            let mut r = and_boxes((-12.3, 0.25), (18.3, 0.25), &[]);
            let w = r.world.part_world_mut().expect("a part");
            (0..3).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDITOR | pe_world::perm::ADMIN));
            w.hold_all(Frame(0));
            if let Has::At(x) | Has::Deleted(x) = has[me] {
                puts(w, x);
            }
            if let Has::Nothing(x) = has[me] {
                let mut here = w.here().clone();
                here.forget(place(x), false);
                w.set_here(here);
            }
            let gone = matches!(has[me], Has::Deleted(_)).then(|| deletes(keys, 40, LAMP));
            // Both are somewhere else: of a player who is nowhere all places are old.
            let far = Pos::ORIGIN.checked_add(Offset([2_000.0, 0.25, 16.3])).expect("in range");
            pe_world::test_util::stand_at(w, 1, &[(keys.key(0), far), (keys.key(1), far)], Frame(5));
            r.tell_others(keys.key(me), 60);
            r.cells.arrivals.anew().1.write().expect("by hand").insert(Frame(anew), Arc::default());
            for f in 30..236 {
                if f == 230 {
                    r.keyframe(Frame(f));
                    assert!(r.count_as_stated(Frame(f)), "{what}: it is kept");
                }
                if f == 200 {
                    let w = r.world.part_world_mut().expect("a part");
                    w.word_is_in(keys.key(1 - me), Frame(f), &keys.key(me));
                }
                let acts: Vec<&SignedEntry> = gone.iter().filter(|_| f == 40).collect();
                r.step(&acts, true);
            }
            assert!(r.cells.arrivals.anew().upto(r.frame).is_some_and(|a| a.at == Frame(anew)), "{what}");
            for Has::At(x) | Has::Deleted(x) | Has::Nothing(x) in has {
                let c = place(x);
                assert!(!part(&r).is_old(&c), "{what}: {me} holds what is at {x} for old, and nothing is drawn");
                assert_eq!(part(&r).here().has(&c), !matches!(has[me], Has::Nothing(_)), "{what}: {me} has {x}");
            }
            r
        });
        let places: BTreeSet<CellKey> =
            has.iter().map(|(Has::At(x) | Has::Deleted(x) | Has::Nothing(x))| place(*x)).collect();
        // By what each has before they hear anything.
        let of = |r: &ReplicaImpl<PeWorld>, me: usize| -> Vec<Answer> {
            let named = places.iter().filter(|c| !part(r).cells_now().is_empty(c));
            named.map(|c| says(r, keys.key(me), Frame(230), None, *c)).collect()
        };
        let said = [of(&both[0], 0), of(&both[1], 1)];
        for (me, r) in both.iter_mut().enumerate() {
            assert_eq!(said[me].is_empty(), matches!(has[me], Has::Nothing(_)), "{what}: what {me} names");
            for a in &said[1 - me] {
                r.take_far(a).expect("it is taken");
                let waits = r.cells.arrivals.far().with(|l| std::mem::take(&mut l.answers));
                for a in waits.into_values().flatten() {
                    r.answer_goes_in(&a, r.frame).expect("it goes in");
                }
            }
            assert_eq!(r.faults, 0, "{what}");
        }
        let hashes = |r: &ReplicaImpl<PeWorld>| -> Vec<Hash> {
            places.iter().map(|c| part(r).cells_now().hash_alone(c)).collect()
        };
        assert_eq!(hashes(&both[0]), hashes(&both[1]), "{what}: both have the same");
        both.each_ref().map(|r| lies(r, LAMP).map(|at| at[0]))
    }

    /// (Found with `it_goes_on_settling_while_three_run_side_by_side`) A place wakes as somebody comes into it, and what lies in it settles there, the same for everybody. A moment later an answer comes from before that, with the
    /// box just as it was here too: it says nothing new, and the box stays as it is since the place woke. But if the box was brought by somebody else meanwhile, the answer counts, as ever. Red with what woke here taken for
    /// something that others brought: the box went back to where it was before, on this machine alone, and was certain there.
    #[test]
    fn what_was_said_from_before_a_place_woke_doesn_t_undo_that() {
        let keys = TestKeys::new(5, 3);
        let scene = |me: usize, x: f64| {
            let mut r = and_boxes((-12.3, 0.25), (x, 0.25), &[]);
            let w = r.world.part_world_mut().expect("a part");
            w.hold_all(Frame(0));
            let far = Pos::ORIGIN.checked_add(Offset([2_000.0, 0.25, 16.3])).expect("in range");
            pe_world::test_util::stand_at(w, 1, &[(keys.key(0), far), (keys.key(1), far)], Frame(5));
            r.tell_others(keys.key(me), 60);
            for f in 30..126 {
                if f == 120 {
                    r.keyframe(Frame(f));
                    assert!(r.count_as_stated(Frame(f)), "it is kept");
                }
                r.step(&[], true);
            }
            r
        };
        for own in [true, false] {
            let (mut r, giver, mut woken) = (scene(0, 18.3), scene(1, 18.3), scene(0, 18.6));
            let c = part(&r).places().cell(BOX).expect("a place");
            let (before, after) = (lies(&r, BOX), lies(&woken, BOX));
            assert!(before != after && before == lies(&giver, BOX), "it tests nothing: {before:?}, {after:?}");
            let of = own.then(|| Arc::new(given(&mut r, [BOX], &[c].into())));
            // The place is only as new as what it was made of.
            let cells = vec![(c, Known { state: CellState::Whole { since: Frame(0) }, within: false })];
            let woken = Arrival { woke: true, replaces: true, own: of, cells, ..given(&mut woken, [BOX], &[c].into()) };
            r.put_arrival(&woken).expect("it goes in");
            assert_eq!(lies(&r, BOX), after);
            r.take_far(&says(&giver, keys.key(1), Frame(120), None, c)).expect("it is taken");
            let waits = r.cells.arrivals.far().with(|l| std::mem::take(&mut l.answers));
            for a in waits.into_values().flatten() {
                r.answer_goes_in(&a, r.frame).expect("it goes in");
            }
            assert_eq!(lies(&r, BOX), if own { after } else { before }, "its own: {own}");
        }
    }

    /// By a third player. Whoever deleted it themselves never takes it back, whatever the lot says ([`ReplicaImpl::judge`]).
    fn deletes(keys: &TestKeys, f: u64, x: ObjectId) -> SignedEntry {
        use pe_world::edit::{Actor, Op, Target, Transaction};
        let ops = vec![Op::Delete { id: Target::Existing(x) }];
        let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
        let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs };
        pe_seams::test_util::EntryBuilder::new(keys, 2).next(pe_seams::Class::Edit, Frame(f), t.encode().into())
    }

    /// (`1355p6`; @diverge-eng, @engine-architect, @chunks-reviewer) Somebody has lost a place with a lamp in it, where nobody is, and doesn't know it. All begin anew: they have it again, at whichever frame that is, and whoever still had it keeps it.
    /// Red with the lot drawn between something and nothing: about half the time they had nothing for good, and the other one never heard of it.
    #[test]
    fn a_place_that_somebody_lost_is_there_again_once_all_begin_anew() {
        let keys = TestKeys::new(5, 3);
        for anew in 100..112 {
            for has in [[Has::At(40.3), Has::Nothing(40.3)], [Has::Nothing(40.3), Has::At(40.3)]] {
                assert_eq!(after_anew(&keys, has, anew), [Some(40.3); 2], "{has:?}, anew at {anew}");
            }
        }
    }

    /// The same if a third player has deleted it, and only one of the two heard of that: the lot says which of the two it is, and both have the same. A place from which something was deleted isn't one that got lost. Red with
    /// that one taken for lost too: where the lot was for it, each took what the other one had.
    #[test]
    fn a_place_in_which_somebody_deleted_the_last_thing_isn_t_one_that_got_lost() {
        let keys = TestKeys::new(5, 3);
        let of = |anew: u64| {
            let is = after_anew(&keys, [Has::Deleted(40.3), Has::At(40.3)], anew);
            assert_eq!(is[0], is[1], "anew at {anew}");
            is[0]
        };
        let all: Vec<Option<f64>> = (100..112).map(of).collect();
        assert!(all.contains(&None) && all.contains(&Some(40.3)), "both come up: {all:?}");
    }

    /// The same if one has it in another place than the other one, and neither place has anything else in it: it is in one of the two afterwards, the same for both. Red with each place by itself: each took it from the
    /// other one.
    #[test]
    fn what_was_carried_to_another_place_is_in_one_of_them_once_all_begin_anew() {
        let keys = TestKeys::new(5, 3);
        let of = |anew: u64| {
            let is = after_anew(&keys, [Has::At(40.3), Has::At(72.3)], anew);
            assert!(is[0].is_some() && is[0] == is[1], "anew at {anew}: {is:?}");
            is[0]
        };
        let all: Vec<Option<f64>> = (100..112).map(of).collect();
        assert!(all.contains(&Some(40.3)) && all.contains(&Some(72.3)), "both come up: {all:?}");
    }

    /// (@engine-architect) A pile lies at rest in a group, and somebody has it 3 mm elsewhere. After that frame this player makes something in the same group, away from the pile. When the answer goes in, the
    /// pile is as they have it, asleep and with its contacts: if it began them anew here alone, it would settle another way than theirs.
    ///
    /// Red with all that hangs below what an edit wrote put where its row says: the pile wakes.
    #[test]
    fn a_pile_at_rest_comes_as_whoever_answers_has_it() {
        use pe_seams::test_util::EntryBuilder;
        use pe_world::edit::{Actor, Op, Row, Target, Transaction};
        let keys = TestKeys::new(5, 2);
        let group = ObjectId::from_u128((1 << 90) + 2);
        let pile = [3, 4, 5].map(|n| ObjectId::from_u128((1 << 90) + n));
        let (at, does, up_to) = (Frame(150), 152, 170);
        let spot = |x: f64, y: f64, z: f64| Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range");
        let rows = vec![Row::of(&pe_sim::Transform::at(spot(0.0, 3.0, 0.0)))];
        let ops = vec![Op::Create { new: 0, parent: Target::Existing(group), index: None, rows }];
        let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
        let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs };
        let e = EntryBuilder::new(&keys, 1).next(pe_seams::Class::Edit, Frame(does), t.encode().into());
        let stands = since_ever(&keys, -200.0, 10.0);
        let (both, away) = ([&e], is_away(&keys));
        let away = [&away];
        let scene = |by: f64, edited: bool| {
            // Two side by side, and one on both.
            let on_floor = [(pile[0], (10.0 + by, 16.3)), (pile[1], (10.5 + by, 16.3)), (pile[2], (10.25 + by, 26.3))];
            let mut r = with_people((-12.3, 0.25), (18.3, 0.25), &on_floor, &stands);
            let mut pose = r.physics.pose(pile[2]).expect("a body");
            pose.position = [10.25 + by, 0.75, 16.3];
            r.physics.set_state(pile[2], pose, [0.0; 3], [0.0; 3]).expect("within the world");
            let w = r.world.part_world_mut().expect("a part");
            w.insert(pile[2], pe_sim::Transform::at(spot(10.25 + by, 0.75, 16.3))).expect("placed");
            w.create(group, None, keys.key(0), pe_world::GENESIS).expect("made");
            w.insert(group, pe_sim::Transform::at(spot(0.0, 0.0, 0.0))).expect("placed");
            pile.into_iter().for_each(|x| assert!(w.reparent_for_test(x, Some(group)), "it hangs there"));
            w.hold_all(Frame(0));
            w.word_is_in(keys.key(1), Frame(140), &keys.key(0));
            r.tell_others(keys.key(0), 60);
            for f in 30..up_to {
                if f == at.0 {
                    r.keyframe(at);
                    assert!(r.count_as_stated(at), "it is kept");
                }
                let acts = if f == 30 {
                    &away[..]
                } else if edited && f == does {
                    &both[..]
                } else {
                    &[]
                };
                r.step(acts, true);
            }
            r
        };
        let (mut r, mut giver) = (scene(0.0, true), scene(0.003, false));
        let is = |r: &ReplicaImpl<PeWorld>| pile.map(|x| (r.physics.pose(x).expect("a body"), r.physics.is_awake(x)));
        let theirs = is(&giver);
        assert!(theirs.iter().all(|(_, awake)| *awake == Ok(false)), "it is at rest: {theirs:?}");
        assert!(
            giver.physics.island_of(pile[0]).len() == 3,
            "it is a pile: {:?}, {theirs:?}",
            giver.physics.island_of(pile[0])
        );
        assert!(is(&r).iter().zip(&theirs).all(|(a, b)| a.0 != b.0), "it tests nothing");
        let of: BTreeSet<CellKey> = pile.iter().filter_map(|x| part(&giver).places().cell(*x)).collect();
        let known = Known { state: CellState::Whole { since: at }, within: false };
        let cells = of.iter().map(|c| (*c, known)).collect();
        let brings = Some(Arrival { cells, ..giver.things_at(at, pile).expect("it is kept") });
        let places = of.into_iter().map(|c| (c, PlaceIs::Here(Hash::ZERO))).collect();
        let (alone, log, stood) = (BTreeSet::new(), Arc::default(), BTreeSet::new());
        let a = GoesIn {
            from: keys.key(1),
            at,
            since: None,
            places,
            alone,
            log,
            also: pile.into(),
            brings,
            stood,
            counted: Arc::default(),
            same: None,
        };
        r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(Beside(true))));
        r.answer_goes_in(&Arc::new(a), Frame(up_to)).expect("it goes in");
        assert_eq!(is(&r), theirs, "as it goes in");
        (0..60).for_each(|_| {
            r.step(&[], true);
            giver.step(&[], true);
        });
        assert_eq!(is(&r), is(&giver), "a second later");
    }

    /// (@engine-architect, @diverge-eng: case 46, where two begin a return with the same and still get something else out of it) One player's version of a pile takes the place of another's, who had it 3 mm elsewhere:
    /// at rest, or just as it was pushed. From there on both do the same with it, to the last bit, whoever pushes it again: with it come its contacts, those that don't touch included, and whether it sleeps.
    /// What two compare can't see all of that ([`pe_physics::PhysicsWorld::body_digests`]), so a difference there would show only later, and nobody would find where it came from.
    #[test]
    fn a_pile_that_was_taken_over_goes_on_as_for_whoever_had_it() {
        use pe_seams::Class;
        use pe_world::Input;
        let keys = TestKeys::new(5, 3);
        let pile = [3, 4, 5].map(|n| ObjectId::from_u128((1 << 90) + n));
        let spot = |x: f64, y: f64, z: f64| Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range");
        let mut wrong = Vec::new();
        for (what, pushed) in [("at rest", None), ("just pushed", Some(162)), ("still falling", Some(150))] {
            let (mut by, there) = pushes_there(&keys);
            let stands: Vec<_> = since_ever(&keys, -200.0, 10.0).into_iter().chain([there]).collect();
            let mut push = |f: u64, x: ObjectId, impulse: [f32; 3]| {
                by.next(Class::Input, Frame(f), Input::Push { object: x, impulse, at: None }.encode().into())
            };
            let early = pushed.map(|f| push(f, pile[2], [40.0, 60.0, 10.0]));
            let late = push(170, pile[0], [300.0, 0.0, 120.0]);
            let scene = |off: f64| {
                let on_floor =
                    [(pile[0], (10.0 + off, 16.3)), (pile[1], (10.5 + off, 16.3)), (pile[2], (10.25 + off, 26.3))];
                let mut r = with_people((-12.3, 0.25), (18.3, 0.25), &on_floor, &stands);
                let mut pose = r.physics.pose(pile[2]).expect("a body");
                pose.position = [10.25 + off, 0.75, 16.3];
                r.physics.set_state(pile[2], pose, [0.0; 3], [0.0; 3]).expect("within the world");
                let w = r.world.part_world_mut().expect("a part");
                w.insert(pile[2], pe_sim::Transform::at(spot(10.25 + off, 0.75, 16.3))).expect("placed");
                w.set_member(keys.key(2), pe_world::perm::EDITOR | pe_world::perm::ADMIN);
                let settings = pe_world::InputSettings { push_budget: 1_000_000, ..w.input_settings() };
                w.set_input_settings(settings).expect("within what is allowed");
                w.hold_all(Frame(0));
                r.tell_others(keys.key(0), 60);
                for f in 30..170 {
                    r.step(&early.iter().filter(|_| pushed == Some(f)).collect::<Vec<_>>(), true);
                }
                r
            };
            let (mut r, mut giver) = (scene(0.0), scene(0.003));
            let is = |r: &ReplicaImpl<PeWorld>| {
                pile.map(|x| {
                    let ph = &r.physics;
                    (ph.pose(x).expect("a body"), ph.velocity(x).expect("a body"), ph.is_awake(x))
                })
            };
            let digests = |r: &ReplicaImpl<PeWorld>| r.physics.body_digests_of(pile).expect("bodies");
            assert_ne!(is(&r), is(&giver), "{what}: it tests nothing");
            assert_eq!(is(&giver).iter().any(|x| x.2 == Ok(true)), pushed.is_some(), "{what}: {:?}", is(&giver));
            // Told of, and not as a place: what is here for certain stays then.
            let came = given(&mut giver, pile, &BTreeSet::new());
            let came = Arrival { named: Some(pile[0]), ..came };
            r.put_arrival(&came).expect("it goes in");
            assert_eq!(is(&r), is(&giver), "{what}: as it goes in");
            let alike = digests(&r) == digests(&giver);
            let mut first = None;
            for f in 170..400 {
                let acts = if f == 170 { vec![&late] } else { vec![] };
                r.step(&acts, true);
                giver.step(&acts, true);
                if is(&r) != is(&giver) {
                    first = first.or(Some(f));
                }
            }
            let went = is(&r)[0].0.position[0] - 10.0;
            assert!(went > 0.1, "{what}: the push did nothing, {went}");
            println!(
                "TAKEN OVER {what}: digests alike {alike}, first otherwise at {first:?}, in the end {:?} and {:?}",
                is(&r)[0].0.position,
                is(&giver)[0].0.position
            );
            if !alike || first.is_some() {
                wrong.push((what, alike, first));
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    /// A box slides away from a crate that it lies close to without a touch, and somebody says how it does. The crate is the same here, so it stays, and only the box comes: as fast as they have it. And the two
    /// have a contact again, or the box could go into the crate if it came back.
    ///
    /// Red with a group that comes in whole or not at all: the box is built from its rows, and is at rest.
    #[test]
    fn what_comes_without_what_lies_close_to_it_keeps_its_speed() {
        let keys = TestKeys::new(5, 3);
        let crate_ = ObjectId::from_u128((1 << 90) + 1);
        let at = Frame(50);
        // 62 kg, so a good metre a second.
        let push = pe_world::Input::Push { object: BOX, impulse: [80.0, 0.0, 0.0], at: None };
        let (mut by, there) = pushes_there(&keys);
        let push = by.next(pe_seams::Class::Input, at, push.encode().into());
        let (pushed, away) = ([&push], is_away(&keys));
        let scene = |slides: bool| {
            // The other one stands there, and this player beside it.
            let stands: Vec<_> = since_ever(&keys, -200.0, 10.0).into_iter().chain([there.clone()]).collect();
            let mut r = with_people((-12.3, 0.25), (18.3, 0.25), &[(crate_, (17.79, 16.3))], &stands);
            let w = r.world.part_world_mut().expect("a part");
            w.set_member(keys.key(2), pe_world::perm::EDITOR | pe_world::perm::ADMIN);
            let settings = pe_world::InputSettings { push_budget: 1_000_000, ..w.input_settings() };
            w.set_input_settings(settings).expect("within what is allowed");
            r.step(&[&away], false);
            (31..at.0).for_each(|_| _ = r.step(&[], false));
            // Its contacts are found by a step.
            r.physics.look_anew([BOX]).expect("a body");
            r.step(if slides { &pushed[..] } else { &[] }, false);
            r.keyframe(Frame(at.0 + 1));
            assert!(r.count_as_stated(Frame(at.0 + 1)), "it is kept");
            r
        };
        let at = Frame(at.0 + 1);
        let (mut r, giver) = (scene(false), scene(true));
        let theirs = giver.physics.velocity(BOX).expect("a body");
        assert!(theirs.0[0] > 0.5, "it slides: {theirs:?}");
        let near = |r: &ReplicaImpl<PeWorld>| r.physics.group_of(&[BOX], false).expect("a group").0.contains(&crate_);
        let touches = giver.physics.island_of(BOX).contains(&crate_);
        assert!(near(&giver) && !touches, "it lies close, without a touch: near {}, {theirs:?}", near(&giver));
        let c = part(&giver).places().cell(BOX).expect("a place");
        let cells = vec![(c, Known { state: CellState::Whole { since: at }, within: false })];
        let brings = Some(Arrival { cells, ..giver.things_at(at, [BOX, crate_]).expect("it is kept") });
        let (places, stood) = (vec![(c, PlaceIs::Here(Hash::ZERO))], BTreeSet::new());
        let (alone, log, also) = (BTreeSet::new(), Arc::default(), BTreeSet::new());
        let a = GoesIn {
            from: keys.key(1),
            at,
            since: None,
            places,
            alone,
            log,
            also,
            brings,
            stood,
            counted: Arc::default(),
            same: None,
        };
        r.tell_others(keys.key(0), 60);
        r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(NobodyNear)));
        let had = r.physics.pose(crate_).expect("a body");
        r.answer_goes_in(&Arc::new(a), at).expect("it goes in");
        assert_eq!(lies(&r, BOX), lies(&giver, BOX), "the box went in");
        assert_eq!(r.physics.pose(crate_).expect("a body"), had, "the crate stays");
        assert_eq!(r.physics.velocity(BOX).expect("a body"), theirs, "how fast it is");
        r.step(&[], false);
        assert!(near(&r), "they have no contact");
    }

    /// Whether nothing that was kept of what rests has turned out to be another one than what is there.
    fn is_as_kept(r: &ReplicaImpl<PeWorld>) -> bool {
        let c = r.reruns();
        [c.resting_wrong, c.kept_wrong, c.leaves_wrong] == [0; 3]
    }

    /// How far a box of 50 cm that lies like this reaches from its middle along x.
    fn reach_of(pose: &Pose) -> f64 {
        let [x, y, z, w] = pose.rotation.map(f64::from);
        0.25 * [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w)]
            .map(f64::abs)
            .iter()
            .sum::<f64>()
    }

    /// (@chunks-reviewer) A box and a crate are at rest 4 cm from each other: they have a contact, but don't touch, which they would from 2 cm on. Somebody says how they have the box, 3 mm elsewhere than here. The crate is the same for both and stays, also where the two touch, or it is another one here too and
    /// comes right after the box, in the same frame. Each time the two are at rest afterwards, as at theirs, and have their contact: once the box is pushed into the crate, it goes as it does there, to the last bit.
    ///
    /// Red if whatever lacks a contact is woken; where they touch, if the crate doesn't go in along with the box; and once it is pushed, if nothing is done about the contact.
    #[test]
    fn what_is_at_rest_beside_the_same_thing_comes_asleep_and_with_its_contact() {
        let keys = TestKeys::new(5, 2);
        let crate_ = ObjectId::from_u128((1 << 90) + 1);
        let both = [BOX, crate_];
        let at = Frame(151);
        let away = is_away(&keys);
        let scene = |off: [f64; 2], gap: f64| {
            // Beside the course that the world has: at 18 it would stand under them.
            let stands = since_ever(&keys, -200.0, 10.0);
            let more = [(crate_, (26.8 - gap, 16.3))];
            let mut r = with_people((-12.3, 0.25), (27.3, 0.25), &more, &stands);
            // They tell each other nothing until the answer: what is far would be only a copy, and stand still.
            r.step(&[&away], false);
            (31..at.0).for_each(|_| _ = r.step(&[], false));
            // Only put elsewhere in the end: beside another box the crate would come to rest another way.
            for (x, by) in both.into_iter().zip(off).filter(|(_, by)| *by != 0.0) {
                let mut pose = r.physics.pose(x).expect("a body");
                pose.position[0] += by;
                r.physics.set_pose(x, pose).expect("within the world");
                let was = *part(&r).store().get::<pe_sim::Transform>(x).expect("a place");
                let is = pe_sim::Transform { pos: [was.pos[0] + by, was.pos[1], was.pos[2]], ..was };
                r.world.part_world_mut().expect("a part").insert(x, is).expect("placed");
            }
            r.keyframe(at);
            assert!(r.count_as_stated(at), "it is kept");
            r
        };
        let is = |r: &ReplicaImpl<PeWorld>| {
            both.map(|x| {
                let ph = &r.physics;
                (ph.pose(x).expect("a body"), ph.velocity(x).expect("a body"), ph.is_awake(x))
            })
        };
        let near = |r: &ReplicaImpl<PeWorld>| r.physics.group_of(&[BOX], false).expect("a group").0.contains(&crate_);
        let cases = [
            ("the crate is the same", [0.003, 0.0], 0.04),
            ("the crate comes too", [0.003, -0.002], 0.04),
            ("the crate is the same, and they touch", [0.003, 0.0], -0.001),
        ];
        for (what, off, gap) in cases {
            let (mut r, mut giver) = (scene(off, gap), scene([0.0; 2], gap));
            let theirs = is(&giver);
            assert!(theirs.iter().all(|x| x.2 == Ok(false)), "{what}: they are at rest: {theirs:?}");
            let touches = giver.physics.island_of(BOX).contains(&crate_);
            assert_eq!((near(&giver), touches), (true, gap < 0.0), "{what}: how close they lie, {theirs:?}");
            let same = [0, 1].map(|n| is(&r)[n] == theirs[n]);
            assert_eq!(same, off.map(|by| by == 0.0), "{what}: it tests nothing");
            let says = |x: ObjectId| {
                let brings = Some(Arrival { cells: Vec::new(), ..giver.things_at(at, both).expect("it is kept") });
                let (places, stood, also) = (Vec::new(), BTreeSet::new(), BTreeSet::from([x]));
                let (alone, log, counted) = (BTreeSet::new(), Arc::default(), Arc::default());
                let from = keys.key(1);
                Arc::new(GoesIn { from, at, since: None, places, alone, log, also, brings, stood, counted, same: None })
            };
            let all = if off[1] == 0.0 { vec![says(BOX)] } else { vec![says(BOX), says(crate_)] };
            // The same without an answer: the scene has faults of its own, since its player's body is only a box, and how many goes by whether that player stands still.
            let mut quiet = scene(off, gap);
            for r in [&mut r, &mut quiet] {
                r.tell_others(keys.key(0), 60);
                r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(NobodyNear)));
            }
            r.cells.arrivals.far().with(|l| l.answers.insert(at, all));
            [&mut r, &mut quiet, &mut giver].into_iter().for_each(|r| _ = r.step(&[], false));
            assert_eq!(r.faults, quiet.faults, "{what}: a fault as it goes in, {:?}", r.cell_counts());
            assert_eq!(is(&r), theirs, "{what}: as it goes in");
            assert!(near(&r), "{what}: they have no contact");
            // A live step looks at one more of the bodies at rest, and whether the state kept of it is right ([`ReplicaImpl::check_a_resting_body`]).
            for f in 0..10 {
                [&mut r, &mut quiet, &mut giver].into_iter().for_each(|r| _ = r.step(&[], true));
                let faults = [r.faults, quiet.faults];
                let is_right = faults[0] == faults[1] && is_as_kept(&r);
                assert!(is_right, "{what}: a fault {f} live steps later, {faults:?}, {:?}", r.reruns());
            }
            assert_eq!(is(&r), theirs, "{what}: ten steps later");
            // By the physics alone: in a step of the world what is far stands still for this player.
            for f in 0..120 {
                for r in [&mut r, &mut giver] {
                    if f == 5 {
                        let push = pe_physics::Push::Impulse([-360.0, 0.0, 0.0]);
                        r.physics.push(BOX, push).expect("a body");
                    }
                    r.physics.step(1.0 / 60.0).expect("a step");
                }
                assert_eq!(is(&r), is(&giver), "{what}: {f} steps later");
            }
            let went = is(&giver)[1].0.position[0] - theirs[1].0.position[0];
            assert!(went < -0.01, "{what}: the crate wasn't hit, {went}");
        }
    }

    /// These are only older copies here, and run elsewhere.
    struct Copies(Vec<ObjectId>);

    impl pe_world::stage_part::Others for Copies {
        fn thing(&self, x: ObjectId) -> bool {
            self.0.contains(&x)
        }
        fn runs_elsewhere(&self, x: ObjectId) -> bool {
            self.0.contains(&x)
        }
        fn place(&self, _: &CellKey) -> bool {
            false
        }
        fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
            false
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            false
        }
    }

    /// (@chunks-reviewer) Somebody says how they had a box at a frame, at rest. Since then something has got beside it here, without an edit, and whoever says so has that somewhere else. If it runs here, the two have
    /// their contact afterwards, and the box sleeps on, whether the other one is awake or not. If it is only an older copy here, the box stays at rest, as at theirs, with its contact with
    /// a crate that is the same for both. Without that crate where the other one runs here: it would stay, and the box look for it anyway.
    ///
    /// So it was in four tests of what players tell each other: a box came to rest, another one flew past it, and only one player had it awake.
    ///
    /// Red with what runs here left out, and with whatever lacks a contact woken.
    #[test]
    fn what_got_beside_it_since_is_met_if_it_runs_here() {
        let keys = TestKeys::new(5, 2);
        let [crate_, late] = [1, 6].map(|n| ObjectId::from_u128((1 << 90) + n));
        let at = Frame(151);
        let away = is_away(&keys);
        let stands = since_ever(&keys, -200.0, 10.0);
        let scene = |off: f64, crate_at: f64| {
            let more = [(crate_, (17.76, crate_at)), (late, (18.3, 22.3))];
            let mut r = with_people((-12.3, 0.25), (18.3 + off, 0.25), &more, &stands);
            r.step(&[&away], false);
            (31..at.0).for_each(|_| _ = r.step(&[], false));
            r.keyframe(at);
            assert!(r.count_as_stated(at), "it is kept");
            r
        };
        let near =
            |r: &ReplicaImpl<PeWorld>, x: ObjectId| r.physics.group_of(&[BOX], false).expect("a group").0.contains(&x);
        for (copy, steps) in [(false, 5), (false, 90), (true, 5)] {
            let crate_at = if copy { 16.3 } else { 10.3 };
            let giver = scene(0.0, crate_at);
            let theirs = giver.physics.pose(BOX).expect("a body");
            assert_eq!(giver.physics.is_awake(BOX), Ok(false), "copy {copy}: it is at rest");
            // Up to right before the answer.
            let goes_on = || {
                let mut r = scene(0.003, crate_at);
                // 4 cm from the box, which may lie askew: they have a contact and don't touch.
                let mut pose = r.physics.pose(late).expect("a body");
                let by = reach_of(&theirs) + reach_of(&pose) + 0.04;
                pose.position = [theirs.position[0] + by, 0.25, theirs.position[2]];
                r.physics.set_state(late, pose, [0.0; 3], [0.0; 3]).expect("within the world");
                let there = Pos::ORIGIN.checked_add(Offset(pose.position)).expect("in range");
                r.world.part_world_mut().expect("a part").insert(late, pe_sim::Transform::at(there)).expect("placed");
                (0..steps).for_each(|_| _ = r.step(&[], false));
                let copies = if copy { vec![late] } else { Vec::new() };
                r.tell_others(keys.key(0), 60);
                r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(Copies(copies))));
                r
            };
            // The other one gets no answer: the scene has faults of its own, since its player's body is only a box, and how many goes by whether that player stands still.
            let (mut r, mut quiet) = (goes_on(), goes_on());
            assert_eq!(r.physics.is_awake(late), Ok(steps == 5), "copy {copy}: whether the other one is awake");
            assert!(near(&r, late) && !near(&giver, late), "copy {copy}: it tests nothing");
            assert!(!r.physics.island_of(BOX).contains(&late), "copy {copy}: they touch, so it tests something else");
            let brings = Some(Arrival { cells: Vec::new(), ..giver.things_at(at, [BOX, crate_]).expect("it is kept") });
            let (places, stood, also) = (Vec::new(), BTreeSet::new(), BTreeSet::from([BOX]));
            let (alone, log, counted, from) = (BTreeSet::new(), Arc::default(), Arc::default(), keys.key(1));
            let a = GoesIn { from, at, since: None, places, alone, log, also, brings, stood, counted, same: None };
            assert_eq!(part(&r).is_copy(late), copy);
            let f = r.frame;
            r.cells.arrivals.far().with(|l| l.answers.insert(f, vec![Arc::new(a)]));
            [&mut r, &mut quiet].into_iter().for_each(|r| _ = r.step(&[], false));
            assert_eq!(r.faults, quiet.faults, "copy {copy}: a fault as it goes in, {:?}", r.cell_counts());
            assert_eq!(near(&r, crate_), copy, "copy {copy}: whether the box and the crate have a contact");
            assert_eq!(r.physics.pose(BOX), Ok(theirs), "copy {copy}, {steps}: it is where they have it");
            assert_eq!(r.physics.is_awake(BOX), Ok(false), "copy {copy}, {steps}: it is at rest at theirs");
            assert!(copy || near(&r, late), "{steps}: it has no contact with what got there");
            for f in 0..10 {
                [&mut r, &mut quiet].into_iter().for_each(|r| _ = r.step(&[], true));
                let faults = [r.faults, quiet.faults];
                let is_right = faults[0] == faults[1] && is_as_kept(&r);
                assert!(is_right, "copy {copy}, {steps}: a fault {f} live steps later, {faults:?}, {:?}", r.reruns());
            }
        }
    }

    /// (@chunks-reviewer) A return goes in as of 50, and somebody had said from afar how they have one of its places, by their own side's world. That goes: what lies there stays as it is, also if they named
    /// it by itself, and a place that is to be fetched stays on its way. So does their word, for not all of theirs is in any more. What was to go in before that, and what is about other places,
    /// stays. Red with these answers left as they are.
    #[test]
    fn what_was_said_from_afar_of_a_return_s_places_doesn_t_go_in() {
        let who = TestKeys::new(5, 2).key(1);
        for leaves in [false, true] {
            for (what, by_itself, comes) in
                [("a place", false, false), ("by itself", true, false), ("fetched", false, true)]
            {
                let what = format!("{what}, left out {leaves}");
                let scene = |x: f64| {
                    let mut r = two_boxes((-12.3, 0.25), (x, 0.25));
                    (30..50).for_each(|_| _ = r.step(&[], false));
                    r.keyframe(Frame(50));
                    assert!(r.frame == Frame(50) && r.count_as_stated(Frame(50)), "{what}: it is kept");
                    r
                };
                let (mut r, giver) = (scene(18.3), scene(18.9));
                let c = part(&giver).places().cell(BOX).expect("a place");
                assert_eq!(part(&r).places().cell(BOX), Some(c), "{what}");
                let cells = vec![(c, Known { state: CellState::Whole { since: Frame(50) }, within: false })];
                let brings = Some(Arrival { cells, ..giver.things_at(Frame(50), [BOX]).expect("it is kept") });
                let elsewhere = CellKey { c: [c.c[0] + 90, c.c[1], c.c[2]], ..c };
                let is = PlaceIs::Here(Hash::ZERO);
                let of = |at: u64, since, places: Vec<CellKey>, also: Vec<ObjectId>| GoesIn {
                    from: who,
                    at: Frame(at),
                    since,
                    places: places.into_iter().map(|c| (c, is)).collect(),
                    alone: BTreeSet::new(),
                    log: Arc::default(),
                    also: also.into_iter().collect(),
                    brings: brings.clone(),
                    stood: BTreeSet::new(),
                    counted: Arc::default(),
                    same: None,
                };
                r.tell_others(TestKeys::new(5, 2).key(0), 60);
                let w = r.world.part_world_mut().expect("a part");
                w.set_others(Some(Arc::new(NobodyNear)));
                if comes {
                    let mut here = w.here().clone();
                    here.set(c, Known { state: CellState::Coming, within: false });
                    w.set_here(here);
                }
                let far = r.cells.arrivals.far().clone();
                let told = if by_itself { of(50, None, vec![], vec![BOX]) } else { of(50, None, vec![c], vec![]) };
                far.with(|l| {
                    l.answers.insert(Frame(49), vec![Arc::new(of(49, None, vec![c], vec![]))]);
                    let word = of(50, Some(Frame(1)), vec![], vec![]);
                    l.answers.insert(Frame(50), vec![Arc::new(told), Arc::new(word)]);
                    l.answers.insert(Frame(70), vec![Arc::new(of(50, None, vec![c, elsewhere], vec![]))]);
                });
                let (had, theirs) = (lies(&r, BOX), lies(&giver, BOX));
                assert_ne!(had, theirs, "{what}: it tests nothing");
                if leaves {
                    far.leave_out(Frame(50), &[c].into(), &|_| false);
                    assert_eq!((far.at(Frame(49)).len(), far.at(Frame(50)).len()), (1, 0), "{what}");
                    assert_eq!(far.at(Frame(70))[0].places, [(elsewhere, is)], "{what}");
                }
                for a in far.at(Frame(50)) {
                    r.answer_goes_in(&a, Frame(50)).expect("it goes in");
                }
                assert_eq!(lies(&r, BOX), if leaves { had } else { theirs }, "{what}");
                assert_eq!(part(&r).here().has(&c), !(comes && leaves), "{what}: it still has to come");
                assert_eq!(part(&r).has_word_of(&who).is_some(), !leaves, "{what}: their word");
            }
        }
    }

    /// (Case 45, @chunks-reviewer) This machine goes on with its own copy of a place, in which a thing is missing, or lies elsewhere. Whoever has it as it is only guesses the place at first, and what they knew is
    /// just as old as that copy: nothing says which counts, so the copy stays, and the log hears of it. Once they are certain, theirs counts. Red with that answer taken for no newer, too, and with the tie not told.
    #[test]
    fn an_old_copy_yields_once_somebody_is_certain() {
        const THERE: ObjectId = ObjectId::from_u128((1 << 100) + 2);
        let keys = TestKeys::new(5, 2);
        for x in [THERE, BOX] {
            let more = if x == THERE { vec![(x, (80.3, 16.3))] } else { vec![] };
            let mut r = two_boxes((16.3, 0.25), (-12.3, 0.25));
            let mut giver = and_boxes((16.3, 0.25), (if x == BOX { -12.7 } else { -12.3 }, 0.25), &more);
            r.tell_others(keys.key(0), 60);
            assert_eq!(r.frame, Frame(30));
            (30..50).for_each(|_| {
                giver.step(&[], false);
            });
            (30..52).for_each(|_| {
                r.step(&[], false);
            });
            let w = r.world.part_world_mut().expect("a part");
            w.all_right_as_of(Frame(30));
            w.set_others(Some(Arc::new(NobodyNear)));
            assert_eq!(part(&r).row_as_of(x), Some(Frame(30)), "{x:?}: it tests nothing");
            let c = part(&giver).places().cell(x).expect("a place");
            let had = part(&r).store().exists(x).then(|| lies(&r, x)).flatten();
            assert_ne!(had, lies(&giver, x), "{x:?}: it tests nothing");
            for certain in [false, true] {
                let (is, since) = match certain {
                    true => (PlaceIs::Here(Hash::ZERO), Frame(50)),
                    false => (PlaceIs::Guess(Hash::ZERO), Frame(30)),
                };
                let known = Known { state: CellState::Whole { since }, within: false };
                let brings = Arrival { cells: vec![(c, known)], ..given(&mut giver, [x], &[c].into()) };
                let a = GoesIn {
                    from: keys.key(1),
                    at: Frame(50),
                    since: None,
                    places: vec![(c, is)],
                    alone: BTreeSet::new(),
                    log: Arc::default(),
                    also: BTreeSet::new(),
                    brings: Some(brings),
                    stood: BTreeSet::new(),
                    counted: Arc::default(),
                    same: None,
                };
                let ties: Vec<_> = r.ties_with(&a).into_iter().map(|t| (t.thing, t.at, t.here, t.theirs)).collect();
                let told = if certain { vec![] } else { vec![(x, Frame(30), x == BOX, true)] };
                assert_eq!(ties, told, "{x:?}, certain {certain}");
                r.answer_goes_in(&Arc::new(a), r.frame).expect("it goes in");
                let is = part(&r).store().exists(x).then(|| lies(&r, x)).flatten();
                assert_eq!(is, if certain { lies(&giver, x) } else { had }, "{x:?}, certain {certain}");
            }
        }
    }

    /// (The game with the 2 km box; @chunks-reviewer, @vdw-physics) A box where nobody is was a guess, and it was decided here at frame 40 how it is. Then somebody says how they have it:
    /// - of a place that they only guess, and that rests on what they knew at 35: the decided one stays, however new their answer is;
    /// - the same resting on 45, or of a place that they have for certain as of 50: theirs counts, and is as right as that and no more.
    ///
    /// Red with the decision not noted, since the place here is as of 30, and with the answer's own frame taken for what it only guesses.
    #[test]
    fn an_older_guess_doesn_t_undo_what_was_decided_here() {
        let keys = TestKeys::new(5, 2);
        for (rests_on, guess, counts) in [(35, true, false), (45, true, true), (50, false, true)] {
            let what = format!("right as of {rests_on}, a guess {guess}");
            let (mut r, mut giver) = (two_boxes((16.3, 0.25), (-12.3, 0.25)), two_boxes((16.3, 0.25), (-12.7, 0.25)));
            r.tell_others(keys.key(0), 60);
            assert_eq!(r.frame, Frame(30));
            (30..40).for_each(|_| {
                r.step(&[], false);
            });
            let w = r.world.part_world_mut().expect("a part");
            w.mark_open([BOX], Frame(32));
            w.set_others(Some(Arc::new(NobodyNear)));
            assert_eq!(r.end_guesses(&[(Frame(38), BOX, Frame(u64::MAX))]), [BOX]);
            assert!(r.guesses_end(Frame(40)));
            let had = lies(&r, BOX);

            (30..50).for_each(|_| {
                giver.step(&[], false);
            });
            let c = part(&giver).places().cell(BOX).expect("a place");
            assert_eq!(part(&r).places().cell(BOX), Some(c), "it tests nothing");
            let since = CellState::Whole { since: Frame(rests_on) };
            let brings = Arrival {
                cells: vec![(c, Known { state: since, within: false })],
                ..given(&mut giver, [BOX], &[c].into())
            };
            let is = if guess { PlaceIs::Guess(Hash::ZERO) } else { PlaceIs::Here(Hash::ZERO) };
            let (places, brings) = (vec![(c, is)], Some(brings));
            let (alone, log, also) = (BTreeSet::new(), Arc::default(), BTreeSet::new());
            let stood = BTreeSet::new();
            let a = GoesIn {
                from: keys.key(1),
                at: Frame(50),
                since: None,
                places,
                alone,
                log,
                also,
                brings,
                stood,
                counted: Arc::default(),
                same: None,
            };
            (40..52).for_each(|_| {
                r.step(&[], false);
            });
            r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(NobodyNear)));
            assert_eq!(lies(&r, BOX), had, "{what}: it stands still");
            r.answer_goes_in(&Arc::new(a), Frame(52)).expect("it goes in");
            assert_eq!(lies(&r, BOX), if counts { lies(&giver, BOX) } else { had }, "{what}");
            assert_ne!(lies(&giver, BOX), had, "{what}: it tests nothing");
            assert_eq!(part(&r).row_as_of(BOX), Some(Frame(if counts { rests_on } else { 40 })), "{what}");
        }
    }
}
