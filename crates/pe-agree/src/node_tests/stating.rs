//! Statements about parts of a world through the node (regions, step 3d): signed, sent, passed on and settled by. What fits
//! and what doesn't is [`crate::statements`]' own tests'.

use super::*;
use crate::codec::{Wire, encode, statement_signing_bytes};
use crate::statements::{Statement, Wait};
use pe_seams::statement::{Ending, Ends, Heard, Lack, Parted, Ranges, Short, Stated, With};
use pe_seams::{FaultKind, Signer};

pub(super) const G: u64 = 18;

/// Everybody is everywhere.
pub(super) struct Everywhere;

impl Ranges for Everywhere {
    fn has_all(&self, _: &MemberKey, _: &MemberKey, _: Frame, _: &Lack) -> bool {
        true
    }
}

fn sim(n: u32, seed: u64) -> Sim {
    Sim::with(n, seed, |c| c.state_every = G)
}

/// What member `i` states when all is well.
pub(super) fn fine(s: &Sim, i: usize, frame: u64) -> Stated {
    let me = s.keys.key(i);
    let short = |what: &str, x: &MemberKey, y: &MemberKey| -> Short {
        Hash::of(what, &[&x.0[..], &y.0[..], &frame.to_le_bytes()[..]].concat()).into()
    };
    let mut with: Vec<With> = (0..s.nodes.len())
        .filter(|j| *j != i)
        .map(|j| s.keys.key(j))
        .map(|o| With {
            member: o,
            both: short("both", &me.min(o), &me.max(o)),
            left: short("left", &me.min(o), &me.max(o)),
            told: short("told", &me, &o),
            got: short("told", &o, &me),
            acts: short("acts", &me.min(o), &me.max(o)),
            since: Frame(0),
        })
        .collect();
    with.sort_by_key(|w| w.member);
    Stated {
        frame: Frame(frame),
        settled: Frame(0),
        from: Frame(0),
        actions: Hash::of("a", &frame.to_le_bytes()),
        common: Short::default(),
        with,
        lacks: vec![],
        open: vec![],
        more: false,
        vouched: vec![],
        copies: vec![],
    }
}

pub(super) fn signed(s: &Sim, i: usize, number: u64, stated: Stated) -> Statement {
    let mut x = Statement { signer: s.keys.key(i), number, stated, sig: pe_seams::Signature([0; 64]) };
    x.sig = s.keys.signer(i).sign(&statement_signing_bytes(Agreement::line(&s.nodes[0]), &x));
    x
}

pub(super) fn all_state(s: &mut Sim, who: &[usize], frame: u64) {
    for &i in who {
        let stated = fine(s, i, frame);
        s.nodes[i].state(stated, Heard::default());
    }
}

fn settled(s: &mut Sim) -> Vec<Option<u64>> {
    s.nodes.iter_mut().map(|n| n.settle_parts(&Everywhere).map(|f| f.0 / G)).collect()
}

#[test]
fn a_frame_that_all_state_alike_settles_for_each() {
    let mut s = sim(3, 31);
    s.run(1_000);
    all_state(&mut s, &[0, 1, 2], G);
    all_state(&mut s, &[0, 1], 2 * G);
    s.run(1_500);
    assert_eq!(settled(&mut s), [Some(1); 3]);
    assert_eq!(settled(&mut s), [None; 3], "nothing new");
    let waits = s.nodes[0].parts_wait_for(Frame(2 * G), &Everywhere);
    assert_eq!(waits, [Wait::Unstated(s.keys.key(2))]);
    // The third computes something else: each of the others sees who differs from whom.
    let mut odd = fine(&s, 2, 2 * G);
    odd.with.iter_mut().for_each(|w| w.both = Short([1; 16]));
    s.nodes[2].state(odd, Heard::default());
    s.run(2_000);
    assert_eq!(settled(&mut s), [None; 3]);
    let pairs = s.nodes[0].parts_apart(Frame(2 * G));
    assert!(pairs.len() == 2 && pairs.iter().all(|(a, b)| *a == s.keys.key(2) || *b == s.keys.key(2)), "{pairs:?}");
}

/// The third's PC is far behind, but it isn't silent. What it stated of an earlier frame doesn't fit any more, and it can't state that
/// otherwise. Once a later statement says so, all three settle past it, the third itself as well. Red without its saying so sent along.
#[test]
fn whoever_is_too_far_behind_to_state_a_frame_anew_holds_nobody_up() {
    let mut s = sim(3, 41);
    s.run(1_400);
    for f in [G, 2 * G, 3 * G] {
        all_state(&mut s, &[0, 1], f);
        let mut stated = fine(&s, 2, f);
        if f == 2 * G {
            stated.with.iter_mut().for_each(|w| w.both = Short([1; 16]));
        }
        s.nodes[2].state(stated, Heard::default());
    }
    s.run(1_800);
    assert_eq!(settled(&mut s), [Some(1); 3]);
    all_state(&mut s, &[0, 1], 4 * G);
    let stated = Stated { from: Frame(3 * G), ..fine(&s, 2, 4 * G) };
    s.nodes[2].state(stated, Heard::default());
    s.run(2_200);
    assert_eq!(settled(&mut s), [Some(4); 3]);
}

/// The third states nothing any more, though all their actions come. The log can tell that from actions that are missing: without the third's statements the others would settle as far as they have stated, and
/// without anybody else's, or with everybody's, no further. Red with the newest frame that doesn't fit named instead of the oldest, and with nobody left out.
#[test]
fn the_log_tells_who_has_stated_nothing_from_whose_actions_are_missing() {
    let mut s = sim(3, 47);
    s.run(1_400);
    all_state(&mut s, &[0, 1, 2], G);
    for f in 2..=4 {
        all_state(&mut s, &[0, 1], f * G);
    }
    s.run(1_800);
    assert_eq!(settled(&mut s), [Some(1); 3]);
    let who = [0, 1, 2].map(|i| s.keys.key(i));
    let far = s.nodes[0].how_far(Frame(4 * G), &Everywhere).expect("it states");
    assert_eq!(far.first, Some((Frame(2 * G), vec![(who[2], "unstated")])), "the oldest");
    let of = |i: usize| *far.of.iter().find(|x| x.0 == who[i]).expect("a member");
    assert_eq!([0, 1, 2].map(|i| of(i).2), [Some(4), Some(4), Some(1)].map(|f| f.map(|f: u64| Frame(f * G))));
    assert!([0, 1, 2].iter().all(|i| of(*i).1 >= Frame(4 * G)), "all actions are here: {far:?}");
    let without = |but: &[usize]| {
        let but: Vec<MemberKey> = but.iter().map(|i| who[*i]).collect();
        far.without.iter().find(|x| x.0 == but).map(|x| x.1)
    };
    assert_eq!([without(&[]), without(&[0]), without(&[1])], [Some(None); 3], "the third is still waited for");
    assert_eq!(without(&[2]), Some(Some(Frame(4 * G))));
    assert_eq!(far.without.len(), 4, "only one is behind: {far:?}");
}

/// The third still loads the domain and says so each time. The other two settle on meanwhile. Once it is in, the frame below which it states nothing stays, though it stamps ever later ones, and from there on it is waited
/// for. It states nothing of before, also if asked to. Red with only its actions promised: then its statements are waited for. Red with only these left out: then its actions are.
#[test]
fn nobody_waits_for_whoever_still_loads_and_everybody_does_from_then_on() {
    let mut s = Sim::with(3, 37, |c| (c.state_every, c.parts_only) = (G, true));
    // Nothing of it is stepped as long as there is no world, so it says of itself only that it stands at the beginning.
    (s.every_ms[2], s.behind[2]) = (0, 1 << 40);
    s.run(300);
    let mut newest = vec![None; 3];
    let settle = |s: &mut Sim, newest: &mut Vec<Option<u64>>| {
        settled(s).into_iter().zip(newest.iter_mut()).for_each(|(now, was)| *was = now.or(*was));
    };
    let (mut loads, mut stated) = (Frame(0), 0);
    // The last one is from 3 s: frame 180, which is one to be stated.
    for ms in (350..=3_050).step_by(50) {
        loads = s.clock.frame_at(HostTime(s.now)).expect("it runs");
        Agreement::loads_at(&mut s.nodes[2], loads);
        while (stated + 1) * G < loads.0 {
            stated += 1;
            all_state(&mut s, &[0, 1], stated * G);
        }
        s.run(ms);
        settle(&mut s, &mut newest);
    }
    let first = loads.next().0.div_ceil(G);
    assert!(stated >= 8 && newest[..2].iter().all(|n| n.is_some_and(|n| n + 2 >= first)), "{newest:?} of {first}");
    assert_eq!(newest[2], None, "it has no world yet");
    let load = |s: &Sim| [0, 1, 2].map(|i| Agreement::loads(&s.nodes[0], &s.keys.key(i)));
    assert_eq!(load(&s), [false, false, true]);
    let early = fine(&s, 2, (first - 1) * G);
    assert!(!s.nodes[2].states_at(early.frame) && !s.nodes[2].state(early, Heard::default()));
    // Nor the very frame that it names: a tick later it would name one after it (@chunks-reviewer).
    assert!(loads.0.is_multiple_of(G), "it tests nothing: {loads:?}");
    let now = fine(&s, 2, loads.0);
    assert!(!s.nodes[2].states_at(loads) && !s.nodes[2].state(now, Heard::default()));

    // In now, and it plays.
    (s.every_ms[2], s.behind[2]) = (50, 0);
    s.run(4_000);
    assert_eq!(load(&s), [false; 3], "it is in");
    let now = s.clock.frame_at(HostTime(s.now)).expect("it runs").0 / G;
    (stated + 1..now).for_each(|n| all_state(&mut s, &[0, 1], n * G));
    s.run(4_200);
    settle(&mut s, &mut newest);
    assert!(now > first + 1 && newest[..2].iter().all(|n| *n == Some(first - 1)), "it is waited for: {newest:?}");
    (first..now).for_each(|n| all_state(&mut s, &[2], n * G));
    s.run(4_600);
    settle(&mut s, &mut newest);
    assert_eq!(newest, [Some(now - 1); 3]);
    let far = s.nodes[2].own_next();
    let counts = s.nodes[2].own_counts(far);
    assert!(
        counts.states == loads.next() && counts.next > loads,
        "{:?} and {:?} of {loads:?}",
        counts.states,
        counts.next
    );
}

/// Nobody states a frame it could still stamp something below, and nothing at all where it is off.
#[test]
fn a_frame_is_stated_only_once_it_is_past() {
    let mut s = sim(2, 32);
    s.run(1_000);
    let far = 90 * G;
    let stated = fine(&s, 0, far);
    s.nodes[0].state(stated, Heard::default());
    assert_eq!(s.nodes[0].parts_wait_for(Frame(far), &Everywhere).len(), 3, "its own is missing as well");
    let mut off = Sim::new(2, 32);
    off.run(1_000);
    all_state(&mut off, &[0, 1], G);
    off.run(1_500);
    assert!(!off.nodes[0].states_at(Frame(G)) && off.nodes[0].parts_settled().is_none());
    assert_eq!(settled(&mut off), [None; 2]);
}

/// A statement counts whoever brings it, if its signer signed it. A bad signature is its sender's fault.
#[test]
fn a_statement_is_taken_from_anybody_if_its_signer_signed_it() {
    let mut s = sim(3, 33);
    s.run(1_000);
    let (at, one, two) = (HostTime(s.now), s.keys.key(1), s.keys.key(2));
    let good = signed(&s, 2, 1, fine(&s, 2, G));
    let mut bad = good.clone();
    bad.stated.common = Short([9; 16]);
    let r = s.nodes[0].receive(one, Lane::Protocol, &encode(&Wire::Statement(bad)), at);
    assert!(matches!(r, Err(ref f) if f.kind == FaultKind::BadSignature && f.author.is_none()), "{r:?}");
    assert_eq!(s.nodes[0].receive(one, Lane::Protocol, &encode(&Wire::Statement(good.clone())), at), Ok(()));
    let waits = |s: &Sim| s.nodes[0].parts_wait_for(Frame(G), &Everywhere);
    assert!(!waits(&s).contains(&Wait::Unstated(two)) && waits(&s).contains(&Wait::Unstated(one)));
    // Where none are made, one is a fault.
    let mut off = Sim::new(3, 33);
    off.run(1_000);
    let r = off.nodes[0].receive(two, Lane::Protocol, &encode(&Wire::Statement(good)), HostTime(off.now));
    assert!(matches!(r, Err(ref f) if f.kind == FaultKind::Protocol), "{r:?}");
}

/// Somebody signs two things under one number, one for each of the others. Whoever gets both sends both on.
#[test]
fn whoever_tells_two_people_different_things_is_shown_to_all() {
    let mut s = sim(3, 34);
    s.run(1_000);
    let (at, two) = (HostTime(s.now), s.keys.key(2));
    let one = signed(&s, 2, 7, fine(&s, 2, G));
    let other = signed(&s, 2, 7, Stated { common: Short([9; 16]), ..fine(&s, 2, G) });
    for x in [&one, &other, &one, &other] {
        s.nodes[0].receive(two, Lane::Protocol, &encode(&Wire::Statement(x.clone())), at).expect("signed");
    }
    assert_eq!(s.nodes[0].stated_twice(), [[one.clone(), other.clone()]]);
    s.run(1_500);
    assert_eq!(s.nodes[1].stated_twice().len(), 1, "it reached the third");
    assert_eq!(s.nodes[1].stated_twice()[0].iter().map(|x| x.number).collect::<Vec<_>>(), [7, 7]);
}

/// Two whose link is gone hear each other's statements by the third, as they do each other's actions.
#[test]
fn statements_go_round_a_link_that_is_missing() {
    let mut s = sim(3, 35);
    s.per_frame = vec![Some((1, 0)); 3];
    s.links_down.push((1, 2, 1_000, i64::MAX / MS));
    s.links_down.push((2, 1, 1_000, i64::MAX / MS));
    s.run(9_000);
    let frame = s.now as u64 / MS as u64 * 60 / 1_000 / G * G - G;
    all_state(&mut s, &[0, 1, 2], frame);
    s.run(10_500);
    assert_eq!(settled(&mut s), [Some(frame / G); 3]);
}

/// One is gone. The others tell each other what they have of theirs, name how far it fits, and go on without them from there.
#[test]
fn the_others_go_on_without_one_who_is_gone() {
    let mut s = sim(3, 36);
    s.run(1_000);
    all_state(&mut s, &[0, 1, 2], G);
    s.run(1_200);
    // Its last statement reaches one of the two alone.
    let last = signed(&s, 2, 50, fine(&s, 2, 2 * G));
    let two = s.keys.key(2);
    s.nodes[0].receive(two, Lane::Protocol, &encode(&Wire::Statement(last)), HostTime(s.now)).expect("signed");
    all_state(&mut s, &[0, 1], 2 * G);
    all_state(&mut s, &[0, 1], 3 * G);
    s.run(1_400);
    let said = |s: &Sim, i: usize| {
        s.nodes[i].parted_from(&two, Frame(u64::MAX), None, &[], &Everywhere).map(|p| (p.fits.0 / G, p.last))
    };
    assert_eq!((said(&s, 0), said(&s, 1)), (Some((2, 50)), Some((1, 1))));
    for i in [0, 1] {
        s.nodes[i].pass_on_statements_of(two);
    }
    s.run(1_600);
    assert_eq!((said(&s, 0), said(&s, 1)), (Some((2, 50)), Some((2, 50))));
    assert_eq!(settled(&mut s)[..2], [Some(2), Some(2)]);
    assert_eq!(s.nodes[0].parts_wait_for(Frame(3 * G), &Everywhere), [Wait::Unstated(two)]);
    let answers =
        [0, 1].iter().filter_map(|&i| s.nodes[i].parted_from(&two, Frame(u64::MAX), None, &[], &Everywhere)).collect();
    let ends = Ends::of_all([Ending {
        who: two,
        begun: Frame(4 * G),
        again: None,
        said: answers,
        settled: Frame(0),
        words: vec![],
        words_at: Frame(0),
        gone: true,
        by: None,
    }]);
    for i in [0, 1] {
        s.nodes[i].set_ends(ends.clone());
    }
    assert_eq!(settled(&mut s)[..2], [None; 2], "both still reckon with the one who is gone");
    for i in [0, 1] {
        let mut stated = fine(&s, i, 3 * G);
        stated.with.retain(|w| w.member != two);
        s.nodes[i].state(stated, Heard::default());
    }
    s.run(1_800);
    assert_eq!(settled(&mut s)[..2], [Some(3), Some(3)]);
}

/// (Case 27, @provenance-eng) Somebody quits and is back at once in a new game, before the others have said how their old part ended. What they do and state from then on is none of
/// it: the last action and the last statement that are named stay the same, and nothing is said anew. Red with their newest action named, for they say where they are four times a
/// second until that end is known, and with their newest statement: the others never name the same, the end never becomes known, and they never get a body.
#[test]
fn what_somebody_does_who_is_back_is_not_the_last_of_their_old_part() {
    use super::admission::{leaves_and_is_admitted_again, restart_member_1};
    use pe_seams::{Stating, statement::Asked};
    let mut number = 0;
    let mut sim = Sim::with(2, 41, |c| c.state_every = G);
    // Whoever comes back starts by this.
    sim.base.state_every = G;
    let (mut s, left, _) = leaves_and_is_admitted_again(sim, 41, |s| {
        all_state(s, &[0, 1], 5 * G);
        number = s.nodes[1].last_number();
    });
    let one = s.keys.key(1);
    let say = |s: &Sim| s.nodes[0].parted_from(&one, left, None, &[], &Everywhere).expect("its world is there");
    let first = say(&s);
    assert!(number > 0 && first.last == number, "{first:?}, not {number}");
    assert!(first.act.0 > Frame(0) && first.act.0 <= left, "{first:?}, gone at {left:?}");

    restart_member_1(&mut s, &[0, 1], &[0]);
    let t = s.now / MS;
    s.run(t + 1_500);
    assert!(s.submitted_at[1].iter().any(|f| *f > left), "they act again: it tests nothing");
    let frame = s.clock.frame_at(HostTime(s.now)).expect("a frame").0 / G * G - G;
    let next = signed(&s, 1, (1 << 32) + 1, fine(&s, 1, frame));
    s.nodes[0].receive(one, Lane::Protocol, &encode(&Wire::Statement(next)), HostTime(s.now)).expect("signed");
    let then = say(&s);
    assert_eq!((then.last, then.act), (first.last, first.act));
    let asked =
        [Asked { who: one, begun: left, until: None, said: Some(first), named: Vec::new(), by: None, late: false }];
    assert!(Stating::gone_to_say(&s.nodes[0], &asked, &Everywhere).is_empty(), "it is said already");
}

/// One was taken out and is a member again already, but nobody has said yet how far their old game's part goes. All state alike since, and yet
/// nothing settles from the frame at which they were taken out until that is known. Red with only those who are gone now looked at.
#[test]
fn nothing_settles_past_an_end_that_isn_t_known_though_its_player_is_back() {
    let mut s = sim(3, 40);
    s.run(1_400);
    for f in [2 * G, 4 * G] {
        all_state(&mut s, &[0, 1, 2], f);
    }
    s.run(1_800);
    for n in &mut s.nodes {
        n.set_ends(Ends::default().with_open(Some(Frame(3 * G))));
    }
    assert_eq!(settled(&mut s), [Some(2); 3]);
    assert_eq!(settled(&mut s), [None; 3]);
    for n in &mut s.nodes {
        n.set_ends(Ends::default());
    }
    assert_eq!(settled(&mut s), [Some(4); 3]);
}

/// (@world-model, scene `leave_apart_two_of_four_605_s`) Two leave more than ten minutes apart. As the second one goes, the world lets go of the first one's end, or it never named one. They count no longer than it keeps ends, by the
/// frame that is looked at: what is still to settle from before that waits for them, and the next frame settles all the same. How far the second one's part goes doesn't wait for them either. As long as the world says that
/// an end isn't known yet nothing settles, however long ago that was. Red without the limit: nothing settles any more, for good.
#[test]
fn whoever_left_long_ago_holds_nobody_up_once_the_world_names_no_end_of_theirs() {
    use pe_seams::statement::{ENDS_KEPT, Gap};
    for known in [true, false] {
        let mut s = sim(4, 45);
        s.every_ms = vec![1_000; 4];
        let [two, three] = [2, 3].map(|i| s.keys.key(i));
        let present = |s: &Sim| s.clock.frame_at(HostTime(s.now)).expect("a frame").0;
        let goes = |s: &mut Sim, i: usize| {
            let at = present(s);
            leave(s, i);
            let t = s.now / MS;
            s.run(t + 1_000);
            s.absent[i] = true;
            Frame(at)
        };
        let ends = |of: &[(MemberKey, Frame)]| -> Ends {
            of.iter().map(|(who, at)| (*who, Gap { begun: *at, last: *at, again: None })).collect()
        };
        s.run(1_000);
        all_state(&mut s, &[0, 1, 2, 3], G);
        s.run(1_500);
        assert_eq!(settled(&mut s), [Some(1); 4]);
        let first = goes(&mut s, 2);
        if known {
            (0..2).for_each(|i| s.nodes[i].set_ends(ends(&[(two, first)])));
        }
        let limit = first.0 + ENDS_KEPT * 60;
        let (before, after) = (limit / G * G, limit / G * G + G);
        s.run((after as i64 + 30) * 1_000 / 60);
        let state = |s: &mut Sim, frame: u64| {
            for i in [0, 1, 3] {
                let mut stated = fine(s, i, frame);
                stated.with.retain(|w| w.member != two);
                assert!(s.nodes[i].state(stated, Heard::default()), "{frame}");
            }
            let t = s.now / MS;
            s.run(t + 300);
        };
        state(&mut s, before);
        let second = goes(&mut s, 3);
        (0..2).for_each(|i| s.nodes[i].set_ends(ends(&[(three, second)])));
        assert_eq!(settled(&mut s)[..2], [None; 2], "known {known}: from before the limit");
        assert_eq!(s.nodes[0].parts_wait_for(Frame(before), &Everywhere), [Wait::Unstated(two)]);

        // The second one's last statement, which was on its way as they went.
        let mut last = fine(&s, 3, after);
        last.with.retain(|w| w.member != two);
        let last = encode(&Wire::Statement(signed(&s, 3, 50, last)));
        for i in [0, 1] {
            s.nodes[i].receive(three, Lane::Protocol, &last, HostTime(s.now)).expect("signed");
            let mut stated = fine(&s, i, after);
            stated.with.retain(|w| w.member != two);
            assert!(s.nodes[i].state(stated, Heard::default()));
        }
        let t = s.now / MS;
        s.run(t + 300);
        let p = s.nodes[0].parted_from(&three, second, None, &[two, three], &Everywhere).expect("its world is there");
        assert_eq!((p.fits, p.reckons_with.contains_key(&two)), (Frame(after), false), "known {known}");
        (0..2).for_each(|i| s.nodes[i].set_ends(ends(&[(three, second)]).with_open(Some(first))));
        assert_eq!(settled(&mut s)[..2], [None; 2], "known {known}: an end that isn't known yet");
        (0..2).for_each(|i| s.nodes[i].set_ends(ends(&[(three, second)])));
        assert_eq!(settled(&mut s)[..2], [Some(after / G); 2], "known {known}");
    }
}

/// (Batch 1335, `leave_loading_somebody_quits`) Somebody is let in and gone again while the world still loads for them: they never stated a frame. Once the world names their end, at their very leaving, the others settle the next
/// frame that they state. Red with no end: they wait for a statement of whoever is gone.
#[test]
fn whoever_is_gone_before_they_stated_anything_holds_nobody_up() {
    let mut s = sim(3, 46);
    s.every_ms = vec![1_000; 3];
    let two = s.keys.key(2);
    s.run(1_000);
    all_state(&mut s, &[0, 1], G);
    s.run(1_500);
    assert_eq!(settled(&mut s)[..2], [None; 2], "they count as long as they are a member");
    let at = s.clock.frame_at(HostTime(s.now)).expect("a frame");
    let by = leave(&mut s, 2);
    s.run(3_000);
    s.absent[2] = true;
    let after = (at.0 / G + 1) * G;
    for i in [0, 1] {
        let mut stated = fine(&s, i, after);
        stated.with.retain(|w| w.member != two);
        assert!(s.nodes[i].state(stated, Heard::default()));
    }
    s.run(3_500);
    assert_eq!(settled(&mut s)[..2], [None; 2], "without an end");
    assert_eq!(s.nodes[0].parts_wait_for(Frame(after), &Everywhere), [Wait::Unstated(two)]);
    let (said, words) = (vec![], vec![]);
    let end =
        Ending { who: two, begun: at, again: None, said, words, words_at: at, gone: true, settled: at, by: Some(by) };
    (0..2).for_each(|i| s.nodes[i].set_ends(Ends::of_all([end.clone()])));
    assert_eq!(settled(&mut s)[..2], [Some(after / G); 2]);
}

/// A slow one names a statement as the last of its part that it never made. The others wait three seconds for it, and then name the
/// newest that they have; and a newer one once they have that. Red with the number waited for: that end never becomes known.
#[test]
fn a_last_statement_that_never_comes_is_not_waited_for() {
    use pe_seams::{Stating, statement::Asked};
    let mut s = sim(3, 38);
    s.per_frame = vec![Some((1, 0)); 3];
    s.run(1_000);
    all_state(&mut s, &[0, 1, 2], G);
    s.run(1_500);
    let (two, number) = (s.keys.key(2), s.nodes[2].last_number());
    let end = Asked {
        who: two,
        begun: Frame(80),
        until: Some(number + 1),
        said: None,
        named: Vec::new(),
        by: None,
        late: false,
    };
    let asked = |said| [Asked { said, ..end.clone() }];
    let say = |s: &Sim, said| Stating::gone_to_say(&s.nodes[0], &asked(said), &Everywhere);
    assert!(say(&s, None).is_empty(), "it may be on its way");
    s.run(4_500);
    let all = say(&s, None);
    let [(who, Frame(80), said)] = &all[..] else { panic!("{all:?}") };
    assert_eq!((*who, said.last), (two, number));
    assert!(say(&s, Some(said.clone())).is_empty(), "once");
    let next = signed(&s, 2, number + 1, fine(&s, 2, 2 * G));
    s.nodes[0].receive(two, Lane::Protocol, &encode(&Wire::Statement(next)), HostTime(s.now)).expect("signed");
    all_state(&mut s, &[0], 2 * G);
    assert_eq!(say(&s, Some(said.clone())).iter().map(|(.., p)| p.last).collect::<Vec<_>>(), [number + 1]);
}

/// (`l46-1123d`) Somebody lets go of their part and acts on, in the same frame too. Both others name that very word of theirs as the last action, though the first one gets it only later: until then they say nothing.
/// If it never comes, they name what they have after three seconds. Red with no action named, with the newest one of that frame, and without waiting for it.
#[test]
fn whoever_lets_go_of_their_part_is_named_with_that_word_of_theirs() {
    use pe_seams::{EntrySource, Stating, statement::Asked};
    let mut s = sim(3, 38);
    s.per_frame = vec![Some((2, 0)); 3];
    s.run(1_000);
    all_state(&mut s, &[0, 1, 2], G);
    s.run(1_500);
    let (two, number) = (s.keys.key(2), s.nodes[2].last_number());
    s.link_down = Some((2, 0, 1_500, 1_700));
    s.run(1_600);
    let (at, ..) = Stating::last_act_of(&s.nodes[2], &two).expect("they act");
    let theirs = s.nodes[2].entries_at(at).expect("a frame").iter().filter(|e| e.entry.author == two);
    let mut theirs: Vec<_> = theirs.map(|e| (e.entry.seq, e.id())).collect();
    theirs.sort_unstable();
    let [(seq, by), _] = theirs[..] else { panic!("two in one frame: {theirs:?}") };
    let end =
        Asked { who: two, begun: at, until: Some(number), said: None, named: Vec::new(), by: Some(by), late: false };
    let say = |s: &Sim, i: usize, end: &Asked| {
        let said = Stating::gone_to_say(&s.nodes[i], std::slice::from_ref(end), &Everywhere);
        said.first().map(|(.., p)| p.act)
    };
    s.run(1_680);
    assert_eq!([0, 1].map(|i| say(&s, i, &end)), [None, Some((at, seq, by))], "the first one lacks it");
    s.run(3_000);
    assert_eq!([0, 1].map(|i| say(&s, i, &end)), [Some((at, seq, by)); 2]);
    // One that never comes.
    let never = Asked { by: Some(EntryRef(Hash([9; 32]))), ..end };
    s.run(4_000);
    assert_eq!(say(&s, 0, &never), None, "it may be on its way");
    s.run(5_500);
    assert!(say(&s, 0, &never).is_some_and(|act| act.0 < at));
}

/// (`l46-1157d`) Somebody gives up while the first of the others works its world out again, so nothing of what that one stated holds. It has all that they did, and says so at once. Not of somebody who lets go otherwise: there it
/// has to know how far their statements fit. Red with nothing said until its world is there again.
#[test]
fn whoever_steps_again_still_says_that_it_has_all_of_somebody_who_gives_up() {
    use pe_seams::{Stating, statement::Asked};
    let mut s = sim(3, 38);
    s.per_frame = vec![Some((1, 0)); 3];
    s.run(1_000);
    all_state(&mut s, &[0, 1, 2], G);
    s.run(1_500);
    let (two, number) = (s.keys.key(2), s.nodes[2].last_number());
    let (begun, _, by) = Stating::last_act_of(&s.nodes[2], &two).expect("they act");
    s.run(1_700);
    let end = |by| {
        let (until, said, named) = (Some(number), None, Vec::new());
        Asked { who: two, begun, until, said, named, by, late: false }
    };
    let say = |s: &Sim, by| {
        let said = Stating::gone_to_say(&s.nodes[0], &[end(by)], &Everywhere);
        said.first().map(|(.., p)| (p.act.2, p.last))
    };
    assert_eq!([Some(by), None].map(|by| say(&s, by).map(|said| said.1)), [Some(number); 2]);
    s.nodes[0].withdraw_from(Frame(0));
    assert_eq!([Some(by), None].map(|by| say(&s, by)), [Some((by, number)), None]);
    // One that it hasn't got.
    s.run(6_000);
    assert_eq!(say(&s, Some(EntryRef(Hash([9; 32])))), None);
}

/// A slow one's last statement reaches only one of the two others. The other one names the one before it, and is sent what it lacks,
/// and nothing past the last that counts. Red with nothing sent: the two would name different ones for good; and with it
/// sent only once.
#[test]
fn whoever_lacks_the_last_statement_is_sent_it() {
    use pe_seams::{Stating, statement::Asked};
    let mut s = sim(3, 39);
    s.per_frame = vec![Some((1, 0)); 3];
    s.run(1_000);
    all_state(&mut s, &[0, 1, 2], G);
    s.run(1_500);
    let (one, two, number) = (s.keys.key(1), s.keys.key(2), s.nodes[2].last_number());
    for (n, f) in [(1, 2 * G), (2, 3 * G)] {
        let next = signed(&s, 2, number + n, fine(&s, 2, f));
        s.nodes[0].receive(two, Lane::Protocol, &encode(&Wire::Statement(next)), HostTime(s.now)).expect("signed");
    }
    let has = |s: &Sim| s.nodes[1].parted_from(&two, Frame(u64::MAX), None, &[], &Everywhere).map(|p| p.last);
    all_state(&mut s, &[0, 1], 3 * G);
    assert_eq!(has(&s), Some(number));
    let named = vec![(one, number)];
    let asked =
        [Asked { who: two, begun: Frame(80), until: Some(number + 1), said: None, named, by: None, late: false }];
    // The first one gets lost on its way.
    s.link_down = Some((0, 1, 1_500, 1_600));
    Stating::send_what_lacks(&mut s.nodes[0], &asked);
    s.run(1_700);
    Stating::send_what_lacks(&mut s.nodes[0], &asked);
    s.run(1_900);
    assert_eq!(has(&s), Some(number), "not at once");
    s.run(6_600);
    Stating::send_what_lacks(&mut s.nodes[0], &asked);
    s.run(6_800);
    assert_eq!(has(&s), Some(number + 1), "and not the one after it");
}

/// One falls silent after a statement that doesn't fit. The others settle on, and what is known of it stays what it was then:
/// up to which frame its results fitted, however far the others get without it. Red with that asked anew each time, since what
/// is settled counts as fitting.
#[test]
fn what_is_known_of_a_silent_one_stays_as_it_fell_silent() {
    use pe_seams::Stating;
    let mut s = sim(3, 37);
    s.per_frame = vec![Some((1, 0)); 3];
    s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
    s.run(1_000);
    all_state(&mut s, &[0, 1, 2], G);
    s.run(1_200);
    assert_eq!(settled(&mut s), [Some(1); 3]);
    all_state(&mut s, &[0, 1], 2 * G);
    let mut odd = fine(&s, 2, 2 * G);
    odd.with[0].told = Short([1; 16]);
    s.nodes[2].state(odd, Heard::default());
    s.run(1_400);
    assert_eq!(settled(&mut s), [None; 3]);
    s.absent[2] = true;
    // Before they count as gone they are quiet for a while.
    let quiet = |s: &Sim| (Stating::quiet(&s.nodes[0]), s.nodes[0].silent(&Everywhere).len());
    s.run(2_400);
    assert_eq!(quiet(&s), (vec![], 0));
    s.run(3_400);
    assert_eq!(quiet(&s), (vec![s.keys.key(2)], 0));
    let mut known = Vec::new();
    for (at, frame) in [(6_000, 12 * G), (8_000, 20 * G)] {
        s.run(at);
        all_state(&mut s, &[0, 1], frame);
        s.run(at + 300);
        assert_eq!(settled(&mut s)[..2], [Some(frame / G); 2], "without the third");
        let silent = s.nodes[0].silent(&Everywhere);
        assert_eq!((silent.len(), silent[0].who, silent[0].fits), (1, s.keys.key(2), Frame(G)));
        known.push(silent[0].acts);
    }
    assert!(known[0] == known[1] && (Frame(60)..Frame(100)).contains(&known[0]), "{known:?}");
}

/// (Case 45, `l45-1116b`) Somebody leaves and is let in again, and nobody hears them while they load. This one has settled nothing since long before, but nothing of theirs is unknown from before this visit
/// began: they are silent since then. The same each time they come, also if they never got as far as a body, and whether the end of a visit before is known or not. Red with what fitted last taken each time, and
/// with what was known as they fell silent.
#[test]
fn whoever_is_let_in_again_is_silent_since_then_at_most() {
    use super::admission::leaves_and_is_admitted_again;
    use pe_seams::Stating;
    let sim = Sim::with(2, 41, |c| c.state_every = G);
    let (mut s, left, mut at) = leaves_and_is_admitted_again(sim, 41, |s| {
        s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
        all_state(s, &[0, 1], 5 * G);
    });
    assert!(left > Frame(5 * G) && at > left);
    let one = s.keys.key(1);
    let from = |s: &Sim| {
        let all = s.nodes[0].silent(&Everywhere);
        assert_eq!(all.iter().map(|x| x.who).collect::<Vec<_>>(), [one]);
        all[0].from()
    };
    for n in 0..3 {
        let t = s.now / MS;
        s.run(t + 3_500);
        for open in [None, Some(left)] {
            s.nodes[0].set_ends(Ends::default().with_open(open));
            assert_eq!(from(&s), at, "visit {n}, {open:?}");
            s.nodes[0].settle_parts(&Everywhere);
            assert_eq!(from(&s), at, "visit {n}, {open:?}, once it is kept");
        }
        super::remove::remove(&mut s, 0, 1, pe_seams::RemoveReason::Admin);
        let t = s.now / MS;
        s.run(t + 500);
        assert!(s.nodes[0].silent(&Everywhere).is_empty(), "nobody is there");
        s.nodes[0].settle_parts(&Everywhere);
        let _ = admit(&mut s, 0, 1, 1);
        at = *s.submitted_at[0].last().expect("the admit");
    }
}

/// (@chunks-reviewer) One is silent, and the first can't tell whom a guess waits for, so the second's word on how far they have settled counts. They take it back in a statement of a frame that has settled for the first:
/// it isn't kept there, and counts all the same. Red with only the number of such a statement noted.
#[test]
fn a_word_on_how_far_somebody_has_settled_counts_also_in_a_statement_that_isn_t_kept() {
    use pe_seams::Stating;
    let settled = |takes_it_back: bool| {
        let mut s = sim(3, 39);
        s.per_frame = vec![Some((1, 0)); 3];
        s.nodes.iter_mut().for_each(|n| Stating::go_on_without(n, true));
        s.run(1_000);
        all_state(&mut s, &[0, 1, 2], G);
        s.run(1_400);
        assert_eq!(s.nodes[0].settle_parts(&Everywhere), Some(Frame(G)));
        s.absent[2] = true;
        s.run(6_200);
        let guess = |s: &Sim, i, f| Stated { open: vec![pe_seams::ObjectId::from_u128(7)], ..fine(s, i, f) };
        let own = guess(&s, 0, 19 * G);
        s.nodes[0].state(own, Heard::default());
        let (one, first, at) = (s.keys.key(1), s.nodes[1].last_number() + 1, HostTime(s.now));
        let mut says = vec![guess(&s, 1, 19 * G), Stated { settled: Frame(19 * G), ..guess(&s, 1, 20 * G) }];
        if takes_it_back {
            says.push(fine(&s, 1, G));
        }
        for (number, stated) in (first..).zip(says) {
            let x = encode(&Wire::Statement(signed(&s, 1, number, stated)));
            s.nodes[0].receive(one, Lane::Protocol, &x, at).expect("signed");
        }
        s.nodes[0].settle_parts(&Everywhere)
    };
    assert_eq!(settled(false), Some(Frame(19 * G)));
    assert_eq!(settled(true), None);
}

/// Whoever is removed says nothing more, so what they left is looked for at once, for ten seconds. Red with only the members asked.
#[test]
fn whoever_was_just_removed_counts_as_quiet_at_once() {
    use pe_seams::Stating;
    let mut s = sim(3, 38);
    s.per_frame = vec![Some((1, 0)); 3];
    s.run(1_500);
    let quiet = |s: &Sim| [0, 1].map(|i: usize| Stating::quiet(&s.nodes[i]));
    assert_eq!(quiet(&s), [vec![], vec![]]);
    super::remove::remove(&mut s, 0, 2, pe_seams::RemoveReason::Admin);
    s.run(2_500);
    assert_eq!(quiet(&s), [vec![s.keys.key(2)], vec![s.keys.key(2)]]);
    s.run(13_000);
    assert_eq!(quiet(&s), [vec![], vec![]]);
}

/// (Case 45, @chunks-reviewer) Whoever says how somebody ended also names up to where the others have settled, by their own statements: one who never says anything may have settled further, and the end must not
/// be put below that. If somebody has settled more since, it is said anew. Those who have let go of their own part don't count: they take over another world anyway. Red with only one's own named.
#[test]
fn what_somebody_has_settled_who_says_nothing_is_named_with_an_end() {
    use pe_seams::{Stating, statement::Asked};
    let mut s = sim(4, 43);
    s.per_frame = vec![Some((1, 0)); 4];
    s.run(1_000);
    all_state(&mut s, &[0, 1, 2, 3], G);
    s.run(1_500);
    let (two, three) = (s.keys.key(2), s.keys.key(3));
    let end = |who, until, said| Asked { who, begun: Frame(80), until, said, named: Vec::new(), by: None, late: false };
    let say = |s: &Sim, asked: &[Asked]| -> Vec<Parted> {
        let all = Stating::gone_to_say(&s.nodes[0], asked, &Everywhere);
        all.into_iter().filter(|(who, ..)| *who == three).map(|(.., p)| p).collect()
    };
    let first = say(&s, &[end(three, None, None)]);
    assert_eq!(first.iter().map(|p| p.settled).collect::<Vec<_>>(), [Frame(0)], "nobody has settled anything");
    assert!(say(&s, &[end(three, None, Some(first[0].clone()))]).is_empty(), "once");

    assert_eq!(s.nodes[2].settle_parts(&Everywhere), Some(Frame(G)));
    all_state(&mut s, &[0, 1, 2, 3], 2 * G);
    s.run(2_000);
    let then = say(&s, &[end(three, None, Some(first[0].clone()))]);
    assert_eq!(then.iter().map(|p| p.settled).collect::<Vec<_>>(), [Frame(G)]);
    assert!(say(&s, &[end(three, None, Some(then[0].clone()))]).is_empty(), "once more only");
    // One with a modified game names a frame that is still to come.
    let (number, at) = (s.nodes[2].last_number(), s.clock.frame_at(HostTime(s.now)).expect("a frame"));
    let next = (at.0 / G + 1) * G;
    let made_up = signed(&s, 2, number + 1, Stated { settled: Frame(next), ..fine(&s, 2, next) });
    s.nodes[0].receive(two, Lane::Protocol, &encode(&Wire::Statement(made_up)), HostTime(s.now)).expect("signed");
    assert!(Stating::settled_by(&s.nodes[0]).contains(&(two, Frame(next))), "it isn't here: it tests nothing");
    let named = say(&s, &[end(three, None, None)]);
    assert_eq!(named.iter().map(|p| p.settled).collect::<Vec<_>>(), [Frame(0)]);
    let let_go = [end(two, Some(1), None), end(three, None, None)];
    assert_eq!(say(&s, &let_go).iter().map(|p| p.settled).collect::<Vec<_>>(), [Frame(0)]);
}
