//! Statements about parts of a world through the node (regions, step 3d): signed, sent, passed on and settled by. What fits
//! and what doesn't is [`crate::statements`]' own tests'.

use super::*;
use crate::codec::{Wire, encode, statement_signing_bytes};
use crate::statements::{Statement, Wait};
use pe_seams::statement::{Ending, Ends, Heard, Lack, Ranges, Short, Stated, With};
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
    let asked = [Asked { who: one, begun: left, until: None, said: Some(first), named: Vec::new(), late: false }];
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
    let end = Asked { who: two, begun: Frame(80), until: Some(number + 1), said: None, named: Vec::new(), late: false };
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
    let asked = [Asked { who: two, begun: Frame(80), until: Some(number + 1), said: None, named, late: false }];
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
