//! A claim by a player who lost the right for it without knowing (pe-seams table.rs, `gov::with_proof`).

use super::base_ahead::{at_ms, linked_heads};
use super::remove::remove;
use super::*;
use pe_seams::gov::PROVEN;
use pe_seams::{GovOp, Held, ROLE_ADMIN, Remove, RemoveReason, SetStanding};

fn run_on(s: &mut Sim, ms: i64) {
    let t = s.now / MS;
    s.run(t + ms);
}

/// Member `i` signs `payload` at its present: what it signed.
fn protocol(s: &mut Sim, i: usize, payload: Bytes) -> SignedEntry {
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let e = s.builders[i].next_unsigned(Class::Protocol, present, payload);
    let e = s.nodes[i].submit(e).expect("an own entry refused");
    s.submitted[i].push(e.id());
    s.submitted_at[i].push(present);
    e
}

/// Members 0 and 1 are admins, 2 and 3 are not; what 1 and 2 send reaches 0 and 3 late.
fn two_admins(seed: u64) -> Sim {
    let keys = TestKeys::new(seed, 4);
    let admins = [keys.key(0), keys.key(1)];
    let mut s = Sim::with(4, seed, |c| {
        let role = |k: &MemberKey| if admins.contains(k) { ROLE_ADMIN | 1 } else { 1 };
        c.genesis_gov = pe_seams::GovState::genesis(c.members.iter().map(|m| (*m, role(m))));
    });
    s.run(2_000);
    s.slow_links = vec![(1, 0, 1_500, 0), (1, 3, 1_500, 0), (2, 0, 1_500, 0), (2, 3, 1_500, 0)];
    s
}

/// Bea (1) kicks Ana (0). Before Ana's game or Sam's (3) hears of it, Ana makes Sam an admin and Sam kicks Tim (2). In the end
/// Ana is out, her entry and Sam's kick count for nothing, and Sam stays with everybody, since his kick carries Ana's entry.
/// Red with an own claim signed as the app wrote it: Sam is taken for a forger and goes.
#[test]
fn an_honest_player_who_could_not_know_is_no_forger() {
    for seed in [1_201u64, 1_202, 1_203] {
        let mut s = two_admins(seed);
        let [ana, bea, tim, sam] = [0, 1, 2, 3].map(|i| s.keys.key(i));
        remove(&mut s, 1, 0, RemoveReason::Admin);
        run_on(&mut s, 100);
        let made = protocol(&mut s, 0, SetStanding { chosen: Some(Held::ADMIN), ..SetStanding::about(sam) }.encode());
        assert!(!made.entry.payload.starts_with(PROVEN), "Ana has been an admin from the start: nothing to prove");
        run_on(&mut s, 400);
        assert!(Agreement::present_table(&s.nodes[3]).is_admin(&sam), "seed {seed}: Sam takes himself for an admin");
        let kick = protocol(&mut s, 3, Remove { key: tim, reason: RemoveReason::Admin }.encode());
        assert_eq!(pe_seams::gov::proof_of(&kick), [made], "seed {seed}: it carries Ana's entry");
        assert_eq!(GovOp::of(&kick), Some(GovOp::Kick { key: tim, reason: RemoveReason::Admin }));
        assert!(!Agreement::present(&s.nodes[3]).contains(&tim), "seed {seed}: Tim is out for Sam, for now");
        run_on(&mut s, 5_000);
        let mut want = vec![bea, tim, sam];
        want.sort();
        for i in 1..4 {
            assert_eq!(Agreement::present(&s.nodes[i]), want, "seed {seed}: member {i}");
            let table = Agreement::present_table(&s.nodes[i]);
            assert!(!table.is_admin(&sam) && table.standing(&sam).named && !table.contains(&ana));
        }
        // Sam's game told him that he was an admin, and that he isn't any more; the others never took him for one.
        let told = |i: usize| -> Vec<u32> {
            let about_sam = |e: &AgreeEvent| match e {
                AgreeEvent::RoleChanged { member, rights, .. } if *member == sam => Some(*rights),
                _ => None,
            };
            s.events[i].iter().filter_map(about_sam).collect()
        };
        assert_eq!((told(3), told(1), told(2)), (vec![pe_seams::ADMIN_RIGHTS, 1], vec![], vec![]), "seed {seed}");
        let table = Agreement::present_table(&s.nodes[1]);
        assert!((2..4).all(|i| Agreement::present_table(&s.nodes[i]) == table), "seed {seed}: the same table");
    }
}

/// (@chunks-reviewer) Sam (3) signs two edits, and between them Ana makes him an admin. Long after that everybody can still say what he was allowed at each of the two, and
/// a node that starts from a later world says that it can't tell. Red with the table of the present given for both.
#[test]
fn what_somebody_was_allowed_is_known_later_too() {
    let mut s = two_admins(1_206);
    s.slow_links.clear();
    let sam = s.keys.key(3);
    let edit = |s: &mut Sim| {
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        let e = s.builders[3].next_unsigned(Class::Edit, present, Bytes::from_static(b"an edit"));
        let e = s.nodes[3].submit(e).expect("an own entry refused");
        s.submitted[3].push(e.id());
        s.submitted_at[3].push(present);
        e
    };
    let first = edit(&mut s);
    run_on(&mut s, 500);
    protocol(&mut s, 0, SetStanding { chosen: Some(Held::ADMIN), ..SetStanding::about(sam) }.encode());
    run_on(&mut s, 500);
    let second = edit(&mut s);
    s.run(10_000);
    for (i, n) in s.nodes.iter().enumerate() {
        let was_admin = |e: &SignedEntry| pe_seams::EntrySource::roles_before(n, e).map(|t| t.is_admin(&sam));
        assert_eq!((was_admin(&first), was_admin(&second)), (Some(false), Some(true)), "member {i}");
    }
    let frame = at_ms(&s, 9_000);
    let table = Agreement::present_table(&s.nodes[2]);
    let heads = linked_heads(&s, 2, &[0, 1, 2, 3], frame);
    s.nodes[1].rebase(crate::JoinBase { frame, table, heads });
    assert!(pe_seams::EntrySource::roles_before(&s.nodes[1], &first).is_none(), "from before all that it knows");
}

/// (@engine-architect) Whoever has been counted out holds nobody's settled frame back. Tim (1), cut off, kicks Ana (0). Ana
/// makes Sam (3) an admin and counts Tim out, and that is settled with everybody there when Sam kicks Lee (2). Then Tim is
/// back, and his kick counts at its own frame: Sam never was an admin, and still is no forger. Red with a proof only while the
/// right isn't settled.
#[test]
fn a_right_that_was_settled_is_proven_still_when_somebody_comes_back() {
    a_settled_right(1_204, false);
}

/// The same with Tim awaited, but Sam's game took a world from after Ana's entry meanwhile, as a slow one does: its fold
/// starts with Sam as an admin. Red where the entry is looked for in the fold alone.
#[test]
fn a_right_is_proven_still_after_a_newer_world() {
    a_settled_right(1_205, true);
}

fn a_settled_right(seed: u64, newer_world: bool) {
    let mut s = two_admins(seed);
    s.slow_links.clear();
    let [ana, tim, lee, sam] = [0, 1, 2, 3].map(|i| s.keys.key(i));
    s.partition = Some((1, 2_050, 40_000));
    run_on(&mut s, 200);
    remove(&mut s, 1, 0, RemoveReason::Admin);
    run_on(&mut s, 800);
    let made = protocol(&mut s, 0, SetStanding { chosen: Some(Held::ADMIN), ..SetStanding::about(sam) }.encode());
    s.run(10_000);
    if !newer_world {
        remove(&mut s, 0, 1, RemoveReason::Departed);
    }
    s.run(30_000);
    if newer_world {
        let frame = at_ms(&s, 29_000);
        let table = Agreement::present_table(&s.nodes[2]);
        let heads = linked_heads(&s, 2, &[0, 2, 3], frame);
        s.nodes[3].rebase(crate::JoinBase { frame, table, heads });
    }
    s.run(39_000);
    assert!(s.nodes[3].settled_frame() > made.entry.stamp, "it is settled, or the row tests nothing");
    let kick = protocol(&mut s, 3, Remove { key: lee, reason: RemoveReason::Admin }.encode());
    assert_eq!(pe_seams::gov::proof_of(&kick), [made]);
    run_on(&mut s, 500);
    assert!((0..4).filter(|i| ![1, 2].contains(i)).all(|i| !Agreement::present(&s.nodes[i]).contains(&lee)));
    assert!(Agreement::present_table(&s.nodes[3]).is_admin(&sam), "nobody has heard of Tim's kick yet");
    s.run(55_000);
    let mut want = vec![tim, lee, sam];
    want.sort();
    // Sam's own game fetches the world from before it, with a newer one: here nobody does it for it.
    for i in 1..if newer_world { 3 } else { 4 } {
        assert_eq!(Agreement::present(&s.nodes[i]), want, "member {i}");
        let table = Agreement::present_table(&s.nodes[i]);
        assert!(!table.is_admin(&sam) && !table.contains(&ana));
    }
    assert!(s.nodes.iter().all(|n| n.unproven_claims() == 0));
}
