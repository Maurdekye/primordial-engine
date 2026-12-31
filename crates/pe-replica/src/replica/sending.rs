//! (Regions, step 5) Whom an action goes to (world-model.md 3.5b): those who need one of the things it is about, at its frame. By
//! the same question as telling ([`super::telling`]), and asked again whenever the frame is stepped again, since its author
//! may have been wrong about where a thing was.
//!
//! **It decides and counts.** Whoever needs one of this player's own actions is named to agreement ([`ReplicaImpl::acts_to_send`]), which
//! sends it to them alone, but only where members send each other what concerns them (pe-agree's `parts_only`). Until that is on,
//! every action still goes to every member. Whether the choice was right shows only at whoever lacked an action that concerned them
//! (`LackCounts::unlike`): here everybody who needs one is sent it.
//!
//! Its author can only ask again while they are there. What they leave behind when they go is kept in mind for the others
//! ([`Sending::undone`]).
//!
//! **An author may name places in which their action doesn't act,** by mistake or on purpose. Nobody can tell from the action alone, and
//! whoever it does concern may never hear of it. So whoever has stepped it keeps in mind whom it concerned, for when they ask
//! ([`Sending::needed_by`]).

use pe_core::coords::CellKey;
use pe_seams::Class;
use pe_seams::acting::{ActAt, ActPlaces, AskActs, MAX_ACT_FRAMES};
use pe_seams::statement::Lack;
use pe_seams::told::{Cause, LeftIs};
use pe_seams::who_needs::{Players, Present, Signed};
use pe_world::World;
use pe_world::here::{About, about, takes_out};

use super::telling::Near;
use super::*;

/// An entry that may have moved something here that this machine doesn't have, or has only as it was.
#[derive(Clone, Debug)]
pub(super) struct Said {
    pub(super) payload: Bytes,
    /// Everybody has it, and it names nothing of what it did ([`takes_out`]).
    pub(super) takes_out: bool,
    /// It has a verdict here, but by an old copy of something.
    pub(super) by_old: bool,
    /// It only moves a body or a hand of its author's that is nowhere any more.
    of_gone_body: bool,
    is: LeftIs,
    /// Of an edit that acts where this machine's player is.
    edit: Option<EditLacks>,
}

/// An edit without a verdict here, which acts in a place that this machine's player has ([`ReplicaImpl::edits_lacking`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditLacks {
    /// Its frame.
    pub at: Frame,
    pub edit: EntryRef,
    /// What it takes that isn't here; all of it if everything is here, but not for certain.
    pub lacks: Vec<ObjectId>,
    /// Which of its cells the player has: of those it names, or if it names none, of those where what it changes is.
    pub cells: Vec<CellKey>,
}

/// An action as a step applied it.
#[derive(Debug)]
pub(super) struct Act {
    id: EntryRef,
    author: MemberKey,
    chain: ChainId,
    seq: u64,
    /// What it is about; `None` for what everybody needs.
    about: Option<About>,
    pub(super) made: Vec<ObjectId>,
    /// What it says, if it is lacking something or takes something out: whoever has all of it may tell what it did
    /// ([`super::telling`]).
    says: Option<Said>,
    /// Whether it did anything.
    applied: bool,
    /// Whether it is an input, and one whose doing doesn't follow from the entries alone: a hand has to be here for it.
    by_hand: bool,
    /// Whether it says where it acts, and the cells, as [`name_cells`] finds them.
    names: bool,
    pub(super) cells: Vec<CellKey>,
    /// Whether it is an edit, and has a verdict here; or has none.
    judged: bool,
    lacks_verdict: bool,
    is_edit: bool,
    /// Whether its author only moved themselves by it ([`LeftIs::moves_themselves`]).
    moves: bool,
    bytes: u64,
}

/// Each gets the cells that its entry names.
pub(super) fn name_cells(all: &mut [Act], by: &super::acted::Acted) {
    if all.iter().any(|a| a.names) {
        let mut cells = by.acts_in();
        all.iter_mut().for_each(|a| a.cells = cells.remove(&a.id).unwrap_or_default());
    }
}

impl Act {
    /// `by_old`: whether it went by something that is only a copy here.
    pub(super) fn of(e: &SignedEntry, outcome: &Outcome, by_old: bool, (of_gone_body, is): (bool, LeftIs)) -> Act {
        let [lacking, applied] =
            [matches!(outcome, Outcome::NotHere { .. }), matches!(outcome, Outcome::Applied { .. })];
        let (takes_out, about) = (takes_out(e), about(e.entry.class, &e.entry.payload));
        let by_hand = e.entry.class == Class::Input && about.as_ref().is_some_and(|a| !a.counts_everywhere);
        let made = if let Outcome::Applied { created, .. } = outcome { created.clone() } else { Vec::new() };
        Act {
            id: e.id(),
            author: e.entry.author,
            chain: e.entry.chain,
            seq: e.entry.seq,
            about,
            made,
            says: (lacking || by_old || applied && takes_out).then(|| Said {
                payload: e.entry.payload.clone(),
                takes_out: applied && takes_out,
                by_old,
                of_gone_body: lacking && of_gone_body,
                is,
                edit: None,
            }),
            applied,
            by_hand,
            names: !e.entry.places.is_empty(),
            cells: Vec::new(),
            judged: e.entry.class == Class::Edit && !lacking,
            lacks_verdict: e.entry.class == Class::Edit && lacking,
            is_edit: e.entry.class == Class::Edit,
            moves: is.moves_themselves,
            bytes: e.entry.payload.len() as u64,
        }
    }

    /// How it moved `x` or made it, if it did: by what it did to `x`, or to something that `above` names, which `x` hung on; or by what
    /// it copied. `gone`: whether that isn't there any more.
    pub(super) fn moved(&self, x: ObjectId, above: &[ObjectId], gone: impl Fn(ObjectId) -> bool) -> Option<Cause> {
        let at = self.at();
        if self.says.as_ref().is_some_and(|s| s.takes_out) {
            return above.iter().find(|a| **a != x && gone(**a)).map(|by| Cause::Act { at, by: *by });
        }
        let about = self.about.as_ref().filter(|_| self.applied)?;
        let by = match self.made.contains(&x) {
            true => about.takes.first().copied(),
            false => std::iter::once(&x).chain(above).find(|a| about.named.contains(a)).copied(),
        };
        by.map(|by| Cause::Act { at, by })
    }

    /// How it moved something by what it did to a part of that: an object it names that `is` one.
    pub(super) fn moved_by_part(&self, is: impl Fn(ObjectId) -> bool) -> Option<Cause> {
        let about = self.about.as_ref().filter(|_| self.applied)?;
        about.named.iter().find(|x| is(**x)).map(|by| Cause::Act { at: self.at(), by: *by })
    }

    pub(super) fn at(&self) -> ActAt {
        ActAt { author: self.author, chain: self.chain, seq: self.seq }
    }

    /// Whether it did something to one of these, or to nobody knows what.
    pub(super) fn touches(&self, of: &BTreeSet<ObjectId>) -> bool {
        self.about.as_ref().is_some_and(|a| !a.named.is_disjoint(of))
    }

    /// An edit that was judged here, whatever came of it.
    pub(super) fn is_judged_edit(&self) -> bool {
        self.judged
    }

    /// Whether everybody gets it, wherever they are.
    pub(super) fn is_for_all(&self) -> bool {
        self.about.as_ref().is_none_or(|a| a.counts_everywhere) || self.is_edit && !pe_world::here::SOME_LACK_PARTS
    }

    pub(super) fn is_by_hand(&self) -> bool {
        self.by_hand
    }

    /// Where what it made came from.
    pub(super) fn source(&self, x: ObjectId) -> Option<ObjectId> {
        self.about.as_ref()?.takes.first().copied().filter(|_| self.made.contains(&x))
    }

    /// What it may have changed or made.
    pub(super) fn changed(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.about.iter().flat_map(|a| a.named.iter().copied()).chain(self.made.iter().copied())
    }

    /// Whether it made something for which it had to be known what lies there: whoever lacks the place can't tell where it is,
    /// though everybody gets the action.
    pub(super) fn is_by_place(&self) -> bool {
        self.about.is_none() && !self.made.is_empty()
    }

    /// What somebody has to have to work out what it does.
    pub(super) fn takes(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.about.iter().flat_map(|a| a.named.iter().chain(&a.takes).copied())
    }
}

/// How many actions would have gone to how many of the others, had they gone only to those who need them. Counted once a frame
/// can't be stepped again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SendCounts {
    pub acts: u64,
    /// Of these, those that everybody needs, and of those the ones that are about a thing somewhere: pushes, whose sum counts.
    pub for_all: u64,
    pub counted: u64,
    /// To how many others they went, all together, and with how many bytes.
    pub went: u64,
    pub went_bytes: u64,
    /// To how many they would have gone.
    pub would: u64,
    pub would_bytes: u64,
    /// How many needed them in the end.
    pub needed: u64,
    /// How many they would have gone to only once a frame was stepped again, and at most how many frames later.
    pub late: u64,
    pub latest: u64,
}

/// How long after the oldest state it stays known which edits were judged here for certain, in frames: ten minutes at 60 Hz, some 80 bytes for each edit.
const JUDGED_FRAMES: u64 = 36_000;

/// Whom one action would have gone to.
#[derive(Clone, Debug)]
struct Choice {
    id: EntryRef,
    at: ActAt,
    /// Whether it is this player's own.
    own: bool,
    /// What it says if something it is about isn't here, though not everybody is sent it anyway; or if it takes something out.
    lacking: Option<Said>,
    /// Its author's place in the roll.
    author: Players,
    /// How many others there were.
    others: u32,
    for_all: bool,
    /// Everybody needs it for its author's sum alone.
    counted: bool,
    bytes: u64,
    /// When it was first asked, as the newest frame stepped then.
    first: Frame,
    /// By every answer so far, and by the last one.
    sent: Players,
    needed: Players,
    /// Who needs it by what was near right after the step alone, if nothing is known of what was near before it. `needed` is just those then, and whoever needed it by what had been decided before ([`Sending::decided`]).
    by_after: Option<Players>,
    late: u32,
    latest: u64,
    /// Where it acted, if it says that itself: in the cells of what it is about.
    cells: Option<Box<[CellKey]>>,
    /// Whether it is an edit that was judged here by what was here for certain.
    judged: bool,
    /// Whether somebody else only moved themselves by it.
    moves_other: bool,
}

/// An action that names places, and whom and which cells it did concern.
#[derive(Clone, Debug)]
struct Named {
    chain: ChainId,
    seq: u64,
    needed: Players,
    cells: Box<[CellKey]>,
    /// [`Choice::moves_other`].
    moves_other: bool,
}

impl Choice {
    /// `was`: what was decided when this frame was last stepped, before the newest frame was `now`.
    fn after(&mut self, was: &Choice, now: Frame) {
        let more = self.needed & !was.sent;
        self.first = was.first;
        self.sent = was.sent | self.needed;
        self.late = was.late + more.count();
        self.latest = if more.is_empty() { was.latest } else { was.latest.max(now.0.saturating_sub(was.first.0)) };
    }
}

#[derive(Default)]
pub(super) struct Sending {
    of: BTreeMap<Frame, Vec<Choice>>,
    counts: SendCounts,
    /// Whom this player's own go to, as far as agreement hasn't been told ([`ReplicaImpl::acts_to_send`]).
    new: Vec<(Frame, ActAt, Players)>,
    /// Those that lack something here, by their stamps, also those of frames that aren't kept any more: as far back as
    /// anybody asks. By themselves, so that looking for them costs nothing as long as there are none.
    lacking: BTreeMap<Frame, Vec<(ActAt, Said)>>,
    /// Those that name places, for as long.
    named: BTreeMap<Frame, Vec<Named>>,
    /// The edits of frames that aren't kept any more, if they were judged here by what was here for certain: no word on how something was before one is lacking then, however late
    /// it comes ([`Self::stepped`]).
    judged: BTreeMap<Frame, Vec<ActAt>>,
}

impl Sending {
    /// The roll gave all places anew, so nobody can be told by an old one, not the author either. What was decided counts for
    /// everybody then, and as sent to nobody yet: they are sent an action more, and nobody lacks one.
    pub(super) fn places_anew(&mut self) {
        let all = self.of.values_mut().flatten();
        all.for_each(|c| (c.sent, c.needed, c.by_after, c.author) = (Players::NONE, Players::ALL, None, Players::NONE));
        self.named.values_mut().flatten().for_each(|n| n.needed = Players::ALL);
        self.new.iter_mut().for_each(|(_, _, who)| *who = Players::ALL);
    }

    /// Those among what is asked that concern whoever asks, by the last step of their frames here. `who`: their place in the roll.
    ///
    /// It reaches as far back as an answer can: that names nothing from before what is settled, and what is kept here ends
    /// [`MAX_ACT_FRAMES`] before the oldest state, which isn't later than that.
    ///
    /// **Not how somebody else moved themselves if it isn't known here where they were** (`l46-1157d`). They know that best themselves, and named it to whoever needs it. A visitor who had only just come and didn't have the body of one of
    /// the others said to another, whom it didn't fit with, that all of that one's movements concerned them. That was 25 s of them at once, and all of it was stepped again.
    fn needed_by(&self, who: Option<usize>, ask: &AskActs) -> BTreeSet<(ChainId, u64)> {
        if ask.from >= ask.to {
            return BTreeSet::new();
        }
        let concerns = |n: &&Named| match &ask.places {
            // Of how somebody else moved themselves, `ALL` only says that it isn't known here where they were.
            ActPlaces::Both { .. } if n.moves_other && n.needed == Players::ALL => false,
            ActPlaces::Both { .. } => who.is_some_and(|p| n.needed.has(p)),
            // They weren't there yet. What everybody needs they had to have all the same.
            ActPlaces::In(all) => {
                let covered = |c: &CellKey| all.iter().any(|l| l.covers(&Lack { cell: *c, within: false }));
                n.needed == Players::ALL || n.cells.iter().any(covered)
            }
        };
        let all = self.named.range(ask.from..ask.to).flat_map(|(_, all)| all);
        all.filter(concerns).map(|n| (n.chain, n.seq)).collect()
    }

    /// The actions of `who` stamped at `from` or later that lack something here, by their stamps. Not what moves a body of theirs that is nowhere any more. Somebody slow
    /// who came in moved the body of their last visit for a minute, and hundreds of that went to everybody as they left, one after the other. Each time all stepped a minute or two
    /// again, for nothing (case 46, `l46-1113b`).
    fn undone(&self, who: &MemberKey, from: Frame) -> Vec<(Frame, ActAt)> {
        let all = self.lacking.range(from..).flat_map(|(f, all)| all.iter().map(|of| (*f, of)));
        let all = all.filter(|(_, (_, said))| !said.takes_out && !said.of_gone_body).map(|(f, (at, _))| (f, *at));
        all.filter(|(_, at)| at.author == *who).collect()
    }

    /// What each of these is.
    fn undone_is(&self, who: &MemberKey, from: Frame) -> BTreeMap<ActAt, LeftIs> {
        let all = self.undone(who, from);
        all.into_iter().filter_map(|(f, at)| Some((at, self.said(f, &at)?.is))).collect()
    }

    /// What an entry of the step of `f` says that lacked something here or took something out.
    pub(super) fn said(&self, f: Frame, at: &ActAt) -> Option<&Said> {
        self.lacking.get(&f)?.iter().find(|(a, _)| a == at).map(|(_, said)| said)
    }

    /// Whether this entry was in the step of `f`, whatever came of it. Of a frame that isn't kept any more only an edit that was judged for certain counts as that, for
    /// [`JUDGED_FRAMES`]: nobody can say any more what another one lacked.
    pub(super) fn stepped(&self, f: Frame, at: &ActAt) -> bool {
        self.of.get(&f).is_some_and(|all| all.iter().any(|c| c.at == *at))
            || self.judged.get(&f).is_some_and(|all| all.contains(at))
    }

    pub(super) fn counts(&self) -> SendCounts {
        self.counts
    }

    fn decided(&mut self, f: Frame, mut all: Vec<Choice>, now: Frame) {
        // Stepped again though it was gone, it counts as it is now.
        self.judged.remove(&f);
        let was = self.of.get(&f);
        for c in &mut all {
            let before = was.and_then(|was| was.iter().find(|w| w.id == c.id));
            // The first step of a world that begins at `f`: it has no note of what was near before, but whoever was near then is known from the last time, unless that was such a step too. A copy doesn't know
            // of any last time, and leaves it to the line that takes it over.
            if let Some(w) = before.filter(|w| w.by_after.is_none())
                && let Some(after) = c.by_after.take()
            {
                c.needed = w.needed | after;
                // Whoever comes there later asks by place.
                if let Some(cells) = &mut c.cells {
                    let all: BTreeSet<CellKey> = cells.iter().chain(w.cells.iter().flatten()).copied().collect();
                    *cells = all.into_iter().collect();
                }
            }
            let new = c.needed & !before.map_or(Players::NONE, |w| w.sent) & !c.author;
            if c.own && !new.is_empty() {
                self.new.push((f, c.at, new));
            }
            match before {
                Some(w) => c.after(w, now),
                // Whom a copy named in between was never told to agreement.
                None => c.sent = c.needed,
            }
        }
        let lacking: Vec<(ActAt, Said)> = all.iter().filter_map(|c| Some((c.at, c.lacking.clone()?))).collect();
        if lacking.is_empty() {
            self.lacking.remove(&f);
        } else {
            self.lacking.insert(f, lacking);
        }
        let named = all.iter().filter_map(|c| {
            let cells = c.cells.clone()?;
            Some(Named { chain: c.at.chain, seq: c.at.seq, needed: c.needed, cells, moves_other: c.moves_other })
        });
        let named: Vec<Named> = named.collect();
        if named.is_empty() {
            self.named.remove(&f);
        } else {
            self.named.insert(f, named);
        }
        if all.is_empty() {
            self.of.remove(&f);
        } else {
            self.of.insert(f, all);
        }
    }

    /// What a copy decided of the frames it stepped beside, from `base` on. What was judged in them before is no longer known: the copy may have stepped them without it.
    pub(super) fn take_over(&mut self, base: Frame, copy: Sending, now: Frame) {
        drop(self.judged.split_off(&base));
        self.judged.extend(copy.judged);
        for (f, all) in copy.of {
            self.decided(f, all, now);
        }
    }

    /// Counts the frames before `oldest`, which are never stepped again.
    pub(super) fn trim(&mut self, oldest: Frame) {
        let past = Frame(oldest.0.saturating_sub(MAX_ACT_FRAMES));
        if self.lacking.first_key_value().is_some_and(|(f, _)| *f < past) {
            self.lacking = self.lacking.split_off(&past);
        }
        if self.named.first_key_value().is_some_and(|(f, _)| *f < past) {
            self.named = self.named.split_off(&past);
        }
        if self.of.first_key_value().is_none_or(|(f, _)| *f >= oldest) {
            return;
        }
        let kept = self.of.split_off(&oldest);
        let gone = std::mem::replace(&mut self.of, kept);
        for (f, all) in &gone {
            let judged: Vec<ActAt> = all.iter().filter(|c| c.judged).map(|c| c.at).collect();
            if !judged.is_empty() {
                self.judged.insert(*f, judged);
            }
        }
        let past = Frame(oldest.0.saturating_sub(JUDGED_FRAMES));
        if self.judged.first_key_value().is_some_and(|(f, _)| *f < past) {
            self.judged = self.judged.split_off(&past);
        }
        for c in gone.into_values().flatten() {
            let to = |p: Players| u64::from((p & !c.author).count().min(c.others));
            let n = &mut self.counts;
            n.acts += 1;
            n.for_all += u64::from(c.for_all);
            n.counted += u64::from(c.counted);
            n.went += u64::from(c.others);
            n.went_bytes += u64::from(c.others) * c.bytes;
            n.would += to(c.sent);
            n.would_bytes += to(c.sent) * c.bytes;
            n.needed += to(c.needed);
            n.late += u64::from(c.late);
            n.latest = n.latest.max(c.latest);
        }
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// Whom this machine's actions, and the others', would have gone to so far.
    pub fn send_counts(&self) -> SendCounts {
        self.telling.sending.counts()
    }

    /// The actions of `who` stamped at `from` or later that this machine can't work out, since something they are about isn't
    /// here: only those that not everybody is sent anyway.
    pub(super) fn acts_left_undone(&self, who: &MemberKey, from: Frame) -> Vec<(Frame, ActAt)> {
        self.telling.sending.undone(who, from)
    }

    /// The actions that concern `who` among those they ask about, whatever places they name.
    pub(super) fn acts_left_undone_are(&self, who: &MemberKey, from: Frame) -> BTreeMap<ActAt, LeftIs> {
        self.telling.sending.undone_is(who, from)
    }

    pub(super) fn acts_needed_by(&self, who: &MemberKey, ask: &AskActs) -> BTreeSet<(ChainId, u64)> {
        self.telling.sending.needed_by(self.telling.roll.place(who), ask)
    }

    /// Who needs which of this player's own actions, as far as that is new since the last call. What goes to everybody goes to members too of whom it isn't known here where they are.
    pub fn acts_to_send(&mut self) -> Vec<(ActAt, Vec<MemberKey>)> {
        let new = std::mem::take(&mut self.telling.sending.new);
        let roll = &self.telling.roll;
        let who = |all: Players| -> Vec<MemberKey> {
            let mut who: Vec<MemberKey> = all.places().filter_map(|p| roll.key(p)).collect();
            if all.places().any(|p| roll.key(p).is_none())
                && let Some(w) = self.world.pe_world()
            {
                who.extend(w.member_list().present.into_iter().filter(|m| roll.place(m).is_none()));
            }
            who
        };
        new.into_iter().map(|(_, at, all)| (at, who(all))).filter(|(_, who)| !who.is_empty()).collect()
    }

    /// After the step of `f`: whom its actions go to. Where nothing is known of what was near whom, as after a history that says nothing of it has taken this one's place, that is everybody:
    /// an action of which nobody says whom it goes to goes to nobody, none of the others asks for it, and no later frame would ever be signed there (case 44).
    ///
    /// Not the first step of a world that is stepped again from `f` on, if it had been decided before whom this one goes to (`l45-1243e`): a world has a note only of what its own steps led to. One action
    /// of each went to everybody that way, they stepped all since then once more for it, 485 s after a long return, and somebody was sent out meanwhile. Nor if nothing had been decided of it, as for whoever goes on in the
    /// others' world (`l45-1195b`): then it is whoever is near after the step. Only an edit can put something somewhere else in one step, so that somebody was near it only before, and everybody gets every edit
    /// ([`Act::is_for_all`]). What that doesn't see is an author who states for the first time in this very step where they are: [`Self::goes_to`] names everybody for what they did before that.
    pub(super) fn note_whom(&mut self, f: Frame, acts: &[Act]) {
        let t = &self.telling;
        let Some(world) = self.world.pe_world().filter(|w| t.on() && w.has_ranges()) else { return };
        if acts.is_empty() && !t.sending.of.contains_key(&f) && !t.sending.judged.contains_key(&f) {
            return;
        }
        let after = t.near(f.next());
        let near = t.near(f).zip(after);
        let present = near.map_or_else(|| world.presences(), |(_, after)| after.present.clone());
        let by = Signed { now: &present, roll: &t.roll, since: None };
        let now = self.reached.max(f);
        let choice = |act: &Act| {
            let some = near.and_then(|(before, after)| self.goes_to(world, act, before, after));
            let author = t.roll.place(&act.author).map_or(Players::NONE, Players::one);
            let by_after = after.filter(|_| near.is_none()).and_then(|after| self.goes_to(world, act, after, after));
            let needed = some.or(by_after).unwrap_or(Players::ALL);
            let cells = act.names.then(|| {
                let notes = [t.near(f), after];
                let of = |x| notes.into_iter().flatten().filter_map(move |n| n.cell(x));
                act.changed().flat_map(of).collect::<BTreeSet<_>>().into_iter().collect()
            });
            Choice {
                id: act.id,
                at: act.at(),
                own: Some(act.author) == t.me,
                lacking: act
                    .says
                    .clone()
                    .filter(|s| s.takes_out || act.about.as_ref().is_some_and(|a| !a.counts_everywhere))
                    .map(|s| Said { edit: near.and_then(|(b, a)| self.edit_lacks(f, act, b, a)), ..s }),
                counted: act.about.as_ref().is_some_and(|a| a.counts_everywhere),
                author,
                others: (by.everybody() & !author).count(),
                for_all: some.or(by_after).is_none(),
                bytes: act.bytes,
                first: now,
                sent: needed,
                needed,
                by_after,
                late: 0,
                latest: 0,
                cells,
                judged: act.is_judged_edit() && act.says.is_none(),
                moves_other: act.moves && Some(act.author) != t.me,
            }
        };
        let all: Vec<Choice> = acts.iter().map(choice).collect();
        self.telling.sending.decided(f, all, now);
    }

    /// What `act` of the step of `f` lacks here, if it is an edit without a verdict that acts where this machine's player is.
    fn edit_lacks(&self, f: Frame, act: &Act, before: &Near, after: &Near) -> Option<EditLacks> {
        let me = self.telling.me.filter(|_| act.lacks_verdict)?;
        let mine = |c: &CellKey| before.present.has(&me, c) || after.present.has(&me, c);
        let cells: BTreeSet<CellKey> = match act.names {
            true => act.cells.iter().copied().collect(),
            false => act.changed().flat_map(|x| [before, after].into_iter().filter_map(move |n| n.cell(x))).collect(),
        };
        let cells: Vec<CellKey> = cells.into_iter().filter(mine).collect();
        let takes: BTreeSet<ObjectId> = act.takes().collect();
        let mut lacks: Vec<ObjectId> = takes.iter().copied().filter(|x| before.cell(*x).is_none()).collect();
        if lacks.is_empty() {
            lacks.extend(takes);
        }
        (!cells.is_empty()).then_some(EditLacks { at: f, edit: act.id, lacks, cells })
    }

    /// The edits that this machine can't judge though they act where its player is, by their frames, as far as nobody has told all
    /// that they did ([`Self::answered`]). One that is no longer among them has a verdict here, or an answer, or didn't happen. As
    /// long as one is, that place can't settle here: what it lacks is looked for among everybody.
    pub fn edits_lacking(&self) -> Vec<EditLacks> {
        let answered: BTreeSet<ActAt> = self.answered().into_iter().map(|(_, act)| act).collect();
        let all = self.telling.sending.lacking.values().flatten().filter(|(at, _)| !answered.contains(at));
        all.filter_map(|(_, said)| said.edit.clone()).collect()
    }

    /// Who needs one of the things that `act` is about, or its author's body, when it came or right after it: somebody who comes in
    /// at that very frame was sent nothing of before it, and is told nothing of a thing that stands still. `None`: everybody, as
    /// for something that isn't here, or that groups others wherever they are. And as a domain gets a range, for all that somebody does before they
    /// have signed where they are: they may still act anywhere, and nobody will ask for a place again because of them ([`Trail::is_old`]).
    ///
    /// [`Trail::is_old`]: pe_seams::presence::Trail::is_old
    fn goes_to(&self, world: &World, act: &Act, before: &Near, after: &Near) -> Option<Players> {
        if before.present.range(&act.author).is_some_and(|r| r.is_everywhere()) {
            return None;
        }
        // Everybody works every edit out, wherever they are.
        if act.is_for_all() {
            return None;
        }
        let needs = |x| {
            let [was, is] = [before, after].map(|near| near.needs(x, &self.telling.roll, None));
            was.or(is).map(|who| who | is.unwrap_or(Players::NONE))
        };
        let mut out = None;
        // Whoever has only what it copies has to have it too: nobody else can tell what it made.
        for x in act.changed().chain(act.takes()) {
            if world.only_groups(x) {
                return None;
            }
            let who = needs(x)?;
            out = Some(out.unwrap_or(Players::NONE) | who);
        }
        let body = world.body_of(act.author).and_then(needs);
        out.map(|p| p | body.unwrap_or(Players::NONE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(id: u8, needed: &[usize]) -> Choice {
        let needed: Players = needed.iter().copied().collect();
        let chain = ChainId(Hash([9; 32]));
        Choice {
            id: EntryRef(Hash([id; 32])),
            at: ActAt { author: MemberKey([0; 32]), chain, seq: id.into() },
            own: id < 3,
            lacking: None,
            author: Players::one(0),
            others: 3,
            for_all: false,
            counted: false,
            bytes: 10,
            first: Frame(20),
            sent: needed,
            needed,
            by_after: None,
            late: 0,
            latest: 0,
            cells: None,
            judged: false,
            moves_other: false,
        }
    }

    /// (Case 44, @engine-architect) A box goes to whoever is near it, and what this player does to it as well. If nothing is known any more of what was near whom, that goes to everybody. Red with nobody
    /// named then, and with only those named of whom it is known where they are: it went to nobody, none of the others knew that they lacked anything, and nothing settled any more.
    #[test]
    fn what_nobody_can_say_whom_it_concerns_goes_to_everybody() {
        use pe_seams::test_util::TestKeys;
        use pe_seams::{Offset, Pos};

        let keys = TestKeys::new(5, 4);
        let [me, near, far, lost] = [0, 1, 2, 3].map(|n| keys.key(n));
        let mut r = joined::tests::two_boxes((16.3, 0.25), (18.3, 0.25));
        let at = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 0.25, 16.3])).expect("in range");
        let there = [(me, at(16.3)), (near, at(18.3)), (far, at(5_000.0))];
        pe_world::test_util::stand_at(r.world.world_mut(), 1, &there, Frame(5));
        // Of one of them nobody knows here where they are.
        [me, near, far, lost].into_iter().for_each(|m| r.world.world_mut().set_member(m, pe_world::perm::EDIT));
        r.tell_others(me, 60);
        (0..3).for_each(|_| _ = r.step(&[], true));
        let f = Frame(r.frame.0 - 1);
        assert!(r.telling.near(f).is_some() && r.telling.near(r.frame).is_some(), "it tests nothing");
        let act = |id: u8| Act {
            id: EntryRef(Hash([id; 32])),
            author: me,
            chain: ChainId(Hash([9; 32])),
            seq: id.into(),
            about: Some(About { named: [joined::tests::BOX].into(), ..About::default() }),
            made: Vec::new(),
            says: None,
            applied: true,
            by_hand: true,
            names: true,
            cells: Vec::new(),
            judged: false,
            lacks_verdict: false,
            is_edit: false,
            moves: false,
            bytes: 10,
        };
        let goes = |r: &mut ReplicaImpl<crate::PeWorld>, id: u8, is_edit| -> Vec<(u64, BTreeSet<MemberKey>)> {
            r.note_whom(f, &[Act { is_edit, ..act(id) }]);
            r.acts_to_send().into_iter().map(|(at, who)| (at.seq, who.into_iter().collect())).collect()
        };
        assert_eq!(goes(&mut r, 1, false), [(1, [near].into())]);
        // A world that begins with this step has only the note of what came of it: whoever it goes to stays the same, and one that nobody had decided of before goes to whoever is near then.
        r.telling.near.remove(&f);
        assert_eq!(goes(&mut r, 1, false), []);
        assert_eq!(goes(&mut r, 2, false), [(2, [near].into())]);
        // Whoever comes to that place later asks for what was done there, and is told of it too.
        let there = r.telling.near(f.next()).and_then(|n| n.cell(joined::tests::BOX)).expect("it lies somewhere");
        let places = ActPlaces::In(vec![Lack { cell: there, within: false }]);
        let ask = AskActs { nr: 0, from: f, to: f.next(), places };
        assert_eq!(r.telling.sending.needed_by(None, &ask), [(ChainId(Hash([9; 32])), 2)].into());
        // An edit may have put it there from somewhere else, and somebody there still has it (@chunks-reviewer).
        assert_eq!(goes(&mut r, 4, true), [(4, [near, far, lost].into())]);
        r.telling.near.clear();
        assert_eq!(goes(&mut r, 3, false), [(3, [near, far, lost].into())]);
    }

    /// (Case 46, `l46-1113b`) Somebody moves the body and a hand of theirs that are gone everywhere, and grabs a thing that isn't here. Only the grab is said to the others once they are
    /// gone: the thing may lie where somebody else is. Red with all three. Then they have come in, but this machine couldn't tell where, and didn't make their body. Somebody else may have
    /// it (@chunks-reviewer), so what moves that one and its hand is said too. Red with nothing said of any body that isn't here.
    #[test]
    fn what_somebody_did_with_a_body_that_is_gone_is_left_to_nobody() {
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        use pe_seams::{Offset, Pos};
        use pe_world::Input;

        let keys = TestKeys::new(5, 2);
        let [me, other] = [0, 1].map(|n| keys.key(n));
        let mut r = joined::tests::two_boxes((16.3, 0.25), (18.3, 0.25));
        let at = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 0.25, 16.3])).expect("in range");
        pe_world::test_util::stand_at(r.world.world_mut(), 1, &[(me, at(16.3)), (other, at(18.3))], Frame(5));
        [me, other].into_iter().for_each(|m| r.world.world_mut().set_member(m, pe_world::perm::EDIT));
        r.tell_others(me, 60);
        (0..3).for_each(|_| _ = r.step(&[], true));
        let (mut by, gone) = (EntryBuilder::new(&keys, 1), ObjectId::from_u128(0xdead));
        let line = by.clone().next(Class::Input, Frame(0), Bytes::new()).entry.line;
        let mut left = |r: &mut ReplicaImpl<crate::PeWorld>, does: &[Input]| -> Vec<usize> {
            let f = r.frame;
            let all: Vec<SignedEntry> =
                does.iter().map(|i| by.next(Class::Input, f, Bytes::from(i.encode()))).collect();
            r.step(&all.iter().collect::<Vec<_>>(), true);
            assert_eq!(r.telling.sending.lacking.get(&f).map(Vec::len), Some(does.len()), "it tests nothing");
            let left: BTreeSet<u64> = r.acts_left_undone(&other, f).iter().map(|(_, at)| at.seq).collect();
            (0..all.len()).filter(|n| left.contains(&all[*n].entry.seq)).collect()
        };
        let old = [
            Input::Away { body: gone },
            Input::HandMode { hand: gone, mode: 0 },
            Input::Grab { object: gone, hand: None },
        ];
        assert_eq!(left(&mut r, &old), [2], "they have none");
        let (body, came) = (ObjectId::from_u128(0xbeef), Frame(4));
        pe_world::test_util::came_in(r.world.world_mut(), other, body, came);
        let hand = ObjectId::hand(line, other, 1, came);
        let new = [Input::Away { body }, Input::HandMode { hand, mode: 0 }];
        assert_eq!(left(&mut r, &[&old[..], &new[..]].concat()), [2, 3, 4], "another one than that");
    }

    /// (Case 45, `l45-1123a`; @engine-architect) Somebody takes hold of a box, carries it a metre on and leaves. One player had all of it. The one who has to say what they left lacked their hand, and says all of
    /// it: whoever gets only that they took hold of it has the box elsewhere. Then the box lies in the same place for whoever got that. If they only moved, nothing is said. Red without a look at what they took
    /// along.
    #[test]
    fn what_somebody_carried_who_is_gone_lies_in_the_same_place_for_whoever_is_told_of_it() {
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        use pe_seams::{Offset, Pos};
        use pe_world::components::Hand;
        use pe_world::{GENESIS, HandPose, Input};

        let keys = TestKeys::new(5, 2);
        let [me, other] = [0, 1].map(|n| keys.key(n));
        let at = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 0.25, 16.3])).expect("in range");
        let above = |x: f64, y: f64| at(x).checked_add(Offset([0.0, y, 0.0])).expect("in range");
        let (hand, body) = (ObjectId::from_u128(0xbeef), ObjectId::from_u128(0xb0d));
        // A little above the box.
        let there = [0, 1].map(|n| {
            let centres = pe_seams::presence::Centres::of(at(16.3 + 2.0 * n as f64), pe_seams::presence::ORDINARY);
            let stands = Input::Present { centres: centres.expect("a place"), jumps: false, angle: None };
            EntryBuilder::new(&keys, n).next(Class::Input, Frame(0), Bytes::from(stands.encode()))
        });
        let made = |with_hand: bool| {
            let mut r = joined::tests::boxes_and((16.3, 0.25), (18.3, 0.25), &[], &there, |w| {
                if with_hand {
                    w.create(body, None, other, GENESIS).expect("made");
                    w.insert(body, pe_sim::Transform::at(at(18.3))).expect("placed");
                    w.create(hand, None, other, GENESIS).expect("made");
                    w.insert(hand, pe_sim::Transform::at(above(18.3, 0.35))).expect("placed");
                    w.insert(hand, Hand { owner: other, strength: 10_000.0, ..Hand::default() })
                        .expect("a strong hand");
                }
            });
            let w = r.world.world_mut();
            pe_world::test_util::stand_at(w, 1, &[(me, at(16.3)), (other, at(18.3))], Frame(5));
            [me, other].into_iter().for_each(|m| w.set_member(m, pe_world::perm::EDIT));
            // Theirs since the start, so none counts as gone.
            pe_world::test_util::came_in(w, other, body, Frame(0));
            r.tell_others(me, 60);
            (0..3).for_each(|_| _ = r.step(&[], true));
            r
        };
        let start = made(true).frame;
        let grab = Input::Grab { object: joined::tests::BOX, hand: Some(hand) };
        for carries in [true, false] {
            let mut by = EntryBuilder::new(&keys, 1);
            let mut all: Vec<SignedEntry> = Vec::new();
            for n in 0..20u64 {
                let f = Frame(start.0 + n);
                if carries && n == 2 {
                    all.push(by.next(Class::Input, f, Bytes::from(grab.encode())));
                }
                // Without the box it goes over it.
                let pos = above(18.3 + 0.05 * n as f64, if carries { 0.35 } else { 2.0 });
                let pose = HandPose { pos, rot: [0.0, 0.0, 0.0, 1.0], grip: 1.0, engaged: true, fingers: None };
                let moves = Input::Hand { hand, poses: vec![pose], hold: 0 };
                all.push(by.next(Class::Input, f, Bytes::from(moves.encode())));
            }
            let leaves = by.next(Class::Protocol, Frame(start.0 + 20), Bytes::from_static(pe_seams::LEAVE));
            // Everybody has that they leave.
            let run = |r: &mut ReplicaImpl<crate::PeWorld>, has: &dyn Fn(&SignedEntry) -> bool| {
                let mut held = false;
                for f in start.0..start.0 + 60 {
                    let here = all.iter().filter(|e| has(e)).chain([&leaves]).filter(|e| e.entry.stamp.0 == f);
                    r.step(&here.collect::<Vec<_>>(), true);
                    if f == start.0 + 3 {
                        let holds = |(x, c): (ObjectId, pe_world::Claim)| (x, c.hand) == (joined::tests::BOX, hand);
                        held |= r.world.world_mut().claims().any(holds);
                    }
                }
                (held, r.world.world_mut().store().world_transform(joined::tests::BOX).expect("the box").pos)
            };
            let (held, truth) = run(&mut made(true), &|_| true);
            assert_eq!(held, carries, "they hold it: else it tests nothing");
            let moved = (truth - at(18.3)).0[0].abs();
            assert_eq!(moved > 0.5, carries, "it moved by {moved}");
            let mut lacks = made(false);
            run(&mut lacks, &|_| true);
            let mut left = lacks.acts_left_undone(&other, Frame(0));
            assert_eq!(left.len(), all.len(), "it tests nothing");
            let is = lacks.acts_left_undone_are(&other, Frame(0));
            crate::lacks::without_their_moves(&mut left, &is, Frame(u64::MAX));
            let said: BTreeSet<u64> = left.iter().map(|(_, a)| a.seq).collect();
            assert_eq!(said.is_empty(), !carries);
            let (_, told) = run(&mut made(true), &|e| said.contains(&e.entry.seq));
            if carries {
                assert_eq!(told, truth);
            }
        }
    }

    /// Asked again, an action goes to whoever is new, and nobody is taken back. What is counted is what became of it in the end.
    #[test]
    fn an_action_goes_to_whoever_a_later_answer_names_and_is_counted_once() {
        let mut s = Sending::default();
        s.decided(Frame(10), vec![choice(1, &[0, 1]), choice(2, &[0])], Frame(20));
        s.decided(Frame(10), vec![choice(1, &[0, 2]), choice(2, &[0]), choice(3, &[0, 3])], Frame(26));
        // Of this player's own, whoever is new each time; the second is nobody else's business, and the third isn't theirs.
        let new =
            std::mem::take(&mut s.new).into_iter().map(|(f, at, who)| (f.0, at.seq, who.places().collect::<Vec<_>>()));
        assert_eq!(new.collect::<Vec<_>>(), [(10, 1, vec![1]), (10, 1, vec![2])]);
        s.decided(Frame(11), vec![Choice { for_all: true, counted: true, ..choice(4, &[0, 1, 2, 3, 9]) }], Frame(20));
        s.trim(Frame(10));
        assert_eq!(s.counts(), SendCounts::default(), "it may be stepped again");
        s.trim(Frame(12));
        // The first to 1 and later 2, the second to nobody, the third to 3, the last to all three.
        let want = SendCounts {
            acts: 4,
            for_all: 1,
            counted: 1,
            went: 12,
            went_bytes: 120,
            would: 6,
            would_bytes: 60,
            needed: 5,
            late: 1,
            latest: 6,
        };
        assert_eq!(s.counts(), want);
        s.trim(Frame(99));
        assert_eq!(s.counts(), want);
    }

    /// What somebody did to things that aren't here is known by its author and frame, also once the frame is past; what is worked
    /// out here after all isn't among it. This player's own are: they may have moved something here that they don't have.
    #[test]
    fn what_lacks_something_here_is_kept_in_mind() {
        let mut s = Sending::default();
        let who = MemberKey([0; 32]);
        let lacks = |id| Choice {
            lacking: Some(Said {
                payload: Bytes::new(),
                takes_out: false,
                by_old: false,
                of_gone_body: false,
                is: LeftIs::default(),
                edit: None,
            }),
            ..choice(id, &[0])
        };
        let left =
            |s: &Sending, from| s.undone(&who, Frame(from)).iter().map(|(f, at)| (f.0, at.seq)).collect::<Vec<_>>();
        s.decided(Frame(10), vec![lacks(3), choice(4, &[0]), lacks(1)], Frame(20));
        s.decided(Frame(12), vec![lacks(5), lacks(6)], Frame(20));
        s.decided(Frame(12), vec![lacks(5), choice(6, &[0])], Frame(21));
        assert_eq!(left(&s, 0), [(10, 3), (10, 1), (12, 5)]);
        assert!(s.said(Frame(10), &choice(3, &[]).at).is_some() && s.said(Frame(10), &choice(4, &[]).at).is_none());
        s.trim(Frame(11));
        assert_eq!(left(&s, 0), [(10, 3), (10, 1), (12, 5)]);
        assert_eq!((left(&s, 11), left(&s, 13)), (vec![(12, 5)], Vec::new()));
        assert!(s.undone(&MemberKey([1; 32]), Frame(0)).is_empty(), "somebody else's");
        // Only as far back as anybody asks.
        s.trim(Frame(MAX_ACT_FRAMES + 10));
        assert_eq!(left(&s, 0), [(10, 3), (10, 1), (12, 5)]);
        s.trim(Frame(MAX_ACT_FRAMES + 11));
        assert_eq!(left(&s, 0), [(12, 5)]);
    }

    /// Of a frame that isn't kept any more only an edit that was judged here for certain is still known to have been in it, for ten minutes. Red with all of them let go of together with
    /// their frame, and with one that lacked something counting, too.
    #[test]
    fn which_edits_were_judged_is_known_after_their_frame_is_gone() {
        let known = |s: &Sending| [(10, 1), (10, 2), (12, 3)].map(|(f, id)| s.stepped(Frame(f), &choice(id, &[]).at));
        let judged = Choice { judged: true, ..choice(1, &[0]) };
        let both = || {
            let mut s = Sending::default();
            s.decided(Frame(10), vec![judged.clone(), choice(2, &[0])], Frame(20));
            s.decided(Frame(12), vec![Choice { judged: true, ..choice(3, &[0]) }], Frame(20));
            s
        };
        let mut s = both();
        assert_eq!(known(&s), [true; 3]);
        // The first frame is stepped again without it.
        s.decided(Frame(10), vec![choice(2, &[0])], Frame(21));
        assert_eq!(known(&s), [false, true, true]);
        s.decided(Frame(10), vec![judged.clone(), choice(2, &[0])], Frame(22));
        s.trim(Frame(12));
        assert_eq!(known(&s), [true, false, true]);
        // A frame that was gone already is stepped again without it: by this line itself, and by a copy.
        let gone = || {
            let mut s = both();
            s.trim(Frame(13));
            s
        };
        let mut again = gone();
        assert_eq!(known(&again), [true, false, true]);
        again.decided(Frame(10), vec![], Frame(30));
        assert_eq!(known(&again), [false, false, true]);
        for (base, want) in [(13, [true, false, true]), (11, [true, false, false]), (10, [false; 3])] {
            let mut again = gone();
            again.take_over(Frame(base), Sending::default(), Frame(30));
            assert_eq!(known(&again), want, "from {base} on");
        }
        s.decided(Frame(JUDGED_FRAMES), vec![choice(4, &[0])], Frame(JUDGED_FRAMES));
        s.trim(Frame(JUDGED_FRAMES + 11));
        assert_eq!(known(&s), [false, false, true]);
    }

    /// A copy steps a frame twice before the main line has it, and names another the second time. The first one was never told to
    /// agreement: named again later, they are sent it.
    #[test]
    fn whom_only_a_copy_named_in_passing_is_still_to_be_sent_it() {
        let (mut copy, mut s) = (Sending::default(), Sending::default());
        copy.decided(Frame(10), vec![choice(1, &[0, 1])], Frame(20));
        copy.decided(Frame(10), vec![choice(1, &[0, 2])], Frame(21));
        s.take_over(Frame(10), copy, Frame(22));
        s.decided(Frame(10), vec![choice(1, &[0, 1, 2])], Frame(23));
        let new = s.new.iter().map(|(_, at, who)| (at.seq, who.places().collect::<Vec<_>>())).collect::<Vec<_>>();
        assert_eq!(new, [(1, vec![2]), (1, vec![1])]);
    }

    /// (`l45-1243e`) A copy begins at frame 10 after a return: of that step it knows only who is near after it. The live line knows who was near before, so the action goes to those two and to nobody else.
    /// So it does if the copy stepped it twice, and if the live line steps it again itself. If nobody had decided of it before, it goes to whoever is near after it, and nobody is sent it twice. Red with all sent it, and
    /// with whoever was near before left out. Whoever comes later to the place where it acted is told of it as well, by where that was before the step and by where it is after it. Red with only one of the
    /// two kept.
    #[test]
    fn the_first_step_of_a_world_goes_to_whoever_was_near_before_or_is_after_it() {
        let cell = |x| CellKey { level: -5, c: [x, 0, 0] };
        let first = |after: &[usize]| Choice {
            needed: after.iter().copied().collect(),
            sent: after.iter().copied().collect(),
            by_after: Some(after.iter().copied().collect()),
            cells: Some([cell(2)].into()),
            ..choice(1, &[])
        };
        let known = |needed: &[usize]| Choice { cells: Some([cell(1)].into()), ..choice(1, needed) };
        // In which of these two places somebody who comes later is told of it.
        let told = |s: &Sending| {
            [1, 2].map(|x| {
                let places = ActPlaces::In(vec![Lack { cell: cell(x), within: false }]);
                !s.needed_by(None, &AskActs { nr: 0, from: Frame(10), to: Frame(11), places }).is_empty()
            })
        };
        let new = |s: &mut Sending| -> Vec<Players> { std::mem::take(&mut s.new).into_iter().map(|n| n.2).collect() };
        let of = |s: &Sending| s.of[&Frame(10)][0].needed;
        let to = |who: &[usize]| -> Players { who.iter().copied().collect() };
        for (copied, twice) in [(true, false), (true, true), (false, false), (false, true)] {
            let mut s = Sending::default();
            s.decided(Frame(10), vec![known(&[0, 1])], Frame(20));
            assert_eq!(new(&mut s), [to(&[1])]);
            let mut copy = Sending::default();
            for _ in 0..1 + usize::from(twice) {
                let line = if copied { &mut copy } else { &mut s };
                line.decided(Frame(10), vec![first(&[0, 2])], Frame(30));
            }
            if copied {
                s.take_over(Frame(10), copy, Frame(31));
            }
            assert_eq!((new(&mut s), of(&s)), (vec![to(&[2])], to(&[0, 1, 2])), "by a copy: {copied}, twice: {twice}");
            assert_eq!(told(&s), [true, true], "by a copy: {copied}, twice: {twice}");
        }

        // The line that takes the copy over has no decision either.
        for twice in [false, true] {
            let (mut s, mut copy) = (Sending::default(), Sending::default());
            for _ in 0..1 + usize::from(twice) {
                copy.decided(Frame(10), vec![first(&[0, 2])], Frame(30));
            }
            s.take_over(Frame(10), copy, Frame(31));
            assert_eq!((new(&mut s), of(&s)), (vec![to(&[2])], to(&[0, 2])), "twice: {twice}");
            assert_eq!(told(&s), [false, true], "twice: {twice}");
        }

        let mut s = Sending::default();
        s.decided(Frame(10), vec![first(&[0, 2])], Frame(20));
        assert_eq!(new(&mut s), [to(&[2])]);
        s.decided(Frame(10), vec![first(&[0, 2])], Frame(21));
        s.decided(Frame(10), vec![known(&[0, 3])], Frame(22));
        assert_eq!((new(&mut s), of(&s), told(&s)), (vec![to(&[3])], to(&[0, 3]), [true, false]));
    }

    /// A copy gives all places anew after it decided whom its actions concern: whose places those were nobody knows, so the live line
    /// names them to everybody, and also its own from before the copy began. Red with what a copy decided counting for nobody.
    #[test]
    fn what_a_copy_decided_by_old_places_is_named_to_everybody() {
        let names = |id, needed: &[usize]| Choice { cells: Some(Box::default()), ..choice(id, needed) };
        let (mut copy, mut s) = (Sending::default(), Sending::default());
        s.decided(Frame(8), vec![names(1, &[0, 1])], Frame(20));
        s.decided(Frame(10), vec![names(2, &[0, 1])], Frame(20));
        s.new.clear();
        copy.decided(Frame(10), vec![names(2, &[0, 2])], Frame(21));
        copy.places_anew();
        s.places_anew();
        s.take_over(Frame(10), copy, Frame(22));
        assert_eq!(s.new, [(Frame(10), choice(2, &[]).at, Players::ALL)]);
        let ask = AskActs { nr: 0, from: Frame(0), to: Frame(99), places: ActPlaces::Both { wide: false } };
        for who in [0, 1, 2, 63] {
            let of = s.needed_by(Some(who), &ask).into_iter().map(|(_, seq)| seq);
            assert_eq!(of.collect::<Vec<_>>(), [1, 2], "{who}");
        }
        // The next step of a frame knows the new places.
        s.decided(Frame(8), vec![names(1, &[0, 3])], Frame(23));
        assert_eq!(s.new[1..], [(Frame(8), choice(1, &[]).at, Players::one(3))]);
    }

    /// (`l46-1157d`) Where somebody was isn't known here, so what they did may concern anybody. Of how they only moved themselves that isn't said to somebody who asks because the two don't fit: its author named it to whoever
    /// needs it. If it is known whom it concerned, or they did something else, it is. Whoever wasn't there yet is told by the places as ever. Red with all of it said.
    #[test]
    fn how_somebody_moved_whose_place_isn_t_known_here_is_theirs_to_say() {
        let cell = CellKey { level: -5, c: [1, 0, 0] };
        let of = |id, needed: Players, moves_other| Choice {
            cells: Some([cell].into()),
            needed,
            sent: needed,
            moves_other,
            ..choice(id, &[])
        };
        let mut s = Sending::default();
        let known: Players = [0, 1].into_iter().collect();
        let all = vec![of(3, Players::ALL, true), of(4, known, true), of(5, Players::ALL, false)];
        s.decided(Frame(10), all, Frame(20));
        let says = |who, places| {
            let ask = AskActs { nr: 0, from: Frame(0), to: Frame(99), places };
            s.needed_by(Some(who), &ask).into_iter().map(|(_, seq)| seq).collect::<Vec<_>>()
        };
        let both = || ActPlaces::Both { wide: false };
        assert_eq!([1, 2].map(|who| says(who, both())), [vec![4, 5], vec![5]]);
        assert_eq!(says(2, ActPlaces::In(vec![Lack { cell, within: false }])), [3, 4, 5]);
    }

    /// What names places concerns whoever needs it by the last step of its frame, and whoever has a cell in which it acted, for as
    /// long as anybody can ask. Red with the first answer kept, and with it let go of together with its frame.
    #[test]
    fn whom_an_action_that_names_places_did_concern_is_kept_in_mind() {
        let cell = |x| CellKey { level: -5, c: [x, 0, 0] };
        let names = |id, needed: &[usize], x: i128| {
            let cells: Box<[CellKey]> = [cell(x)].into();
            Choice { cells: Some(cells), ..choice(id, needed) }
        };
        let ask = |from, to, places| AskActs { nr: 0, from: Frame(from), to: Frame(to), places };
        let both = |from, to| ask(from, to, ActPlaces::Both { wide: false });
        let of =
            |s: &Sending, who, ask: &AskActs| s.needed_by(who, ask).into_iter().map(|(_, seq)| seq).collect::<Vec<_>>();
        let mut s = Sending::default();
        let everybody = Choice { needed: Players::ALL, sent: Players::ALL, ..names(6, &[], 9) };
        s.decided(Frame(10), vec![names(3, &[0, 1], 1), choice(4, &[0, 1]), everybody], Frame(20));
        s.decided(Frame(12), vec![names(5, &[0, 2], 2)], Frame(20));
        assert_eq!((of(&s, Some(1), &both(0, 99)), of(&s, Some(2), &both(0, 99))), (vec![3, 6], vec![5, 6]));
        assert_eq!((of(&s, Some(2), &both(11, 99)), of(&s, Some(2), &both(0, 12))), (vec![5], vec![6]));
        assert!(of(&s, None, &both(0, 99)).is_empty() && of(&s, Some(1), &both(99, 0)).is_empty());
        let there = |x| ActPlaces::In(vec![Lack { cell: cell(x), within: false }]);
        assert_eq!(of(&s, Some(1), &ask(0, 99, there(2))), [5, 6], "whoever wasn't there yet goes by the cells");
        // Stepped again, the first one concerns another.
        s.decided(Frame(10), vec![names(3, &[0, 2], 7)], Frame(21));
        assert!(of(&s, Some(1), &both(0, 99)).is_empty());
        assert_eq!(of(&s, Some(2), &both(0, 99)), [3, 5]);
        s.trim(Frame(MAX_ACT_FRAMES + 10));
        assert_eq!(of(&s, Some(2), &both(0, 99)), [3, 5]);
        s.trim(Frame(MAX_ACT_FRAMES + 11));
        assert_eq!(of(&s, Some(2), &both(0, 99)), [5]);
        assert!(of(&s, Some(1), &both(0, 99)).is_empty());
        s.places_anew();
        assert_eq!(of(&s, Some(1), &both(0, 99)), [5], "whose places they were nobody knows any more");
    }
}
