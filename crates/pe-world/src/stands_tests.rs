use pe_core::Pos;
use pe_seams::presence::{Centres, ORDINARY, Reach};

use super::*;
use crate::Input;

const HZ: u64 = 60;

fn who(n: u8) -> MemberKey {
    MemberKey([n; 32])
}

fn cell(x: i128) -> CellKey {
    CellKey { level: ORDINARY, c: [x, 0, 0] }
}

fn act(at: u64, n: u8) -> LastAct {
    (Frame(at), u64::from(n), EntryRef(Hash([n; 32])))
}

fn still() -> Stands {
    Stands::Still { lacks: Vec::new(), guesses: Vec::new(), without: Vec::new() }
}

fn but(without: &[(u8, LastAct)]) -> Stands {
    Stands::Still {
        lacks: Vec::new(),
        guesses: Vec::new(),
        without: without.iter().map(|(n, a)| (who(*n), *a)).collect(),
    }
}

/// A world with these, who are all there since frame 1.
fn world(all: &[u8]) -> World {
    let mut w = World::new(1, crate::BlobStore::default());
    for n in all {
        w.set_member(who(*n), crate::perm::EDITOR);
    }
    w.present.at.set_reach(Reach::NEAR, [], Frame(0));
    all.iter().for_each(|n| is_there(&mut w, *n, 1));
    w
}

fn is_there(w: &mut World, n: u8, at: u64) {
    w.present_input(Frame(at), who(n), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
}

/// `n` says it, and the frame ends.
fn says(w: &mut World, at: u64, n: u8, what: Stands) -> Result<(), Reason> {
    let r = w.stands_input(Frame(at), who(n), what);
    w.end_frame_standing(Frame(at));
    r
}

fn from(w: &World) -> Option<u64> {
    w.anew().map(|a| a.from.0)
}

/// Red if the last signature isn't waited for, or F isn't five seconds after it.
#[test]
fn all_begin_anew_once_everybody_has_said_so() {
    let mut w = world(&[1, 2, 3]);
    let lacks = |x| Stands::Still { lacks: vec![cell(x)], guesses: vec![cell(x + 10)], without: Vec::new() };
    says(&mut w, 100, 1, lacks(1)).unwrap();
    says(&mut w, 200, 2, lacks(2)).unwrap();
    assert_eq!(from(&w), None);
    assert_eq!((w.ends().holds(&who(1)), w.ends().holds(&who(3))), (Some(None), None));
    // Once more: the newer one counts, and it stands since the first.
    let both = Stands::Still { lacks: vec![cell(1), cell(3)], guesses: vec![cell(2), cell(3)], without: Vec::new() };
    assert!(says(&mut w, 250, 1, both).is_err(), "one of them is both");
    says(&mut w, 250, 1, lacks(5)).unwrap();
    assert_eq!((w.stands()[&who(1)].since, w.stands()[&who(1)].at), (Frame(100), Frame(250)));
    says(&mut w, 300, 3, still()).unwrap();
    let a = w.anew().expect("all have").clone();
    assert_eq!(a.from, Frame(300 + 5 * HZ));
    assert_eq!(a.said, [(who(1), vec![cell(5)]), (who(2), vec![cell(2)]), (who(3), vec![])].into());
    assert_eq!(a.guesses, [(who(1), vec![cell(15)]), (who(2), vec![cell(12)]), (who(3), vec![])].into());
    // Nobody's word is left, and up to there nobody can say more.
    assert!(w.stands().is_empty());
    assert_eq!(says(&mut w, 400, 1, still()), Err(invalid()));
    let ends = w.ends();
    assert_eq!((ends.anew(), ends.holds(&who(1))), (Some(a.from), None));
    // What two tell each other counts from there, and time goes on for everybody.
    let since = |f: u64| ends.since(&who(1), &who(2), Frame(f)).0;
    assert_eq!([since(599), since(600), since(900)], [0, 600, 600]);
    assert!(ends.counts(&who(1), Frame(599)) && ends.counts(&who(1), Frame(600)));
    // And again, later on. The one before is still known, and none older.
    for (at, is) in [(700, vec![600, 1_002]), (1_100, vec![1_002, 1_402])] {
        (1..=3).for_each(|n| says(&mut w, at - 1 + u64::from(n), n, still()).unwrap());
        assert_eq!(w.present.standing.from().map(|f| f.0).collect::<Vec<_>>(), is);
    }
}

/// Whoever takes it back stops it, and settles from five seconds later on. So does "not yet". Red if the one or the other settles again at once.
#[test]
fn it_can_be_taken_back() {
    for what in [Stands::TakenBack, Stands::NotYet] {
        let mut w = world(&[1, 2]);
        assert_eq!(says(&mut w, 90, 1, Stands::TakenBack), Err(invalid()), "nothing to take back");
        says(&mut w, 100, 1, still()).unwrap();
        says(&mut w, 200, 1, what.clone()).unwrap();
        assert_eq!(w.ends().holds(&who(1)), Some(Some(Frame(200 + 5 * HZ))), "{what:?}");
        // Once more: "not yet" goes by the first.
        if what == Stands::NotYet {
            says(&mut w, 260, 1, what.clone()).unwrap();
            assert_eq!(w.ends().holds(&who(1)), Some(Some(Frame(200 + 5 * HZ))));
        }
        says(&mut w, 300, 2, still()).unwrap();
        assert_eq!(from(&w), None);
        says(&mut w, 400, 1, still()).unwrap();
        assert_eq!(from(&w), Some(400 + 5 * HZ));
    }
}

/// F lies after whatever was missing last, also if that's no signature: red if it goes by the highest stamp alone.
#[test]
fn somebodys_leaving_may_be_what_was_missing() {
    let mut w = world(&[1, 2, 3]);
    says(&mut w, 100, 1, still()).unwrap();
    says(&mut w, 110, 2, still()).unwrap();
    w.leave(who(3), EntryRef(Hash([1; 32]))).unwrap();
    w.end_frame_standing(Frame(5_000));
    assert_eq!(from(&w), Some(5_000 + 5 * HZ));
}

/// Whoever leaves or lets go of their own part has said nothing.
#[test]
fn the_word_of_whoever_is_gone_doesnt_count() {
    let mut w = world(&[1, 2, 3]);
    says(&mut w, 100, 1, still()).unwrap();
    w.parts_input(Frame(110), who(1), 4).unwrap();
    assert!(w.stands().is_empty());
    assert_eq!(says(&mut w, 120, 1, still()), Err(invalid()), "they have no part");
    says(&mut w, 130, 2, still()).unwrap();
    w.leave(who(2), EntryRef(Hash([1; 32]))).unwrap();
    assert!(w.stands().is_empty());
}

/// Whoever has only just been let in is waited for, for a minute; whoever is in has to say it too.
#[test]
fn whoever_joins_for_long_isnt_waited_for() {
    let mut w = world(&[1, 2]);
    w.set_member(who(3), crate::perm::EDITOR);
    says(&mut w, 100, 1, still()).unwrap();
    says(&mut w, 110, 2, still()).unwrap();
    let came = w.came(&who(3)).0;
    w.end_frame_standing(Frame(came + JOINS_S * HZ - 1));
    assert_eq!(from(&w), None);
    let mut comes = w.clone();
    is_there(&mut comes, 3, 1_000);
    comes.end_frame_standing(Frame(came + JOINS_S * HZ));
    assert_eq!(from(&comes), None, "they are in");
    w.end_frame_standing(Frame(came + JOINS_S * HZ));
    assert_eq!(from(&w), Some(came + (JOINS_S + ANEW_AFTER_S) * HZ));
}

/// One of three hangs: the two go on after ten minutes, if both name the same last action, and their part ends where all begin anew.
#[test]
fn one_who_hangs_isnt_waited_for() {
    let mut w = world(&[1, 2, 3]);
    let last = act(90, 7);
    says(&mut w, 100, 1, still()).unwrap();
    says(&mut w, 200, 2, still()).unwrap();
    let long = HANGS_S * HZ;
    assert_eq!(w.hangs_from(&who(1), &who(3)), Some(Frame(100 + long)));
    assert_eq!(says(&mut w, 99 + long, 1, but(&[(3, last)])), Err(invalid()), "too early");
    assert_eq!(says(&mut w, 100 + long, 1, but(&[(2, last)])), Err(invalid()), "that one has said so");
    says(&mut w, 100 + long, 1, but(&[(3, last)])).unwrap();
    says(&mut w, 200 + long, 2, but(&[(3, act(91, 8))])).unwrap();
    assert_eq!(from(&w), None, "another action");
    says(&mut w, 230 + long, 2, but(&[(3, last)])).unwrap();
    let f = Frame(230 + long + 5 * HZ);
    assert_eq!(w.anew().map(|a| (a.from, a.without.clone())), Some((f, vec![(who(3), last)])));
    assert_eq!(w.ends().of(&who(3)), []);
    w.end_frame_standing(f);
    assert_eq!(w.ends().end(&who(3), f), Some(f));
    assert!(w.ends().counts(&who(3), Frame(f.0 - 1)) && !w.ends().counts(&who(3), f.next()));
    // Once it answers they go on with the others' part.
    w.go_on_input(Frame(f.0 + 50), who(3)).unwrap();
    assert!(w.ends().counts(&who(3), Frame(f.0 + 50)));
}

/// Of two halves only the one with whoever stays goes on: with the lowest key where several opened the session. Red if either may, and if the other one never does: then two players stand for good once the wrong game hangs.
#[test]
fn it_takes_more_than_half_or_whoever_stays() {
    let long = HANGS_S * HZ;
    for (all, signs, goes) in [
        (&[1, 2][..], &[1][..], true),
        (&[1, 2], &[2], false),
        (&[1, 2, 3], &[2, 3], true),
        (&[1, 2, 3], &[1], false),
        (&[1, 2, 3, 4], &[1, 2], true),
        (&[1, 2, 3, 4], &[3, 4], false),
    ] {
        let mut w = world(all);
        let hang: Vec<(u8, LastAct)> = all.iter().filter(|n| !signs.contains(n)).map(|n| (*n, act(5, *n))).collect();
        for n in signs {
            says(&mut w, 100, *n, still()).unwrap();
            says(&mut w, 100 + long, *n, but(&hang)).unwrap();
        }
        assert_eq!(from(&w).is_some(), goes, "{signs:?} of {all:?}");
        // Half of them five minutes later, though whoever stays isn't among them.
        if !goes && signs.len() * 2 == all.len() {
            let alone = 100 + (HANGS_S + ALONE_S) * HZ;
            w.end_frame_standing(Frame(alone - 1));
            assert_eq!(from(&w), None);
            w.end_frame_standing(Frame(alone));
            assert_eq!(from(&w), Some(alone + 5 * HZ), "{signs:?} of {all:?}");
        }
    }
}

/// "Not yet" keeps somebody from counting as hanging, for six minutes.
#[test]
fn not_yet_is_a_word_for_a_while() {
    let mut w = world(&[1, 2, 3]);
    says(&mut w, 100, 1, still()).unwrap();
    for at in (0..20).map(|m| 200 + m * 60 * HZ) {
        says(&mut w, at, 3, Stands::NotYet).unwrap();
        let word = at.min(200 + NOT_YET_S * HZ);
        assert_eq!(w.hangs_from(&who(1), &who(3)), Some(Frame(word + HANGS_S * HZ)));
    }
    // Said again after a long while, it's a new word.
    let mut later = w.clone();
    let at = 200 + (19 * 60 + NOT_YET_AGAIN_S) * HZ;
    for (at, since) in [(at, 200), (at + 1 + NOT_YET_AGAIN_S * HZ, at + 1 + NOT_YET_AGAIN_S * HZ)] {
        says(&mut later, at, 3, Stands::NotYet).unwrap();
        assert_eq!(later.stands()[&who(3)].since, Frame(since));
    }
    // And what they are named with is no older than that word.
    let at = 200 + (NOT_YET_S + HANGS_S).max(20 * 60) * HZ;
    assert_eq!(says(&mut w, at, 1, but(&[(3, act(150, 1))])), Err(invalid()));
    says(&mut w, at, 1, but(&[(3, act(200 + 19 * 60 * HZ, 1))])).unwrap();
}

/// Whoever is at it says so for as long as it takes: nobody begins anew without them, also after an hour. Ten minutes after their last word they hang like anybody else. Red with the six minutes of "not yet".
#[test]
fn whoever_builds_a_script_may_take_as_long_as_it_takes() {
    let busy = |from| Stands::Busy { from: Frame(from), why: Why::Script };
    let mut w = world(&[1, 2, 3]);
    assert_eq!(says(&mut w, 100, 3, busy(101)), Err(invalid()), "what is still to come keeps nobody busy");
    for n in 1..=2 {
        says(&mut w, 100, n, still()).unwrap();
    }
    let last = 200 + 60 * 60 * HZ;
    for at in (0..=60).map(|m| 200 + m * 60 * HZ) {
        says(&mut w, at, 3, busy(90)).unwrap();
        w.end_frame_standing(Frame(at));
        assert_eq!((from(&w), w.hangs_from(&who(1), &who(3))), (None, Some(Frame(at + HANGS_S * HZ))));
    }
    assert_eq!(w.stands()[&who(3)].since, Frame(200));
    assert_eq!(w.ends().holds(&who(3)), Some(Some(Frame(200 + 5 * HZ))), "they settle as soon as they are through");
    assert_eq!(says(&mut w, last + HANGS_S * HZ - 1, 1, but(&[(3, act(last, 1))])), Err(invalid()));
    says(&mut w, last + HANGS_S * HZ, 1, but(&[(3, act(last, 1))])).unwrap();
}

/// Its rows and entries come back from their bytes, and nothing else is one.
#[test]
fn it_is_written_one_way() {
    let two = vec![(who(2), act(5, 1)), (who(4), act(6, 2))];
    let all = [
        Stands::Still { lacks: vec![cell(-3), cell(4)], guesses: vec![cell(1), cell(2)], without: two },
        still(),
        Stands::TakenBack,
        Stands::NotYet,
        Stands::Busy { from: Frame(7), why: Why::Script },
    ];
    for s in all {
        let i = Input::Stands(s);
        let b = i.encode();
        assert_eq!(Input::decode(&b).as_ref(), Some(&i));
        assert!((0..b.len()).all(|n| Input::decode(&b[..n]).is_none()));
        for (at, bit) in (0..b.len()).flat_map(|at| (0..8).map(move |bit| (at, bit))) {
            let mut other = b.clone();
            other[at] ^= 1 << bit;
            if let Some(o) = Input::decode(&other) {
                assert_eq!(o.encode(), other);
            }
        }
    }
    let s = Standing::sample(who(1), who(2));
    let rows: Vec<_> = s.entries().collect();
    let rows: Vec<(&[u8], &[u8])> = rows.iter().map(|(k, v)| (&k[..], &v[..])).collect();
    assert_eq!(Standing::from_entries(&rows), Some(s));
    assert!(rows.iter().all(|(k, _)| Standing::is_row(k)));
}

/// Somebody leaves as all begin anew: how far their part goes is known only after F, and it is never lower. Else what happened since settling stood would be worked out without them.
/// Red if the end goes by what had settled alone.
#[test]
fn nobodys_part_ends_before_all_began_anew() {
    use crate::presence::Gone;
    let mut w = world(&[1, 2, 3]);
    (1..=3).for_each(|n| says(&mut w, 1_000 + u64::from(n), n, still()).unwrap());
    let f = from(&w).unwrap();
    w.present.write_known(Frame(1_100), HZ as u32);
    w.leave(who(3), EntryRef(Hash([1; 32]))).unwrap();
    let began = w.left(&who(3)).unwrap().at;
    let last = pe_seams::statement::Parted {
        fits: Frame(40),
        settled: Frame(40),
        last: 4,
        act: (Frame(50), 2, EntryRef(Hash([4; 32]))),
        reckons_with: Default::default(),
        silent: Default::default(),
        word: Default::default(),
    };
    for n in [1, 2] {
        w.gone_input(Frame(1_150), who(n), Gone::of(who(3), began, &last)).unwrap();
    }
    w.present.write_known(Frame(f - 1), HZ as u32);
    assert_eq!(w.ends().end(&who(3), began), None);
    w.present.write_known(Frame(f), HZ as u32);
    assert_eq!(w.ends().end(&who(3), began), Some(Frame(f - 1)));
}

/// Whoever is going over to the others' world isn't waited for, needn't be named, and doesn't count for more than half. Red if they are waited for.
#[test]
fn whoever_goes_over_isnt_waited_for() {
    for all in [&[1, 2, 3][..], &[1, 2]] {
        let (over, stay) = all.split_last().unwrap();
        let mut w = world(all);
        w.parts_input(Frame(50), who(*over), 4).unwrap();
        assert!(w.goes_over(&who(*over)));
        stay.iter().for_each(|n| says(&mut w, 99 + u64::from(*n), *n, still()).unwrap());
        let last = 99 + stay.len() as u64;
        assert_eq!(from(&w), Some(last + 5 * HZ), "{all:?}");
        assert_eq!(w.anew().map(|a| a.without.clone()), Some(vec![]));
    }
    // If it was only they who hadn't said so, their letting go is what was missing.
    let mut w = world(&[1, 2]);
    says(&mut w, 100, 1, still()).unwrap();
    w.parts_input(Frame(200), who(2), 4).unwrap();
    w.end_frame_standing(Frame(200));
    assert_eq!(from(&w), Some(200 + 5 * HZ));
}

/// With nobody there who could say so, nothing begins anew.
#[test]
fn if_all_go_over_nobody_begins_anew() {
    let mut w = world(&[1, 2]);
    says(&mut w, 100, 1, still()).unwrap();
    for n in [1, 2] {
        w.parts_input(Frame(110), who(n), 4).unwrap();
    }
    w.end_frame_standing(Frame(110));
    assert_eq!((from(&w), w.who_is_there(Frame(110)).count()), (None, 0));
}

/// What nobody has any more once all began anew is brought back whole by whoever may change what others made, just as it is for them, to somebody who doesn't have it at all. Before that frame only an admin may,
/// and never somebody who may only change their own. Red with it left to admins, and with nobody asked for their right.
#[test]
fn once_all_began_anew_what_nobody_has_is_brought_back_whole() {
    use crate::components::Name;
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    let keys = TestKeys::new(9, 2);
    let mut w = world(&[1]);
    says(&mut w, 100, 1, still()).unwrap();
    let f = from(&w).expect("all have");
    w.set_member(keys.key(0), crate::perm::EDITOR);
    w.set_member(keys.key(1), crate::perm::EDIT);
    let x = pe_core::ObjectId::from_u128((1 << 100) + 7);
    let mut has = w.clone();
    has.create(x, None, who(1), crate::GENESIS).expect("made");
    has.insert(x, pe_sim::Transform::at(Pos::ORIGIN)).expect("placed");
    // With a name, whose bytes travel along: one that names them without having them is refused.
    let text = has.blobs().put(b"a crate of its own");
    has.insert(x, Name { text }).expect("named");
    let (ids, t) = has.puts_as_here(&[(x, true)]);
    let t = t.expect("an edit");
    assert_eq!(ids, [x]);
    for (i, at, is_done) in [(0, f - 1, false), (0, f, true), (1, f, false)] {
        for mut w in [w.clone(), has.clone()] {
            w.set_frame(Frame(at));
            let e = EntryBuilder::new(&keys, i).next(pe_seams::Class::Edit, Frame(at), t.encode().into());
            let had = w.store().exists(x);
            let done = matches!(w.apply_edit(Frame(at), &e).0, pe_seams::Outcome::Applied { .. });
            assert_eq!((done, w.store().exists(x)), (is_done, had || is_done), "{i} at {at}");
            if is_done {
                let of = |w: &World| {
                    let (s, n) = (w.store(), w.store().node(x));
                    let row = |c| s.get_raw(c, x).map(<[u8]>::to_vec);
                    (n.creator, n.made, row(pe_sim::ComponentId::TRANSFORM), row(<Name as pe_sim::Component>::ID))
                };
                assert_eq!(of(&w), of(&has), "just as it was");
            }
        }
    }
}

/// (@chunks-reviewer) Something isn't where it is here any more, and an edit is to bring it back. If that is refused, since its author may not do so, it is as lost as before, and whoever is next tries it; else it is known
/// where it is. Red with everything taken for known that an edit names.
#[test]
fn what_a_refused_edit_was_to_bring_back_is_as_lost_as_before() {
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    let keys = TestKeys::new(9, 2);
    let mut w = world(&[1]);
    says(&mut w, 100, 1, still()).unwrap();
    let f = from(&w).expect("all have");
    w.set_member(keys.key(0), crate::perm::EDITOR);
    w.set_member(keys.key(1), crate::perm::EDIT);
    let x = pe_core::ObjectId::from_u128((1 << 100) + 7);
    w.create(x, None, who(1), crate::GENESIS).expect("made");
    w.insert(x, pe_sim::Transform::at(Pos::ORIGIN)).expect("placed");
    w.are_astray([(x, None)], Frame(f + 10));
    let t = w.puts_as_here(&[(x, true)]).1.expect("an edit");
    for (i, is_done) in [(1, false), (0, true)] {
        let mut w = w.clone();
        let at = Frame(f + 20);
        w.set_frame(at);
        let e = EntryBuilder::new(&keys, i).next(pe_seams::Class::Edit, at, t.encode().into());
        w.begin_edit();
        let before = w.clone();
        let done = matches!(w.apply_edit(at, &e).0, pe_seams::Outcome::Applied { .. });
        w.keep_edit(at, &e, before);
        assert_eq!((done, w.is_astray(x)), (is_done, !is_done));
    }
}
