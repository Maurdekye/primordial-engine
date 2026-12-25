//! What a script's run did, as whoever can run it tells whoever can't (docs/spec/logic.md 3.6b; world-model.md 3.5b). A runner
//! notes it and puts it in; the replica takes it to the others.

use std::collections::{BTreeMap, BTreeSet};

use pe_core::{Hash, MemberKey, ObjectId};

/// A run: which system of which script, on which object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunOf {
    /// The script's asset.
    pub script: Hash,
    /// The system's index in its script's manifest.
    pub system: u32,
    pub object: ObjectId,
}

/// A method that a run called, itself or in another method. Whoever has the outer one's object runs that, and all it called comes of
/// it. For whoever hasn't, and has what was called in it, that call is told as well.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Called {
    /// Which of the calls before it in its run it was made in; `None` for one that the system made itself.
    pub within: Option<u32>,
    /// Which of the calls that its caller declares.
    pub slot: u32,
    pub on: ObjectId,
    pub args: Vec<u8>,
    /// By `ctx.tell`: its caller heard nothing of it (3.8a).
    pub told: bool,
    /// The objects that the method's own commands change.
    pub hits: BTreeSet<ObjectId>,
    /// Of one that was told: what the method asked for beside its own object. Not in the bytes, as [`Outcome::asked`].
    pub asked: Asked,
}

/// Where a call is in its run: which of the system's own calls, which of the calls of that method, and so on.
pub type Way = Vec<u32>;

/// Where each of `calls` is, `first` being where the first one is.
pub fn ways(calls: &[Called], first: &[u32]) -> Vec<Way> {
    let mut out: Vec<Way> = Vec::with_capacity(calls.len());
    let (mut inner, mut outermost) = (vec![0; calls.len()], 0);
    for c in calls {
        let (mut way, n) = match c.within {
            None => (first[..first.len() - 1].to_vec(), &mut outermost),
            Some(p) => (out[p as usize].clone(), &mut inner[p as usize]),
        };
        way.push(*n + if c.within.is_none() { first[first.len() - 1] } else { 0 });
        *n += 1;
        out.push(way);
    }
    out
}

/// The calls of `calls` that belong to the `head`th, one that was told, with that one first; or with `None` those that belong to the run
/// itself. A call that was told belongs to what it was made in, but what came of it only to itself.
/// What came of a call comes right after it, so a run with many costs no more than what each of them did.
fn belonging(calls: &[Called], head: Option<usize>) -> Vec<Called> {
    let mut of: Vec<Option<usize>> = Vec::with_capacity(calls.len());
    let mut at: BTreeMap<usize, u32> = BTreeMap::new();
    let mut out = Vec::new();
    let from = head.unwrap_or(0);
    for (k, c) in calls.iter().enumerate().skip(from) {
        let first = Some(k) == head;
        let within = c.within.map(|p| p as usize).filter(|p| *p >= from && !first);
        if head.is_some() && !first && within.is_none() {
            break;
        }
        let to = within.and_then(|p| if calls[p].told { Some(p) } else { of[p - from] });
        of.push(to);
        if !first && to != head {
            continue;
        }
        let mut c = c.clone();
        c.within = c.within.filter(|_| !first).map(|p| at[&(p as usize)]);
        c.asked = Asked::default();
        if c.told && !first {
            c.hits.clear();
        }
        at.insert(k, out.len() as u32);
        out.push(c);
    }
    out
}

/// What came of each call of `calls` that was told, for whoever can't run its method: as an outcome whose first call is that one, by
/// where that is, `first` being where the first of `calls` is. Those of which nothing came to anybody else are left out.
pub fn told_in(calls: &[Called], first: &[u32]) -> Vec<(Way, Outcome)> {
    if calls.iter().all(|c| c.within.is_none() && c.hits.is_empty()) {
        return Vec::new();
    }
    let ways = ways(calls, first);
    let told = calls.iter().enumerate().zip(ways).filter(|((_, c), _)| c.told);
    told.map(|((k, c), way)| {
        (way, Outcome { calls: belonging(calls, Some(k)), asked: c.asked.clone(), ..Outcome::default() })
    })
    .filter(|(_, o)| o.calls.len() > 1 || !o.calls[0].hits.is_empty())
    .collect()
}

/// The most work a run is said to have cost: all that the scripts of a cell may do in a step (pe-logic's `STEP_FUEL`). What its
/// commands do is in it, so it may be more than one call may use.
pub const MOST_COST: u64 = 60_000_000;

/// What a run cost, for the account of its object's cell (docs/spec/logic.md 4.5), on a machine that can't do it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cost {
    /// What it ran, with the methods it called.
    pub ran: u64,
    /// What its commands did.
    pub acts: u64,
    /// It failed, so this comes out of what failures may use.
    pub failed: bool,
    /// Only a guest says so, who could have made it up: then it counts for no more than a run that nobody tells of. Not in the
    /// bytes.
    pub claimed: bool,
}

impl Cost {
    pub fn is_none(&self) -> bool {
        *self == Cost::default()
    }

    /// What it takes of the turns, for one that takes turns; `quiet` is what one costs that nobody tells of.
    pub fn of_turn(&self, quiet: u64) -> u64 {
        if self.claimed { self.ran.min(quiet) } else { self.ran }
    }

    /// As it is told: more than all there is makes no difference.
    pub fn capped(self) -> Cost {
        let ran = self.ran.min(MOST_COST);
        Cost { ran, acts: self.acts.min(MOST_COST - ran), ..self }
    }
}

/// What a run did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The object's changed rows, by component name, since its own id differs from version to version.
    pub rows: Vec<(String, Vec<u8>)>,
    pub calls: Vec<Called>,
    /// The commands as the script gave them, one after another (pe-sdk's `layout::Command`).
    pub commands: Vec<u8>,
    /// With commands: the guest who made the object, if one did. They reach only what that guest made too (world-model.md 7.8a).
    pub guest: Option<MemberKey>,
    /// For a system that waits for a change: the frame of its run before, which gives it its turn. Otherwise 0.
    pub turn: u32,
    /// What it cost, if whoever can't do it wouldn't know: one that did nothing and cost no more than the fixed price of such runs
    /// says nothing of it.
    pub cost: Cost,
    /// What the run asked for beside its own rows. Whoever has all of it, and the object, runs it themselves. For whoever tells
    /// others of it, and not in the bytes.
    pub asked: Asked,
    /// The objects that its commands change. Likewise, but with `too_much`.
    pub on: BTreeSet<ObjectId>,
    /// All of it is too much to tell. Then nothing is said but this and, in `on`, what it did something to: that is a guess
    /// wherever the run can't be done.
    pub too_much: bool,
}

/// What a run asked for: things by their ids, and all within a distance of its object.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Asked {
    pub things: BTreeSet<ObjectId>,
    /// The largest radius it searched, in metres; 0 for none.
    pub around: f32,
}

/// The radius is never NaN: no search has one.
impl Eq for Asked {}

/// The most of each a run may have in its bytes: far more than a system can do on one object.
const MOST: u32 = 1 << 16;

/// Puts `calls` into `out`, the outermost of them made within the call `within` of `out`, with what `of` says of each that was told in
/// its place. `head`: they are what is said of the first of them.
fn put_told(
    out: &mut Vec<Called>,
    calls: &[Called],
    within: Option<u32>,
    head: bool,
    first: &[u32],
    of: &BTreeMap<Way, (ObjectId, Outcome)>,
) {
    let mut at: Vec<u32> = Vec::with_capacity(calls.len());
    for (k, (c, way)) in calls.iter().zip(ways(calls, first)).enumerate() {
        let mut c = c.clone();
        c.within = c.within.map_or(within, |p| Some(at[p as usize]));
        at.push(out.len() as u32);
        let more =
            of.get(&way).filter(|(on, _)| c.told && !(head && k == 0) && *on == c.on && out.len() < MOST as usize);
        match more {
            Some((_, o)) if o.too_much => {
                c.hits.clone_from(&o.on);
                out.push(c);
            }
            Some((_, o)) if o.calls.first().is_some_and(|f| (f.slot, &f.args, f.told) == (c.slot, &c.args, true)) => {
                put_told(out, &o.calls, c.within, true, &way, of);
            }
            _ => out.push(c),
        }
    }
}

fn put_ids(out: &mut Vec<u8>, ids: &BTreeSet<ObjectId>) {
    out.extend((ids.len() as u32).to_le_bytes());
    ids.iter().for_each(|id| out.extend(id.to_u128().to_le_bytes()));
}

impl Outcome {
    /// Whether it did nothing anybody has to be told.
    pub fn is_nothing(&self) -> bool {
        self.rows.is_empty()
            && self.calls.is_empty()
            && self.commands.is_empty()
            && !self.too_much
            && self.cost.is_none()
    }

    /// The objects it did something to, itself or by a method, beside its own. Some of them more than once.
    pub fn targets(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.on.iter().copied().chain(self.calls.iter().flat_map(|c| c.hits.iter().copied().chain([c.on])))
    }

    /// Without what came of the calls that were told, which is told by itself ([`told_in`]): by whoever has their objects.
    pub fn without_told(&self) -> Outcome {
        Outcome { calls: belonging(&self.calls, None), ..self.clone() }
    }

    /// With what came of the calls that were told: `of` says it of each by where it is, and which object it was called on. What doesn't
    /// fit is left out.
    pub fn with_told(&self, of: &BTreeMap<Way, (ObjectId, Outcome)>) -> Outcome {
        let mut calls = Vec::with_capacity(self.calls.len());
        put_told(&mut calls, &self.calls, None, false, &[0], of);
        Outcome { calls, ..self.clone() }
    }

    /// Only that it did something, and to what: for one whose bytes are more than can be told.
    pub fn too_much(&self) -> Outcome {
        Outcome { on: self.targets().collect(), too_much: true, cost: self.cost, ..Outcome::default() }
    }

    /// Whether whoever gets its bytes takes them.
    pub fn may_be_read(&self) -> bool {
        let hits = self.calls.iter().map(|c| c.hits.len()).max().unwrap_or(0);
        let on = if self.too_much { self.on.len() } else { 0 };
        [self.rows.len(), self.calls.len(), hits, on].iter().all(|n| *n <= MOST as usize)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let bytes = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend((b.len() as u32).to_le_bytes());
            out.extend(b);
        };
        out.push(u8::from(self.too_much) | u8::from(self.cost.failed) << 1);
        out.extend((self.cost.ran as u32).to_le_bytes());
        out.extend((self.cost.acts as u32).to_le_bytes());
        if self.too_much {
            put_ids(&mut out, &self.on);
            return out;
        }
        out.extend(self.turn.to_le_bytes());
        out.extend((self.rows.len() as u32).to_le_bytes());
        for (name, row) in &self.rows {
            bytes(&mut out, name.as_bytes());
            bytes(&mut out, row);
        }
        out.extend((self.calls.len() as u32).to_le_bytes());
        for c in &self.calls {
            out.extend(c.within.map_or(0, |p| p + 1).to_le_bytes());
            out.extend(c.slot.to_le_bytes());
            out.extend(c.on.to_u128().to_le_bytes());
            bytes(&mut out, &c.args);
            out.push(u8::from(c.told));
            put_ids(&mut out, &c.hits);
        }
        bytes(&mut out, &self.commands);
        out.push(u8::from(self.guest.is_some()));
        out.extend(self.guest.iter().flat_map(|k| k.0));
        out
    }

    /// `None` for bytes that [`Self::to_bytes`] wouldn't write.
    pub fn from_bytes(mut b: &[u8]) -> Option<Outcome> {
        fn word(b: &mut &[u8]) -> Option<u32> {
            let (w, rest) = b.split_first_chunk::<4>()?;
            *b = rest;
            Some(u32::from_le_bytes(*w))
        }
        fn flag(b: &mut &[u8]) -> Option<bool> {
            let (&one, rest) = b.split_first()?;
            *b = rest;
            (one < 2).then_some(one == 1)
        }
        fn count(b: &mut &[u8]) -> Option<u32> {
            word(b).filter(|n| *n <= MOST)
        }
        fn bytes(b: &mut &[u8]) -> Option<Vec<u8>> {
            let n = word(b)? as usize;
            let (one, rest) = b.split_at_checked(n)?;
            *b = rest;
            Some(one.to_vec())
        }
        fn id(b: &mut &[u8]) -> Option<ObjectId> {
            let (one, rest) = b.split_first_chunk::<16>()?;
            *b = rest;
            Some(ObjectId::from_u128(u128::from_le_bytes(*one)))
        }
        fn ids(b: &mut &[u8]) -> Option<BTreeSet<ObjectId>> {
            let mut all = BTreeSet::new();
            for _ in 0..count(b)? {
                let id = id(b)?;
                if all.last().is_some_and(|last| *last >= id) {
                    return None;
                }
                all.insert(id);
            }
            Some(all)
        }
        let b = &mut b;
        let (&what, rest) = b.split_first()?;
        *b = rest;
        let cost = Cost { ran: word(b)?.into(), acts: word(b)?.into(), failed: what & 2 != 0, claimed: false };
        if what > 3 || cost.ran + cost.acts > MOST_COST {
            return None;
        }
        if what & 1 != 0 {
            let on = ids(b)?;
            return b.is_empty().then_some(Outcome { on, too_much: true, cost, ..Outcome::default() });
        }
        let turn = word(b)?;
        let rows =
            (0..count(b)?).map(|_| Some((String::from_utf8(bytes(b)?).ok()?, bytes(b)?))).collect::<Option<_>>()?;
        let calls = (0..count(b)?)
            .map(|k| {
                let within = word(b)?.checked_sub(1);
                let of = |b: &mut &[u8]| {
                    let (slot, on, args, told, hits) = (word(b)?, id(b)?, bytes(b)?, flag(b)?, ids(b)?);
                    Some(Called { within, slot, on, args, told, hits, asked: Asked::default() })
                };
                of(b).filter(|_| within.is_none_or(|p| p < k))
            })
            .collect::<Option<_>>()?;
        let commands = bytes(b)?;
        let guest = match flag(b)? {
            true => Some(MemberKey(*b.split_off(..32)?.as_array()?)),
            false => None,
        };
        b.is_empty().then_some(Outcome { rows, calls, commands, guest, turn, cost, ..Outcome::default() })
    }
}

/// The runs from elsewhere of one stage: what each did, `None` for one that did nothing there but is known to have run.
pub type Afar = BTreeMap<RunOf, Option<Outcome>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn call(within: Option<u32>, on: u128, told: bool) -> Called {
        let (args, hits, asked) = (vec![], BTreeSet::new(), Asked::default());
        Called { within, slot: 0, on: ObjectId::from_u128(on), args, told, hits, asked }
    }

    /// What came of each call that was told is said by itself, and put together again it is the whole run, in its order. What is said of
    /// one that doesn't fit changes nothing. Red if a call is named by its place among all of its run, which differs with who tells it.
    #[test]
    fn a_run_comes_apart_at_what_was_told() {
        let mut calls = vec![
            call(None, 1, true),
            call(Some(0), 2, false),
            call(Some(1), 3, true),
            call(Some(2), 4, true),
            call(Some(0), 5, true),
            call(None, 6, false),
            call(Some(5), 7, true),
            call(Some(6), 8, false),
            call(None, 1, true),
        ];
        calls[4].hits = BTreeSet::from([ObjectId::from_u128(9)]);
        let all = Outcome { calls: calls.clone(), turn: 3, ..Outcome::default() };
        let base = all.without_told();
        let on = |o: &Outcome| o.calls.iter().map(|c| (c.within, c.on.to_u128())).collect::<Vec<_>>();
        assert_eq!(on(&base), [(None, 1), (None, 6), (Some(1), 7), (None, 1)]);
        let units = told_in(&calls, &[0]);
        let said: Vec<(Way, Vec<_>)> = units.iter().map(|(w, o)| (w.clone(), on(o))).collect();
        let want = [
            (vec![0], vec![(None, 1), (Some(0), 2), (Some(1), 3), (Some(0), 5)]),
            (vec![0, 0, 0], vec![(None, 3), (Some(0), 4)]),
            (vec![0, 1], vec![(None, 5)]),
            (vec![1, 0], vec![(None, 7), (Some(0), 8)]),
        ];
        assert_eq!(said, want);
        // Whoever makes one of them again names what came of it in the same way.
        assert_eq!(told_in(&belonging_all(&calls, 2), &[0, 0, 0]), [units[1].clone()]);
        let of: BTreeMap<Way, (ObjectId, Outcome)> =
            units.iter().map(|(w, o)| (w.clone(), (o.calls[0].on, o.clone()))).collect();
        assert_eq!(base.with_told(&of), all);
        let mut wrong = of.clone();
        wrong.values_mut().for_each(|(_, o)| o.calls[0].args = vec![1]);
        assert_eq!(base.with_told(&wrong), base);
        let much = of.into_iter().map(|(w, (on, o))| (w, (on, o.too_much()))).collect();
        let hits: Vec<usize> = base.with_told(&much).calls.iter().map(|c| c.hits.len()).collect();
        assert_eq!(hits, [4, 0, 2, 0]);
    }

    /// Call `from` with all that it called in turn.
    fn belonging_all(calls: &[Called], from: usize) -> Vec<Called> {
        let more = calls[from + 1..].iter().take_while(|c| c.within >= Some(from as u32)).count();
        let of = calls[from..=from + more].iter().cloned();
        of.map(|c| Called { within: c.within.and_then(|p| p.checked_sub(from as u32)), ..c }).collect()
    }

    #[test]
    fn an_outcome_comes_back_from_its_bytes_and_nothing_else_is_one() {
        let id = ObjectId::from_u128;
        let all = Outcome {
            rows: vec![("Door".into(), vec![1, 2, 3]), ("pe.Transform".into(), vec![0; 96])],
            calls: vec![
                Called {
                    within: None,
                    slot: 3,
                    on: id(7 << 70 | 5),
                    args: vec![9; 4],
                    told: true,
                    hits: [3, 9 << 90].map(id).into(),
                    asked: Asked::default(),
                },
                call(Some(0), 1, false),
            ],
            commands: vec![2, 0, 0, 0, 0, 0, 0, 0],
            guest: Some(MemberKey([5; 32])),
            turn: 77,
            cost: Cost { ran: 70_000, acts: 3, failed: true, claimed: false },
            ..Outcome::default()
        };
        // More than there is for all of a cell is nothing anybody can have used.
        let most = Outcome { cost: Cost { ran: MOST_COST - 3, acts: 3, ..Cost::default() }, ..Outcome::default() };
        let over = Outcome { cost: Cost { acts: 4, ..most.cost }, ..Outcome::default() };
        assert_eq!(Outcome::from_bytes(&over.to_bytes()), None);
        assert_eq!(over.cost.capped(), most.cost);
        let much = all.too_much();
        assert_eq!(much.on, [1, 3, 7 << 70 | 5, 9 << 90].map(id).into());
        assert!(!much.is_nothing() && much.targets().eq(much.on.iter().copied()));
        for o in [all, Outcome::default(), much, most] {
            assert!(o.may_be_read());
            let b = o.to_bytes();
            assert_eq!(Outcome::from_bytes(&b), Some(o));
            assert!((0..b.len()).all(|n| Outcome::from_bytes(&b[..n]).is_none()), "cut short");
            assert_eq!(Outcome::from_bytes(&[&b[..], &[0]].concat()), None);
            for (at, bit) in (0..b.len()).flat_map(|at| (0..8).map(move |bit| (at, bit))) {
                let mut other = b.clone();
                other[at] ^= 1 << bit;
                // Whatever it says then, it says in one way.
                if let Some(o) = Outcome::from_bytes(&other) {
                    assert_eq!(o.to_bytes(), other);
                }
            }
        }
    }
}
