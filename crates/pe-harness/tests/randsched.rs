//! randsched over the real seams (DESIGN.md 7, 6): a fixed seed budget finds nothing in the lockstep mock nor in
//! pe-agree, finds a forged entry that the mock accepts and a world that one member computes wrong, and the shrinker
//! reduces such a failure to what causes it.

use pe_harness::clock::SEC;
use pe_harness::kv::Op;
use pe_harness::props::Prop;
use pe_harness::randsched::{
    Garbage, Item, Lockstep, PeAgree, Schedule, Target, broken, evaluate, generate, outcome, search, shrink,
};

const SEEDS: u64 = 120;

/// Every seed's schedule breaks nothing over `t`, and the budget as a whole held worlds that somebody had changed to the
/// replay.
fn passes_the_budget<T: Target>(t: &T) {
    let (mut compared, mut to_the_end) = (Vec::new(), 0);
    for seed in 0..SEEDS {
        let s = generate(seed);
        let o = outcome(t, &s);
        assert!(o.violations.is_empty(), "{s:#?}\n{:#?}", o.violations);
        compared.push(o.compared);
        to_the_end += u64::from(o.to_the_end);
    }
    let runs = compared.iter().filter(|&&n| n > 0).count() as u64;
    println!(
        "MEASURED roots of a changed world held to the replay: {} in {runs} of {SEEDS} runs, in {to_the_end} of them after \
         the last input",
        compared.iter().sum::<usize>()
    );
    assert!(runs * 10 >= SEEDS * 9, "only {runs} of {SEEDS} runs compared a changed world with the replay");
}

#[test]
fn the_lockstep_mock_passes_the_seed_budget() {
    passes_the_budget(&Lockstep { accept_forged_name: false });
}

#[test]
fn pe_agree_passes_the_seed_budget() {
    passes_the_budget(&PeAgree { first_adds_wrong: false });
}

/// One member's world comes out otherwise than the others' after an `Add`: the budget finds it, and what's left of the
/// schedule still adds.
#[test]
fn a_world_that_one_member_computes_wrong_is_found() {
    let t = PeAgree { first_adds_wrong: true };
    let (s, vs) = search(&t, 0..SEEDS).expect("the budget finds the wrong world");
    let first = broken(&vs);
    assert!(first.contains(&Prop::P1) && first.contains(&Prop::P2), "{first:?}: {vs:#?}");
    let small = shrink(&t, s);
    let adds = |i: &Item| matches!(i, Item::Input { op: Op::Add { .. }, .. });
    assert!(small.items.iter().any(adds), "{small:#?}");
}

/// An invalid input counts from its delivery: one that a cut keeps from its receiver was never there to refuse.
#[test]
fn garbage_that_never_arrives_is_no_invalid_input() {
    let schedule = |cut: bool| {
        let mut items = vec![
            Item::Input { at: SEC / 2, node: 1, op: Op::Add { obj: 10, field: 1, delta: 1 } },
            Item::Garbage { from: 3, to: 1, at: SEC, kind: Garbage::Short },
        ];
        if cut {
            items.push(Item::Partition { groups: vec![vec![1, 2], vec![3]], from: 0, until: 4 * SEC });
        }
        Schedule { seed: 1, members: vec![1, 2, 3], faulty: Some(3), link: Default::default(), end: 2 * SEC, items }
    };
    for (cut, delivered) in [(false, 1), (true, 0)] {
        let o = outcome(&PeAgree { first_adds_wrong: false }, &schedule(cut));
        assert!(o.violations.is_empty(), "cut {cut}: {:#?}", o.violations);
        assert_eq!(o.delivered, delivered, "cut {cut}");
    }
}

#[test]
fn the_planted_bug_is_found_and_shrunk_to_its_cause() {
    let t = Lockstep { accept_forged_name: true };
    let (s, vs) = search(&t, 0..SEEDS).expect("the budget finds the planted bug");
    let first = broken(&vs);
    assert!(first.contains(&Prop::P6), "an accepted forgery is an unrefused invalid input: {first:?}");
    let small = shrink(&t, s.clone());
    assert!(small.items.len() <= s.items.len() && small.end <= s.end);
    assert!(
        small.items.iter().any(|i| matches!(i, Item::Garbage { kind: Garbage::ForgedName { .. }, .. })),
        "the forgery survives shrinking: {small:#?}"
    );
    let left = broken(&evaluate(&t, &small));
    assert!(first.iter().all(|p| left.contains(p)), "shrinking kept every broken property: {first:?} -> {left:?}");
    // Nothing removable is left: dropping any one item loses a broken property.
    for i in 0..small.items.len() {
        let mut c = small.clone();
        c.items.remove(i);
        let got = broken(&evaluate(&t, &c));
        assert!(!first.iter().all(|p| got.contains(p)), "item {i} was removable: {:#?}", small.items[i]);
    }
}
