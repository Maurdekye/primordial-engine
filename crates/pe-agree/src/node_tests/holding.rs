//! What somebody did apart from the others goes in all at once or not at all (regions, step 4; `node/holding.rs`).

use super::admission::heads_below;
use super::remove::remove;
use super::returns::{new_game, protocol};
use super::stating::{Everywhere, G, all_state, fine, signed};
use super::*;
use crate::codec::{Wire, encode};
use pe_diverge::course::{Answer, Course, Do, Whose};
use pe_seams::acting::ActAt;
use pe_seams::holding::HoldsBack;
use pe_seams::noted::Noted;
use pe_seams::statement::{Ends, Gap, Heard, Short};
use pe_seams::{CellKey, RemoveReason, Return, Stating};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

const MANY: u64 = 600;

/// Three members with an entry each every 50 ms, who go on without whoever is silent.
fn sim(seed: u64, parts: bool) -> Sim {
    let mut s = Sim::with(3, seed, |c| (c.state_every, c.parts_only) = (G, parts));
    s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
    s
}

/// The same with a member 2 whose game sets itself no bound for stamps ahead.
fn with_a_wild_one(seed: u64) -> Sim {
    let mut s = Sim::with_each(3, seed, |i, c| {
        (c.state_every, c.parts_only) = (G, true);
        if i == 2 {
            c.stamp_ahead_s = f64::INFINITY;
        }
    });
    s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
    s
}

/// Member 2 is cut off from the others from `from` to `to`, in ms.
fn apart(seed: u64, from: i64, to: i64) -> Sim {
    let mut s = sim(seed, true);
    s.partition = Some((2, from, to));
    s
}

fn frame(ms: i64) -> Frame {
    Frame(ms as u64 * 60 / 1_000)
}

/// The frames below `MANY * 2` at which `i` serves something of `author`'s, with how many.
fn served(s: &Sim, i: usize, author: usize) -> Vec<(Frame, usize)> {
    let (n, who) = (&s.nodes[i], s.keys.key(author));
    let at = |f: Frame| n.entries_at(f).unwrap_or_default().iter().filter(|e| e.entry.author == who).count();
    (0..2 * MANY).map(|f| (Frame(f), at(Frame(f)))).filter(|(_, many)| *many > 0).collect()
}

/// How many of `author`'s that are stamped from `from` to before `to` member `i` serves, and how many there are.
fn within(s: &Sim, i: usize, author: usize, (from, to): (Frame, Frame)) -> (usize, usize) {
    let here = served(s, i, author).iter().filter(|(f, _)| (from..to).contains(f)).map(|(_, many)| many).sum();
    (here, s.submitted_at[author].iter().filter(|f| (from..to).contains(*f)).count())
}

fn held(s: &Sim, i: usize) -> Vec<(usize, Option<Option<Frame>>, u64)> {
    let who = |k: MemberKey| (0..s.nodes.len()).find(|j| s.keys.key(*j) == k).expect("one of the three");
    let mut held: Vec<_> = s.nodes[i].held_back().iter().map(|h| (who(h.who), h.again, h.count)).collect();
    held.sort_by_key(|h| h.0);
    held
}

/// Those `i` hears again.
fn back(s: &Sim, i: usize) -> Vec<MemberKey> {
    s.nodes[i].held_back().iter().filter(|h| matches!(h.again, Some(Some(_)))).map(|h| h.who).collect()
}

/// What the kicked member 1 did up to the kick, while member 2 didn't hear it: member 0 has it, and member 2 asks for it by its places before
/// the two worlds are put together (the course does, by what the other side's world holds).
fn ones_go_to_two(s: &mut Sim, kick: Frame) {
    go_to_two(s, 1, 0, kick);
}

/// The same with what member `of` did, from member `by`.
fn go_to_two(s: &mut Sim, of: usize, by: usize, until: Frame) {
    let author = s.keys.key(of);
    let all = (frame(2_900).0..=until.0).flat_map(|f| s.nodes[by].entries_at(Frame(f)).unwrap_or_default());
    let theirs: Vec<SignedEntry> = all.filter(|e| e.entry.author == author).cloned().collect();
    let (from, at) = (s.keys.key(by), HostTime(s.now));
    s.nodes[2].receive(from, Lane::Action, &encode(&Wire::Entries(theirs)), at).expect("good ones");
    let t = s.now / MS;
    s.run(t + 100);
}

/// Of member 2's entries from `seq` on none reaches member 0, while that is on.
fn kept_from_zero(s: &mut Sim, seq: u64) -> Rc<Cell<bool>> {
    let (on, two) = (Rc::new(Cell::new(true)), s.keys.key(2));
    let is_on = on.clone();
    s.drop_if = Some(Box::new(move |_, to, w| {
        let late = |e: &SignedEntry| e.entry.author == two && e.entry.seq >= seq;
        is_on.get()
            && to == 0
            && match w {
                Wire::Entries(es) => es.iter().any(late),
                Wire::Numbered { entries, .. } => entries.iter().any(|(_, e)| late(e)),
                _ => false,
            }
    }));
    on
}

/// Member 2 falls silent for good, and member 1 has the last second of what it did, which member 0 hasn't. It gets to member 0 by
/// member 1 later on, and has no effect there: it is here, its places aren't empty, no frame changes, and what is known of member 2 ends
/// before it. Once member 1 is known to have it in its world, it goes in as anything late: then the two have the same.
/// But not if it lies further back than ten seconds. Red if what comes late of somebody silent is taken in as it comes, and if the
/// two stay apart for good.
#[test]
fn what_comes_late_of_somebody_silent_goes_in_only_where_another_has_it() {
    for (seed, until, goes) in [(9701, 7_000, true), (9702, 15_000, false)] {
        let mut s = sim(seed, true);
        let on = kept_from_zero(&mut s, 40);
        s.down_from[2] = 3_000;
        s.run(until);
        assert_eq!(held(&s, 0), [(2, Some(None), 0)], "seed {seed}");
        on.set(false);
        let (one, two, first) = (s.keys.key(1), s.keys.key(2), s.submitted_at[2][39]);
        let all = (first.0..frame(3_100).0).flat_map(|f| s.nodes[1].entries_at(Frame(f)).unwrap_or_default());
        let late: Vec<SignedEntry> = all.filter(|e| e.entry.author == two).cloned().collect();
        assert!(late.len() > 10 && late[0].entry.seq == 40, "seed {seed}: {}", late.len());
        let _ = s.nodes[0].take_changed_from();
        let at = HostTime(s.now);
        s.nodes[0].receive(one, Lane::Action, &encode(&Wire::Entries(late.clone())), at).expect("good ones");
        s.run(until + 200);
        let many = late.len() as u64;
        assert_eq!(held(&s, 0), [(2, Some(None), many)], "seed {seed}");
        let acts: Vec<ActAt> =
            (late.iter()).map(|e| ActAt { author: two, chain: e.entry.chain, seq: e.entry.seq }).collect();
        assert!(
            acts.iter()
                .all(|a| s.nodes[0].is_held_back(a) && s.nodes[0].has_at(&pe_log::ChainKey::of(&late[0]), a.seq))
        );
        assert_eq!(within(&s, 0, 2, (first, frame(9_000))).0, 0, "seed {seed}");
        assert_eq!(within(&s, 1, 2, (first, frame(9_000))).0 as u64, many);
        assert_eq!(s.nodes[0].held_on(&acts[0].chain, 39, 39 + many), many);
        let changed = s.nodes[0].take_changed_from();
        assert!(changed.is_none_or(|f| f > frame(until - 1_000)), "seed {seed}: from {changed:?}");
        // Up to the last count of which nothing was missing, a quarter of a second before at most.
        let acts_to = Stating::silent(&s.nodes[0], &Everywhere)[0].acts;
        assert!(acts_to <= first && acts_to.0 + 16 > first.0, "{acts_to:?}, and {first:?} is held back");
        // Not from somebody who is apart, and not what isn't held back.
        assert!(!s.nodes[0].take_over(&two, &acts));
        assert!(!s.nodes[0].take_over(&one, &[ActAt { seq: 3, ..acts[0] }]));
        assert_eq!(s.nodes[0].take_over(&one, &acts), goes, "seed {seed}");
        let (here, left) = if goes { (many, 0) } else { (0, many) };
        assert_eq!(held(&s, 0), [(2, Some(None), left)]);
        assert_eq!(within(&s, 0, 2, (first, frame(9_000))).0 as u64, here);
        assert_eq!(s.nodes[0].take_changed_from(), goes.then_some(first));
        if goes {
            s.assert_same_served_below(&[0, 1], frame(until - 1_000));
        }
    }
}

/// Members 0 and 1 are apart from member 2 for six seconds, and member 2 kicks member 1 meanwhile. When they are together
/// again, what member 2 does from then on goes in at once, also what follows on something in its chain that is held back. What it did
/// before has no effect, so member 1 goes on in member 0's world. With all of it in, member 1 is out from the kick on, and members 0
/// and 2 have the same. If the world was put in as of a frame, nothing before that has changed. Red with the kick taken in as it comes,
/// with later entries held back as well, and with a change told from before that frame.
#[test]
fn a_kick_on_the_other_side_counts_once_all_goes_in() {
    for (seed, as_of) in [(9703, false), (9704, true)] {
        let mut s = apart(seed, 3_000, 9_000);
        s.run(4_000);
        remove(&mut s, 2, 1, RemoveReason::Admin);
        let kick = *s.submitted_at[2].last().unwrap();
        s.run(11_500);
        let one = s.keys.key(1);
        let [(2, Some(Some(again)), count)] = held(&s, 0)[..] else { panic!("seed {seed}: {:?}", held(&s, 0)) };
        assert!((frame(9_000)..frame(9_600)).contains(&again), "seed {seed}: {again:?}");
        let gap = (frame(3_100), again);
        let (served, made) = within(&s, 0, 2, gap);
        assert!(served == 0 && made > 100 && count as usize >= made, "seed {seed}: {served} of {made}, {count} held");
        let since = (again, frame(11_000));
        let (served, made) = within(&s, 0, 2, since);
        assert!(served == made && made > 20, "seed {seed}: {served} of {made} since {again:?}");
        assert!(Agreement::present(&s.nodes[0]).contains(&one) && !s.nodes[0].members_with_all().contains(&one));
        assert!(!Agreement::present(&s.nodes[2]).contains(&one));
        let ones = within(&s, 0, 1, (kick, frame(11_000)));
        assert!(ones.0 == ones.1 && ones.1 > 100, "seed {seed}: {ones:?}");
        // What its world holds up to then: nothing of the kick, and all that its own side did.
        let holds = HoldsBack::holds(&s.nodes[0]).expect("all of its side is here");
        assert_eq!(holds.until, Some(again));
        let head = |i: usize| holds.heads.iter().find(|h| h.author == s.keys.key(i)).expect("it did something").seq;
        assert!(s.submitted_at[2][head(2) as usize - 1] <= frame(3_100), "seed {seed}");
        assert_eq!(head(1), s.submitted_at[1].iter().filter(|f| **f < again).count() as u64);
        // What isn't in it begins right after that, and it says when: nobody else may still know.
        let twos = holds.heads.iter().find(|h| h.author == s.keys.key(2)).expect("it did something").chain;
        let run = holds.but.iter().find(|b| b.chain == twos).expect("its actions are held back");
        assert_eq!((run.from, run.stamp), (head(2) + 1, s.submitted_at[2][head(2) as usize]), "seed {seed}");

        ones_go_to_two(&mut s, kick);
        for i in [0, 2] {
            let _ = (s.nodes[i].take_changed_from(), s.nodes[i].take_members_from());
            let first = s.nodes[i].held_back()[0].again.flatten();
            let all = back(&s, i);
            s.nodes[i].take_in(&all, &[], first.filter(|_| as_of));
            let changed = s.nodes[i].take_changed_from().expect("a change");
            assert_eq!(changed < frame(3_500), !as_of, "seed {seed}: {i} from {changed:?}");
            assert!(!as_of || Some(changed) == first, "seed {seed}: {i} from {changed:?}");
        }
        assert!(!Agreement::present(&s.nodes[0]).contains(&one));
        assert_eq!(within(&s, 0, 1, (kick.next(), frame(11_000))).0, 0);
        s.assert_same_served_below(&[0, 2], frame(11_000));
    }
}

/// (Case 4, 727) Member 2 is apart for six seconds, and most of what it does is for nobody else. As long as its world isn't put together with this one, member 0 doesn't say of what it passed over that it was
/// for others: that is still to be worked out. From then on it does. Red with it said from the start.
#[test]
fn what_somebody_did_apart_is_not_said_to_be_for_others_until_it_is_in() {
    let mut s = apart(9717, 3_000, 9_000);
    s.nodes[2].goes_for_test = Some(Box::new(|e, _| e.entry.seq.is_multiple_of(20)));
    s.run(11_500);
    let two = s.keys.key(2);
    let says = |s: &mut Sim| {
        // At the end of the chain there is something of the kind most of the time, but not always.
        (0..20).any(|_| {
            let t = s.now / MS;
            s.run(t + 100);
            let holds = HoldsBack::holds(&s.nodes[0]).expect("all of its side is here");
            let of = |h: &&pe_seams::agree::ChainHead| h.author == two;
            let chain = holds.heads.iter().find(of).expect("it did something").chain;
            holds.passed.iter().any(|(c, _)| *c == chain)
        })
    };
    assert_eq!(back(&s, 0), [two]);
    assert!(held(&s, 0)[0].2 > 0, "nothing is held back: it tests nothing");
    assert!(!says(&mut s));
    s.nodes[0].take_in(&[two], &[], None);
    assert!(says(&mut s));
}

/// Once all that somebody did apart is in on both sides, what they have can differ only by mistake. That is told of as of any two who
/// differ, though they don't count yet, so that their places are put right: else they would never count again. As long as something of theirs
/// waits, or the two went by different actions, they aren't compared; and a newer statement that has yet to come takes nothing back.
/// Red without it, with whoever isn't in yet compared as well, and with the newest frame alone looked at.
#[test]
fn whoever_is_back_and_has_only_other_places_is_told_of() {
    let mut s = apart(9711, 3_000, 8_000);
    let (zero, two) = (s.keys.key(0), s.keys.key(2));
    let mut at = 9_000;
    let mut state = |s: &mut Sim, change: fn(&mut pe_seams::statement::With)| {
        at += 1_000;
        s.run(at);
        let f = frame(at).0 / G * G - G;
        all_state(s, &[0, 1], f);
        let mut theirs = fine(s, 2, f);
        theirs.with.iter_mut().for_each(change);
        s.nodes[2].state(theirs, Heard::default());
        s.run(at + 200);
        Stating::apart(&s.nodes[0], Frame(f))
    };
    assert_eq!(state(&mut s, |w| w.both = Short([1; 16])), [], "their actions aren't in");
    let all = back(&s, 0);
    s.nodes[0].take_in(&all, &[], None);
    assert_eq!(state(&mut s, |w| w.acts = Short([1; 16])), [], "they went by others");
    let both = [(zero.min(two), zero.max(two))];
    assert_eq!(state(&mut s, |w| w.both = Short([1; 16])), both);
    // The next one, of which theirs is still on its way.
    let next = frame(12_500).0 / G * G;
    s.run(12_500);
    all_state(&mut s, &[0, 1], next);
    assert_eq!(Stating::apart(&s.nodes[0], Frame(next)), both);
    assert_eq!(state(&mut s, |_| ()), []);
}

/// Somebody falls silent, is heard again and falls silent once more before what they did is in. What went in at once in between stays,
/// what they did in both times apart is held back. Red with one time apart taken for the other.
#[test]
fn a_second_time_apart_leaves_what_went_in_between_them() {
    let mut s = apart(9705, 3_000, 8_000);
    s.run(9_500);
    let Some((_, Some(Some(first)), _)) = held(&s, 0).first().copied() else { panic!("{:?}", held(&s, 0)) };
    s.partition = Some((2, 9_500, 15_000));
    s.run(17_000);
    let Some((_, Some(Some(second)), count)) = held(&s, 0).first().copied() else { panic!("{:?}", held(&s, 0)) };
    assert!(second >= frame(15_000), "{second:?}");
    let part = |a: Frame, b: Frame| within(&s, 0, 2, (a, b));
    let (between, last) = (part(first, frame(9_400)), part(second, frame(16_500)));
    assert!(between.0 == between.1 && between.1 > 10, "{between:?}");
    assert!(last.0 == last.1 && last.1 > 10, "{last:?}");
    let gaps = [part(frame(3_100), first), part(frame(9_700), second)];
    assert!(
        gaps.iter().all(|(here, made)| *here == 0 && *made > 50) && count as usize > gaps[0].1 + gaps[1].1,
        "{gaps:?}"
    );
    let all = back(&s, 0);
    s.nodes[0].take_in(&all, &[], None);
    let all = back(&s, 2);
    s.nodes[2].take_in(&all, &[], None);
    s.assert_same_served_below(&[0, 2], frame(16_500));
}

/// Somebody who is back counts as silent for settling, however much they state, until all of theirs is in and a statement of theirs
/// fits: one made with the same actions. Red if they count as soon as they are heard, and with a fit asked only of frames that aren't
/// settled yet, since the others settle without them.
#[test]
fn whoever_is_back_counts_once_their_world_fits() {
    let mut s = apart(9706, 3_000, 8_000);
    let (one, two) = (s.keys.key(1), s.keys.key(2));
    let mut at = 9_000;
    let mut state = |s: &mut Sim, fits: bool| {
        at += 1_000;
        s.run(at);
        let f = frame(at).0 / G * G - G;
        all_state(s, &[0, 1], f);
        let mut theirs = fine(s, 2, f);
        if !fits {
            theirs.with.iter_mut().for_each(|w| w.acts = Short([1; 16]));
        }
        // As fast as they are, the two settle before it gets here.
        s.run(at + 100);
        let settled = s.nodes[0].settle_parts(&Everywhere);
        s.nodes[2].state(theirs, Heard::default());
        s.run(at + 200);
        let _ = s.nodes[0].settle_parts(&Everywhere);
        (settled == Some(Frame(f)), Stating::silent(&s.nodes[0], &Everywhere).iter().map(|x| x.who).collect::<Vec<_>>())
    };
    assert_eq!(state(&mut s, true), (true, vec![two]), "its actions aren't in");
    let all = back(&s, 0);
    s.nodes[0].take_in(&all, &[], None);
    // What it stated before was made without them.
    let from = s.nodes[0].take_changed_from().expect("theirs are in");
    s.nodes[0].reopen_from(from.next());
    s.nodes[0].withdraw_from(from);
    assert_eq!(state(&mut s, false), (true, vec![two]), "it has others in");
    assert_eq!(state(&mut s, true), (true, vec![]));
    assert!(s.nodes[0].held_back().is_empty());
    assert_eq!(state(&mut s, true), (false, vec![]), "it is waited for again");
    assert_eq!(s.nodes[0].parts_wait_for(Frame(frame(at).0 / G * G - G), &Everywhere), []);
    assert!(Agreement::present(&s.nodes[0]).contains(&one));
}

/// Whoever is back signed an action for the last frame there is while they were away, with a game that sets itself no bound. They count
/// from about when they were heard again, as anybody does, and all of theirs can go in; the wild one has no effect. Red with what is held
/// back counted as far ahead as it is stamped: the others' games end there.
#[test]
fn a_stamp_far_ahead_doesn_t_keep_whoever_is_back_apart() {
    let mut s = with_a_wild_one(9712);
    s.partition = Some((2, 3_000, 8_000));
    s.run(7_000);
    // All of it is held back before they are heard again.
    let many = wild_of_two(&mut s);
    assert!(many > 50, "{many}");
    s.run(9_500);
    for i in 0..2 {
        let h = held(&s, i);
        let [(2, Some(Some(again)), many)] = h[..] else { panic!("{h:?}") };
        assert!(again > frame(7_900) && again < frame(10_000) && many > 50, "{h:?}");
        let who = back(&s, i);
        s.nodes[i].take_in(&who, &[], None);
        assert_eq!(s.nodes[i].held_ahead().0, 1, "the wild one waits for its frame");
    }
    s.run(9_600);
    let (here, made) = within(&s, 0, 2, (Frame(0), frame(6_900)));
    assert!(here == made && made > 100, "{here} of {made}");
}

/// What member 0's course goes by here: all of its node, and nothing noted anywhere.
struct OfNode<'a>(&'a Node, Frame);

impl pe_diverge::course::Here for OfNode<'_> {
    fn log(&self) -> &dyn HoldsBack {
        self.0
    }
    fn present(&self) -> Frame {
        self.1
    }
    fn settled(&self) -> Frame {
        Frame(self.1.0.saturating_sub(60))
    }
    fn shared_to(&self) -> Frame {
        Frame(0)
    }
    fn noted(&self, _: Frame) -> Option<Noted> {
        Some(Noted::default())
    }
    fn where_they_were(&self, _: &Whose, _: Frame) -> Noted {
        Noted::default()
    }
    fn has(&self, _: &CellKey) -> bool {
        true
    }
    fn had(&self, _: &MemberKey, _: &CellKey, _: Frame) -> Option<Frame> {
        None
    }
    fn known_before(&self, _: Frame) -> pe_seams::presence::KnownBefore {
        Default::default()
    }
    fn left(&self, _: &MemberKey) -> Option<Frame> {
        None
    }
    fn steps_before(&self) -> u64 {
        0
    }
    fn works_out(&self, _: &CellKey) -> bool {
        true
    }
    fn came_to(&self, _: &MemberKey, _: &std::collections::BTreeSet<CellKey>, _: Frame) -> BTreeMap<CellKey, Frame> {
        BTreeMap::new()
    }

    fn begins(&self, cells: &BTreeMap<CellKey, Frame>, _: bool) -> Option<std::collections::BTreeSet<CellKey>> {
        Some(cells.keys().copied().collect())
    }
    fn agreed(&self, _: &Whose) -> Option<(Answer, Frame)> {
        None
    }
}

/// Member 0's course runs until `to`, in ms, and asks those of `with`, who answer at once with what they hold. When it asked, in ms, and
/// how often there was anything else to do.
fn course_runs(s: &mut Sim, c: &mut Course, with: &[usize], to: i64) -> (Vec<i64>, usize) {
    let (mut asked, mut others) = (Vec::new(), 0);
    let who: Vec<MemberKey> = with.iter().map(|i| s.keys.key(*i)).collect();
    for ms in (s.now / MS + 100..=to).step_by(100) {
        s.run(ms);
        let now = HostTime(s.now);
        for d in c.tick(now, &who, &OfNode(&s.nodes[0], frame(ms))) {
            match d {
                Do::Ask { to, what } => {
                    let i = with.iter().find(|i| s.keys.key(**i) == to).expect("one of those who can be asked");
                    asked.push(ms);
                    let noted = Noted { reaches: frame(ms), ..Noted::default() };
                    c.noted(to, &what, HoldsBack::holds(&s.nodes[*i]).map(|h| (h, noted)), false, now);
                }
                Do::Say { to, of, went: Some(_) } => c.heard(to, of, Some(vec![]), now),
                Do::Say { .. } => {}
                _ => others += 1,
            }
        }
    }
    (asked, others)
}

/// Member 2's next action is stamped for the last frame there is.
fn does_a_wild_one(s: &mut Sim) -> SignedEntry {
    let wild = s.builders[2].next_unsigned(Class::Input, Frame(u64::MAX), vec![0u8; 8].into());
    let wild = s.nodes[2].submit(wild).expect("member 2 sets no bound");
    s.submitted[2].push(wild.id());
    s.submitted_at[2].push(Frame(u64::MAX));
    wild
}

/// Member 2 does so, and it gets to the other two, each by the other, while they don't hear member 2, with all it did since the last they
/// have. How many are held back then.
fn wild_of_two(s: &mut Sim) -> u64 {
    let wild = does_a_wild_one(s);
    let (two, at) = (s.keys.key(2), HostTime(s.now));
    let since =
        (frame(2_400).0..=frame(s.now / MS).0).flat_map(|f| s.nodes[2].entries_at(Frame(f)).unwrap_or_default());
    let mut all: Vec<SignedEntry> = since.filter(|e| e.entry.author == two).cloned().collect();
    all.push(wild);
    for i in 0..2 {
        let other = s.keys.key(1 - i);
        s.nodes[i].receive(other, Lane::Action, &encode(&Wire::Entries(all.clone())), at).expect("good ones");
    }
    let t = s.now / MS;
    s.run(t + 100);
    let [(2, Some(None), many)] = held(s, 0)[..] else { panic!("{:?}", held(s, 0)) };
    assert_eq!(held(s, 1), held(s, 0));
    many
}

fn course_of_zero(s: &Sim) -> Course {
    Course::new(pe_diverge::course::Config { me: s.keys.key(0), hz: 60.0, strip: 1.0 })
}

/// (@chunks-reviewer) All that is held back of somebody who is back is one action stamped for the last frame there is. No history has it,
/// so nobody is ever told to take it in. It goes in by itself, waits for its frame like anybody's, and they count again. Red with it held
/// back: everybody asks everybody for their notes every ten seconds, for good.
#[test]
fn one_wild_stamp_alone_keeps_nobody_apart() {
    let mut s = with_a_wild_one(9713);
    s.partition = Some((2, 3_000, 8_000));
    s.run(2_500);
    s.every_ms[2] = 0;
    s.run(6_000);
    assert_eq!(wild_of_two(&mut s), 1, "nothing else is held back");
    let mut c = course_of_zero(&s);
    let (asked, others) = course_runs(&mut s, &mut c, &[1, 2], 36_000);
    assert!(!asked.is_empty() && others == 0, "it looked, and there was nothing to do: {asked:?}, {others}");
    assert!(asked.iter().all(|ms| *ms < 24_000), "it goes on asking: {asked:?}");
    let h = s.nodes[0].held_back();
    assert!(h.len() == 1 && (h[0].count, h[0].first) == (0, None), "{h:?}");
    assert_eq!(s.nodes[0].held_ahead().0, 1, "it waits for its frame");
    let f = frame(36_000).0 / G * G - G;
    all_state(&mut s, &[0, 1, 2], f);
    s.run(36_200);
    let _ = s.nodes[0].settle_parts(&Everywhere);
    assert!(s.nodes[0].held_back().is_empty(), "they count again: {:?}", s.nodes[0].held_back());
}

/// (@chunks-reviewer) The same action, but their game ended and they were let in anew: nobody can name it as one of the old game, since its
/// stamp is later than that. Red with it held back, as above.
#[test]
fn a_wild_stamp_of_an_old_game_leaves_nothing_to_ask_for() {
    let mut s = with_a_wild_one(9714);
    s.run(2_500);
    s.every_ms[2] = 0;
    s.down_from[2] = 3_000;
    s.run(6_000);
    assert_eq!(wild_of_two(&mut s), 1, "nothing else is held back");
    remove(&mut s, 1, 2, RemoveReason::Admin);
    s.run(6_500);
    admit(&mut s, 1, 2, 1);
    s.run(7_000);
    let h = s.nodes[0].held_back();
    assert!(h.len() == 1 && h[0].anew.is_some() && (h[0].count, h[0].first, h[0].old) == (0, None, None), "{h:?}");
    let mut c = course_of_zero(&s);
    let (asked, others) = course_runs(&mut s, &mut c, &[1], 30_000);
    assert_eq!((asked, others), (vec![], 0));
}

/// Where everybody gets everything, nothing is ever held back: whoever was away has all of theirs in as soon as it is here.
#[test]
fn nothing_is_held_back_where_everybody_gets_everything() {
    let mut s = sim(9707, false);
    s.partition = Some((2, 3_000, 9_000));
    s.run(12_000);
    for n in &mut s.nodes {
        assert!(n.held_back().is_empty() && Agreement::holds_back(n).is_none());
    }
    let (here, made) = within(&s, 0, 2, (Frame(0), frame(11_000)));
    assert!(here == made && made > 150, "{here} of {made}");
    s.assert_same_served_below(&[0, 1, 2], frame(11_000));
}

/// Somebody's game ended, and an admin let them in anew. They count at once, and what turns up of their old game is held back still, until
/// it is named. Red if it goes in with the first of their new game, and if they stay silent for the rest.
#[test]
fn what_an_old_game_did_stays_held_back_when_its_player_is_let_in_anew() {
    let mut s = sim(9708, true);
    let on = kept_from_zero(&mut s, 40);
    s.down_from[2] = 3_000;
    s.run(7_000);
    remove(&mut s, 1, 2, RemoveReason::Admin);
    s.run(7_500);
    admit(&mut s, 1, 2, 1);
    s.run(8_000);
    on.set(false);
    let (one, two, first) = (s.keys.key(1), s.keys.key(2), s.submitted_at[2][39]);
    let all = (first.0..frame(3_100).0).flat_map(|f| s.nodes[1].entries_at(Frame(f)).unwrap_or_default());
    let late: Vec<SignedEntry> = all.filter(|e| e.entry.author == two).cloned().collect();
    let at = HostTime(s.now);
    s.nodes[0].receive(one, Lane::Action, &encode(&Wire::Entries(late.clone())), at).expect("good ones");
    s.run(8_100);
    let h = s.nodes[0].held_back();
    assert_eq!((h.len(), h[0].again, h[0].count), (1, None, late.len() as u64), "{h:?}");
    assert!(h[0].anew.is_some_and(|f| f > frame(7_400)) && late.len() > 10, "{h:?}");
    assert_eq!(within(&s, 0, 2, (first, frame(4_000))).0, 0);
    // Named, it goes in, as far as it is named.
    let last = &late[4].entry;
    s.nodes[0].take_in(&[], &[(last.chain, 1, last.seq)], None);
    assert_eq!(within(&s, 0, 2, (first, frame(4_000))).0, 5);
    assert_eq!(s.nodes[0].held_back()[0].count, late.len() as u64 - 5);
}

/// Member `j` comes in by an `Admit` of member `i`'s, in its `game`th game, from an image of member 0's of just after it. The frame of the `Admit`.
fn comes_in(s: &mut Sim, i: usize, j: usize, game: u32) -> Frame {
    comes_in_with(s, i, j, game, None)
}

/// The same, with the heads as `giver`'s own world has them, if there is one.
fn comes_in_with(s: &mut Sim, i: usize, j: usize, game: u32, giver: Option<usize>) -> Frame {
    // So that they may let in somebody else in turn.
    let _ = admit(s, i, j, pe_seams::ROLE_ADMIN);
    let at = s.let_in[j].expect("it wasn't a member");
    let t = s.now / MS;
    s.run(t + 600);
    let base = frame(t + 300);
    let table = Agreement::present_table(&s.nodes[0]);
    let others: Vec<usize> = (0..s.nodes.len()).filter(|k| *k != j).collect();
    let heads = match giver {
        Some(g) => s.nodes[g].holds_below(base).heads,
        None => heads_below(s, &others, base),
    };
    let mut cfg = s.base.clone();
    (cfg.state_every, cfg.parts_only) = (G, true);
    let me = s.keys.key(j);
    cfg.members = table.members().keys().copied().filter(|k| *k != me).collect();
    cfg.members.sort();
    let node = Node::awaiting_base(cfg, Box::new(s.keys.signer(j)), Box::new(s.keys.clone()), HostTime(s.now));
    s.nodes[j] = node;
    s.nodes[j].let_in(at);
    Stating::go_on_without(&mut s.nodes[j], true);
    s.builders[j] = EntryBuilder::restarted(&s.keys, j, game);
    s.submitted[j].clear();
    s.submitted_at[j].clear();
    s.absent[j] = false;
    s.nodes[j].rebase(crate::JoinBase { frame: base, table, heads });
    s.every_ms[j] = s.every_ms[0];
    at
}

/// (Case 4, `l4-729c`, @provenance-eng) Member 1 does nothing any more before member 2 comes in, so of that chain 2 knows only what its own start names. Then 2 is cut off for a while and
/// comes back. What its world holds names that chain all along, as far as it went, and 2 gives member 3 their start: 3 lacks nothing from before it, and settles on. Red with only
/// what ever came here asked: 3 took the first action of that chain for missing, called for a start from before it, and stood still for good.
#[test]
fn whoever_was_apart_still_names_a_chain_that_had_ended_before_their_start() {
    let mut s = Sim::build(4, 2, 9733, |_, c| (c.state_every, c.parts_only) = (G, true));
    s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
    s.run(3_000);
    s.every_ms[1] = 0;
    s.run(4_000);
    comes_in(&mut s, 0, 2, 0);
    let one = s.keys.key(1);
    let end = (s.submitted[1].len() as u64, *s.submitted[1].last().expect("it did something"));
    let of_one = |holds: pe_seams::holding::Holds| -> Vec<(u64, EntryRef)> {
        holds.heads.iter().filter(|h| h.author == one).map(|h| (h.seq, h.entry)).collect()
    };
    s.partition = Some((2, 6_000, 11_000));
    for (ms, apart) in [(5_900, false), (10_500, true), (13_000, true)] {
        s.run(ms);
        assert_eq!(held(&s, 2).iter().any(|h| h.0 == 1), apart, "at {ms} ms");
        assert_eq!(of_one(s.nodes[2].holds_below(frame(5_500))), [end], "at {ms} ms");
        // From before its start it knows nothing.
        assert!(of_one(s.nodes[2].holds_below(frame(2_000))).is_empty(), "at {ms} ms");
    }
    assert!(served(&s, 2, 1).is_empty(), "something of member 1's came to member 2: it tests nothing");
    for i in 0..3 {
        let back = back(&s, i);
        assert_eq!(back.len(), if i == 2 { 2 } else { 1 }, "all are heard again at {i}");
        s.nodes[i].take_in(&back, &[], None);
    }
    s.run(13_500);
    assert_eq!(of_one(HoldsBack::holds(&s.nodes[2]).expect("all is in")), [end]);

    comes_in_with(&mut s, 0, 3, 0, Some(2));
    let t = s.now / MS;
    s.run(t + 3_000);
    let lacks: Vec<_> = s.events[3].iter().filter(|e| matches!(e, AgreeEvent::BelowBase { .. })).collect();
    assert!(lacks.is_empty(), "{lacks:?}");
    let h = pe_seams::EntrySource::horizon(&s.nodes[3]).expect("an h");
    assert!(h.0 + 60 > frame(s.now / MS).0, "it stands at {h:?} at {} ms", s.now / MS);
}

/// (Case 4, `l4-742b`, @provenance-eng, @world-chunks) A return is planned by where each head lies that a world names. Of a chain that had ended before a member's own start nothing is here, and it ends where that
/// start says. So too if its author does something again later on, for every frame before that. Without an answer that member can't say what its own world holds, and plans no return at all: what the one who was away
/// did is lost. Red with a chain only looked for among those of which something is here, and with nothing known of what is from before that.
#[test]
fn whoever_names_a_head_can_say_where_it_lies() {
    let mut s = Sim::build(3, 2, 9741, |_, c| (c.state_every, c.parts_only) = (G, true));
    s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
    s.run(3_000);
    let every = std::mem::take(&mut s.every_ms[1]);
    s.run(4_000);
    comes_in(&mut s, 0, 2, 0);
    let one = s.keys.key(1);
    let end = s.submitted[1].len() as u64;
    let at = frame(5_500);
    let chain = s.nodes[0].holds_below(at).heads.into_iter().find(|h| h.author == one).expect("it did something").chain;
    s.partition = Some((2, 6_000, 11_000));
    for ms in [5_900, 10_500, 13_000, 14_000] {
        s.run(ms);
        for i in [0, 2] {
            let n = &s.nodes[i];
            let heads = n.holds_below(at).heads;
            assert!(heads.iter().any(|h| (h.chain, h.seq) == (chain, end)), "member {i} at {ms} ms doesn't name it");
            for h in heads {
                assert_eq!(n.last_place(&h.chain, h.seq, at), Some(h.seq), "member {i} at {ms} ms: {h:?}");
            }
            // As far as it goes by now.
            let last = n.chains_of(&one).into_iter().find(|(c, _)| *c == chain).map_or(end, |(_, last)| last);
            assert_eq!(last > end, ms == 14_000, "member {i} at {ms} ms: it tests nothing");
            assert_eq!(n.last_place(&chain, last, at), Some(end), "member {i} at {ms} ms");
        }
        if ms == 13_000 {
            s.every_ms[1] = every;
        }
    }
}

/// (Case of `who_comes_back_after_somebody_else_joined`; batch 653) While member 2 is away member 0 lets in 3, and 3 lets in 4. Once 2 hears them again, both are held back like whoever let them in, with
/// all they did from their first action on, though 2 had settled beyond that. That is so too where an entry names somebody a second time, for another role or since they left and came in again
/// (@chunks-reviewer). All of it goes in at once with the entries that let them in, and from then on they are members like any. Red with them left as somebody unknown: what they did
/// before 2 settled changes nothing, or only a part of it is there and nobody notices.
#[test]
fn whom_the_other_side_let_in_is_held_back_with_them() {
    let mut s = Sim::build(5, 3, 9731, |_, c| (c.state_every, c.parts_only) = (G, true));
    s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
    s.partition = Some((2, 3_000, 9_000));
    s.run(4_500);
    let three = comes_in(&mut s, 0, 3, 0);
    s.run(5_500);
    comes_in(&mut s, 3, 4, 0);
    s.run(6_700);
    let _ = admit(&mut s, 0, 3, pe_seams::ROLE_ADMIN | 1);
    remove(&mut s, 0, 4, RemoveReason::Admin);
    s.every_ms[4] = 0;
    s.run(7_200);
    let four = comes_in(&mut s, 3, 4, 1);
    s.run(8_900);
    assert!(s.nodes[2].present_table().members().len() == 3, "nobody told member 2 of them");
    // Alone it settled up to there.
    all_state(&mut s, &[2], 24 * G);
    s.nodes[2].settle_parts(&Everywhere);
    s.run(11_000);
    let h = held(&s, 2);
    let who: Vec<usize> = h.iter().map(|h| h.0).collect();
    assert_eq!(who, [0, 1, 3, 4], "{h:?}");
    assert!(h.iter().all(|h| matches!(h.1, Some(Some(_)))), "all are heard again: {h:?}");
    let until = s.nodes[2].held_back().iter().filter_map(|h| h.again?).max().expect("heard");
    for (i, at) in [(3, three), (4, four)] {
        let (_, again, here) = h.iter().find(|h| h.0 == i).expect("held");
        // From the frame on at which they are heard again it isn't held back.
        let again = again.flatten().expect("heard");
        let did = s.submitted_at[i].iter().filter(|f| **f < again).count() as u64;
        assert!(did > 20 && here + 2 >= did, "member {i}, in at {at:?}: {here} of {did} are here");
    }
    assert!(HoldsBack::all_here(&s.nodes[2], until), "all of it is known to be here");

    let whole: Vec<MemberKey> = [0, 1, 3, 4].map(|i| s.keys.key(i)).into();
    s.nodes[2].take_in(&whole, &[], Some(until));
    s.run(11_500);
    let members = s.nodes[2].present_table();
    assert!([3, 4].iter().all(|i| members.members().contains_key(&s.keys.key(*i))), "both are members");
    assert!(held(&s, 2).iter().all(|h| h.2 == 0), "nothing is held back any more: {:?}", held(&s, 2));
    for (i, at) in [(3, three), (4, four)] {
        let (here, did) = within(&s, 2, i, (at, frame(11_000)));
        assert_eq!(here, did, "member {i}'s actions count, all of them");
        assert_eq!(within(&s, 0, i, (at, frame(11_000))), (did, did));
    }
}

/// (@chunks-reviewer) Member 0 lets in 3 while 2 is away, and then goes without a word. Member 2 hears 3 all the same, and knows of all they did. Red with 3 there only as long as 0 is.
#[test]
fn whom_somebody_let_in_who_is_gone_since_is_heard_by_themselves() {
    let mut s = Sim::build(4, 3, 9732, |_, c| (c.state_every, c.parts_only) = (G, true));
    s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
    s.partition = Some((2, 3_000, 9_000));
    s.run(4_500);
    comes_in(&mut s, 0, 3, 0);
    s.down_from[0] = 7_000;
    s.run(9_500);
    assert_eq!(held(&s, 2).iter().map(|h| h.0).collect::<Vec<_>>(), [0, 1], "nobody told it of 3 yet");
    go_to_two(&mut s, 0, 1, frame(7_000));
    s.run(11_000);
    let h = held(&s, 2);
    let [(0, Some(None), _), (1, Some(Some(_)), _), (3, Some(Some(until)), here)] = h[..] else { panic!("{h:?}") };
    let did = s.submitted_at[3].iter().filter(|f| **f < until).count() as u64;
    assert!(did > 20 && here + 2 >= did && HoldsBack::all_here(&s.nodes[2], until), "{here} of {did} are here");
}

/// Somebody is heard again, but the two worlds never become one, and so they leave and are let in anew. From then on they are a newcomer, and only what their old game did apart stays held
/// back. Red with somebody who is heard again left as they are: they would stay apart for good.
#[test]
fn whoever_is_let_in_anew_after_they_were_heard_again_is_a_newcomer() {
    let mut s = apart(9721, 3_000, 8_000);
    s.run(9_500);
    let h = held(&s, 0);
    assert!(matches!(h[..], [(2, Some(Some(_)), many)] if many > 10), "heard again, and still apart: {h:?}");
    remove(&mut s, 1, 2, RemoveReason::Admin);
    s.run(10_000);
    admit(&mut s, 1, 2, 1);
    s.run(11_000);
    let now = held(&s, 0);
    assert!(
        matches!(now[..], [(2, None, many)] if many >= h[0].2),
        "a newcomer, and the old game is held back as before: {now:?}"
    );
}

/// (@chunks-reviewer) Somebody's game ends with no word. The others go on without them and settle far beyond what they stated, and then an admin lets their new game in by a
/// `Return`: nobody saw them go. What the new game does and states is none of what the old one did, so what is said of the old one stays the same. Red with their newest action
/// named, which is one of the new game's, and with what they had stated by the `Return` not noted: then no statement of theirs is named at all, or one of the new game's.
#[test]
fn what_is_said_of_an_old_game_that_fell_silent_stays_when_a_return_brings_its_player_back() {
    for parts in [true, false] {
        let mut s = sim(9717, parts);
        // Whoever comes back starts by this.
        (s.base.state_every, s.base.parts_only) = (G, parts);
        let one = s.keys.key(1);
        s.run(1_000);
        all_state(&mut s, &[0, 1, 2], 2 * G);
        s.run(1_500);
        for i in [0, 2] {
            assert_eq!(s.nodes[i].settle_parts(&Everywhere), Some(Frame(2 * G)), "parts {parts}: member {i}");
        }
        let number = s.nodes[1].last_number();
        assert!(number > 0, "they stated something");
        s.down_from[1] = 2_000;
        s.every_ms[1] = 0;
        s.run(6_700);
        all_state(&mut s, &[0, 2], 22 * G);
        s.run(7_000);
        for i in [0, 2] {
            assert_eq!(s.nodes[i].settle_parts(&Everywhere), Some(Frame(22 * G)), "parts {parts}: {i} without them");
        }
        let at = protocol(&mut s, 0, Return::of_member(one).encode());
        s.run(8_000);
        let say = |s: &Sim, i: usize| s.nodes[i].parted_from(&one, at, None, &[], &Everywhere).expect("a world");
        let first = [0, 2].map(|i| say(&s, i));
        for p in &first {
            assert_eq!(p.last, number, "parts {parts}: {p:?}");
            assert!(p.act.0 >= frame(1_400) && p.act.0 <= frame(2_000), "parts {parts}: {p:?}");
        }

        new_game(&mut s, at, &[0, 1, 2]);
        Stating::go_on_without(&mut s.nodes[1], true);
        s.run(9_500);
        for i in [0, 2] {
            let acts = served(&s, i, 1).iter().filter(|(f, _)| *f > at).count();
            assert!(acts > 5, "parts {parts}: {acts} frames with something of the new game at {i}: it tests nothing");
        }
        let f = s.clock.frame_at(HostTime(s.now)).expect("a frame").0 / G * G - G;
        let next = signed(&s, 1, (1 << 32) + 1, fine(&s, 1, f));
        let now = HostTime(s.now);
        for i in [0, 2] {
            s.nodes[i].receive(one, Lane::Protocol, &encode(&Wire::Statement(next.clone())), now).expect("signed");
        }
        let then = [0, 2].map(|i| say(&s, i));
        assert_eq!(then.map(|p| (p.last, p.act)), first.map(|p| (p.last, p.act)), "parts {parts}");
    }
}

/// (@chunks-reviewer) Somebody's line breaks as they state something, and it reaches only member 0. Member 0 passes it on as soon as they count as silent, so both name it as the
/// last one of their old game after a `Return`, though member 0 has settled far beyond it by then and has it no more. Where the others don't go on without somebody silent, it is
/// passed on at the `Return`. Red without either: member 2 names the one before, the two never agree, that end never becomes known, and nothing settles any more.
#[test]
fn the_last_statement_of_somebody_silent_gets_to_all_who_go_on() {
    for on in [true, false] {
        let mut s = sim(9718, on);
        s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, on));
        let one = s.keys.key(1);
        s.run(1_000);
        all_state(&mut s, &[0, 1, 2], 2 * G);
        s.run(1_500);
        let before = s.nodes[1].last_number();
        s.drop_if = Some(Box::new(|from, to, w| (from, to) == (1, 2) && matches!(w, Wire::Statement(_))));
        all_state(&mut s, &[0, 1, 2], 4 * G);
        s.run(2_000);
        let number = s.nodes[1].last_number();
        assert!(number > before && before > 0, "{number} after {before}");
        s.drop_if = None;
        s.down_from[1] = 2_000;
        s.every_ms[1] = 0;
        s.run(6_700);
        if on {
            all_state(&mut s, &[0, 2], 22 * G);
            s.run(7_000);
            assert_eq!(s.nodes[0].settle_parts(&Everywhere), Some(Frame(22 * G)), "without them");
        }
        let at = protocol(&mut s, 0, Return::of_member(one).encode());
        s.run(8_000);
        let last = [0, 2].map(|i| s.nodes[i].parted_from(&one, at, None, &[], &Everywhere).expect("a world").last);
        assert_eq!(last, [number; 2], "going on without them: {on}");
    }
}

/// Members 1 and 2 are each on their own for a while and are both back. What only one of them did goes in, and the other's stays held
/// back. This member's world is a mixture from where the other was heard again on, until that is in too: then it holds what everybody's
/// does, and says so. Red if all who are heard again go in with the first, and if it goes on saying where its side ended.
#[test]
fn those_who_come_back_go_in_one_after_the_other() {
    let mut s = apart(9709, 3_000, 8_000);
    s.run(9_500);
    let (one, two) = (s.keys.key(1), s.keys.key(2));
    // Member 0 hears neither for a while.
    s.partition = Some((0, 9_500, 15_000));
    s.run(17_000);
    let h = held(&s, 0);
    let [(1, Some(Some(first)), ones), (2, Some(Some(second)), twos)] = h[..] else { panic!("{h:?}") };
    assert!(ones > 50 && twos > 100, "{h:?}");
    let until = |s: &Sim| HoldsBack::holds(&s.nodes[0]).expect("all of its side is here").until;
    assert_eq!(until(&s), Some(first.min(second)));
    s.nodes[0].take_in(&[one], &[], None);
    assert_eq!(held(&s, 0), [(1, Some(Some(first)), 0), (2, Some(Some(second)), twos)]);
    s.run(17_100);
    assert_eq!(until(&s), Some(second));
    let holds = HoldsBack::holds(&s.nodes[0]).expect("still");
    let heads = holds.heads.iter().find(|h| h.author == one).expect("it did something").seq;
    assert!(s.submitted_at[1][heads as usize] >= second && s.submitted_at[1][heads as usize - 1] < second);
    s.nodes[0].take_in(&[two], &[], None);
    s.run(17_200);
    assert_eq!(until(&s), None);
    assert!(HoldsBack::holds(&s.nodes[0]).expect("still").but.is_empty());
}

/// What a place says of a chain: the last one up to it that is stamped below a frame, also of what is held back, and nothing of what
/// isn't here yet.
#[test]
fn a_chain_is_known_as_far_as_it_is_here() {
    let mut s = apart(9710, 3_000, 9_000);
    s.run(11_000);
    let (n, two) = (&s.nodes[0], s.keys.key(2));
    let [(chain, last)] = n.chains_of(&two)[..] else { panic!("{:?}", n.chains_of(&two)) };
    let at = |seq: u64| s.submitted_at[2][seq as usize - 1];
    let mid = frame(6_000);
    let below = s.submitted_at[2].iter().filter(|f| **f < mid).count() as u64;
    assert_eq!(n.last_place(&chain, last, mid), Some(below), "it is held back, and here");
    assert_eq!(n.last_place(&chain, below - 3, mid), Some(below - 3));
    assert_eq!(n.last_place(&chain, last + 1, mid), None);
    assert_eq!(n.stamp_from(&chain, below), Some(at(below)));
    assert!(n.all_here(mid) && !n.all_here(frame(20_000)));
}

/// What is held back stays in memory while what came after it goes to the disk, so memory begins behind it. What a chain did before it is still known to end
/// right there. Red with the place at which memory begins given for it: then nobody ever saw again that anything was held back.
#[test]
fn what_is_held_back_is_found_when_what_came_after_it_has_left_memory() {
    let mut s = Sim::with(3, 9716, |c| (c.state_every, c.parts_only, c.keep_s) = (G, true, 1.0));
    let log = || {
        let dir = std::path::Path::new("spill");
        crate::spill::Spill::create(crate::store::SimFs::new(), dir, crate::spill::DEFAULT_CAP_BYTES).unwrap()
    };
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(|n| n.with_spill(Box::new(log()))).collect();
    s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
    s.partition = Some((2, 3_000, 9_000));
    s.run(16_000);
    let (n, two) = (&s.nodes[0], s.keys.key(2));
    let holds = n.holds_below(frame(15_900));
    let head = holds.heads.iter().find(|h| h.author == two).expect("it did something");
    let run = *holds.but.iter().find(|b| b.chain == head.chain).expect("some of it is held back");
    let key = pe_log::ChainKey { author: two, chain: run.chain };
    assert!(n.chain_floor(&key) > run.to && head.seq > run.to, "what came after it is on disk");
    let at = |seq: u64| s.submitted_at[2][seq as usize - 1];
    assert_eq!((run.stamp, n.stamp_from(&run.chain, run.from)), (at(run.from), Some(at(run.from))));
    assert_eq!(n.last_place(&run.chain, head.seq, run.stamp), Some(run.from - 1));
    // One or two from before it may still be in memory, and those are later than that.
    let first = n.last_place(&run.chain, head.seq, Frame(0));
    assert!(first.is_some_and(|seq| seq < run.from), "{first:?}, held back from {}", run.from);
}

/// Three members who keep a second of everything in memory, and the rest on disk.
fn with_little_memory(seed: u64) -> Sim {
    let mut s = Sim::with(3, seed, |c| (c.state_every, c.parts_only, c.keep_s) = (G, true, 1.0));
    let log = || {
        let dir = std::path::Path::new("spill");
        crate::spill::Spill::create(crate::store::SimFs::new(), dir, crate::spill::DEFAULT_CAP_BYTES).unwrap()
    };
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(|n| n.with_spill(Box::new(log()))).collect();
    s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
    s
}

/// Everybody knows exactly where everybody's chain stood at each frame before `to`, though memory begins behind that.
fn all_know_where_all_stood(s: &Sim, to: Frame) {
    for (i, n) in s.nodes.iter().enumerate() {
        for (j, at) in s.submitted_at.iter().enumerate() {
            let who = s.keys.key(j);
            let [(chain, last)] = n.chains_of(&who)[..] else { panic!("{:?}", n.chains_of(&who)) };
            let floor = n.chain_floor(&pe_log::ChainKey { author: who, chain });
            assert!(at[floor as usize - 1] >= to, "of {j} at {i}: it tests nothing");
            for f in (frame(500).0..to.0).step_by(7).map(Frame) {
                let below = at.iter().filter(|stamp| **stamp < f).count();
                let what = format!("of {j} at {i} before {f:?}");
                assert_eq!(n.last_place(&chain, last, f), Some(below as u64), "{what}");
                let head = n.holds_below(f).heads.into_iter().find(|h| h.author == who).expect("it did something");
                assert_eq!((head.seq, head.entry), (below as u64, s.submitted[j][below - 1]), "{what}");
            }
            for (seq, stamp) in (1..).zip(at).take(last as usize).step_by(5) {
                assert_eq!(n.stamp_from(&chain, seq), Some(*stamp), "of {j} at {i}, place {seq}");
            }
        }
    }
}

/// (Case 44, found by @provenance-eng) Where everybody's chain stood at a frame is known exactly however long ago that was. Ordinary entries are only on disk by then, but the one that
/// gives somebody a role stays in memory: the last one before the frame that memory has is that, and far from the last one there was. Member 1 did nothing for six seconds, and there it is known without
/// a look at the disk. Red with memory alone asked: a return that had taken some minutes began with what everybody had done up to the last admission, and no frame after it was ever stated.
#[test]
fn where_a_chain_stood_is_known_when_all_from_then_has_left_memory() {
    let mut s = with_little_memory(9717);
    s.run(3_000);
    let _ = admit(&mut s, 0, 1, 2);
    s.run(8_000);
    let every = std::mem::replace(&mut s.every_ms[1], 0);
    s.run(14_000);
    s.every_ms[1] = every;
    s.run(25_000);
    all_know_where_all_stood(&s, frame(22_000));
}

/// (@chunks-reviewer) What was held back leaves memory only once it goes in, long after what came later. Member 2 was cut off for 19 seconds and did nothing for twelve of them. Two things keep a stamp
/// after that pause: each one that goes in late gets its own (`ChainLog::takes_part_late`), and `ChainLog::prune` goes by the last one below. Red without both: then what came after the pause passes for
/// older than a frame in the middle of it.
#[test]
fn where_a_chain_stood_is_known_also_of_what_was_held_back() {
    let mut s = with_little_memory(9718);
    s.partition = Some((2, 3_000, 22_000));
    s.run(5_000);
    let every = std::mem::replace(&mut s.every_ms[2], 0);
    s.run(17_000);
    s.every_ms[2] = every;
    s.run(28_000);
    for i in 0..3 {
        let back = back(&s, i);
        assert_eq!(back.len(), if i == 2 { 2 } else { 1 }, "all are heard again at {i}");
        s.nodes[i].take_in(&back, &[], None);
    }
    s.run(36_000);
    all_know_where_all_stood(&s, frame(33_000));
}

/// Both sides' actions by frame, before any of the other's has an effect: what each serves, put together, in one order on both, and as if
/// all were in. So a kick on the other side takes the kicked one's actions out, and what this member serves stays as it is. Red with
/// members judged by this side's list alone.
#[test]
fn both_sides_actions_come_as_if_all_were_in() {
    let mut s = apart(9711, 3_000, 9_000);
    s.run(4_000);
    remove(&mut s, 2, 1, RemoveReason::Admin);
    let kick = *s.submitted_at[2].last().unwrap();
    s.run(11_500);
    ones_go_to_two(&mut s, kick);
    let (from, to) = (frame(2_500), frame(8_500));
    let both = |s: &Sim, i: usize| {
        let n = &s.nodes[i];
        let whose: Vec<MemberKey> = n.held_back().iter().map(|h| h.who).collect();
        let chains = whose.iter().flat_map(|w| n.chains_of(w));
        let runs: Vec<_> = chains.map(|(chain, last)| (chain, 1, last)).collect();
        n.both_sides(from, to, &runs).expect("it is in memory")
    };
    let before = served(&s, 0, 2);
    let all = both(&s, 0);
    let ids = |all: &BTreeMap<Frame, Vec<SignedEntry>>| -> Vec<_> { all.values().flatten().map(|e| e.id()).collect() };
    assert_eq!(ids(&all), ids(&both(&s, 2)), "the same on both, in one order");
    let (one, two) = (s.keys.key(1), s.keys.key(2));
    let of = |who: MemberKey, a: Frame| all.range(a..).flat_map(|(_, v)| v).filter(|e| e.entry.author == who).count();
    assert_eq!(of(one, kick.next()), 0, "it was kicked there");
    assert!(of(one, from) > 5 && of(two, kick.next()) > 50);
    assert_eq!(served(&s, 0, 2), before);
    let held = s.nodes[0].held_of(&two, Some(kick));
    assert!(!held.is_empty() && held.iter().all(|e| e.entry.stamp < kick && e.entry.author == two));
    let back = back(&s, 0);
    s.nodes[0].take_in(&back, &[], None);
    let now: Vec<_> =
        (from.0..to.0).flat_map(|f| s.nodes[0].entries_at(Frame(f)).unwrap_or_default().to_vec()).collect();
    assert_eq!(now.iter().map(|e| e.id()).collect::<Vec<_>>(), ids(&all), "as it is once all are in");
}

/// Members 0 and 1 don't hear member 2 for over a minute. It goes on for as long, then its game ends, and somebody lets it in anew. What it did
/// last lies less than ten seconds back, and its new game says that it has that. Nothing of it goes in: an admin has to agree first. That stays
/// so however little of it is named, also once some of it is in. Red if what is near goes in as anything late, and if the parting counts
/// from the first action that is still held back.
#[test]
fn nothing_of_an_old_game_goes_in_unasked_however_near_it_is() {
    let mut s = apart(9715, 3_000, 200_000);
    s.run(66_000);
    s.down_from[2] = 66_000;
    remove(&mut s, 1, 2, RemoveReason::Admin);
    s.run(66_500);
    admit(&mut s, 1, 2, 1);
    s.run(67_000);
    let two = s.keys.key(2);
    let all = (frame(3_100).0..frame(66_000).0).flat_map(|f| s.nodes[2].entries_at(Frame(f)).unwrap_or_default());
    let late: Vec<SignedEntry> = all.filter(|e| e.entry.author == two).cloned().collect();
    assert!(late.len() > 1_000, "{}", late.len());
    let at = HostTime(s.now);
    let one = s.keys.key(1);
    for some in late.chunks(100) {
        let bytes = encode(&Wire::Entries(some.to_vec()));
        s.nodes[0].receive(one, Lane::Action, &bytes, at).expect("good ones");
    }
    s.run(67_100);
    let h = s.nodes[0].held_back();
    let hz = 60.0;
    assert!(h.len() == 1 && h[0].anew.is_some() && h[0].needs_a_word(hz), "{h:?}");
    let last = &late[late.len() - 5..];
    let acts: Vec<ActAt> = last.iter().map(|e| ActAt { author: two, chain: e.entry.chain, seq: e.entry.seq }).collect();
    assert!(last[0].entry.stamp > frame(60_000));
    assert!(!s.nodes[0].take_over(&one, &acts), "it is near, and still nobody agreed");
    // With all but the last three seconds in, it still waits.
    let (chain, to) = (late[0].entry.chain, late[late.len() - 50].entry.seq);
    s.nodes[0].take_in(&[], &[(chain, 1, to)], None);
    let h = s.nodes[0].held_back();
    assert!(h[0].count > 0 && h[0].first > Some(frame(60_000)) && h[0].needs_a_word(hz), "{h:?}");
    assert!(!s.nodes[0].take_over(&one, &acts));
}

/// (Case 44, @provenance-eng) Two worlds are put together after a time apart, and before anything has fitted since, member 2 falls behind and goes over to the others: their part ends. The others say that it fits up
/// to the first frame stated after that, not up to what fitted last before the time apart: their worlds begin where they were put together, and all of them would have to go over as well. That is so
/// too if they stated nothing since (@domain-eng: a friend who was gone two seconds after that). Whoever wasn't in it then ends where they did. Red without it. It is so whoever had been away: member 2, also if they drop off
/// once more before that, or member 0, so that member 1 had always been with member 2. Red with that frame known only of those who are being compared after their own return (@chunks-reviewer).
#[test]
fn whoever_goes_over_right_after_a_return_was_there_until_then() {
    for (seed, away, once_more) in [(9733, 2, false), (9734, 2, true), (9735, 0, false)] {
        let mut s = sim(seed, true);
        s.partition = Some((away, 3_000, 8_000));
        let two = s.keys.key(2);
        s.run(1_000);
        all_state(&mut s, &[0, 1, 2], 2 * G);
        s.run(1_500);
        for i in 0..3 {
            assert_eq!(s.nodes[i].settle_parts(&Everywhere), Some(Frame(2 * G)), "seed {seed}: member {i}");
        }
        // They went by other actions than the others, before the return and also right after it.
        let state = |s: &mut Sim, f: u64| {
            all_state(s, &[0, 1], f);
            let mut theirs = fine(s, 2, f);
            theirs.with.iter_mut().for_each(|w| w.acts = Short([1; 16]));
            s.nodes[2].state(theirs, Heard::default());
            s.nodes[2].last_number()
        };
        s.run(9_500);
        let at = s.nodes[1].held_back()[0].again.flatten().expect("heard again");
        let first = (at.0 / G + 1) * G;
        let before = state(&mut s, first - 2 * G);
        let after = state(&mut s, first);
        s.run(10_000);
        // Whoever was with the one who had been away the whole time has nobody else to compare with here.
        let others: &[usize] = if away == 2 { &[0, 1] } else { &[1] };
        let say = |s: &Sim, number: u64| -> std::collections::BTreeSet<Frame> {
            let began = Frame(s.now as u64 / MS as u64 * 60 / 1_000);
            let of = |i: &usize| {
                let p = s.nodes[*i].parted_from(&two, began, Some(number), &[], &Everywhere).expect("a world");
                assert_eq!(p.last, number, "seed {seed}: member {i} has it");
                p.fits
            };
            others.iter().map(of).collect()
        };
        assert_eq!(say(&s, after), [Frame(2 * G)].into(), "seed {seed}: still apart");
        if away == 2 {
            // Somebody else's world went in, and member 2 has been away since before that.
            others.iter().for_each(|i| s.nodes[*i].take_in(&[], &[], Some(at)));
            assert_eq!(say(&s, after), [Frame(2 * G)].into(), "seed {seed}: they weren't in it");
        }
        for i in others {
            let all = back(&s, *i);
            s.nodes[*i].take_in(&all, &[], Some(at));
        }
        if once_more {
            s.partition = Some((2, 10_000, 16_000));
            s.run(17_500);
            assert!(matches!(held(&s, 0)[..], [(2, Some(Some(_)), _)]), "seed {seed}: {:?}", held(&s, 0));
        }
        assert_eq!(say(&s, after), [Frame(first)].into(), "seed {seed}");
        assert_eq!(say(&s, before), [Frame(first)].into(), "seed {seed}: also if they had stated nothing since");
    }
}

/// (@chunks-reviewer) Member 2 comes back, the worlds are put together, they state the first frame after that, it doesn't fit, and they are taken out. Their part ends at that very frame, and nobody can put it
/// right any more: it holds nobody up, and the others settle past it. If it ends later, the others have a state to step from, so it does count that nothing of theirs has fitted. Red without the first:
/// nothing settles until that frame isn't kept any more.
#[test]
fn what_doesn_t_fit_of_somebody_who_was_gone_right_after_a_return_holds_nobody_up() {
    for (seed, later) in [(9741, 0), (9742, 1)] {
        let mut s = apart(seed, 3_000, 8_000);
        let two = s.keys.key(2);
        s.run(1_000);
        all_state(&mut s, &[0, 1, 2], 2 * G);
        s.run(1_500);
        for i in 0..3 {
            assert_eq!(s.nodes[i].settle_parts(&Everywhere), Some(Frame(2 * G)), "seed {seed}: member {i}");
        }
        s.run(9_500);
        let at = s.nodes[0].held_back()[0].again.flatten().expect("heard again");
        let first = (at.0 / G + 1) * G;
        for i in [0, 1] {
            let all = back(&s, i);
            s.nodes[i].take_in(&all, &[], Some(at));
        }
        let last = first + later * G;
        for f in (first..=last).step_by(G as usize) {
            all_state(&mut s, &[0, 1], f);
            let mut theirs = fine(&s, 2, f);
            theirs.with.iter_mut().for_each(|w| w.acts = Short([1; 16]));
            s.nodes[2].state(theirs, Heard::default());
        }
        s.run(10_000);
        remove(&mut s, 0, 2, RemoveReason::Admin);
        let begun = *s.submitted_at[0].last().expect("the removal");
        s.run(11_500);
        assert!([0, 1].iter().all(|i| !Agreement::present(&s.nodes[*i]).contains(&two)), "seed {seed}: they are out");
        let gap = Gap { begun, last: Frame(last), again: None };
        for i in [0, 1] {
            s.nodes[i].set_ends([(two, gap)].into_iter().collect::<Ends>());
        }
        let next = frame(11_000).0 / G * G;
        assert!(next > begun.0 && begun.0 > last, "seed {seed}: {next}, {begun:?}, {last}");
        for i in [0, 1] {
            let mut stated = fine(&s, i, next);
            stated.with.retain(|w| w.member != two);
            s.nodes[i].state(stated, Heard::default());
        }
        s.run(11_800);
        for i in [0, 1] {
            let waits = s.nodes[i].parts_wait_for(Frame(next), &Everywhere);
            assert_eq!(waits, [], "seed {seed}: member {i}");
            let settled = s.nodes[i].settle_parts(&Everywhere);
            assert_eq!(settled, (later == 0).then_some(Frame(next)), "seed {seed}: member {i}");
        }
    }
}

/// (Case 44, `l44-739a`; @chunks-reviewer) Member 2 is cut off from the others and is done with its return first. By what they state it can tell that the others aren't: the two don't count as put together, though
/// all they count is the same, so it doesn't take their places for right, and nobody counts anew because of it. Once the others are done they do. Red without the mark, and with it taken for other actions
/// than theirs: then the two begin to count anew every 15 s.
///
/// Member 1 leaves while the others weren't done yet. The last frame with it is one with the mark, which nobody states anew, and still all that comes later settles. Red with that frame asked to fit.
#[test]
fn whoever_is_done_first_knows_that_the_others_are_not() {
    let mut s = apart(9751, 3_000, 8_000);
    let (one, two) = (s.keys.key(1), s.keys.key(2));
    s.run(1_000);
    all_state(&mut s, &[0, 1, 2], 2 * G);
    s.run(1_500);
    for i in 0..3 {
        assert_eq!(s.nodes[i].settle_parts(&Everywhere), Some(Frame(2 * G)), "member {i}");
    }
    s.run(9_500);
    let again = |s: &Sim, i: usize| s.nodes[i].held_back()[0].again.flatten().expect("heard again");
    let at = again(&s, 0).max(again(&s, 1)).max(again(&s, 2));
    let goes_in = |s: &mut Sim, i: usize| {
        let all = back(s, i);
        assert!(!all.is_empty() && held(s, i).iter().any(|h| h.2 > 0), "member {i} holds nothing back");
        s.nodes[i].take_in(&all, &[], Some(at));
    };
    goes_in(&mut s, 2);
    let first = (at.0 / G + 1) * G;
    let states = |s: &mut Sim, who: &[usize], f: u64, until: i64| {
        all_state(s, who, f);
        s.run(until);
        let mut there = Stating::put_together(&s.nodes[2], Frame(f));
        there.sort_unstable();
        let mut unlike: Vec<MemberKey> =
            (0..2).flat_map(|i| Stating::told_unlike(&s.nodes[i], 99 * G)).map(|u| u.who).collect();
        unlike.extend(Stating::told_unlike(&s.nodes[2], 99 * G).iter().map(|u| u.who));
        (there, unlike)
    };
    // Two frames: a word of the first one alone counts for nothing if its signer is gone right after.
    let last = first + G;
    for (f, until) in [(first, 9_800), (last, 10_100)] {
        assert_eq!(states(&mut s, &[0, 1, 2], f, until), (vec![], vec![]), "at {f}: the others hold it back");
    }
    // One of them leaves before it is done.
    remove(&mut s, 0, 1, RemoveReason::Admin);
    let begun = *s.submitted_at[0].last().expect("the removal");
    s.run(11_000);
    goes_in(&mut s, 0);
    let gap = Gap { begun, last: Frame(last), again: None };
    for i in [0, 2] {
        assert!(!Agreement::present(&s.nodes[i]).contains(&one), "it is out for member {i}");
        s.nodes[i].set_ends([(one, gap)].into_iter().collect::<Ends>());
    }
    let next = frame(11_000).0 / G * G;
    assert!(next > begun.0 && begun.0 > last, "{next}, {begun:?}, {last}");
    for i in [0, 2] {
        let mut stated = fine(&s, i, next);
        stated.with.retain(|w| w.member != one);
        s.nodes[i].state(stated, Heard::default());
    }
    s.run(11_600);
    assert_eq!(Stating::put_together(&s.nodes[2], Frame(next)), [s.keys.key(0)], "both are done");
    for i in [0, 2] {
        assert_eq!(s.nodes[i].settle_parts(&Everywhere), Some(Frame(next)), "member {i}, with {two:?} back");
    }
}
