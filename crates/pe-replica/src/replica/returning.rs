//! (Regions, step 4) A replica's side of [`pe_seams::returning`]: its notes and history as they go to others ([`super::noted`],
//! [`super::past`]), the small world on a thread of its own ([`super::again`]), and the result in the running world ([`super::joined`]).

use pe_core::coords::{CellKey, cell_size};
use pe_physics::GroupedImage;
use pe_seams::noted::{Boxes, Boxing, Change, Made, Noted, Span};
use pe_seams::presence::{Centres, Presences, Range, Reach, SMALL, Trail, Zone};
use pe_seams::returning::{
    Begins, Cube, Failed, GivesNoted, GivesPast, LeavesOut, Left, LeftOut, Newest, NotThere, Own, Ran, Reached,
    Returns, StillOpen, ToWorkOut, Together, Version, WorksOut,
};
use pe_world::World;
use pe_world::here::{CellState, Known};

use super::again::{About, Again, Begun, Failed as Why, Past, Seed};
use super::by_group::groups_of;
use super::cells::{Arrival, things_of};
use super::joined::{Joined, Joins};
use super::notes::Awake;
use super::past::PastPart;
use super::*;

fn why(e: Why) -> Failed {
    match e {
        Why::NoState => Failed::NoState,
        Why::Scripts => Failed::Scripts,
        Why::Open => Failed::Open,
        Why::Refused | Why::Stuck | Why::Lacks | Why::Meets => Failed::Refused,
    }
}

/// `r` as what puts two sides together.
pub(super) fn of<W: WorldModel<Saved = World> + Clone + 'static>(r: &mut ReplicaImpl<W>) -> &mut dyn Returns {
    r
}

/// A small world, or what it takes to make one.
struct Small<W: WorldModel> {
    seed: Seed<W>,
    own: Past,
    /// What came of the other side's, and what is to be worked out, until it begins.
    theirs: Past,
    what: Option<ToWorkOut>,
    until: Frame,
    me: MemberKey,
    /// As the two parted.
    shared: Option<World>,
    /// What the other side noted, and what guests made on both, for the time before.
    noted: Arc<Noted>,
    made: BTreeMap<Frame, Vec<Made>>,
    /// Both sides' history is one: what it is without some edits is worked out ([`ToWorkOut::without`]).
    one_history: bool,
    apart: Frame,
    /// The places that a side was asked for, since nobody had them as they were to begin.
    asked: BTreeSet<CellKey>,
    /// [`ToWorkOut::for_all`]
    for_all: BTreeSet<CellKey>,
    /// Those of them that nobody there had either ([`WorksOut::nobody_had`]).
    nobody_had: BTreeSet<CellKey>,
    /// [`Ran::CantBegin`].
    cant_begin: BTreeSet<CellKey>,
    again: Option<Again<W>>,
}

/// What lies in `cells` in this state, and what of `was` is gone.
fn version(f: Frame, (world, key): (&World, &Keyframe), cells: &[CellKey], was: Option<&World>) -> Option<Version> {
    let of: Vec<Cube> = cells.iter().map(|c| (*c, false)).collect();
    let there = things_of(f, Some(world), key, world.things_in(&of))?;
    let gone = was.map(|w| w.things_in(&of)).unwrap_or_default().into_iter().filter(|x| !world.store().exists(*x));
    let image: Arc<dyn std::any::Any + Send + Sync> = Arc::new(Keyframe::Grouped(there.image));
    let state = StateToSave { world: there.world.snapshot(f), physics: Some(image) };
    Some(Version { state, removed: gone.collect() })
}

impl<W: WorldModel<Saved = World> + Clone> Small<W> {
    fn new(seed: Seed<W>, own: Past, what: ToWorkOut) -> Small<W> {
        let shared = own.states.range(..=what.apart).next_back().map(|(_, (w, _))| w.clone());
        let (until, me) = (what.until, what.me);
        let own = Past { newest: what.newest.clone(), ..own };
        let (theirs, noted, made) = Default::default();
        let (one_history, apart) = (!what.without.is_empty(), what.apart);
        let for_all = what.for_all.clone();
        let (what, asked, nobody_had, again) = (Some(what), BTreeSet::new(), BTreeSet::new(), None);
        let cant_begin = BTreeSet::new();
        Small {
            seed,
            own,
            theirs,
            what,
            until,
            me,
            shared,
            noted,
            made,
            one_history,
            apart,
            asked,
            for_all,
            nobody_had,
            cant_begin,
            again,
        }
    }

    /// Makes it, if it isn't there yet. If not all that it begins with is here: the places that are to be asked for, by side. In a world with every place, what this player
    /// has of one may be a copy, and somebody else of their side was in it last (536 part 7). And of the other side's history nothing may be here yet that has a place as they had it (701, case 4): it was given up
    /// for that each time, with the same outcome. Whoever isn't there any more can't say. Then what went to such a place waits in it, as in one that
    /// nobody has.
    fn begin(&mut self) -> Result<[BTreeMap<CellKey, Frame>; 2], Failed> {
        if let Some(w) = self.what.clone() {
            let mut theirs = self.theirs.clone();
            if !w.without.is_empty() {
                // Both sides' history is this machine's own.
                theirs = self.own.clone();
            }
            if theirs.states.is_empty() {
                // Nobody has any of it, or no cell is worked out. Up to the parting both had the same. With a place that only gets its real
                // state there is no other side at all.
                let shared = |f: &Frame| *f <= w.apart || !w.copies.is_empty();
                let shared = self.own.states.iter().filter(|(f, _)| shared(f)).map(|(f, s)| (*f, s.clone()));
                theirs.states = shared.collect();
            }
            // Whatever else is worked out has no plan that could leave a place to somebody.
            let is_return = w.copies.is_empty() && w.without.is_empty() && !w.anew;
            let stops = w.stops_open_for.filter(|_| is_return);
            let copies = w.copies.into_iter().map(|c| c.0.downcast::<Arrival>()).collect::<Result<Vec<_>, _>>();
            let about =
                About::new(w.apart, w.cells, w.right, w.entries).with_copies(copies.map_err(|_| Failed::Refused)?);
            let of = |b: &Begins| match b {
                Begins::Of(side) => Begun::Of(*side),
                Begins::Empty => Begun::Empty,
                Begins::Any => Begun::Any,
            };
            // Of a place that is only put right, or goes on without an edit, there is no other side, and what a side has alone nobody else can give.
            let asks = about.copies.is_empty() && w.without.is_empty() && !w.own_only;
            let about = about.without(w.without);
            let about = if w.own_only { about.own_only() } else { about };
            let mut begun: BTreeMap<CellKey, Begun> = w.begun.iter().map(|(c, b)| (*c, of(b))).collect();
            let mut made = loop {
                let past = [self.own.clone(), theirs.clone()];
                match self.seed.begin_or_lack(about.clone().with_begun(begun.clone()), past) {
                    Ok(again) => break again,
                    Err((Why::Lacks, places)) if asks => {
                        let mut new = places.clone();
                        new.iter_mut().for_each(|of| of.retain(|c, _| !self.asked.contains(c)));
                        if new.iter().any(|of| !of.is_empty()) {
                            self.asked.extend(new.iter().flat_map(BTreeMap::keys));
                            return Ok(new);
                        }
                        let places: BTreeSet<CellKey> = places.into_iter().flat_map(BTreeMap::into_keys).collect();
                        self.nobody_had.extend(&places);
                        begun.extend(places.into_iter().map(|c| (c, Begun::Any)));
                    }
                    Err((Why::Lacks, places)) => {
                        if w.own_only {
                            self.cant_begin = places.into_iter().flat_map(BTreeMap::into_keys).collect();
                        }
                        return Err(Failed::NoState);
                    }
                    Err((e, _)) => return Err(why(e)),
                }
            };
            if is_return && !made.guesses().is_empty() {
                self.cant_begin = made.guesses().clone();
                return Err(Failed::Open);
            }
            made.stops_when_open_for(stops);
            (self.what, self.theirs) = (None, Past::default());
            (self.noted, self.made) = (w.theirs, w.made.clone());
            self.again.insert(made).counts_for(w.me, w.made);
        }
        Ok(Default::default())
    }
}

impl<W: WorldModel<Saved = World> + Clone + 'static> WorksOut for Small<W> {
    fn give(&mut self, side: usize, bytes: Option<&[u8]>) -> Result<(), Failed> {
        let refused = |_| Failed::Refused;
        let part = bytes.map(|b| PastPart::from_bytes(b, &self.own)).transpose().map_err(refused)?;
        match (&mut self.again, part) {
            (Some(again), part) if self.one_history => {
                let same = bytes.map(|b| PastPart::from_bytes(b, &self.own)).transpose().map_err(refused)?;
                again.give(0, part).and_then(|()| again.give(1, same)).map_err(refused)
            }
            (Some(again), part) => again.give(side, part).map_err(refused),
            (None, Some(part)) if side == 1 => self.theirs.add(part, &self.own).map_err(refused),
            (None, Some(part)) => {
                let like = self.own.clone();
                self.own.add(part, &like).map_err(refused)
            }
            (None, None) => Ok(()),
        }
    }

    fn run(&mut self, frames: u64) -> Result<Ran, Failed> {
        let (until, one_history) = (self.until, self.one_history);
        let lacks = match self.begin() {
            Err(_) if !self.cant_begin.is_empty() => {
                return Ok(Ran::CantBegin(std::mem::take(&mut self.cant_begin)));
            }
            lacks => lacks?,
        };
        if lacks.iter().any(|of| !of.is_empty()) {
            let places = lacks.map(|of| of.into_iter().map(|(c, f)| ((c, false), f)).collect());
            return Ok(Ran::Lacks { places, things: BTreeSet::new() });
        }
        let again = self.again.as_mut().ok_or(Failed::Refused)?;
        match again.run(until, frames) {
            Ok(true) => Ok(Ran::There),
            Ok(false) => Ok(Ran::To(again.frame())),
            Err(Why::Lacks) => {
                let l = again.lacks().clone();
                let mut places = l.places;
                if one_history {
                    // The same is lacking on both, and is asked for once.
                    for (c, f) in std::mem::take(&mut places[1]) {
                        let from = places[0].entry(c).or_insert(f);
                        *from = f.min(*from);
                    }
                }
                Ok(Ran::Lacks { places, things: l.things })
            }
            Err(e) => Err(why(e)),
        }
    }

    fn put_together(
        &mut self,
        own: Own,
        fetch: &BTreeSet<CellKey>,
        gone: &BTreeSet<ObjectId>,
    ) -> Result<Together, Failed> {
        let own = own.0.downcast::<Joins<W>>().map_err(|_| Failed::Refused)?;
        let again = self.again.as_mut().ok_or(Failed::Refused)?;
        let mut joined = own.for_all(self.for_all.clone()).run(again, fetch, gone).map_err(why)?;
        if let Some(b) = &mut joined.before {
            // What guests made is one sum for both, and where anything is by now the running world says.
            let theirs = Noted {
                guests: vec![],
                started: Default::default(),
                real: Default::default(),
                ..Noted::clone(&self.noted)
            };
            b.noted.push(Arc::new(theirs));
            (b.since, b.made) = (self.apart, self.made.clone());
        }
        joined.was = Some(Arc::new(self.own.clone()));
        Ok(Together(Box::new(joined)))
    }

    fn what_is_open(&self, fetch: &BTreeSet<CellKey>) -> Vec<StillOpen> {
        self.again.as_ref().map(|a| a.what_is_open(fetch)).unwrap_or_default()
    }

    fn marked(&self, place: &CellKey) -> Option<String> {
        self.again.as_ref().and_then(|a| a.marked(place))
    }

    fn not_there(&self) -> Vec<NotThere> {
        self.again.as_ref().map(Again::not_there).unwrap_or_default()
    }

    fn worked(&self) -> BTreeMap<CellKey, Hash> {
        self.again.as_ref().map(Again::cells_worked).unwrap_or_default()
    }

    fn went(&self) -> Vec<BTreeSet<CellKey>> {
        self.again.as_ref().map(Again::went).unwrap_or_default()
    }

    fn lost(&self) -> usize {
        self.again.as_ref().map_or(0, |a| a.lost(&self.own, self.me))
    }

    fn dropped(&self) -> Vec<LeftOut> {
        self.again.as_ref().map(Again::dropped).unwrap_or_default()
    }

    fn nobody_had(&self) -> BTreeSet<CellKey> {
        self.nobody_had.clone()
    }

    fn joined(&self) -> BTreeSet<CellKey> {
        let Some((again, w)) = self.again.as_ref().and_then(|a| Some((a, a.replica().world.part_world()?))) else {
            return BTreeSet::new();
        };
        let places = w.places();
        again.joined().into_iter().filter_map(|x| places.cell(x)).collect()
    }

    fn version(&mut self, cells: &[CellKey]) -> Option<Version> {
        let again = self.again.as_mut()?;
        let (world, key) = again.state()?;
        version(again.frame(), (&world, &key), cells, self.shared.as_ref())
    }
}

/// How far somebody can have gone by these actions of theirs, metres: at a body's top speed for as long as the stick was pushed. They name no place, and where the body is by now this side doesn't know.
fn went_at_most(acts: &[&SignedEntry], hz: u32) -> f64 {
    let pushed = |e: &&SignedEntry| match pe_world::Input::decode(&e.entry.payload) {
        Some(pe_world::Input::Move { samples, hold, .. }) if e.entry.class == pe_seams::Class::Input => {
            let held = samples.last().filter(|s| s.stick != [0, 0]).map_or(0, |_| usize::from(hold));
            samples.iter().filter(|s| s.stick != [0, 0]).count() + held
        }
        _ => 0,
    };
    acts.iter().map(pushed).sum::<usize>() as f64 / f64::from(hz) * f64::from(pe_physics::PLAYER.max_walk)
}

/// Whether anything that lies in `c` may be within `by` metres of `at`.
fn is_within(c: &CellKey, at: Pos, by: f64) -> bool {
    let Some((lo, hi)) = c.min_corner().zip(cell_size(c.level)).map(|(lo, edge)| ((lo - at).0, edge)) else {
        return true;
    };
    let out = by + hi / 8.0;
    (0..3).map(|a| (lo[a]).max(-lo[a] - hi).max(0.0).powi(2)).sum::<f64>() <= out * out
}

/// What somebody whose notes nobody gives may have done something in, or in which something went on because of them. `parted` is the state as the two parted, `passed` where they were with a range, and `everywhere`
/// since when they were everywhere. By what for:
/// 1. The cells around where their body was, as near as anybody with a short range has them, and no farther than theirs went. Of those that are here on every machine only the ones that hold anything: they are up to light-years wide.
/// 2. Those that hold anything as far as they can have gone since ([`went_at_most`]), for they may have bumped into it (@chunks-reviewer).
/// 3. `went_on`: where something moved or a script ran as they parted, in their range or, for whoever was everywhere, anywhere.
/// 4. In their range, where something goes on as soon as somebody comes ([`pe_physics::SavedGroup::goes_on`]): a crate that hung in the air since everybody had left, or since it was made, falls. No action names it, and
///    the replay comes to nothing there.
/// 5. In their range, where something with a script lies: one that runs every ten seconds needn't have run in the frame of the parting.
///
/// Whoever was everywhere counts for 4 and 5 in all of the domain, unless this machine's player was so too, `all_ran`: then time ran everywhere here as well. Otherwise this machine has what is far from its player only
/// as it was, so what rolled or ran there isn't in `went_on`. That looks through the domain once. What their actions name comes besides ([`ReplicaImpl::with_acts_far_away`]).
/// **Nothing is named for lying in their range:** what rests there is the same on both sides, and there may be any number of it. A place that is left out here costs a round if the replay comes to it, and work if it doesn't.
///
/// It needn't have the way of what they threw, nor where they fell or rode: whoever works it out steps their actions and takes in what that leads to. That goes for a place in which only they were, too: nobody
/// gave notes for it, so pe-diverge's `share_out` works it out and fetches it from nobody.
fn did_in(
    (w, image): (&World, Option<&GroupedImage>),
    who: &MemberKey,
    own: &[&SignedEntry],
    hz: u32,
    went_on: Option<&Awake>,
    (passed, everywhere, all_ran): (&Boxes, Option<Frame>, bool),
) -> [(&'static str, BTreeSet<CellKey>); 5] {
    let body = w.body_of(*who).and_then(|b| w.store().world_transform(b)).map_or_else(|| w.join_spawn(), |t| t.pos);
    let around = match Reach::NEAR {
        Reach::Cells(cells) => Centres::of(body, SMALL).map(|centres| Zone { centres, cells }),
        _ => None,
    };
    let near = around.into_iter().flat_map(|z| (z.floor()..=pe_core::coords::MAX_LEVEL).flat_map(move |l| z.on(l)));
    let filled = w.cells_now();
    // Somebody may have a shorter range than that. What they had of a place in which they never were would be asked for for nothing, and until it has come what lies at rest in all that it covers is a guess.
    let was_there = |c: &CellKey| everywhere.is_some() || passed.holds(c);
    let near = near.filter(|c| was_there(c) && (c.level < pe_world::walk::ALL_FROM || !filled.is_empty(c))).collect();
    /// What a body reaches or falls besides, m.
    const BESIDE_M: f64 = 32.0;
    let far = went_at_most(own, hz);
    let is_near = |c: &CellKey| c.level > pe_core::coords::MAX_LEVEL || is_within(c, body, far + BESIDE_M);
    let on_the_way = if far > 0.0 { w.cells_held(&is_near, &is_near) } else { Vec::new() };
    let places = w.places();
    let mut moved = BTreeSet::new();
    if let Some(a) = went_on {
        let theirs = |c: &CellKey| everywhere.is_some() || passed.holds(c);
        moved.extend(a.cells.iter().chain(&a.looked).filter(|c| theirs(c)));
        // Where one place of a group is theirs, time runs in all of it.
        moved.extend(a.groups.iter().filter(|g| g.iter().any(theirs)).flatten());
        moved.extend(a.ran.iter().map(|(c, _)| c).filter(|c| theirs(c)));
        let read = a.read.iter().filter(|(c, _)| theirs(c));
        moved.extend(read.flat_map(|(c, x)| [Some(*c), places.cell(*x)]).flatten());
    }
    let came = match everywhere {
        Some(_) if !all_ran => w.cells_held(&|_| true, &|_| true),
        _ => super::noted::held_in(w, passed),
    };
    let came: Vec<(CellKey, bool)> = came.into_iter().map(|c| (c, false)).collect();
    let scripts: BTreeSet<_> = w.shared_modules().flat_map(|(_, m)| m.components.iter().copied()).collect();
    let (mut goes_on, mut scripted) = (BTreeSet::new(), BTreeSet::new());
    for x in w.things_in(&came) {
        // With no state of the physics kept from then it can't be told.
        match image.map(|i| i.group_of(x)) {
            Some(Some(g)) if g.goes_on() => goes_on.extend(g.members.iter().filter_map(|m| places.cell(*m))),
            None => goes_on.extend(places.cell(x)),
            _ => {}
        }
        if !scripts.is_empty() && w.store().has_row_of(x, |c| scripts.contains(&c)) {
            scripted.extend(places.cell(x));
        }
    }
    let on_the_way = on_the_way.into_iter().collect();
    [("around them", near), ("on their way", on_the_way), ("moved", moved), ("goes on", goes_on), ("scripts", scripted)]
}

/// The space of a cell with what may reach out of it, from corner to corner.
fn space(c: &CellKey) -> Option<(Pos, Pos)> {
    // Below the size of a chunk, that of the chunk: it may name more than there was.
    let up = (-c.level).max(0);
    let whole = CellKey { level: c.level + up, c: c.c.map(|v| v >> up.min(127)) };
    let (lo, edge) = (whole.min_corner()?, cell_size(whole.level)?);
    let out = edge / 8.0;
    Some((lo.checked_sub(Offset([out; 3])).ok()?, lo.checked_add(Offset([edge + out; 3])).ok()?))
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// [`Returns::was_missed`]. With nothing noted, all places that this player was in were taken for places in which something moved, and that was the whole domain (case 45, `l45-1047a`).
    ///
    /// It begins a second before the first thing that the two don't share, as nobody can tell to the frame when that was. And however many are held back by then, more may come that is from earlier
    /// (@chunks-reviewer).
    fn note_since_missed(&mut self, who: MemberKey, from: Frame, first: Option<Frame>) {
        if !self.world.in_parts() {
            return;
        }
        let low = first.map_or(from, |f| f.min(from));
        let was = self.missed_by.get(&who).filter(|m| m.from == from).copied();
        // Whoever is still on their way in is nowhere, and falls silent again and again ([`Self::go_on_without`]). That is so for all of that time: once they are somewhere, nothing of it counts.
        let somewhere = || self.world.pe_world().is_none_or(|w| w.presences().known(&who));
        let now =
            Missed { from, low: was.map_or(low, |m| m.low.min(low)), counts: was.map_or_else(somewhere, |m| m.counts) };
        self.missed_by.insert(who, now);
        let is_noted = ReplicaImpl::apart(self).is_some_and(|a| a <= low);
        // Said again and again, and what can't be stepped again any more stays so.
        if !now.counts || is_noted || was.is_some_and(|m| m.low <= low) {
            return;
        }
        self.note_before(low);
    }

    /// [`Returns::is_asked_since`]. Not for somebody who is still on their way in ([`Self::note_since_missed`]).
    fn note_since_asked(&mut self, who: &MemberKey, first: Frame) {
        let somewhere = || self.world.pe_world().is_none_or(|w| w.presences().known(who));
        if self.world.in_parts() && !ReplicaImpl::apart(self).is_some_and(|a| a <= first) && somewhere() {
            self.note_before(first);
        }
    }

    /// Notes what happens from a second before `low` on, or from as soon after that as can still be stepped again, unless it does already.
    fn note_before(&mut self, low: Frame) {
        let back = Frame(low.0.saturating_sub(u64::from(self.rate.hz())));
        let back = back.max(self.import_at.unwrap_or_default()).max(self.oldest_to_begin_at());
        if ReplicaImpl::apart(self).is_some_and(|a| a <= back) {
            return;
        }
        let back = self.note_from(back.min(self.frame));
        if back < self.frame {
            self.go_back_to(back, "others went on without this player");
        }
    }
}

/// Since when somebody who went on without this player is heard again, and from when on what the two don't share begins.
#[derive(Clone, Copy, Debug)]
pub(super) struct Missed {
    from: Frame,
    low: Frame,
    /// Whether they were anywhere as that was said first.
    counts: bool,
}

impl<W: WorldModel<Saved = World> + Clone + 'static> ReplicaImpl<W> {
    /// Fills in `were` of somebody whose own notes nobody gives, and who was somewhere from `first` on, with where they may have done something ([`did_in`]): as if all of it had moved from when on they were there.
    fn with_what_they_did(&self, who: &MemberKey, first: Frame, acts: &[&SignedEntry], were: &mut Noted) {
        let parted =
            self.states_of_past().range(..=first).next_back().map(|(_, (w, k))| (w.clone(), Some(Arc::clone(k))));
        let Some((w, key)) = parted.or_else(|| Some((self.world.pe_world()?.clone(), None))) else { return };
        let own: Vec<&SignedEntry> =
            acts.iter().copied().filter(|e| e.entry.author == *who && e.entry.stamp >= first).collect();
        let went_on = self.notes().and_then(|n| n.at(first)).map(|n| Arc::clone(&n.awake));
        let hash = super::noted::hash_of_nobodys_notes(who);
        let everywhere = were.everywhere.iter().map(|s| s.from).min();
        let state = (&w, key.as_deref().and_then(groups_of));
        // That this player had a range for a while in between isn't noticed.
        let was_all = |p: &Presences| self.telling.me.is_some_and(|me| p.range(&me).is_some_and(Range::is_everywhere));
        let at_first = self.notes().and_then(|n| n.at(first)).is_some_and(|n| was_all(&n.presences));
        let all_ran = at_first && self.world.pe_world().is_some_and(|w| was_all(&w.presences()));
        let did = did_in(state, who, &own, self.rate.hz(), went_on.as_deref(), (&were.passed, everywhere, all_ran));
        were.guessed = did.iter().map(|(what, cells)| (*what, cells.len())).collect();
        for c in did.into_iter().flat_map(|(_, cells)| cells).collect::<BTreeSet<_>>() {
            // What is only near them counts from the start.
            let from = were.passed.times(&c).map(|s| s.from).chain(everywhere).min().unwrap_or(first);
            let always = Span::new(from, None);
            were.present.push((c, always));
            were.moving.push((c, always));
            were.happened.push((c, from, hash));
            were.now.insert(c, hash);
            // Of the cell alone: here it isn't said of all that lies within a kilometre.
            let whole = c.min_corner().zip(cell_size(c.level)).and_then(|(lo, edge)| {
                let out = Offset([edge / 8.0; 3]);
                Some((lo.checked_sub(out).ok()?, lo.checked_add(Offset([edge * 1.125; 3])).ok()?))
            });
            if let Some((lo, hi)) = whole.or_else(|| space(&c)) {
                were.changed.push(Change { id: ObjectId::NONE, from, lo, hi });
            }
        }
    }
}

impl<W: WorldModel<Saved = World> + Clone + 'static> Returns for ReplicaImpl<W> {
    fn apart(&self) -> Option<Frame> {
        ReplicaImpl::apart(self)
    }

    /// Whoever was silent already as this world began has their first frame there ([`super::silent`]). Of whoever had been heard again by then, and whose return wasn't in yet, its giver said so, or it shows as it comes.
    fn shares_what_was(&self) -> bool {
        let began_before = |apart: Frame| self.began_at.is_none_or(|began| began < apart);
        !self.lacks_an_action() && ReplicaImpl::apart(self).is_none_or(began_before)
    }

    #[allow(clippy::misnamed_getters, reason = "how far the world is, not how far it had ever been")]
    fn reached(&self) -> Frame {
        self.frame
    }

    fn steps_again(&self) -> bool {
        self.late_low().is_some() || ReplicaImpl::steps_again(self) || self.rerun.is_some()
    }

    fn steps_again_from(&self) -> Option<Frame> {
        Returns::steps_again(self).then(|| self.changes_from().unwrap_or(Frame(0)))
    }

    fn noted(&self, from: Frame, side: &BTreeSet<MemberKey>) -> Option<Noted> {
        if ReplicaImpl::apart(self).is_none() {
            // Somebody else may have missed this player all the same.
            return Some(Noted { since: Noted::NEVER, reaches: self.frame, ..Noted::default() });
        }
        ReplicaImpl::noted(self, from, side)?.as_sent()
    }

    fn gives_noted(&self, from: Frame, side: &BTreeSet<MemberKey>) -> Option<GivesNoted> {
        if ReplicaImpl::apart(self).is_none() {
            // Not the type's own function of that name: that one has none to give where nothing is written down, and whoever asked was told "not yet" for as long as they asked (`l45-1221d`).
            let nothing = Returns::noted(self, from, side)?;
            return Some(Box::new(|| Some(nothing)));
        }
        let of = self.notes_of(from, side)?;
        Some(Box::new(|| of.put_together()?.as_sent()))
    }

    fn where_they_were(&self, who: &MemberKey, from: Frame, acts: &[&SignedEntry], known: Option<&Trail>) -> Noted {
        let hz = self.rate.hz();
        let start = self.notes().and_then(|n| n.at(from)).map(|n| n.presences.clone());
        let start = start.or_else(|| known.map(|t| t.at(from)));
        let mut start = start.or_else(|| Some(self.world.pe_world()?.presences())).unwrap_or_default();
        // Here time may have ended because of them by then. For them it went on, where they were, whether they signed anything more or not.
        if start.known(who) && start.range(who).is_none() {
            start.go_on(*who, from);
        }
        let mut trail = Trail::new(hz, from, start);
        let known = known.into_iter().flat_map(Trail::events).filter(|(f, _, e)| *f >= from && e.is_place_of(who));
        let mut events: Vec<_> = known.map(|(f, seq, e)| (f, seq, e.clone())).collect();
        let acts = acts.iter().map(|e| &e.entry).filter(|e| e.stamp >= from);
        events.extend(acts.filter_map(|e| Some((e.stamp, e.seq, pe_world::presence::event_of(e)?))));
        events.retain(|(f, ..)| *f < super::noted::NO_GAME);
        let frames: BTreeSet<Frame> = events.iter().map(|(f, ..)| f.next()).chain([from]).collect();
        trail.add_all(events);
        // From the first time on: they may have left something that goes on. So a level counts only where they hadn't been on it yet. Of two boxes over a cell the earlier one counts.
        let mut passed = Boxing::default();
        let mut seen: BTreeSet<_> = BTreeSet::new();
        let mut linked: BTreeSet<CellKey> = BTreeSet::new();
        let mut everywhere: Option<Frame> = None;
        trail.along(frames, |f, p| {
            if p.range(who).is_some_and(Range::is_everywhere) {
                everywhere = everywhere.or(Some(f));
            } else if let Some(range) = p.range(who) {
                for level in range.floor()..=pe_core::coords::MAX_LEVEL {
                    if let Some(span) = range.span(level).filter(|span| seen.insert((level, *span))) {
                        passed.block(level, span, Span::new(f, None));
                    }
                }
            }
            for (c, _) in p.links(who).filter(|(c, _)| linked.insert(*c)) {
                passed.block(c.level, (c.c, c.c), Span::new(f, None));
            }
        });
        let everywhere = everywhere.map(|f| Span::new(f, None)).into_iter().collect();
        Noted { everywhere, passed: passed.done(), ..Noted::default() }
    }

    fn did_far_away(&self, who: &MemberKey, from: Frame, acts: &[&SignedEntry], were: Noted) -> Noted {
        let mut were = were;
        if let Some(first) = were.everywhere.iter().map(|s| s.from).chain(were.passed.from()).min() {
            self.with_what_they_did(who, first, acts, &mut were);
        }
        let were = self.with_acts_far_away(who, from, acts, were);
        were.as_sent().unwrap_or(were)
    }

    fn gives_past(
        &self,
        me: &MemberKey,
        cubes: &[Cube],
        (from, to): (Frame, Frame),
        newest: &Newest,
    ) -> Option<GivesPast> {
        // Whoever is slower still needs this side's own history.
        let was = self.was_apart.as_ref().filter(|(at, _)| to <= *at).map(|(_, w)| Past::clone(&w.past));
        let past = was.or_else(|| self.past_up_to(to))?;
        let (me, cubes, newest, origin) = (*me, cubes.to_vec(), newest.clone(), self.origin);
        Some(Box::new(move || {
            let was_there = |f: Frame, c: &CellKey, known: &Known| {
                // The state at the start of a frame is what the frame before it left.
                let then = past.notes.at(Frame(f.0.saturating_sub(1))).map(|n| &n.presences);
                let then = then.or_else(|| past.notes.at(f).map(|n| n.were.as_ref().unwrap_or(&n.presences)));
                // From before the notes both sides have the same.
                then.is_none_or(|p| p.has(&me, c))
                    || matches!(known.state, CellState::Whole { since } | CellState::Started { since }
                        if newest.is(&(*c, known.within), since, f))
            };
            past.part(&cubes, from, to, origin, &was_there)?.to_bytes()
        }))
    }

    fn has(&self, cell: &CellKey) -> bool {
        self.world.part_world().is_some_and(|w| w.here().has(cell))
    }

    fn empty_as_of(&self, cells: &BTreeSet<CellKey>, at: Frame) -> BTreeSet<CellKey> {
        // The kept states around that frame, as [`ReplicaImpl::past`] takes them, but without a copy of all of it.
        let kept = self.ring.frames().filter_map(|f| Some((f, self.ring.get(f)?)));
        let kept = kept.chain(self.first.iter().map(|(f, k)| (*f, k))).filter(|(f, k)| self.key_current(*f, k));
        let derived = self.derived.iter().map(|(f, k)| (*f, k)).filter(|(f, k)| self.derived_current(*f, k));
        #[allow(clippy::type_complexity, reason = "it is only written here")]
        let (mut then, mut next): (Option<(Frame, &World)>, Option<(Frame, &World)>) = (None, None);
        for (f, k) in kept.chain(derived) {
            if f <= at && then.is_none_or(|(g, _)| f > g) {
                then = Some((f, &k.world));
            } else if f > at && next.is_none_or(|(g, _)| f < g) {
                next = Some((f, &k.world));
            }
        }
        let (Some((_, then)), Some(now)) = (then, self.world.pe_world()) else { return BTreeSet::new() };
        let mut out: BTreeSet<CellKey> = cells.iter().filter(|c| then.here().has(c)).copied().collect();
        for w in [then].into_iter().chain(next.map(|(_, w)| w)) {
            let lies = w.cells_now();
            out.retain(|c| lies.is_empty(c));
        }
        // By now it is no guess either: that would never end if it weren't fetched (@chunks-reviewer).
        let lies = now.cells_now();
        out.retain(|c| lies.hash(c) == pe_world::open::CellHash::Empty);
        out
    }

    fn work_out(&self, what: ToWorkOut) -> Result<Box<dyn WorksOut>, Failed> {
        let was = self.was_apart.as_ref().filter(|(at, _)| what.anew && *at == what.until);
        let own = if what.anew { was.map(|(_, w)| Past::clone(&w.past)) } else { self.past_for(what.until) };
        Ok(Box::new(Small::new(self.seed(), own.ok_or(Failed::NoState)?, what)))
    }

    fn alone(&self, what: ToWorkOut) -> Result<Box<dyn WorksOut>, Failed> {
        let own = self.past().ok_or(Failed::NoState)?.below(what.apart);
        Ok(Box::new(Small::new(self.seed(), own, what)))
    }

    fn version(&mut self, cells: &[CellKey], apart: Frame) -> Option<Version> {
        let last = self.ring.at_or_before(self.frame).map(|(_, k)| Arc::clone(&k.image));
        let key = self.save_by_group(last.as_deref())?;
        let past = self.past();
        let was = past.as_ref().and_then(|p| p.states.range(..=apart).next_back()).map(|(_, (w, _))| w);
        version(self.frame, (self.world.pe_world()?, &key), cells, was)
    }

    fn has_past(&self) -> bool {
        self.sure_notes().is_some()
    }

    fn has_past_up_to(&self, to: Frame) -> bool {
        Returns::has_past(self) || self.changes_from().is_none_or(|f| to < f) && self.notes().is_some()
    }

    fn kept_before(&self, f: Frame) -> Option<Frame> {
        let of = |p: &Past| {
            let k = p.states.range(..=f).next_back().map(|(k, _)| *k);
            k.filter(|k| p.notes.whole_from() <= *k)
        };
        // The world's first state is always there, and mostly from long before the notes. Taken for one that a small world can begin with, each try came to nothing, and for good.
        let own = self.kept_at(f).filter(|k| self.notes().is_some_and(|n| n.whole_from() <= *k));
        // A state from before the last joining is as good, if that is all there is.
        own.or_else(|| of(&self.was_apart.as_ref()?.1.past))
    }

    fn kept_around(&self, f: Frame) -> String {
        let to = Frame(f.0.saturating_add(4 * self.sig_interval()));
        // Whether it is still as all that came in since makes it.
        let ring = self.ring.frames().filter_map(|k| Some((k, self.key_current(k, self.ring.get(k)?))));
        let derived = self.derived.iter().map(|(k, key)| (*k, self.derived_current(*k, key)));
        let mut kept: Vec<(Frame, bool)> = ring.chain(derived).filter(|(k, _)| *k <= to).collect();
        kept.sort_unstable();
        kept.dedup();
        let says = |(k, good): &(Frame, bool)| if *good { k.0.to_string() } else { format!("{} (outdated)", k.0) };
        // The last ones before it and a few since then.
        let before = kept.partition_point(|(k, _)| *k <= f);
        let kept: Vec<String> = kept[before.saturating_sub(4)..].iter().take(12).map(says).collect();
        let noted = self.notes().map(|n| n.whole_from().0);
        format!(
            "around step {} this game keeps the states of {}; it is noted from {noted:?} on, and the two parted at {:?}",
            f.0,
            if kept.is_empty() { "no step".to_string() } else { kept.join(", ") },
            ReplicaImpl::apart(self).map(|f| f.0)
        )
    }

    fn began_without(&self, from: Frame) -> Noted {
        let started = self.world.pe_world().map(|w| super::noted::started_since(w, from, self.frame));
        let started = started.into_iter().flatten().collect();
        Noted { since: from, reaches: self.frame, started, ..Noted::default() }
    }

    fn begins(&self, cells: &BTreeMap<CellKey, Frame>, anew: bool, newest: &Newest) -> Option<BTreeSet<CellKey>> {
        let was = || Some(Past::clone(&self.was_apart.as_ref()?.1.past));
        let last = cells.values().copied().max().unwrap_or_default();
        let own = if anew { was() } else { self.past_for(last) };
        let own = Past { newest: newest.clone(), ..own? };
        // As a small world takes them: not from before its notes begin.
        let first = own.notes.whole_from();
        // Nor from one that only this machine keeps, as that at which it began after the parting: a small world takes only what both sides have a state of. A place that had come by then was planned here for
        // good, and never had a beginning (case 44, 718).
        let (apart, every) = (ReplicaImpl::apart(self), self.sig_interval().max(1));
        let is_common = |k: Frame| apart.is_none_or(|apart| k <= apart) || k.0.is_multiple_of(every);
        let has = |c: &CellKey, f: Frame| {
            let mut before = own.states.range(first..=f.max(first)).rev().map(|(k, _)| *k);
            before.find(|k| is_common(*k)).is_some_and(|k| k <= f && own.has_cell(k, c))
        };
        Some(cells.iter().filter(|(c, f)| has(c, **f)).map(|(c, _)| *c).collect())
    }

    fn own_until(&self, at: Frame, source: &dyn EntrySource, keep: bool, anew: bool) -> Option<Own> {
        let j = if anew { self.to_join_anew(at)? } else { self.to_join(at, source)? };
        let past = || {
            if anew { Some(Past::clone(&self.was_apart.as_ref()?.1.past)) } else { self.past_for(at) }
        };
        Some(Own(Box::new(if keep { j.keeping(past()?) } else { j })))
    }

    fn go_on(
        &mut self,
        with: &Together,
        reached: &[Reached],
        out: Option<LeavesOut<'_>>,
        heads: Vec<ChainHead>,
        source: &dyn EntrySource,
    ) -> Option<Hash> {
        let joined = with.0.downcast_ref::<Joined<World>>()?.clone();
        if let Some(out) = out {
            self.leave_out(&joined, out);
        }
        let first = out.filter(|o| !o.once_more).map(|o| (Arc::new(o.cells.clone()), joined.state()));
        let root = self.go_on_joined(joined, reached, heads, source).ok()?;
        self.joins_out = first.map(|(cells, state)| (root, cells, state.0.places_aside(), state));
        Some(root)
    }

    fn is_in(&self, root: Hash) -> Option<bool> {
        self.has_joined(root)
    }

    fn is_heard_again(&mut self, who: MemberKey, from: Frame) {
        ReplicaImpl::is_heard_again(self, who, from);
    }

    fn was_missed(&mut self, who: MemberKey, from: Frame, first: Option<Frame>) {
        self.note_since_missed(who, from, first);
    }

    fn is_asked_since(&mut self, who: &MemberKey, first: Frame) {
        self.note_since_asked(who, first);
    }

    fn is_together(&mut self, who: &MemberKey) {
        ReplicaImpl::is_together(self, who);
    }

    fn puts_words_aside(&mut self, r: Option<Frame>) {
        ReplicaImpl::puts_words_aside(self, r);
    }

    fn others_not_in(&mut self, who: BTreeSet<MemberKey>) {
        let was = self.returned.take().filter(|_| !who.is_empty());
        self.returned = was.map(|(cells, world, _)| (cells, world, Some(who)));
    }

    fn others_may_be_out(&mut self, on: bool) {
        self.others_out = on;
    }

    fn others_behind(&mut self, who: BTreeSet<MemberKey>) {
        self.others_behind = who;
    }

    fn partings(&self) -> usize {
        self.parted_at.len()
    }

    fn shares_up_to(&mut self, at: Frame, partings: usize) {
        ReplicaImpl::shares_up_to(self, at, partings);
    }

    fn together(&mut self) {
        ReplicaImpl::together(self);
    }

    fn forget_before(&mut self) {
        ReplicaImpl::forget_before(self);
    }

    fn used_since(&mut self, from: Option<Frame>) {
        ReplicaImpl::used_since(self, from);
    }

    fn may_leave_out_from(&mut self, from: Option<Frame>) {
        ReplicaImpl::may_leave_out_from(self, from);
    }

    fn left_by(&self, edits: &BTreeSet<EntryRef>, from: Frame) -> Option<Left> {
        let mut left = super::without::left_by(self.sure_notes()?, edits, from)?;
        // A cell that came here only later has nothing from before the edit to begin with.
        let (past, now) = (self.past()?, self.world.pe_world()?);
        let had =
            |c: &CellKey, f: Frame| past.states.range(..=f).next_back().is_some_and(|(_, (w, _))| w.here().has(c));
        for (c, f) in std::mem::take(&mut left.cells) {
            if !now.here().has(&c) {
                // Whoever has it works it out.
            } else if had(&c, f) {
                left.cells.insert(c, f);
            } else {
                left.came_later.insert(c);
            }
        }
        Some(left)
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_world::components::{Collider, shape_kind};
    use pe_world::{Input, MoveSample};

    use super::*;

    /// (@chunks-reviewer) Somebody everywhere is apart for twenty seconds, walks all the while, and comes back without notes. Whatever stands within the 100 m that they can have gone is among the
    /// places that they may have touched, though no action of theirs names it, and what is much farther isn't, nor any but the nearest if they stood still. Red with only the places around the
    /// body, and with all there is.
    #[test]
    fn what_stood_on_somebody_s_way_may_have_been_touched() {
        let keys = TestKeys::new(3, 1);
        let mut w = World::new(1, pe_world::BlobStore::default());
        let crates: Vec<ObjectId> = (0..40).map(|n| ObjectId::from_u128(100 + n)).collect();
        for (n, x) in crates.iter().enumerate() {
            let at = w.join_spawn().checked_add(Offset([10.0 * n as f64 + 5.0, 0.0, 0.0])).expect("in range");
            w.create(*x, None, keys.key(0), pe_world::GENESIS).expect("made");
            w.insert(*x, pe_sim::Transform::at(at)).expect("placed");
            let half = Collider { kind: shape_kind::BOX, size: [0.5; 3], ..Collider::default() };
            w.insert(*x, half).expect("a shape");
        }
        w.go_by_cell(true);
        let places = w.places();
        let body = ObjectId::from_u128(1);
        let sample = |stick| MoveSample {
            stick,
            stick_yaw: 0,
            heading: 0,
            jumps: 0,
            head_pos: [0.0, 1.6, 0.0],
            head_rot: [0.0, 0.0, 0.0, 1.0],
            tracked: true,
        };
        let mut b = EntryBuilder::new(&keys, 0);
        let mut acts = |walks: u64| -> Vec<SignedEntry> {
            (0..120)
                .map(|n| {
                    let stick = if n < walks { [0, 127] } else { [0, 0] };
                    let moves = Input::Move { body, samples: vec![sample(stick); 2], hold: 8 };
                    b.next(pe_seams::Class::Input, Frame(100 + 10 * n), Bytes::from(moves.encode()))
                })
                .collect()
        };
        for (walks, metres) in [(120, 100.0), (0, 0.0)] {
            let acts = acts(walks);
            let acts: Vec<&SignedEntry> = acts.iter().collect();
            assert!((went_at_most(&acts, 60) - metres).abs() < 0.01, "{}", went_at_most(&acts, 60));
            let of = (&Boxes::default(), Some(Frame(100)), true);
            let did = did_in((&w, None), &keys.key(0), &acts, 60, None, of);
            assert!(did[0].1.len() < 2_000, "around them: {}", did[0].1.len());
            let touched: BTreeSet<CellKey> = did.into_iter().flat_map(|(_, cells)| cells).collect();
            let is = |n: usize| touched.contains(&places.cell(crates[n]).expect("a place"));
            assert!(is(0) && !is(30), "{metres} m: the one beside them, and not the one 300 m off");
            assert!([10, 11, 12].iter().all(|n| is(*n) == (walks > 0)), "{metres} m");
        }
    }
}
