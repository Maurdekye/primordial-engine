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
    /// Marks of places in which time runs by now, that an answer still had ([`World::marks_of_awake`]), and whether the log has it.
    marks: BTreeMap<(CellKey, MemberKey, Frame), (StoodThere, bool)>,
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

    /// What goes in at `from` or later says nothing of `cells` any more, and nobody's word from then on counts: a return goes in as of `from`, and whoever said it had only their own side's world. A word
    /// says that all of somebody's places are in as of a frame, and with these taken out they aren't.
    pub(super) fn leave_out(&self, from: Frame, cells: &BTreeSet<CellKey>) {
        self.with(|l| {
            for all in l.answers.range_mut(from..).map(|(_, all)| all) {
                let was = std::mem::take(all);
                all.extend(was.into_iter().filter_map(|a| match a.names_one(cells) || a.since.is_some() {
                    true => GoesIn::clone(&a).but(cells).map(Arc::new),
                    false => Some(a),
                }));
            }
            l.answers.retain(|_, all| !all.is_empty());
        });
    }

    pub(super) fn note_stood(&self, all: impl IntoIterator<Item = StoodThere>) {
        self.with(|l| {
            for s in all {
                l.marks.entry((s.place, s.who, s.as_of)).or_insert((s, false));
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

    /// It without these cells, and without what else it names in them. `None` if nothing is left, or if it is somebody's word. What it brings stays: of that only what it names counts.
    fn but(mut self, cells: &BTreeSet<CellKey>) -> Option<GoesIn> {
        if self.since.is_some() {
            return None;
        }
        let in_one = |x: &ObjectId| self.lies(*x).is_some_and(|c| cells.contains(&c));
        let gone: BTreeSet<ObjectId> = self.also.iter().copied().filter(in_one).collect();
        self.also.retain(|x| !gone.contains(x));
        self.places.retain(|(c, _)| !cells.contains(c));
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
        let stood = BTreeSet::new();
        let mut whole = GoesIn { from: a.from, at: a.at, since: a.since, places, alone, log, also, brings, stood };
        // A return is being put in ([`Self::leaves_out_now`]). Whoever asked for this asks again once it is.
        if let Some(out) = self.leaves_out_now() {
            let Some(rest) = whole.but(&out) else { return Ok(WentIn::default()) };
            whole = rest;
        }
        let Parted { here, mut far } = self.part(whole, &me)?;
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
            self.arrive(near).map_err(refused)?;
        }
        // Tried first, to know at which frame it has to go in.
        let now = self.frame;
        let wakes = self.never_woken(&mut far, &me);
        let (tried, _) = self.judge(&far).map_err(|_| NotTaken::Wrong("a part of another registry"))?;
        (out.judged, out.differed) = (tried.judged, tried.differed);
        out.things += tried.ids.len();
        out.guesses = self.guesses_named(&far);
        let at = match tried.back_to.into_iter().chain(wakes).min() {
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
    fn no_news(&self, a: &GoesIn, came: &World, w: &World, ids: &BTreeSet<ObjectId>) -> NoNews {
        let Some((then, _)) = self.state_of(a.at) else { return NoNews::default() };
        let places = w.places();
        let is_same = |x: &ObjectId| {
            (w.store().exists(*x) && then.store().exists(*x) && !w.was_put_in_since(*x, a.at))
                && !self.came_as_of(a.at, places.cell(*x))
                && came.same_but_digest(then, *x)
        };
        let top = |mut x: ObjectId| {
            while let Some(p) = w.store().parent(x) {
                x = p;
            }
            x
        };
        let (mut same, mut other): (BTreeSet<_>, BTreeSet<_>) = ids.iter().copied().partition(is_same);
        while !same.is_empty() && !other.is_empty() {
            let tops: BTreeSet<ObjectId> = other.iter().map(|x| top(*x)).collect();
            let beside: BTreeSet<ObjectId> =
                other.iter().filter(|x| self.physics.has_body(**x)).flat_map(|x| self.physics.island_of(*x)).collect();
            let more = same.iter().copied().filter(|x| beside.contains(x) || tops.contains(&top(*x)));
            other = more.collect();
            same.retain(|x| !other.contains(x));
        }
        let was_right = |x: &ObjectId| {
            let since = w.open().things.get(x);
            since.is_some_and(|f| *f <= a.at)
                && w.leans(*x).is_none_or(|on| on.last() <= a.at)
                && !came.open().things.contains_key(x)
                && a.right_as_of(*x, came.places().cell(*x)) == a.at
        };
        let certain = same.iter().copied().filter(was_right).collect();
        NoNews { same, certain, below: BTreeMap::new() }
    }

    /// What becomes of it and the edits since, if it goes in now, and what it says nothing new of ([`Self::no_news`]).
    fn judge(&self, a: &GoesIn) -> Result<(Again, NoNews), PhysicsError> {
        let w = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let now = Now::of(w, self.cells.arrivals.me().ok_or(PhysicsError::InvalidValue("nobody's world"))?);
        let ours = |x: ObjectId| self.is_ours(w, &now, x);
        let named: BTreeSet<CellKey> = a.places.iter().map(|(c, _)| *c).collect();
        // What went by an edit goes by it again. What went in any other way stays gone.
        let of_edits: BTreeSet<ObjectId> = Self::edits_since(a, w).flat_map(|e| e.wrote()).copied().collect();
        let went = |x: &ObjectId| !of_edits.contains(x) && w.deleted_since(*x, a.at);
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
                let is_newer = |x: &ObjectId| waits(x) || w.counts_instead(*x, &a.from, at(x), &b.world);
                // What this machine worked out all the while, but as a guess, others know better.
                let is_known = |x: ObjectId| w.has_followed(x, a.at) && !w.open().things.contains_key(&x);
                // A mark from before the thing came here again, with something newer that hangs on it.
                let is_late = |x: &ObjectId| !b.world.store().exists(*x) && w.has_newer_below(*x, at(x));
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
        // A throw that came against an old copy is a guess only this machine has. Whoever wasn't there lacks it only for that: it stays, and the lot says how it is (piece 2b).
        let is_thrown = |x: &ObjectId| {
            w.leans(*x).is_some() && now.places.cell(*x).is_some_and(|c| !self.was_there(w, &a.from, &c, a.at))
        };
        let mut astray = w.things_in(&whole);
        astray.retain(|x| {
            !theirs(x)
                && !is_last(x)
                && w.row_as_of(*x) < Some(a.right_as_of(*x, now.places.cell(*x)))
                && !later.contains(x)
                && !w.has_followed(*x, a.at)
                && !self.is_ours(w, &now, *x)
                && !is_thrown(x)
        });
        // Before that place counts as right up to the answer's frame.
        let astray: Vec<(ObjectId, Option<Frame>)> = astray.into_iter().map(|x| (x, w.row_as_of(x))).collect();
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
        let still = |c: &CellKey| here.known(c).is_some_and(|k| k.state == CellState::Coming);
        let still: Vec<String> = a
            .places
            .iter()
            .filter(|(c, _)| still(c))
            .take(12)
            .map(|(c, is)| {
                let is = match is {
                    PlaceIs::Same => "the same",
                    PlaceIs::Guess(_) => "a guess",
                    _ => "for certain",
                };
                format!(
                    "{} {:?} came as {is}, waking {}, stands since {:?}, in the answer {:?}, planned {}",
                    c.level,
                    c.c,
                    waking.contains(c),
                    w.cell_stands(c),
                    a.brings.as_ref().and_then(|b| b.world.cell_stands(c)),
                    self.cells.wakes.by_cell(c)
                )
            })
            .collect();
        if !still.is_empty() {
            println!(
                "DBG still on its way at {}, after an answer as of {} by {:x?}: {}",
                f.0,
                a.at.0,
                &a.from.0[..2],
                still.join("; ")
            );
        }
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

/// What an answer says nothing new of: it stays as it is here.
#[derive(Default)]
struct NoNews {
    same: BTreeSet<ObjectId>,
    /// Those of them that were a guess and are none any more: how they were at its frame was right.
    certain: BTreeSet<ObjectId>,
    /// And what goes with something it hung on that was deleted ([`World::below_gone`]).
    below: BTreeMap<ObjectId, ObjectId>,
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

    use super::super::joined::tests::{BOX, and_boxes, given, lies, part, two_boxes};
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
            let a = GoesIn { from: keys.key(1), at: Frame(50), since: None, places, alone, log, also, brings, stood };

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
                    far.leave_out(Frame(50), &[c].into());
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
            let a = GoesIn { from: keys.key(1), at: Frame(50), since: None, places, alone, log, also, brings, stood };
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
