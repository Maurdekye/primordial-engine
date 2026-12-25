//! (Regions, step 4a) What somebody nobody hears from may still have changed. The others settle without them, and all of that
//! stays open until they are back or their end is known.
//!
//! - **In the places they are in,** or linked to by a script, anything may be another than here, from the frame on up to which their actions are known, or
//!   their last statement that fits if that is earlier (@design-reviewer): [`Silent::from`]. Such a place is open as a whole
//!   ([`OpenParts`]), so what rests there costs nothing.
//! - **What left such a place since,** or touched something from there, is open by itself: whatever moves in those places gets a
//!   mark, and physics passes marks on ([`pe_physics::Wait`]).
//! - **The places they had alone since then** and have left are open as well (@engine-architect): only they computed what
//!   happened there.
//!
//! Marks are no state: never hashed or sent as such. But they go with the states of the physics, back with a roll-back and into
//! a re-run's copy, which marks what it steps by the same rule. Nobody silent, no marks, and no step looks at anything here.

use std::sync::{Arc, RwLock};

use pe_physics::Wait;
use pe_seams::statement::{OpenParts, Silent, SilentPart};

use super::*;

/// Who is silent, shared with every copy of the live line.
#[derive(Clone, Debug, Default)]
pub(super) struct Shared(Arc<RwLock<Arc<Silence>>>);

/// Who is silent now, and the numbers that the marks go by. Each silence has its own: physics forgets for good what it was told is
/// known of a number (@engine-architect), so somebody who falls silent again, or of whom less is known than was thought, would
/// get no marks under their old one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Silence {
    /// Whose silence each number is, since the start.
    names: Vec<MemberKey>,
    now: Vec<Silent>,
    /// From where on what each of `now` may have changed is open here. It lies here for the copies, which can't tell it.
    ///
    /// This world may have begun only after they were last heard: whoever gave its start had gone on without them too, and what is open in it is so from there
    /// on. All that anybody falls silent at before that is the same here. To step it again from there would count as something lost, and whoever came in while
    /// somebody was away began anew every few seconds (found in a run of @provenance-eng's).
    ///
    /// The same with what can't be stepped again any more ([`ReplicaImpl::open_from`]).
    since: Vec<Frame>,
    began: Frame,
}

impl Shared {
    /// Everybody who is, for whoever asks more than once.
    pub(super) fn now(&self) -> Arc<Silence> {
        self.get()
    }

    fn get(&self) -> Arc<Silence> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether nobody hears from `who` now.
    pub(super) fn is(&self, who: &MemberKey) -> bool {
        self.get().is(who)
    }

    fn set(&self, all: Silence) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(all);
    }
}

impl Silence {
    pub(super) fn is(&self, who: &MemberKey) -> bool {
        self.now.iter().any(|s| s.who == *who)
    }

    /// Whether anybody is silent now of whom not all that they did before `at` is here. Not by [`Silent::from`]: somebody who never had what the others joined at `at` hasn't stated anything that
    /// fits since long before that, and still all of them have all that they did (`what_one_of_three_never_got_to_join_isn_t_lost_when_they_drop_out`).
    pub(super) fn is_any_since(&self, at: Frame) -> bool {
        self.now.iter().any(|s| s.acts < at)
    }

    pub(super) fn is_nobody(&self) -> bool {
        self.now.is_empty()
    }

    /// [`Self::since`] of one of them.
    fn since(&self, who: &MemberKey) -> Option<Frame> {
        let at = self.now.iter().position(|s| s.who == *who)?;
        self.since.get(at).copied()
    }

    fn number(&self, who: &MemberKey) -> u32 {
        self.names.iter().rposition(|m| m == who).expect("named when they fell silent") as u32
    }

    /// Up to which frame the actions of each are here: all of them for a silence that is over.
    fn known(&self) -> impl Iterator<Item = (u32, u64)> + '_ {
        let now: BTreeMap<u32, &Silent> = self.now.iter().map(|s| (self.number(&s.who), s)).collect();
        (0..self.names.len() as u32).map(move |n| {
            // A mark names the frame it was made at, and that frame itself isn't known.
            (n, now.get(&n).map_or(u64::MAX, |s| s.from().0.saturating_sub(1)))
        })
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// The members the others go on without now ([`pe_seams::Stating::silent`]). For one who is new among them, or of whom less
    /// is known than before, the frames from there on are stepped again, with marks.
    ///
    /// Not for somebody who has never said where they are, as whoever is still on their way in: they are nowhere and changed nothing. While they load they say now
    /// this, now nothing for a while, and each time all since they were let in would be stepped again: with 2,000 things nobody ever got to give them any.
    pub fn go_on_without(&mut self, silent: &[Silent]) {
        let before = self.cells.arrivals.4.get();
        let was = self.world.pe_world().filter(|_| !silent.is_empty()).map(pe_world::World::presences);
        let somewhere = |s: &&Silent| was.as_ref().is_none_or(|p| p.known(&s.who));
        let silent = &silent.iter().filter(somewhere).copied().collect::<Vec<_>>()[..];
        let began = self.import_at.unwrap_or_default();
        let is_known = before.now == silent && (silent.is_empty() || before.began == began);
        if is_known || !self.world.in_parts() {
            return;
        }
        // By where this world begins now, also for what was known before: whoever goes over to another one has the marks of all it steps from there on.
        let was_since = |s: &Silent| before.since(&s.who).map(|f| f.max(began));
        let since: Vec<Frame> = silent.iter().map(|s| self.open_from(s, &before).max(began)).collect();
        let mut now = Silence { names: before.names.clone(), now: silent.to_vec(), since: since.clone(), began };
        let all = || silent.iter().zip(&since);
        // One who is silent as before, or of whom more is known by now, goes on under the same number.
        let goes_on = |s: &Silent, f: &Frame| was_since(s).is_some_and(|was| was <= *f);
        now.names.extend(all().filter(|(s, f)| !goes_on(s, f)).map(|(s, _)| s.who));
        // The marks begin with a step from there: one who is silent as before, with all that is known of them, has theirs.
        let back = all().filter(|(s, f)| was_since(s) != Some(**f)).map(|(_, f)| *f).min();
        self.cells.arrivals.4.set(now);
        // What happens from there on is written down, for when they are back ([`super::notes`]).
        if let Some(back) = back {
            let from = self.note_from(back);
            if from < self.frame {
                self.go_back_to(from, "somebody isn't heard any more");
            }
        }
    }

    /// From where on what `s` may have changed is open ([`Silence::since`]), with who was silent before: from where they are known no more, or from the oldest frame that can
    /// still be stepped again, if that is later. It can be: what has settled goes back when something comes late, and what is kept doesn't come back with it. Not by what has
    /// settled, which may lie before that as well, or be out of date in this very tick (@chunks-reviewer).
    fn open_from(&self, s: &Silent, before: &Silence) -> Frame {
        let was = before.now.iter().zip(&before.since).find(|(b, _)| b.who == s.who);
        let (from, oldest) = (s.from(), self.oldest_to_begin_at());
        match was {
            // Known up to there or further. Nothing less is open from then on; but if that can't be stepped again any more, more than that stays open, and nothing is lost for it (case 33).
            Some((b, at)) if from >= b.from() => Some(from.max(*at)).filter(|f| *f >= oldest).unwrap_or(*at),
            _ if from >= oldest => from,
            // What is open already stays so.
            _ => was.map_or(oldest, |(_, at)| oldest.min(*at)),
        }
    }

    /// The start of a step at `f`, after all that came in: the first one that somebody silent may have changed something in begins
    /// with a mark on all that moves in their places, for it may leave them in this very step.
    pub(super) fn mark_for_the_silent(&mut self, f: Frame) {
        let silence = self.cells.arrivals.4.get();
        if silence.names.is_empty() {
            return;
        }
        if silence.now.is_empty() && self.physics.waits_on() && self.physics.waiting().next().is_none() {
            self.physics.set_waits(false);
        }
        if !silence.now.is_empty() && !self.physics.waits_on() {
            self.physics.set_waits(true);
        }
        if !self.silence_seen.as_ref().is_some_and(|s| Arc::ptr_eq(s, &silence)) {
            silence.known().for_each(|(who, until)| self.physics.fulfilled(who, until));
            self.silence_seen = Some(silence.clone());
        }
        self.mark_awake(f, |since| since == f);
    }

    /// The end of a step at `f`, everything where it is now: all that moves in the places of those who are silent has a mark, and
    /// so has whatever touches that. What rests there needs none: whatever touches it wakes it, and that shows here in the same
    /// step (@vdw-physics). Only a player's move reads what it doesn't wake.
    pub(super) fn mark_what_moved(&mut self, f: Frame) {
        if self.mark_awake(f, |since| since <= f) {
            self.physics.spread_waits();
        }
    }

    /// Marks what is awake in the places of those who are silent since a frame that `which` names. Whether there is any.
    fn mark_awake(&mut self, f: Frame, which: impl Fn(Frame) -> bool) -> bool {
        let silence = self.cells.arrivals.4.get();
        if !silence.since.iter().any(|at| which(*at)) {
            return false;
        }
        let Some(world) = self.world.pe_world() else { return false };
        let (presences, places) = (world.presences(), world.places());
        let mut moving = self.physics.awake_objects();
        moving.extend(self.physics.read_at_rest());
        let mut marks: Vec<(ObjectId, Wait)> = Vec::new();
        for (s, _) in silence.now.iter().zip(&silence.since).filter(|(_, at)| which(**at)) {
            let Some(range) = presences.range(&s.who) else { continue };
            let wait = Wait { who: silence.number(&s.who), until: f.0 };
            let there = |x: &&ObjectId| {
                places.cell(**x).is_some_and(|c| range.holds(&c) || presences.linked(&s.who, &c).is_some())
            };
            marks.extend(moving.iter().filter(there).map(|x| (*x, wait)));
        }
        for (x, wait) in &marks {
            if self.physics.has_body(*x) && self.physics.add_waits(*x, &[*wait]).is_err() {
                self.faults += 1;
            }
        }
        !marks.is_empty()
    }

    /// What those who are silent may have changed in the state the live line stands at; `None` while nobody is.
    pub fn open_parts(&self) -> Option<OpenParts> {
        let silence = self.cells.arrivals.4.get();
        let world = self.world.pe_world().filter(|_| !silence.now.is_empty())?;
        let (presences, places) = (world.presences(), world.places());
        let mut open = OpenParts::default();
        for s in &silence.now {
            // One who is nowhere changes nothing.
            let Some(range) = presences.range(&s.who).cloned() else { continue };
            // The places they had alone at any time since: by the frames that are stated.
            let since = self.sig_heads.range(s.from()..=s.acts.max(s.from())).filter_map(|(_, h)| h.part.clone());
            let links = presences.links(&s.who).map(|(c, _)| c).collect();
            open.silent.push(SilentPart { silent: *s, range, links, parts: since.collect() });
        }
        let first: BTreeMap<u32, Frame> = silence.now.iter().map(|s| (silence.number(&s.who), s.from())).collect();
        for (x, waits) in self.physics.waiting() {
            // From where on it is open isn't kept: at the earliest from where they are known no more.
            let from = waits.iter().filter_map(|w| first.get(&w.who)).min();
            if let (Some(&from), Some(cell)) = (from, places.cell(x)) {
                let at = open.cells.entry(cell).or_insert(from);
                *at = from.min(*at);
            }
        }
        Some(open)
    }
}
