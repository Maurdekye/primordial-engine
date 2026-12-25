//! How a player's own change ended in a place their machine has left (regions, step 4; `10-agreeing.md` 3.9). A machine
//! only has the surroundings of its player. When it drops a place in which a change of its player hasn't settled yet, it
//! can't see any more whether the change was accepted. So it asks somebody who is there ([`Asking`]), and they tell once
//! the place has settled past it ([`Answering`]).
//!
//! **The answer is one member's word, and nothing but words for the player and their agents is made of it.** The world
//! never reads it, so a wrong one can't put anybody out of step. Whoever shows it names who said it.
//!
//! - **One member is asked at a time.** If they leave, fall silent ([`PATIENCE`]) or don't know, the next one is. When
//!   nobody is left to ask, the end stays unknown.
//! - **While the place hasn't settled, whoever was asked says so** every [`SAY_EVERY`], so that waiting isn't silence.
//! - It costs nothing while no change is open where its player has left.
//!
//! Sans-IO: the driver (pe-app) says who is in a place and how an entry stands there ([`Diverge::ended_tick`]). What comes out
//! goes as [`Msg::EndedAsk`] and [`Msg::EndedTold`].

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_seams::{CellKey, EntryRef, Frame, Hash, HostTime, MemberKey, ObjectId};

use crate::ladder::Diverge;
use crate::msg::{Key, Msg};

/// How long whoever was asked may say nothing before the next one is asked.
pub const PATIENCE: Duration = Duration::from_secs(30);
/// How often whoever was asked says that the place hasn't settled yet.
pub const SAY_EVERY: Duration = Duration::from_secs(10);
/// The most entries one message names, and the most one member may have open with another.
pub const MOST: usize = 256;

/// How an entry stands in a place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The place hasn't settled past it.
    Waiting,
    /// It counted, in the place as settled up to the frame.
    Applied { settled: Frame },
    /// It was refused. `why` is the refusal's number in pe-api's list, and the words are made by whoever asked: nobody
    /// else's text is shown as the engine's.
    Refused { settled: Frame, why: u8, object: Option<ObjectId> },
    /// Whoever was asked can't say: they left the place too, or it's before all they have.
    Unknown,
}

/// What the player is told in the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Told {
    pub entry: EntryRef,
    /// `Applied`, `Refused` or `Unknown`.
    pub end: End,
    /// Whose word it is; `None` if nobody could say.
    pub by: Option<MemberKey>,
}

struct Question<P> {
    place: P,
    /// Who is asked now, and when they last said anything about it, or were asked.
    to: Option<(MemberKey, HostTime)>,
    tried: BTreeSet<MemberKey>,
}

/// The questions about this member's own changes. `P` names a place.
pub struct Asking<P> {
    open: BTreeMap<EntryRef, Question<P>>,
}

impl<P> Default for Asking<P> {
    fn default() -> Self {
        Asking { open: BTreeMap::new() }
    }
}

impl<P: Copy> Asking<P> {
    /// This machine drops `place`, in which `entry` hasn't settled.
    pub fn left(&mut self, entry: EntryRef, place: P) {
        self.open.entry(entry).or_insert(Question { place, to: None, tried: BTreeSet::new() });
    }

    /// The place is here again: this machine sees for itself how the entry ends.
    pub fn back(&mut self, entry: &EntryRef) {
        self.open.remove(entry);
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// Whom to ask now, and what stays unknown since nobody is left to ask. `who` gives the members in a place, in the
    /// order to ask them: those present first, then whoever was there last.
    pub fn tick(
        &mut self,
        now: HostTime,
        who: impl Fn(&P) -> Vec<MemberKey>,
    ) -> (BTreeMap<MemberKey, Vec<EntryRef>>, Vec<Told>) {
        let (mut ask, mut told) = (BTreeMap::<_, Vec<_>>::new(), Vec::new());
        self.open.retain(|entry, q| {
            let there = who(&q.place);
            if let Some((m, heard)) = q.to {
                if there.contains(&m) && now < heard.plus(PATIENCE) {
                    return true;
                }
                q.tried.insert(m);
                q.to = None;
            }
            // One whose list is full is asked in a later tick.
            let mut free = there.iter().filter(|m| !q.tried.contains(m)).peekable();
            if free.peek().is_none() {
                told.push(Told { entry: *entry, end: End::Unknown, by: None });
                return false;
            }
            if let Some(m) = free.find(|m| ask.get(*m).is_none_or(|a| a.len() < MOST)) {
                ask.entry(*m).or_default().push(*entry);
                q.to = Some((*m, now));
            }
            true
        });
        (ask, told)
    }

    /// What `from` says. Only the one who is asked now counts, and only for what they were asked.
    pub fn on_told(&mut self, now: HostTime, from: MemberKey, ends: &[(EntryRef, End)]) -> Vec<Told> {
        let mut told = Vec::new();
        for &(entry, end) in ends {
            let Some(q) = self.open.get_mut(&entry).filter(|q| q.to.is_some_and(|(m, _)| m == from)) else { continue };
            match end {
                End::Waiting => q.to = Some((from, now)),
                End::Unknown => {
                    q.tried.insert(from);
                    q.to = None;
                }
                End::Applied { .. } | End::Refused { .. } => {
                    self.open.remove(&entry);
                    told.push(Told { entry, end, by: Some(from) });
                }
            }
        }
        told
    }
}

#[derive(Default)]
struct Asker {
    entries: BTreeSet<EntryRef>,
    /// When they were last told to wait.
    said: Option<HostTime>,
    /// Entries past [`MOST`]: they hear at once that this member can't say.
    over: Vec<EntryRef>,
}

/// The questions others have asked this member.
#[derive(Default)]
pub struct Answering {
    askers: BTreeMap<MemberKey, Asker>,
}

impl Answering {
    pub fn on_ask(&mut self, from: MemberKey, entries: &[EntryRef]) {
        let a = self.askers.entry(from).or_default();
        for e in entries.iter().take(MOST) {
            if a.entries.contains(e) || a.entries.len() < MOST {
                // Whoever asks anew hears at once.
                a.said = None;
                a.entries.insert(*e);
            } else if a.over.len() < MOST {
                a.over.push(*e);
            }
        }
    }

    /// The entries somebody waits to hear of.
    pub fn entries(&self) -> BTreeSet<EntryRef> {
        self.askers.values().flat_map(|a| a.entries.iter().copied()).collect()
    }

    /// The link to `member` ended: they ask somebody else.
    pub fn gone(&mut self, member: &MemberKey) {
        self.askers.remove(member);
    }

    pub fn is_empty(&self) -> bool {
        self.askers.is_empty()
    }

    /// What to tell whom now. `end` says how an entry stands here: [`End::Unknown`] once this machine has left its place.
    pub fn tick(&mut self, now: HostTime, end: impl Fn(&EntryRef) -> End) -> BTreeMap<MemberKey, Vec<(EntryRef, End)>> {
        let mut out = BTreeMap::new();
        self.askers.retain(|from, a| {
            let say = a.said.is_none_or(|t| now >= t.plus(SAY_EVERY));
            let mut ends: Vec<_> = std::mem::take(&mut a.over).into_iter().map(|e| (e, End::Unknown)).collect();
            a.entries.retain(|e| {
                let end = end(e);
                let waits = end == End::Waiting;
                if !waits || say {
                    ends.push((*e, end));
                }
                waits
            });
            if say {
                a.said = Some(now);
            }
            // The most two ticks' worth: one message each.
            if !ends.is_empty() {
                out.insert(*from, ends);
            }
            !a.entries.is_empty()
        });
        out
    }
}

/// Both halves, and what has been told since the driver last looked. A change's place is a cell it acted in that is gone.
#[derive(Default)]
pub struct Ended {
    pub asking: Asking<CellKey>,
    pub answering: Answering,
    told: Vec<Told>,
}

impl Ended {
    pub fn is_empty(&self) -> bool {
        self.asking.is_empty() && self.answering.is_empty() && self.told.is_empty()
    }

    pub(crate) fn on_told(&mut self, now: HostTime, from: MemberKey, ends: &[(EntryRef, End)]) {
        let told = self.asking.on_told(now, from, ends);
        self.told.extend(told);
    }

    /// Only these are in the session.
    pub(crate) fn only_with(&mut self, members: &[MemberKey]) {
        self.answering.askers.retain(|m, _| members.contains(m));
    }
}

impl Diverge {
    /// The driver, now and then while [`Diverge::ended`] isn't empty, with its present at `at`: asks and answers what is due, and
    /// gives what its player is to be told. `who` and `end` are [`Asking::tick`]'s and [`Answering::tick`]'s.
    pub fn ended_tick(
        &mut self,
        (now, at): (HostTime, Frame),
        who: impl Fn(&CellKey) -> Vec<MemberKey>,
        end: impl Fn(&EntryRef) -> End,
    ) -> Vec<Told> {
        let Some(line) = self.line else { return Vec::new() };
        let (at, root) = (Key::new(line, at), Hash::ZERO);
        let (ask, unknown) = self.ended.asking.tick(now, who);
        for (to, entries) in ask {
            self.send(to, Msg::EndedAsk { at, root, entries });
        }
        for (to, ends) in self.ended.answering.tick(now, end) {
            self.send(to, Msg::EndedTold { at, root, ends });
        }
        let mut told = std::mem::take(&mut self.ended.told);
        told.extend(unknown);
        told
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::Hash;

    use super::*;

    /// Second `s`.
    fn at(s: u64) -> HostTime {
        HostTime(0).plus(Duration::from_secs(s))
    }

    fn k(n: u8) -> MemberKey {
        MemberKey([n; 32])
    }
    fn e(n: u8) -> EntryRef {
        EntryRef(Hash([n; 32]))
    }
    const COUNTED: End = End::Applied { settled: Frame(900) };

    /// One member asked at a time, and the first who knows ends it, by their name. Whoever isn't asked now says nothing
    /// that counts.
    #[test]
    fn who_is_there_is_asked_one_after_the_other() {
        let mut a = Asking::default();
        a.left(e(1), 'x');
        a.left(e(2), 'y');
        let who = |p: &char| if *p == 'x' { vec![k(1), k(2), k(3)] } else { vec![k(1)] };
        let (ask, told) = a.tick(at(0), who);
        assert_eq!((ask, told), ([(k(1), vec![e(1), e(2)])].into(), vec![]));
        assert_eq!(a.tick(at(1), who).0, BTreeMap::new(), "not twice");
        assert_eq!(a.on_told(at(1), k(3), &[(e(1), COUNTED)]), [], "nobody asked them");
        assert_eq!(
            a.on_told(at(1), k(1), &[(e(9), COUNTED), (e(1), End::Unknown), (e(2), COUNTED)]),
            [Told { entry: e(2), end: COUNTED, by: Some(k(1)) }]
        );
        assert_eq!(a.tick(at(2), who).0, [(k(2), vec![e(1)])].into(), "the next one, for what is left");
        // They leave the place, or the game.
        let who = |_: &char| vec![k(1), k(3)];
        assert_eq!(a.tick(at(3), who).0, [(k(3), vec![e(1)])].into());
        assert_eq!(a.on_told(at(4), k(2), &[(e(1), COUNTED)]), [], "too late");
        let refused = End::Refused { settled: Frame(950), why: 4, object: None };
        assert_eq!(a.on_told(at(4), k(3), &[(e(1), refused)]), [Told { entry: e(1), end: refused, by: Some(k(3)) }]);
        assert!(a.is_empty());
    }

    /// Someone who says nothing is given up after [`PATIENCE`], someone who says that it isn't settled yet never is. When
    /// nobody is left, the end is unknown, and that is nobody's word.
    #[test]
    fn silence_isnt_waiting() {
        let mut a = Asking::default();
        a.left(e(1), ());
        let who = |_: &()| vec![k(1), k(2)];
        a.tick(at(0), who);
        for t in 1..20 {
            assert_eq!(a.tick(at(t * 20), who).0, BTreeMap::new(), "{t}");
            a.on_told(at(t * 20), k(1), &[(e(1), End::Waiting)]);
        }
        let last = 19 * 20;
        assert_eq!(a.tick(at(last + 29), who).0, BTreeMap::new());
        assert_eq!(a.tick(at(last + 30), who).0, [(k(2), vec![e(1)])].into());
        let (ask, told) = a.tick(at(last + 60), who);
        assert_eq!((ask, told), (BTreeMap::new(), vec![Told { entry: e(1), end: End::Unknown, by: None }]));
        assert!(a.is_empty());
        // Back in the place, this machine sees for itself.
        a.left(e(2), ());
        a.back(&e(2));
        assert!(a.is_empty());
    }

    /// Whoever is asked says at once that it isn't settled, then now and then, and tells the end once.
    #[test]
    fn whoever_is_asked_tells_once_it_has_settled() {
        let mut a = Answering::default();
        a.on_ask(k(1), &[e(1), e(2)]);
        let yet = |_: &EntryRef| End::Waiting;
        assert_eq!(a.tick(at(0), yet), [(k(1), vec![(e(1), End::Waiting), (e(2), End::Waiting)])].into());
        assert_eq!(a.tick(at(9), yet), BTreeMap::new());
        assert_eq!(a.tick(at(10), yet)[&k(1)].len(), 2);
        let one = |x: &EntryRef| if *x == e(1) { COUNTED } else { End::Waiting };
        assert_eq!(a.tick(at(11), one), [(k(1), vec![(e(1), COUNTED)])].into(), "at once, and not the other again");
        // This machine leaves the place too.
        assert_eq!(a.tick(at(12), |_| End::Unknown), [(k(1), vec![(e(2), End::Unknown)])].into());
        assert!(a.is_empty());
        // No more than [`MOST`] are kept for one member, and the rest are told so.
        let many: Vec<_> = (0..=u16::MAX).take(MOST + 5).map(|n| EntryRef(Hash::plain(&n.to_le_bytes()))).collect();
        a.on_ask(k(2), &many[..MOST]);
        a.on_ask(k(2), &many[MOST..]);
        let first = &a.tick(at(0), yet)[&k(2)];
        assert_eq!(first.iter().filter(|(_, end)| *end == End::Unknown).count(), 5);
        a.gone(&k(2));
        assert!(a.is_empty());
    }

    /// The two halves together, over several members and with silence, leaving and refusals at random: every question ends,
    /// and what is told is how it was, unless it is unknown.
    #[test]
    fn every_question_ends_and_no_end_is_made_up() {
        for seed in 0..200u64 {
            let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut rnd = |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x % n
            };
            let ends = |n: &EntryRef| {
                if n.0.0[0].is_multiple_of(2) {
                    COUNTED
                } else {
                    End::Refused { settled: Frame(900), why: 1, object: None }
                }
            };
            let mut there: BTreeMap<MemberKey, Answering> = (1..=5).map(|n| (k(n), Answering::default())).collect();
            let mute = k(1 + rnd(5) as u8);
            let settles = at(rnd(200));
            let mut me = Asking::default();
            (1..=20).for_each(|n| me.left(e(n), ()));
            let mut told = Vec::new();
            for t in (0..400).map(at) {
                if rnd(60) == 0 && there.len() > 1 {
                    let leaves = *there.keys().nth(rnd(there.len() as u64) as usize).unwrap();
                    there.remove(&leaves);
                }
                let (ask, unknown) = me.tick(t, |_| there.keys().copied().collect());
                told.extend(unknown);
                for (to, entries) in ask {
                    there.get_mut(&to).unwrap().on_ask(k(99), &entries);
                }
                for (m, a) in &mut there {
                    for (_, said) in a.tick(t, |n| if t < settles { End::Waiting } else { ends(n) }) {
                        if *m != mute {
                            told.extend(me.on_told(t, *m, &said));
                        }
                    }
                }
            }
            assert!(me.is_empty(), "seed {seed}");
            assert_eq!(told.iter().map(|t| t.entry).collect::<BTreeSet<_>>().len(), 20, "seed {seed}: each once");
            assert_eq!(told.len(), 20);
            for t in &told {
                assert_eq!(t.by.is_none(), t.end == End::Unknown);
                assert!(t.end == End::Unknown || t.end == ends(&t.entry), "seed {seed}");
            }
            if there.keys().any(|m| *m != mute) {
                assert!(told.iter().all(|t| t.by.is_some()), "seed {seed}: somebody there knew");
            }
        }
    }
}
