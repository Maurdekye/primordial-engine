//! Entries numbered for each receiver, and how each knows that it has all it was sent (regions, step 5).

use super::*;
use crate::codec::{Counts, Pair, Wire, encode};
use pe_log::ChainKey;
use pe_seams::Before;
use pe_seams::acting::ActAt;
use pe_seams::told::Carries;

fn sim(n: u32, seed: u64) -> Sim {
    let mut s = Sim::with(n, seed, |c| c.state_every = 18);
    s.every_ms = vec![40; n as usize];
    s
}

fn missing(s: &Sim, i: usize, author: usize) -> u64 {
    s.nodes[i].missing_from(&s.keys.key(author)).into_iter().map(|r| r.end() - r.start() + 1).sum()
}

/// Whether `i` holds every entry that `author` stamped below the frame up to which it says so.
fn holds_what_it_says(s: &Sim, i: usize, author: usize) -> Option<Frame> {
    let whole = s.nodes[i].whole_from(&s.keys.key(author))?;
    for (k, seq, stamp) in s.nodes[author].own_entries() {
        assert!(stamp >= whole || s.nodes[i].has_at(&k, seq), "{i} lacks {seq} of {author}'s");
    }
    Some(whole)
}

/// With nothing lost each has what the others sent up to the last count, a quarter of a second ago and a trip.
#[test]
fn everybody_knows_that_they_have_everything() {
    let mut s = sim(3, 61);
    s.run(5_000);
    let present = s.clock.frame_at(HostTime(s.now)).expect("it runs");
    for (i, a) in (0..3).flat_map(|i| (0..3).map(move |a| (i, a))).filter(|(i, a)| i != a) {
        let whole = holds_what_it_says(&s, i, a).expect("counted");
        assert!(whole.0 + 60 > present.0, "{i} of {a}: {whole:?} at {present:?}");
    }
}

/// A third of what goes to one member is lost for good. It never says that it has what it lacks, and asks for all of it: once
/// nothing is lost any more it has everything. While all goes to everybody, no number is missing where the chains have no gap.
#[test]
fn what_got_lost_is_missed_and_asked_for() {
    let mut s = sim(3, 62);
    s.run(2_000);
    s.loss = Some((2, 330));
    let mut lacked = 0;
    for t in 1..=40 {
        s.run(2_000 + 100 * t);
        for a in 0..2 {
            holds_what_it_says(&s, 2, a);
            lacked = lacked.max(missing(&s, 2, a));
        }
    }
    assert!(lacked > 0, "nothing was ever missing");
    s.loss = None;
    s.every_ms = vec![0; 3];
    s.run(14_000);
    for a in 0..2 {
        assert_eq!(missing(&s, 2, a), 0);
        for (k, seq, _) in s.nodes[a].own_entries() {
            assert!(s.nodes[2].linked_seq(&k) >= seq, "a gap in {a}'s chain before {seq}");
        }
    }
    s.assert_same_final_log();
}

/// Between two who don't reach each other a third one passes on the counts and the numbers, so both still know what they have.
#[test]
fn over_a_dead_link_a_third_one_passes_the_numbers_on() {
    let mut s = sim(3, 63);
    s.links_down = vec![(0, 1, 2_000, 60_000), (1, 0, 2_000, 60_000)];
    s.run(12_000);
    let present = s.clock.frame_at(HostTime(s.now)).expect("it runs");
    for (i, a) in [(0, 1), (1, 0)] {
        let whole = holds_what_it_says(&s, i, a).expect("counted");
        assert!(whole.0 + 120 > present.0, "{i} of {a}: {whole:?} at {present:?}");
        assert_eq!(missing(&s, i, a), 0);
    }
}

/// Somebody asks for what they lack while much still waits to go out to them: it isn't lined up once more with each question, but for one in five seconds. Once that is out they get it. Whoever can't be reached asks through a
/// third one, and gets it that way: then it is that one's line that counts. With a driver that never says what is in line every question is answered. Red with every such question answered, and with the line to whoever asks looked
/// at though the answer doesn't take it.
#[test]
fn what_is_still_in_line_is_not_lined_up_once_more() {
    let mut s = sim(3, 65);
    s.run(3_000);
    let (one, two) = (s.keys.key(1), s.keys.key(2));
    let (pair, n, _) = s.nodes[0].last_given(&two);
    let ask = Wire::FetchNumbers { author: s.keys.key(0), by: two, pair, ranges: vec![(n - 5, n)] };
    // How many of three questions are answered.
    fn answered(s: &mut Sim, from: pe_seams::MemberKey, ask: &Wire) -> usize {
        (0..3)
            .filter(|_| {
                let (at, before) = (HostTime(s.now), s.nodes[0].queued());
                let _ = s.nodes[0].receive(from, Lane::Protocol, &Bytes::from(encode(ask)), at);
                s.nodes[0].queued() > before
            })
            .count()
    }
    for _ in 0..40 {
        assert_eq!(answered(&mut s, two, &ask), 3, "nobody says what is in line");
    }
    let much = crate::node::ANSWERS_OWED_MOST + 1;
    let says = |s: &mut Sim, all: [(pe_seams::MemberKey, u64); 2]| Agreement::in_line(&mut s.nodes[0], all.into());
    says(&mut s, [(two, much), (one, 0)]);
    assert_eq!(answered(&mut s, two, &ask), 1, "the first one, and then all of it is on its way");
    assert_eq!(answered(&mut s, two, &ask), 0);
    says(&mut s, [(two, 0), (one, much)]);
    assert_eq!(answered(&mut s, two, &ask), 3, "that is another line");
    // Two can't be reached any more, and asks through one.
    s.links_down = vec![(0, 2, 0, i64::MAX / 2_000_000), (2, 0, 0, i64::MAX / 2_000_000)];
    s.run(6_000);
    let (pair, n, _) = s.nodes[0].last_given(&two);
    let ask = Wire::FetchNumbers { author: s.keys.key(0), by: two, pair, ranges: vec![(n - 5, n)] };
    says(&mut s, [(two, 100 * much), (one, 0)]);
    assert_eq!(answered(&mut s, one, &ask), 3, "it goes through one, whose line is free");
    says(&mut s, [(two, 0), (one, much)]);
    assert!(answered(&mut s, one, &ask) <= 1, "and that one's is full");
    s.links_down.clear();
}

/// Whoever is cut off from everybody gives nobody anything to pass on: each entry waits once for each of the others, and not once more for every third one. Once they are back everybody has all of it. Red with every entry
/// given to all as long as somebody isn't heard.
#[test]
fn whoever_is_cut_off_from_everybody_has_nobody_pass_anything_on() {
    use std::cell::Cell;
    use std::rc::Rc;
    let mut s = sim(3, 64);
    let (off, own, others) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(0u64)), Rc::new(Cell::new(0u64)));
    let (is_off, for_them, to_pass_on) = (off.clone(), own.clone(), others.clone());
    let keys: Vec<_> = (0..3).map(|i| s.keys.key(i)).collect();
    s.drop_if = Some(Box::new(move |from, to, w| {
        if let (0, Wire::Numbered { to: whom, entries, .. }) = (from, w)
            && is_off.get()
        {
            let n = if *whom == keys[to] { &for_them } else { &to_pass_on };
            n.set(n.get() + entries.len() as u64);
        }
        is_off.get() && (from == 0 || to == 0)
    }));
    s.run(2_000);
    off.set(true);
    // For a moment it may be that only one of them isn't heard.
    s.run(4_000);
    own.set(0);
    others.set(0);
    s.run(9_000);
    assert!(own.get() > 100, "{} entries", own.get());
    assert_eq!(others.get(), 0, "to be passed on, beside {} for whoever they go to", own.get());
    off.set(false);
    s.every_ms = vec![0; 3];
    s.run(20_000);
    for (i, a) in (0..3).flat_map(|i| (0..3).map(move |a| (i, a))).filter(|(i, a)| i != a) {
        assert_eq!(missing(&s, i, a), 0, "{i} of {a}'s");
    }
    s.assert_same_final_log();
}

/// Only an author counts its own, and whoever was asked to pass it on: a count that is false, or that somebody else brings,
/// changes nothing. One for this member's game before counts no more.
#[test]
fn nobody_counts_for_somebody_else() {
    let mut s = sim(3, 64);
    s.run(3_000);
    let (zero, one, me) = (s.keys.key(0), s.keys.key(1), s.keys.key(2));
    let at = HostTime(s.now);
    let before = s.nodes[2].whole_from(&zero);
    let far = Frame(1 << 30);
    // As the first would sign it, brought by the second.
    let c = s.nodes[0].own_counts(far);
    assert_eq!(s.nodes[2].receive(one, Lane::Protocol, &encode(&Wire::Counts(c.clone())), at), Ok(()));
    assert_eq!(s.nodes[2].whole_from(&zero), before);
    let more = Counts { sent: vec![(me, Frame(0), 1)], ..c };
    let r = s.nodes[2].receive(zero, Lane::Protocol, &encode(&Wire::Counts(more)), at);
    assert!(matches!(r, Err(ref f) if f.kind == pe_seams::FaultKind::BadSignature), "{r:?}");
    assert_eq!(s.nodes[2].whole_from(&zero), before);
    // An ask for the numbers between two other games is answered with nothing.
    let queued = s.nodes[0].queued();
    let old = Wire::FetchNumbers {
        author: zero,
        by: me,
        pair: Pair { author: Frame(9), to: Frame(0) },
        ranges: vec![(1, 5)],
    };
    assert_eq!(s.nodes[0].receive(me, Lane::Protocol, &encode(&old), at), Ok(()));
    assert_eq!(s.nodes[0].queued(), queued);
}

/// A number counts once its entry is here and checked, not when it comes in: one that is refused is still missing, and counts
/// when the true one comes.
#[test]
fn a_refused_entry_does_not_count_as_here() {
    let mut s = sim(3, 65);
    s.run(2_000);
    s.loss = Some((2, 1_000));
    s.run(2_300);
    let (zero, me, at) = (s.keys.key(0), s.keys.key(2), HostTime(s.now));
    let (pair, n, e) = s.nodes[0].last_given(&me);
    let key = ChainKey { author: zero, chain: e.entry.chain };
    let has = |s: &Sim| s.nodes[2].has_at(&key, e.entry.seq);
    let lacks = |s: &Sim| s.nodes[2].missing_from(&zero).iter().any(|r| r.contains(&n));
    let brings =
        |e: SignedEntry| encode(&Wire::Numbered { author: zero, to: me, pair, entries: vec![(n, e)], named: vec![] });
    let mut spoilt = e.clone();
    spoilt.sig.0[5] ^= 1;
    // Whether it is refused at once or on the next tick is no matter here.
    let _ = s.nodes[2].receive(zero, Lane::Action, &brings(spoilt), at);
    let counts = s.nodes[0].own_counts(Frame(1 << 20));
    assert_eq!(s.nodes[2].receive(zero, Lane::Protocol, &encode(&Wire::Counts(counts)), at), Ok(()));
    s.run(2_400);
    assert!(!has(&s) && lacks(&s));
    let at = HostTime(s.now);
    assert_eq!(s.nodes[2].receive(zero, Lane::Action, &brings(e.clone()), at), Ok(()));
    assert!(has(&s) && !lacks(&s));
}

/// Members send each other only what concerns them. An entry that names where it acts goes to nobody until it is said who needs it, then to
/// those alone, each once, and to whoever is named later on too. One that names no place goes to everybody at once, as a
/// chain's first does. Nobody misses anything that wasn't for them. Red with such an entry sent to all, and with whoever is named
/// later on left out.
#[test]
fn an_entry_that_names_a_place_goes_only_to_those_it_is_said_to_concern() {
    let mut s = Sim::with(3, 66, |c| (c.state_every, c.parts_only) = (18, true));
    s.every_ms = vec![0; 3];
    s.run(2_000);
    let act = |s: &mut Sim, places: &[u32]| {
        let stamp = s.clock.frame_at(HostTime(s.now)).expect("it runs");
        let places = places.iter().map(|p| Before { place: *p, last: 0 }).collect();
        let e = s.builders[0].next_at(Class::Input, stamp, Bytes::from_static(b"act"), places);
        let e = s.nodes[0].submit(e).expect("its own").entry;
        ActAt { author: e.author, chain: e.chain, seq: e.seq }
    };
    let on = |s: &mut Sim| {
        let now = s.now / MS;
        s.run(now + 400);
    };
    let has = |s: &Sim, at: &ActAt| [1, 2].map(|i| s.nodes[i].has_act(at));
    let [first, here, none] = [act(&mut s, &[3]), act(&mut s, &[3]), act(&mut s, &[])];
    on(&mut s);
    assert_eq!([first, here, none].map(|a| has(&s, &a)), [[true; 2], [false; 2], [true; 2]]);
    let (me, one, two) = (s.keys.key(0), s.keys.key(1), s.keys.key(2));
    s.nodes[0].send_act(&here, &[one, me]);
    on(&mut s);
    assert_eq!(has(&s, &here), [true, false]);
    // Once is enough, and nobody sends what is somebody else's.
    let queued = [0, 1].map(|i: usize| s.nodes[i].queued());
    s.nodes[0].send_act(&here, &[one]);
    s.nodes[1].send_act(&here, &[two]);
    assert_eq!([0, 1].map(|i: usize| s.nodes[i].queued()), queued);
    s.nodes[0].send_act(&here, &[one, two]);
    on(&mut s);
    assert_eq!(has(&s, &here), [true; 2]);
    on(&mut s);
    assert_eq!([missing(&s, 1, 0), missing(&s, 2, 0)], [0, 0]);
}

/// The log can tell how old an action was as it came: one that names a place comes once it is said who has it or needs it, here two seconds late, and one that names none at once. Its latest stamp counts though its author hasn't said that
/// all up to there was sent. Red with the two kinds counted together.
#[test]
fn how_old_an_action_is_as_it_comes_is_counted_for_those_that_name_a_place_by_themselves() {
    let mut s = Sim::with(2, 68, |c| (c.state_every, c.parts_only) = (18, true));
    s.every_ms = vec![0; 2];
    s.run(2_000);
    assert!(s.nodes[1].take_came().is_empty(), "nobody has asked before");
    let one = s.keys.key(1);
    let act = |s: &mut Sim, places: Vec<Before>| {
        let stamp = s.clock.frame_at(HostTime(s.now)).expect("it runs");
        let e = s.builders[0].next_at(Class::Input, stamp, Bytes::from_static(b"act"), places);
        let e = s.nodes[0].submit(e).expect("its own").entry;
        (e.stamp, ActAt { author: e.author, chain: e.chain, seq: e.seq })
    };
    // A chain's first goes to everybody, whatever it names.
    act(&mut s, vec![]);
    s.run(2_500);
    s.nodes[1].take_came();
    let (at, placed) = act(&mut s, vec![Before { place: 3, last: 0 }]);
    let (none_at, _) = act(&mut s, vec![]);
    s.run(4_500);
    // Two seconds later its author's world has come to it.
    s.nodes[0].send_act(&placed, &[one]);
    s.run(5_000);
    let came = s.nodes[1].take_came();
    let [c] = &came[..] else { panic!("{came:?}") };
    assert_eq!((c.who, c.placed.newest, c.others.newest), (s.keys.key(0), Some(at), Some(none_at)));
    let ([late], [soon]) = (&c.placed.ages[..], &c.others.ages[..]) else { panic!("{c:?}") };
    assert!((118..150).contains(late) && *soon < 30, "{c:?}");
    let again = s.nodes[1].take_came();
    assert!(again[0].placed.ages.is_empty() && again[0].placed.newest == Some(at), "{again:?}");
}

/// The log counts how old an action was only as it comes the first time, also while one from before it is still missing. Red with each counted that comes, and with those not
/// known for here that came past a missing one.
#[test]
fn an_action_that_comes_twice_is_counted_once() {
    let mut s = Sim::with(2, 69, |c| (c.state_every, c.parts_only) = (18, true));
    s.every_ms = vec![0; 2];
    s.run(2_000);
    let (zero, one) = (s.keys.key(0), s.keys.key(1));
    let act = |s: &mut Sim| {
        let stamp = s.clock.frame_at(HostTime(s.now)).expect("it runs");
        let e = s.builders[0].next_at(Class::Input, stamp, Bytes::from_static(b"act"), vec![]);
        s.nodes[0].submit(e).expect("its own");
        let (pair, n, e) = s.nodes[0].last_given(&one);
        (n, encode(&Wire::Numbered { author: zero, to: one, pair, entries: vec![(n, e)], named: vec![] }))
    };
    act(&mut s);
    s.run(2_300);
    s.nodes[1].take_came();
    // From here on nothing gets there but what this test brings.
    s.loss = Some((1, 1_000));
    let (before, after) = (act(&mut s), act(&mut s));
    assert_eq!(after.0, before.0 + 1);
    s.run(2_400);
    let at = HostTime(s.now);
    let mut counted = |bytes: &[u8]| {
        assert_eq!(s.nodes[1].receive(zero, Lane::Action, bytes, at), Ok(()));
        s.nodes[1].take_came().iter().map(|c| c.others.ages.len()).sum::<usize>()
    };
    let came = [&after, &after, &before, &before, &after].map(|(_, bytes)| counted(bytes));
    assert_eq!(came, [1, 0, 1, 0, 0]);
}

/// To whom an entry goes that names a place is said some frames after its own, once that frame is stepped. Until then nobody hears that all from before a later frame was sent
/// to them: whoever puts two sides together waits for that, and would do it without the last frames. Once it is said, it goes on, also for somebody whom the entry
/// doesn't concern. Red with the counts going up to the next frame to be stamped.
#[test]
fn nobody_says_that_all_was_sent_before_it_is_known_to_whom_it_goes() {
    let mut s = Sim::with(3, 67, |c| (c.state_every, c.parts_only) = (18, true));
    s.every_ms = vec![0; 3];
    s.run(2_000);
    let (zero, one, two) = (s.keys.key(0), s.keys.key(1), s.keys.key(2));
    let now = |s: &Sim| s.clock.frame_at(HostTime(s.now)).expect("it runs");
    let act = |s: &mut Sim| {
        let at = now(s);
        let e = s.builders[0].next_at(Class::Input, at, Bytes::from_static(b"act"), vec![Before { place: 3, last: 0 }]);
        let e = s.nodes[0].submit(e).expect("its own").entry;
        (e.stamp, ActAt { author: e.author, chain: e.chain, seq: e.seq })
    };
    let first = act(&mut s).0;
    Carries::said_whom_below(&mut s.nodes[0], first.next());
    let on = |s: &mut Sim| {
        let now = s.now / MS;
        s.run(now + 1_000);
    };
    on(&mut s);
    let (stamp, at) = act(&mut s);
    assert!(stamp > first);
    on(&mut s);
    let whole = |s: &Sim| [1, 2].map(|i: usize| s.nodes[i].whole_from(&zero).expect("counted"));
    assert_eq!(whole(&s), [stamp; 2], "up to the one of which nobody said anything yet");
    s.nodes[0].send_act(&at, &[one]);
    let said = now(&s);
    Carries::said_whom_below(&mut s.nodes[0], said);
    on(&mut s);
    assert_eq!([1, 2].map(|i: usize| s.nodes[i].has_act(&at)), [true, false]);
    assert!(whole(&s).iter().all(|f| *f > stamp), "{:?}, {two:?} isn't concerned", whole(&s));
}
