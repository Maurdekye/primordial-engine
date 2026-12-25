//! (Regions: every player holds the whole domain) How a guess ends that is one only because it went by a copy
//! ([`pe_world::leans`]): a box that came against something of which this machine had only how it was.
//!
//! - **Somebody has it for real:** they say so as soon as they see that it is a guess here, as with any guess ([`super::telling`]). It goes in as of their frame.
//! - **Nobody has:** then the version of one of those who guess it counts, and everybody works out the same whose ([`pe_seams::Stating::is_ours_to_say`]). There
//!   it is no guess any more from a frame on, and the others are told it as something that somebody has for real.
//! - **Not before everybody who could know better has had their say** ([`World::is_all_said`]).
//!
//! **When it ends.** It is kept beside the entries like what arrives ([`super::cells`]), so after a roll-back it ends at the same frame again, unless it went by something else by
//! then.
//! - **As of the first common frame of the round** ([`pe_seams::common_interval`]), once everybody has had their say up to there. Whatever it did since goes on, and nothing is
//!   stepped again for it here: in the kept state of that frame it is no guess any more, and from there on it leans only on what it went by since. So a script that
//!   looks at somebody else's place in every step stays a guess, and all the same everything settles, a few seconds behind (@engine-architect, @pushout-eng).
//! - **Whoever is told it** compares. What is as it is here ends the same way, and only what is another goes in as of that frame, with all since stepped again.
//! - **As of the frame that is stepped next** if that one can't be had, or not everything has been said up to there, and it went by nothing old since.

use std::sync::RwLock;

use pe_seams::statement::Ours;
use pe_world::leans::LeansOn;
use pe_world::{Parts, World};

use super::cells::{Arrival, ArriveError};
use super::*;

type Leaning = BTreeMap<ObjectId, LeansOn>;

/// What ends at one frame.
#[derive(Clone, Debug, Default)]
struct Ends {
    /// These are none any more: what they leaned on then.
    over: Leaning,
    /// As of these earlier frames some are agreed on ([`World::are_settled_up_to`]): those, and what else was a guess then.
    agreed: Vec<(Frame, Arc<(Leaning, Leaning)>)>,
}

/// By the frame at whose start it counts. One list for the live line and all copies that step beside it.
#[derive(Clone, Debug, Default)]
pub(super) struct Ended(Arc<RwLock<BTreeMap<Frame, Ends>>>);

impl Ended {
    pub(super) fn forget_below(&self, f: Frame) {
        let mut all = self.0.write().unwrap_or_else(|e| e.into_inner());
        if all.first_key_value().is_some_and(|(at, _)| *at < f) {
            *all = all.split_off(&f);
        }
    }

    /// What this machine's version counts of as of `f`.
    pub(super) fn names(&self, f: Frame) -> BTreeSet<ObjectId> {
        let all = self.0.read().unwrap_or_else(|e| e.into_inner());
        all.get(&f).into_iter().flat_map(|ends| ends.over.keys().copied()).collect()
    }

    fn at(&self, f: Frame) -> Option<Ends> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).get(&f).cloned()
    }

    fn with(&self, f: Frame, change: impl FnOnce(&mut Ends)) {
        change(self.0.write().unwrap_or_else(|e| e.into_inner()).entry(f).or_default());
    }
}

/// These are no guess any more in `w`.
fn end(w: &mut World, these: impl IntoIterator<Item = ObjectId>) {
    w.are_certain(these);
    w.follow_open();
}

/// What is stated of `s` has only the guesses that `w`, the same state, has by now, and this machine's version of `agreed` counts.
fn has_guesses_of(s: &mut SigState, w: &World, agreed: impl IntoIterator<Item = ObjectId>) {
    if let Some(part) = s.part.as_ref().and_then(|p| p.as_any()?.downcast_ref::<Parts>()) {
        s.part = Some(Arc::new(part.with_guesses_of(w, agreed)));
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// What is stated of the state of `at`, which was made anew: also after a roll-back past it this machine vouches for what its version counts of. Else whoever still guesses it
    /// there would find that nobody has it, and might decide it once more, by their own version (@chunks-reviewer).
    pub(super) fn with_agreed(
        &self,
        at: Frame,
        part: Option<Arc<dyn pe_seams::Part>>,
    ) -> Option<Arc<dyn pe_seams::Part>> {
        let names = self.cells.arrivals.ended().names(at);
        let part = part?;
        match part.as_any().and_then(|p| p.downcast_ref::<Parts>()).filter(|_| !names.is_empty()) {
            Some(p) => Some(Arc::new(p.with_agreed(names))),
            None => Some(part),
        }
    }

    /// [`pe_seams::Tells::ends_guesses`].
    pub fn end_guesses(&mut self, all: &[Ours]) -> Vec<(Frame, ObjectId)> {
        let now = self.frame;
        if self.is_unsettled_here() {
            return Vec::new();
        }
        let Some(me) = self.cells.arrivals.me() else { return Vec::new() };
        // From the last frame on the others look anew whose it is.
        let mut mine: Vec<&Ours> = all.iter().filter(|o| now < o.before).collect();
        let mut out = Vec::new();
        if let Some((at, these, others)) = self.agree_on(&mine, &me) {
            mine.retain(|o| !these.contains_key(&o.what));
            out.extend(these.keys().map(|x| (at, *x)));
            self.cells.arrivals.ended().with(at, |e| e.over.extend(these.clone()));
            self.is_agreed(at, these, others, true);
            self.tell_what_was_guessed(at);
        }
        let Some(w) = self.world.part_world() else { return out };
        let is_over = |o: &&Ours| {
            let on = w.leans(o.what).filter(|on| on.last() < o.last && w.is_all_said(on, &me))?;
            Some((o.what, on.clone()))
        };
        let ends: Leaning = mine.iter().filter_map(is_over).collect();
        if !ends.is_empty() {
            out.extend(ends.keys().map(|x| (now, *x)));
            self.cells.arrivals.ended().with(now, |e| e.over.extend(ends));
            self.begin_again_at(now);
        }
        out
    }

    /// While frames are stepped again, here or beside, what a guess leans on may be something else in a moment.
    fn is_unsettled_here(&self) -> bool {
        self.frame < self.reached || self.steps_again() || self.rerun.is_some()
    }

    /// The common frame as of which this machine's version of `mine` counts, if everybody has had their say up to there: those that leaned then, and what else did.
    fn agree_on(&self, mine: &[&Ours], me: &MemberKey) -> Option<(Frame, Leaning, Leaning)> {
        let at = mine.iter().map(|o| o.first).filter(|f| *f < self.frame && self.is_common(*f)).min()?;
        let ids: BTreeSet<ObjectId> = mine.iter().filter(|o| o.first == at).map(|o| o.what).collect();
        let (these, others) = W::saved_world(&self.ring.get(at)?.world)?.leans_of(&ids);
        // All together: as long as one of them is a guess, that frame doesn't settle, and each would have the others step it again.
        let w = self.world.part_world()?;
        (!these.is_empty() && these.values().all(|on| w.is_all_said(on, me))).then_some((at, these, others))
    }

    /// Whether everybody tells the others as of `f` what has changed.
    fn is_common(&self, f: Frame) -> bool {
        let round = pe_seams::common_interval(self.telling.every, self.world.settings().rate.hz());
        self.telling.on() && pe_seams::is_sig_frame(f, round)
    }

    /// As of `at` these are no guess any more, as they are here: in the state of that frame, in what is stated and given of it, and in what follows from them. `ours`: this
    /// machine's version counts, and it says so to whoever guesses them.
    fn is_agreed(&mut self, at: Frame, these: Leaning, others: Leaning, ours: bool) {
        let ids = || these.keys().copied();
        if let Some(w) = self.ring.get_mut(at).and_then(|k| W::saved_world_mut(&mut k.world)) {
            end(w, ids());
        }
        if let Some(w) = self.given.get_mut(&at).and_then(|g| W::saved_world_mut(&mut g.key.world)) {
            end(w, ids());
        }
        let then = self.ring.get(at).and_then(|k| W::saved_world(&k.world));
        if let Some((s, w)) = self.sig_heads.get_mut(&at).zip(then) {
            has_guesses_of(s, w, ids().filter(|_| ours));
        }
        let now = self.frame;
        self.cells.arrivals.ended().with(now, |e| e.agreed.push((at, Arc::new((these, others)))));
        self.begin_again_at(now);
    }

    /// `a` was told by somebody who has it for real. If it is just as it is here, only as a guess that went by copies, it is none any more as of its frame, and nothing is
    /// stepped again. It stands beside the entries all the same, for a roll-back that comes past it.
    pub(super) fn arrive_told(&mut self, a: Arrival) -> Result<(), ArriveError> {
        let Some((these, others)) = self.guessed_right(&a) else { return self.arrive(a) };
        self.may_begin_at(a.at)?;
        self.wanted_again(&a);
        let at = a.at;
        self.cells.arrivals.add(a);
        self.cell_counts.arrived += 1;
        self.cell_counts.guessed_right += 1;
        self.is_agreed(at, these, others, false);
        Ok(())
    }

    /// What of `a` leaned on copies here at its frame, and what else did, if `a` is otherwise just as it was here then, to the bit.
    fn guessed_right(&self, a: &Arrival) -> Option<(Leaning, Leaning)> {
        if a.at >= self.frame || self.is_unsettled_here() || !a.cells.is_empty() || !a.world.open().is_empty() {
            return None;
        }
        let then = W::saved_world(&self.ring.get(a.at)?.world)?;
        let (these, others) = then.leans_of(&a.ids);
        let guesses = a.ids.iter().filter(|x| then.open().things.contains_key(x)).count();
        if these.is_empty() || guesses != these.len() {
            return None;
        }
        let mut mine = self.things_at(a.at, a.ids.iter().copied())?;
        end(&mut mine.world, a.ids.iter().copied());
        (mine.to_bytes()? == a.to_bytes()?).then_some((these, others))
    }

    /// At the start of `f`: what ends there as a guess. Whether there was any.
    pub(super) fn guesses_end(&mut self, f: Frame) -> bool {
        let Some(Ends { over, agreed }) = self.cells.arrivals.ended().at(f) else { return false };
        let Some(w) = self.world.part_world_mut() else { return false };
        let ends = |x: &ObjectId, was: &LeansOn| w.leans(*x).is_some_and(|on| on.is_within(was));
        let ids: Vec<ObjectId> = over.iter().filter(|(x, was)| ends(x, was)).map(|(x, _)| *x).collect();
        let any = !ids.is_empty() || !agreed.is_empty();
        if !ids.is_empty() {
            end(w, ids);
            // One that takes its root in the step has been stated by now as it was before that.
            if let Some(s) = self.sig_heads.get_mut(&f) {
                has_guesses_of(s, w, over.keys().copied());
            }
        }
        agreed.iter().for_each(|(at, of)| w.are_settled_up_to(*at, &of.0, &of.1));
        any
    }
}
