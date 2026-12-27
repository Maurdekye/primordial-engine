//! (Regions) What guests have made is counted over the whole domain (world-model.md 7.8a), and nobody sees all of it. So
//! whoever has the place where something of theirs came or went tells everybody else, by the way of the things that come near
//! ([`super::telling`]), with its hashes, corrections and answers to what got lost. At the end of each step everybody puts the
//! same into the counts, so they are compared like all that is common ([`pe_world::World::common_hash`]).
//!
//! - **What came or went in the step of `f` is told as of `f + 1`,** and goes in at the end of that step, in every step of it.
//! - **It goes by the places somebody has to have to know it:** where it is, and where else the action that did it acts. All with
//!   the same places are told together, under a name of their own.
//! - **Told is everybody who doesn't have them all, or hasn't had them long enough to have loaded them.** What is told takes the
//!   place of what one works out oneself for the same places, so it's in once.
//! - **It costs what came and went.** At rest nothing, and nothing in a world that everybody has whole.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_seams::noted::Made;
use pe_seams::presence::{Presences, read_cell, write_cell};
use pe_seams::told::{COUNTED, MAX_STATE, state_hash};
use pe_world::World;
use pe_world::guests::{Change, Counted};

use super::acted::Acted;
use super::cells::ArriveError;
use super::telling::{HearError, Tell};
use super::*;

#[derive(Debug, Default)]
struct Heard {
    /// How long, in frames, somebody may take to load a place that came into their range.
    loads_for: u64,
    /// By the frame they are told as of, and by name.
    of: BTreeMap<Frame, BTreeMap<ObjectId, Vec<Change>>>,
    /// All that came and went by the frame whose step it came of, in place of what is told and worked out ([`Elsewhere::is_all`]).
    all: Option<BTreeMap<Frame, Vec<Change>>>,
}

/// What others said of places elsewhere, one for the live line and each copy that steps beside it, as the arrivals are
/// ([`super::cells::Arrivals`]).
#[derive(Clone, Debug, Default)]
pub(super) struct Elsewhere(Arc<std::sync::RwLock<Heard>>);

impl Elsewhere {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, Heard> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Heard> {
        self.0.write().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn load_within(&self, frames: u64) {
        self.write().loads_for = frames;
    }

    /// Of each frame this came and went, in the whole domain: for a small world, which sees little of it ([`super::again`]).
    pub(super) fn is_all(&self, made: BTreeMap<Frame, Vec<Made>>) {
        let of = |m: Made| Change { maker: m.maker, cube: m.cube, things: m.things, parts: m.parts };
        self.write().all = Some(made.into_iter().map(|(f, all)| (f, all.into_iter().map(of).collect())).collect());
    }

    /// Forgets what was told as of frames before `f`, whose steps are never made again.
    pub(super) fn forget_below(&self, f: Frame) {
        if self.read().of.first_key_value().is_some_and(|(at, _)| *at < f) {
            let mut h = self.write();
            h.of = h.of.split_off(&f);
        }
    }
}

/// The name under which what came and went in all of `places` is told, in place of a thing's.
fn name_of(places: &[CellKey]) -> ObjectId {
    let mut b = Vec::new();
    places.iter().for_each(|c| write_cell(&mut b, c));
    let hash = Hash::of("pe.told.counted.v1", &b);
    ObjectId::from_u128(u128::from_le_bytes(*hash.0.first_chunk().expect("a hash has 32 bytes")))
}

/// [`COUNTED`], how many places, these, and what came and went: whose, the cube, and how many things and objects.
fn bytes_of(places: &[CellKey], all: &[Change]) -> Vec<u8> {
    let mut out = vec![COUNTED];
    out.extend(u16::try_from(places.len()).expect("an action names few").to_le_bytes());
    places.iter().for_each(|c| write_cell(&mut out, c));
    for c in all {
        out.extend(c.maker.0);
        c.cube.iter().for_each(|x| out.extend(x.to_le_bytes()));
        [c.things, c.parts].iter().for_each(|n| out.extend(n.to_le_bytes()));
    }
    out
}

/// [`bytes_of`] without its first; `None` for any that wouldn't write.
fn read(mut b: &[u8]) -> Option<(Vec<CellKey>, Vec<Change>)> {
    fn take<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
        let (one, rest) = b.split_first_chunk::<N>()?;
        *b = rest;
        Some(*one)
    }
    let n = u16::from_le_bytes(take(&mut b)?);
    let places: Vec<CellKey> = (0..n).map(|_| read_cell(&mut b)).collect::<Option<_>>()?;
    let mut all: Vec<Change> = Vec::new();
    while !b.is_empty() {
        let maker = MemberKey(take(&mut b)?);
        let mut cube = [0; 3];
        for x in &mut cube {
            *x = i64::from_le_bytes(take(&mut b)?);
        }
        let (things, parts) = (i32::from_le_bytes(take(&mut b)?), i32::from_le_bytes(take(&mut b)?));
        all.push(Change { maker, cube, things, parts });
    }
    let sorted = places.is_sorted_by(|a, b| a < b) && all.is_sorted_by(|a, b| (a.maker, a.cube) < (b.maker, b.cube));
    let some = !places.is_empty() && !all.is_empty() && all.iter().all(|c| (c.things, c.parts) != (0, 0));
    (sorted && some).then_some((places, all))
}

/// Since when `who` has had all of `places`; `None` if they don't.
fn has_since(by: &Presences, who: &MemberKey, places: &[CellKey]) -> Option<Frame> {
    let since = |c: &CellKey| {
        let both = [by.present(who, c), by.linked(who, c)];
        both.into_iter().flatten().min()
    };
    places.iter().map(since).try_fold(Frame(0), |all, one| Some(all.max(one?)))
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// The step of `f` ends: what came and went in it of what guests made goes into the counts, here and elsewhere. What others
    /// have to be told of it goes out with the things told as of the next frame.
    pub(super) fn count_in(&mut self, f: Frame, acted: Option<&Acted>, live: bool) {
        if !self.world.in_parts() {
            return;
        }
        let all = self.came_and_went(f, acted, live);
        if let Some(notes) = self.diary.as_deref_mut() {
            notes.note_made(f, &all);
            notes.note_counted(f, self.world.pe_world().map(|w| w.counted()).unwrap_or_default());
        }
        if !all.is_empty() || self.world.pe_world().is_some_and(|w| !w.counted().is_empty()) {
            self.world.count_in(&all);
        }
    }

    /// What of it came and went in the step of `f`, in the whole domain as far as this machine knows.
    fn came_and_went(&mut self, f: Frame, acted: Option<&Acted>, live: bool) -> Vec<Change> {
        let Some(world) = self.world.pe_world() else { return Vec::new() };
        let (noted, next) = (world.counted(), f.next());
        let (loads_for, told) = {
            let h = self.cells.arrivals.elsewhere().read();
            if let Some(all) = &h.all {
                return all.get(&f).cloned().unwrap_or_default();
            }
            (h.loads_for, h.of.get(&next).cloned().unwrap_or_default())
        };
        if noted.is_empty() && told.is_empty() {
            return Vec::new();
        }
        let Some((me, acted)) = self.cells.arrivals.me().zip(acted) else {
            // Nobody else is there to say anything.
            return Change::of(noted.iter().copied());
        };
        let long = Frame(next.0.saturating_sub(loads_for));
        let open = &world.open().things;
        let mut all: BTreeMap<ObjectId, Vec<Change>> = BTreeMap::new();
        let mut tells: Vec<Tell> = Vec::new();
        for (places, of) in acted.by_places(noted) {
            // What came or went where this machine's player isn't, others say, whatever is still here of it.
            let Some(mine) = has_since(&acted.before, &me, &places) else { continue };
            let (name, changes) = (name_of(&places), Change::of(of.iter().copied()));
            if changes.is_empty() {
                continue;
            }
            // Nobody can rely on a guess.
            let sure = of.iter().all(|c| !open.contains_key(&c.what));
            if sure && !places.is_empty() && self.telling.asks(live) {
                let others = acted.before.ranges().map(|(m, _)| *m).filter(|m| *m != me);
                let since: Vec<_> = others.map(|m| (m, has_since(&acted.before, &m, &places))).collect();
                let who: Vec<MemberKey> =
                    since.iter().filter(|(_, s)| s.is_none_or(|s| s > long)).map(|(m, _)| *m).collect();
                let state = bytes_of(&places, &changes);
                // Whoever has had them longest sends it, and of two the one with the lower key.
                let speaks = since.iter().all(|(m, s)| s.is_none_or(|s| (mine, me) < (s, *m)));
                if !who.is_empty() && state.len() <= MAX_STATE {
                    let hash = state_hash(&state);
                    tells.push(Tell {
                        at: next,
                        what: name,
                        who,
                        asked: Vec::new(),
                        open: false,
                        speaks,
                        hash,
                        state: state.into(),
                        leap: None,
                    });
                }
            }
            all.insert(name, changes);
        }
        all.extend(told);
        self.telling.counts.made += tells.len() as u64;
        self.telling.counts.bytes += tells.iter().map(|t| t.state.len() as u64).sum::<u64>();
        self.telling.also.extend(tells);
        all.into_values().flatten().collect()
    }

    /// What `teller` told as of `at` by the name `what`, from its bytes without the first; `Ok(None)` if they don't have the places
    /// it's about.
    pub(super) fn read_counted(
        &self,
        teller: &MemberKey,
        at: Frame,
        what: ObjectId,
        bytes: &[u8],
    ) -> Result<Option<Vec<Change>>, HearError> {
        let (places, all) = read(bytes).ok_or(HearError::Another)?;
        if name_of(&places) != what || at == Frame(0) {
            return Err(HearError::Another);
        }
        let then = self.ring.at_or_before(Frame(at.0 - 1)).and_then(|(_, k)| W::saved_world(&k.world));
        let there = |w: &World| has_since(&w.presences(), teller, &places).is_some();
        Ok((then.is_some_and(there) || self.world.pe_world().is_some_and(there)).then_some(all))
    }

    /// The step before `at` is made again with this in it.
    pub(super) fn put_in_counted(&mut self, at: Frame, what: ObjectId, all: Vec<Change>) -> Result<(), ArriveError> {
        let step = Frame(at.0 - 1);
        self.may_begin_at(step)?;
        self.cells.arrivals.elsewhere().write().of.entry(at).or_default().insert(what, all);
        self.begin_again_at(step);
        Ok(())
    }

    /// Takes back what was put in. `false` if there's none of that name.
    pub(super) fn take_back_counted(&mut self, at: Frame, what: ObjectId) -> bool {
        let gone = {
            let mut h = self.cells.arrivals.elsewhere().write();
            let gone = h.of.get_mut(&at).is_some_and(|of| of.remove(&what).is_some());
            h.of.retain(|_, of| !of.is_empty());
            gone
        };
        if gone {
            self.begin_again_at(Frame(at.0.saturating_sub(1)));
        }
        gone
    }
}

impl Acted {
    /// `noted`, what came and went in the frame, by the places that somebody has to have to know of it: its own, and those in which
    /// the action that did it acts. What is noted of something that isn't here is left out.
    fn by_places(&self, noted: &[Counted]) -> BTreeMap<Vec<CellKey>, Vec<Counted>> {
        use pe_world::guests::Place;
        let acts_in = self.acts_in();
        let mut out: BTreeMap<Vec<CellKey>, Vec<Counted>> = BTreeMap::new();
        for (i, c) in noted.iter().enumerate() {
            let at = match c.at {
                Place::NotHere => continue,
                Place::Nowhere => None,
                Place::In(cell) => Some(cell),
            };
            let by = self.counted.iter().find(|(_, upto)| i < *upto).and_then(|(id, _)| acts_in.get(id.as_ref()?));
            let places: BTreeSet<CellKey> = by.into_iter().flatten().copied().chain(at).collect();
            out.entry(places.into_iter().collect()).or_default().push(*c);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(x: i128) -> CellKey {
        CellKey { level: -5, c: [x, -3, 70_000] }
    }

    fn change(maker: u8, x: i64, things: i32, parts: i32) -> Change {
        Change { maker: MemberKey([maker; 32]), cube: [x, 0, -1], things, parts }
    }

    /// What is told comes back from its bytes. Cut short, out of order or saying nothing it is nothing.
    #[test]
    fn what_is_told_comes_back() {
        let (places, all) = ([cell(1), cell(2)], [change(1, 5, 1, 3), change(1, 6, -2, -2), change(2, 0, 0, 1)]);
        let b = bytes_of(&places, &all);
        assert_eq!((b[0], read(&b[1..])), (COUNTED, Some((places.to_vec(), all.to_vec()))));
        // Without its last, one change less is one that makes sense.
        let one = 32 + 24 + 8;
        assert!((1..b.len()).filter(|n| !(b.len() - n).is_multiple_of(one)).all(|n| read(&b[1..n]).is_none()));
        for (places, all) in [
            (vec![cell(2), cell(1)], all.to_vec()),
            (vec![], all.to_vec()),
            (places.to_vec(), vec![]),
            (places.to_vec(), vec![all[1], all[0]]),
            (places.to_vec(), vec![all[0], all[0]]),
            (places.to_vec(), vec![change(1, 5, 0, 0)]),
        ] {
            assert_eq!(read(&bytes_of(&places, &all)[1..]), None, "{places:?} {all:?}");
        }
        assert_ne!(name_of(&places), name_of(&places[..1]));
    }
}
