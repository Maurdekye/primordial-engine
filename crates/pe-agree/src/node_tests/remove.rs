//! `Remove` (S3 v1.13; agreement.md 8): an admin takes another member out at the next epoch (M2 S3,
//! @item:primordial-engine/m2-s1-s3-agreement-at-3-8-players-open-internet-h). The user's automatic removal after 30 s
//! of silence builds on it: silence.rs.

use super::*;
use pe_seams::{Remove, RemoveReason};

/// Member `i` signs a `Remove` of member `j`'s key for `reason`.
pub(super) fn remove(s: &mut Sim, i: usize, j: usize, reason: RemoveReason) -> EntryRef {
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = Remove { key: s.keys.key(j), reason }.encode();
    let e = s.builders[i].next_unsigned(Class::Protocol, present, payload);
    let e = s.nodes[i].submit(e).expect("own Remove refused");
    s.submitted[i].push(e.id());
    s.submitted_at[i].push(present);
    e.id()
}

/// The member filter (M2 F4b): pe-agree serves the replica only entries whose author is a member at the entry's place
/// in the membership fold. n = 4, member 0 kicks member 3 at s, and member 3 keeps signing until it sees itself out.
/// On the three, no entry of member 3 stamped above s is ever served, at any time in the run, final or predicted. Its
/// entries at s apply by place: an `Input` (first phase) at s is served, and its other entries at s only if they sort
/// before the kick.
#[test]
fn a_kicked_members_entries_above_the_kick_are_never_served() {
    for seed in [441u64, 442] {
        let mut s = Sim::new(4, seed);
        s.run(1_500);
        let kick = remove(&mut s, 0, 3, RemoveReason::Admin);
        let at = *s.submitted_at[0].last().unwrap();
        let k3 = s.keys.key(3);
        let kept = [0, 1, 2];
        let mut served_above = 0usize;
        let end = s.now / MS + 5_000;
        while s.now / MS < end {
            let next = s.now / MS + 20;
            s.run(next);
            for &i in &kept {
                let n = &s.nodes[i];
                let from = n.kept_from().max(Frame(at.0 + 1));
                let top = s.clock.frame_at(HostTime(s.now)).unwrap();
                for f in from.0..=top.0 {
                    if let Some(v) = n.entries_at(Frame(f)) {
                        served_above += v.iter().filter(|e| e.entry.author == k3).count();
                    }
                }
            }
        }
        let signed_above = s.submitted_at[3].iter().filter(|f| **f > at).count();
        eprintln!(
            "seed {seed}: kick {kick:?} at {at:?}; member 3 signed {signed_above} above it; served {served_above}"
        );
        assert!(signed_above > 0, "seed {seed}: the row needs member 3 to sign above the kick");
        assert_eq!(served_above, 0, "seed {seed}: member 3's entries above its kick were served");
    }
}

/// A kick that arrives stamped below what a member keeps in memory is folded all the same (M2 F4b, @fable-reviewer's
/// review of 102d5c880): a member back from a long time dark. n = 3, `keep_s` 1 s, with a spill on each member (seed
/// 453) or none (seed 454, so the trim holds what it removes for the import's read): member 0 is cut off and kicks
/// member 2 at s; members 1 and 2 go on until member 1 keeps nothing at or below s in memory. Then member 0 comes back
/// and member 1 takes the kick in. Member 2's entries above s are held at member 1 on every read: the re-run's read
/// below the kept frames (`entries_spilled`), the import's (`entries_held`), the live view, and the import's list of
/// entries stepped before it (`entries_past`).
#[test]
fn a_kick_stamped_below_the_kept_frames_holds_the_kicked_members_entries_on_every_read() {
    for (seed, spill) in [(453u64, true), (454, false)] {
        let mut s = Sim::with(3, seed, |c| c.keep_s = 1.0);
        if spill {
            super::stamps::spill_all(&mut s);
        }
        s.run(1_000);
        s.cut_off = Some(0);
        let kick = remove(&mut s, 0, 2, RemoveReason::Admin);
        let at = *s.submitted_at[0].last().unwrap();
        let end = s.now / MS + 10_000;
        while s.nodes[1].kept_from().0 <= at.0 + 30 && s.now / MS < end {
            let next = s.now / MS + 100;
            s.run(next);
        }
        let kept = s.nodes[1].kept_from();
        assert!(kept.0 > at.0 + 30, "seed {seed}: member 1 still keeps the kick's frame {at:?} (kept from {kept:?})");
        let k2 = s.keys.key(2);
        let of_2 = |v: &[pe_seams::SignedEntry]| v.iter().filter(|e| e.entry.author == k2).count();
        let chain_2 = s.builders[2].chain();
        // Member 2's entries above s, by the three reads: below kept_from, from the spill and the hold; above it, live.
        let reads = |s: &Sim| {
            let n = &s.nodes[1];
            let low = (at.0 + 1)..n.kept_from().0;
            let spilled: usize = low.clone().filter_map(|f| n.entries_spilled(Frame(f))).map(|v| of_2(&v)).sum();
            let held: usize = low.filter_map(|f| n.entries_held(Frame(f))).map(|v| of_2(&v)).sum();
            let top = s.final_frame(1).0 + 60;
            let live: usize = (n.kept_from().0..top).map(|f| of_2(n.entries_at(Frame(f)).unwrap_or(&[]))).sum();
            let past = n.entries_past(&[], Frame(top)).unwrap_or_default();
            let past = past.iter().filter(|(c, _, stamp)| *c == chain_2 && *stamp > at).count();
            (spilled, held, live, past)
        };
        let before = reads(&s);
        let low = if spill { before.0 } else { before.1 };
        assert!(
            low > 0 && before.2 > 0 && before.3 > 0,
            "seed {seed}: member 2's entries above s served before: {before:?}"
        );
        s.cut_off = None;
        let chain = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
        let end = s.now / MS + 3_000;
        while !s.nodes[1].holds_entry(&chain, &kick) && s.now / MS < end {
            let next = s.now / MS + 10;
            s.run(next);
        }
        assert!(s.nodes[1].holds_entry(&chain, &kick), "seed {seed}: member 1 never took the kick in");
        assert!(at < s.nodes[1].kept_from(), "seed {seed}: the kick's frame must be below what member 1 keeps");
        let t = s.now / MS;
        s.run(t + 50);
        let after = reads(&s);
        eprintln!(
            "seed {seed}: member 2's entries above s at member 1 (spilled, held, live, past): {before:?} -> {after:?}"
        );
        assert_eq!(after, (0, 0, 0, 0), "seed {seed}: a kick below the kept frames left member 2's entries served");
    }
}

/// (M2 F6, ticket row "h passes a kicked silent key") Member 2 of 3 goes silent at g; while it is present, every
/// settled frame stands still at g (note 3). Member 0, an admin, kicks it at f above g: once members 0 and 1 hold the
/// kick, member 2 leaves the present set, h stops counting it, and the settled frame passes g.
#[test]
fn h_passes_a_kicked_silent_key_once_the_kick_is_held() {
    for seed in [601u64, 602] {
        let mut s = Sim::new(3, seed);
        s.run(1_000);
        s.down_from[2] = s.now / MS;
        s.run(3_000);
        let g = s.final_frame(0);
        assert!(g.0 <= 60 + 15, "seed {seed}: settled should stand still near the silence: {g:?}");
        let k2 = s.keys.key(2);
        assert!(Agreement::present(&s.nodes[0]).contains(&k2), "seed {seed}: still present before the kick");
        let _ = remove(&mut s, 0, 2, RemoveReason::Admin);
        let t = s.now / MS;
        s.run(t + 1_500);
        for i in 0..2 {
            assert!(!Agreement::present(&s.nodes[i]).contains(&k2), "seed {seed}: member {i} still counts member 2");
            let after = s.final_frame(i);
            assert!(after.0 > g.0 + 60, "seed {seed}: member {i}'s settled frame stayed at {after:?} after the kick");
        }
        assert!(
            s.events[0].iter().any(|e| matches!(e, AgreeEvent::Kicked { member, undone: false, .. } if *member == k2)),
            "seed {seed}: no Kicked event"
        );
    }
}

/// (M2 F6, ticket row 4) The late kick of an admitting admin gives the same served set in both arrival orders. n = 4,
/// every genesis member an admin. Member 1, cut off, kicks member 0 at f; member 0 then admits a new key D at a above
/// f. Members 2 and 3 take the `Admit` first: D opens there (`Joined`). When member 1 comes back they take the kick:
/// member 0 isn't a member at a, so the `Admit` loses its effect (`Joined { undone }`) and D is out. Member 1 takes the
/// kick first (its own) and the `Admit` after: D never opens there. On 1, 2 and 3: the same present set and roles,
/// without 0 and D, and the same served entries below the lowest settled frame, which passes a. The replica's digest
/// and root are of the served set [I: by composition, the replica applies only what pe-agree serves].
#[test]
fn a_late_kick_of_an_admitting_admin_gives_the_same_set_in_both_orders() {
    for seed in [611u64, 612] {
        let mut s = Sim::new(4, seed);
        s.run(1_000);
        s.cut_off = Some(1);
        let kick = remove(&mut s, 1, 0, RemoveReason::Admin);
        let f = *s.submitted_at[1].last().unwrap();
        let t = s.now / MS;
        s.run(t + 200);
        let d = MemberKey([0xD0; 32]);
        let a = s.clock.frame_at(HostTime(s.now)).unwrap();
        let payload = crate::node::Admit::new(d, pe_seams::ROLE_ADMIN).encode();
        let e = s.builders[0].next_unsigned(Class::Protocol, a, payload);
        let admit = s.nodes[0].submit(e).expect("own Admit refused").id();
        s.submitted[0].push(admit);
        s.submitted_at[0].push(a);
        assert!(a > f, "seed {seed}: the Admit at {a:?} must be stamped above the kick at {f:?}");
        let end = s.now / MS + 2_000;
        while ![2, 3].iter().all(|&i| Agreement::present(&s.nodes[i]).contains(&d)) && s.now / MS < end {
            let next = s.now / MS + 10;
            s.run(next);
        }
        for i in [2, 3] {
            assert!(Agreement::present(&s.nodes[i]).contains(&d), "seed {seed}: D never opened at member {i}");
        }
        s.cut_off = None;
        let (k0, k1) = (s.keys.key(0), s.keys.key(1));
        let chain_of = |s: &Sim, i: usize| pe_log::ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() };
        let (kick_chain, admit_chain) = (chain_of(&s, 1), chain_of(&s, 0));
        let held_both = |s: &Sim, i: usize| {
            s.nodes[i].holds_entry(&kick_chain, &kick) && s.nodes[i].holds_entry(&admit_chain, &admit)
        };
        let end = s.now / MS + 3_000;
        while ![1, 2, 3].iter().all(|&i| held_both(&s, i)) && s.now / MS < end {
            let next = s.now / MS + 10;
            s.run(next);
        }
        let t = s.now / MS;
        s.run(t + 1_500);
        let want: Vec<MemberKey> = {
            let mut v = vec![k1, s.keys.key(2), s.keys.key(3)];
            v.sort();
            v
        };
        for i in [1, 2, 3] {
            assert!(held_both(&s, i), "seed {seed}: member {i} lacks the kick or the Admit");
            let mut p = Agreement::present(&s.nodes[i]);
            p.sort();
            assert_eq!(p, want, "seed {seed}: member {i}'s present set");
            let roles: Vec<MemberKey> = Agreement::present_roles(&s.nodes[i]).iter().map(|(k, _)| *k).collect();
            assert_eq!(roles, want, "seed {seed}: member {i}'s roles");
            let kicked = s.events[i]
                .iter()
                .any(|e| matches!(e, AgreeEvent::Kicked { member, undone: false, .. } if *member == k0));
            assert!(kicked, "seed {seed}: member {i} never reported member 0 kicked");
        }
        let joined = |i: usize, undone: bool| {
            s.events[i]
                .iter()
                .any(|e| matches!(e, AgreeEvent::Joined { member, undone: u, .. } if *member == d && *u == undone))
        };
        for i in [2, 3] {
            assert!(joined(i, false) && joined(i, true), "seed {seed}: member {i}: D's opening and its undoing");
        }
        assert!(!joined(1, false), "seed {seed}: D opened at member 1, which took the kick first");
        let low = [1, 2, 3].iter().map(|&i| s.final_frame(i)).min().unwrap();
        assert!(low > a, "seed {seed}: the settled frame {low:?} must pass the Admit at {a:?}");
        let n = s.assert_same_served_below(&[1, 2, 3], low);
        eprintln!("seed {seed}: kick at {f:?}, Admit at {a:?}; {n} entries served alike below {low:?}");
        // (Join alignment C3, @engine-architect's narrow (ii)) Members 2 and 3 folded D out: each sent D the entries
        // that closed it, the admitter's kick and D's Admit, so D's own fold can tell it was withdrawn; each knows it
        // folded D out at the Admit's stamp. Member 1 never had D present and sends nothing.
        for i in [1, 2, 3] {
            let sent: Vec<EntryRef> = (s.to_strangers.iter())
                .filter(|(from, to, _)| *from == i && *to == d)
                .filter_map(|(_, _, b)| match crate::codec::decode(b) {
                    Ok(crate::codec::Wire::Entries(es)) => Some(es.iter().map(|e| e.id()).collect::<Vec<_>>()),
                    _ => None,
                })
                .flatten()
                .collect();
            let out = Agreement::folded_out(&s.nodes[i], d);
            if i == 1 {
                assert!(!sent.contains(&kick) && out.is_none(), "seed {seed}: member 1 never had D: {out:?}");
            } else {
                assert!(sent.contains(&kick) && sent.contains(&admit), "seed {seed}: member {i} sent D {sent:?}");
                assert_eq!(out.map(|(f, _)| f), Some(a), "seed {seed}: member {i} folded D out at the Admit");
            }
        }
    }
}

/// (M2 F6; join alignment A7, @api-eng and @engine-architect) A member's own node reports its own removal: n = 3,
/// member 0 kicks member 2, which is up and listening. Member 2's node holds the kick and reports
/// `Kicked { member: itself }`, and its present set no longer holds its own key.
#[test]
fn a_kicked_member_s_own_node_reports_its_own_kick() {
    for seed in [621u64, 622] {
        let mut s = Sim::new(3, seed);
        s.run(1_000);
        let kick = remove(&mut s, 0, 2, RemoveReason::Admin);
        let chain = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
        let t = s.now / MS;
        s.run(t + 2_000);
        let k2 = s.keys.key(2);
        assert!(s.nodes[2].holds_entry(&chain, &kick), "seed {seed}: the kicked member never held its kick");
        let own =
            s.events[2].iter().any(|e| matches!(e, AgreeEvent::Kicked { member, undone: false, .. } if *member == k2));
        assert!(own, "seed {seed}: member 2's node never reported its own kick");
        assert!(!Agreement::present(&s.nodes[2]).contains(&k2), "seed {seed}: member 2 still counts itself present");
    }
}

/// (M2 F6, plan row "`leave_settled` by receipts") A `Leave` settles by the others' receipts, long before the 5 s limit:
/// at n = 2 and n = 3, member 1 leaves; every other member folds it out at once, and still sends it its `Progress`, whose
/// receipts name the `Leave`, so member 1's `leave_settled` holds within a second. Before, the others' present sets no
/// longer covered member 1, so nothing reached it and every graceful leave waited for the limit.
#[test]
fn a_leave_settles_by_the_others_receipts_within_a_second() {
    for (n, seed) in [(2u32, 661u64), (3, 662)] {
        let mut s = Sim::new(n, seed);
        s.run(1_000);
        let _ = super::leave(&mut s, 1);
        let left = s.now / MS;
        let mut settled = None;
        while s.now / MS < left + 3_000 {
            let next = s.now / MS + 10;
            s.run(next);
            if Agreement::leave_settled(&s.nodes[1]) {
                settled = Some(s.now / MS - left);
                break;
            }
        }
        eprintln!("n = {n}: the Leave settled after {settled:?} ms");
        assert!(settled.is_some_and(|ms| ms < 1_000), "n = {n}: the Leave didn't settle within 1 s: {settled:?}");
    }
}

/// One of four is gone without a word, and nobody has removed it. Another leaves: that settles as soon as the other two have
/// its `Leave`, and they pass it on. Red when it waits for the receipt of everybody: then it takes the 5 s limit.
#[test]
fn a_leave_doesn_t_wait_for_somebody_who_was_silent_before() {
    let mut s = Sim::new(4, 664);
    s.run(1_000);
    s.absent[3] = true;
    s.run(5_000);
    let _ = super::leave(&mut s, 1);
    let mut settled = None;
    for ms in (5_010..8_000).step_by(10) {
        s.run(ms);
        if Agreement::leave_settled(&s.nodes[1]) {
            settled = Some(ms - 5_000);
            break;
        }
    }
    assert!(settled.is_some_and(|ms| ms < 1_000), "it didn't settle within 1 s: {settled:?}");
    let one = s.keys.key(1);
    assert!([0, 2].iter().all(|i| !Agreement::present(&s.nodes[*i]).contains(&one)), "it has left");
}

/// A plain member's modified game signs another's departure, which only an admin may: that takes the forger out and nobody else.
/// The others report it as gone from there on, by its own doing. Red when the action that closed somebody is looked for by whom
/// it names: then it counts as somebody whose admission was undone.
#[test]
fn whoever_forges_an_admin_s_claim_has_left() {
    const PLAIN: u32 = 1;
    let mut s = Sim::with(3, 696, |c| {
        let plain = c.members[1];
        let role = |m: &MemberKey| if *m == plain { PLAIN } else { pe_seams::ROLE_ADMIN };
        c.genesis_gov = pe_seams::GovState::genesis(c.members.iter().map(|m| (*m, role(m))));
    });
    s.run(1_000);
    let plain = s.base.members[1];
    let i = (0..3).find(|i| s.keys.key(*i) == plain).expect("one of them");
    let others: Vec<usize> = (0..3).filter(|j| *j != i).collect();
    s.every_ms[i] = 0;
    let _ = remove(&mut s, i, others[0], RemoveReason::Departed);
    let at = *s.submitted_at[i].last().expect("just now");
    s.run(2_000);
    for j in others {
        assert!(!Agreement::present(&s.nodes[j]).contains(&plain), "member {j}");
        assert_eq!(Agreement::present(&s.nodes[j]).len(), 2, "whom it named stays, at member {j}");
        let left = AgreeEvent::Left { member: plain, at, undone: false };
        assert!(s.events[j].contains(&left), "member {j}: {:?}", s.events[j]);
    }
}

/// Kicked, and then let in again by two admins at once: it has joined, by the first of the two that is folded in. Red when no `Admit`
/// is looked at: then the kick counts as undone. That one without an effect doesn't count the next test shows.
#[test]
fn whoever_two_admins_let_in_at_once_has_joined() {
    let mut s = Sim::new(4, 697);
    s.run(1_000);
    let _ = remove(&mut s, 0, 3, RemoveReason::Admin);
    s.every_ms[3] = 0;
    s.run(2_000);
    let k3 = s.keys.key(3);
    assert!(s.events[2].iter().any(|e| matches!(e, AgreeEvent::Kicked { member, .. } if *member == k3)));
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = pe_seams::Admit::new(k3, pe_seams::ROLE_ADMIN).encode();
    let both: Vec<SignedEntry> = [0, 1]
        .map(|i| {
            let e = s.builders[i].next_unsigned(Class::Protocol, present, payload.clone());
            let e = s.nodes[i].submit(e).expect("an admin's");
            s.submitted[i].push(e.id());
            s.submitted_at[i].push(present);
            e
        })
        .into();
    s.events[2].clear();
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(both)));
    s.nodes[2].receive(s.keys.key(0), Lane::Action, &bytes, HostTime(s.now)).expect("two members' entries");
    s.run(3_000);
    let of_it = |e: &&AgreeEvent| matches!(e, AgreeEvent::Joined { member, .. } | AgreeEvent::Kicked { member, .. } if *member == k3);
    let told: Vec<&AgreeEvent> = s.events[2].iter().filter(of_it).collect();
    let joined =
        |e: &AgreeEvent| matches!(e, AgreeEvent::Joined { at, undone: false, by, .. } if *at == present && *by != k3);
    assert!(told.len() == 1 && joined(told[0]), "{told:?}");
}

/// A plain member's modified game lets somebody in whom an admin had kicked, which takes the forger out and lets nobody in. Later on it turns
/// out that this admin had been kicked before: their kick is undone, and that is what is told, though a newer `Admit` names the same
/// player. Red when the newest `Admit` counts whatever it does: then they have joined.
#[test]
fn an_admit_without_an_effect_doesn_t_hide_that_a_kick_is_undone() {
    const PLAIN: u32 = 1;
    let mut s = Sim::with(5, 698, |c| {
        let plain = c.members[1];
        let role = |m: &MemberKey| if *m == plain { PLAIN } else { pe_seams::ROLE_ADMIN };
        c.genesis_gov = pe_seams::GovState::genesis(c.members.iter().map(|m| (*m, role(m))));
    });
    s.run(1_000);
    let plain = s.base.members[1];
    let forger = (0..5).find(|i| s.keys.key(*i) == plain).expect("one of them");
    let admins: Vec<usize> = (0..5).filter(|i| *i != forger).collect();
    let [first, kicker, out, sees] = admins[..] else { panic!("four of them") };
    // Nobody hears of this one yet.
    s.cut_off = Some(first);
    let _ = remove(&mut s, first, kicker, RemoveReason::Admin);
    s.run(1_200);
    let _ = remove(&mut s, kicker, out, RemoveReason::Admin);
    s.every_ms[out] = 0;
    s.run(1_600);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let member = s.keys.key(out);
    let payload = pe_seams::Admit::new(member, pe_seams::ROLE_ADMIN).encode();
    let e = s.builders[forger].next_unsigned(Class::Protocol, present, payload);
    let e = s.nodes[forger].submit(e).expect("its own");
    s.submitted[forger].push(e.id());
    s.submitted_at[forger].push(present);
    s.every_ms[forger] = 0;
    s.run(2_400);
    let there = |s: &Sim, k: &MemberKey| Agreement::present(&s.nodes[sees]).contains(k);
    assert!(!there(&s, &plain) && !there(&s, &member), "the forger is out, and so is whom it named");
    s.events[sees].clear();
    s.cut_off = None;
    s.run(8_000);
    assert!(there(&s, &member) && !there(&s, &s.keys.key(kicker)));
    let told = s.events[sees].iter().filter_map(|e| match e {
        AgreeEvent::Kicked { member: m, undone, .. } if *m == member => Some(("kicked", *undone)),
        AgreeEvent::Joined { member: m, undone, .. } if *m == member => Some(("joined", *undone)),
        _ => None,
    });
    assert_eq!(told.collect::<Vec<_>>(), [("kicked", true)]);
}

/// Somebody is kicked and leaves, and both get to the third member at once. The first of the two is what took them out, and that is told: a
/// kick after they had left closed nothing, and no more did their leave after the kick. Red with either of them counted for whom it names.
#[test]
fn what_came_first_of_a_kick_and_a_leave_is_what_closed_them() {
    for (seed, kick_first) in [(699, true), (700, false)] {
        let mut s = Sim::new(4, seed);
        s.run(1_000);
        s.every_ms[3] = 0;
        let k3 = s.keys.key(3);
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        let [kick, leaves] = if kick_first { [present, present.next()] } else { [present.next(), present] };
        let out = Remove { key: k3, reason: RemoveReason::Admin }.encode();
        let leave = Bytes::from(pe_seams::leave_payload(&Agreement::closed_ends(&s.nodes[3])));
        let both: Vec<SignedEntry> = [(0, kick, out), (3, leaves, leave)]
            .map(|(i, at, payload)| {
                let e = s.builders[i].next_unsigned(Class::Protocol, at, payload);
                let e = s.nodes[i].submit(e).expect("its own");
                s.submitted[i].push(e.id());
                s.submitted_at[i].push(at);
                e
            })
            .into();
        s.events[2].clear();
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(both)));
        s.nodes[2].receive(s.keys.key(0), Lane::Action, &bytes, HostTime(s.now)).expect("two members' entries");
        s.run(3_000);
        assert!(!Agreement::present(&s.nodes[2]).contains(&k3));
        let told = s.events[2].iter().filter_map(|e| match e {
            AgreeEvent::Kicked { member, at, undone: false, .. } if *member == k3 => Some(("kicked", *at)),
            AgreeEvent::Left { member, at, undone: false } if *member == k3 => Some(("left", *at)),
            AgreeEvent::Kicked { member, at, .. } | AgreeEvent::Left { member, at, .. } if *member == k3 => {
                Some(("undone", *at))
            }
            _ => None,
        });
        let what = if kick_first { "kicked" } else { "left" };
        assert_eq!(told.collect::<Vec<_>>(), [(what, present)], "seed {seed}");
    }
}

/// (M2 F6, row 5's 180 s false withdrawal) A membership entry folded at a frame that has since left memory stays folded
/// when a late entry at that same frame links: below `kept_from` the frame's membership set is rebuilt from what was
/// folded there and is still linked, not from the vote's final entries (none since F6). n = 4, `keep_s` 1 s (seed 691):
/// member 0 kicks member 3 at s while member 2, cut off, writes an entry stamped s; member 1 keeps nothing at or below s,
/// then member 2 comes back and its entry at s links at member 1. Member 3 stays out, and no `Kicked { undone }` is
/// reported. Red before the fix: the rebuild dropped the kick from the fold and member 3 came back.
#[test]
fn a_late_entry_at_a_kick_s_frame_below_the_kept_frames_leaves_the_kick_folded() {
    let mut s = Sim::with(4, 691, |c| c.keep_s = 1.0);
    s.run(1_000);
    s.cut_off = Some(2);
    let _kick = remove(&mut s, 0, 3, RemoveReason::Admin);
    let at = *s.submitted_at[0].last().unwrap();
    let late = s.builders[2].next_unsigned(Class::Input, at, Bytes::from_static(b"late at the kick's frame"));
    let late = s.nodes[2].submit(late).expect("member 2's entry refused");
    s.submitted[2].push(late.id());
    s.submitted_at[2].push(at);
    let k3 = s.keys.key(3);
    let end = s.now / MS + 10_000;
    while s.nodes[1].kept_from().0 <= at.0 + 30 && s.now / MS < end {
        let next = s.now / MS + 100;
        s.run(next);
    }
    assert!(s.nodes[1].kept_from().0 > at.0 + 30, "member 1 still keeps the kick's frame {at:?}");
    assert!(!Agreement::present(&s.nodes[1]).contains(&k3), "member 1 took the kick in before member 2 came back");
    s.cut_off = None;
    let chain = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    let end = s.now / MS + 5_000;
    while s.nodes[1].linked_seq(&chain) < late.entry.seq && s.now / MS < end {
        let next = s.now / MS + 10;
        s.run(next);
    }
    assert!(s.nodes[1].linked_seq(&chain) >= late.entry.seq, "member 1 never linked member 2's entry at s");
    let t = s.now / MS;
    s.run(t + 1_000);
    let undone =
        s.events[1].iter().any(|e| matches!(e, AgreeEvent::Kicked { member, undone: true, .. } if *member == k3));
    assert!(!undone, "member 1 reported member 3's kick undone after a late entry at its frame linked");
    for i in 0..3 {
        assert!(!Agreement::present(&s.nodes[i]).contains(&k3), "member {i} counts kicked member 3 again");
    }
}

/// (Row 5's tick budget [V: a linked chunk folding a membership entry judged 4,215 frames again in one call, 14.6 ms])
/// A fold change judges the frames above it again over ticks, under the tick's budget, with h never past a frame not
/// judged yet, and ends with the same served entries as a member with no budget. n = 4 (seed 692): member 0 is cut off
/// and kicks member 3 at s while the others go on for 3 s; then member 0 comes back. Member 1 takes the kick in with a
/// 1 ns budget, member 2 with none.
/// Red before: the kick's fold change judged every frame above s again in the one call that linked it.
#[test]
fn a_fold_change_judges_the_frames_above_it_again_over_ticks_under_the_budget() {
    let mut s = Sim::new(4, 692);
    s.run(1_000);
    s.cut_off = Some(0);
    let kick = remove(&mut s, 0, 3, RemoveReason::Admin);
    let at = *s.submitted_at[0].last().unwrap();
    let t = s.now / MS;
    s.run(t + 3_000);
    s.nodes[1].set_ingest_budget_for_test(1);
    s.cut_off = None;
    let chain = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
    let end = s.now / MS + 3_000;
    while !s.nodes[1].holds_entry(&chain, &kick) && s.now / MS < end {
        let next = s.now / MS + 1;
        s.run(next);
    }
    assert!(s.nodes[1].holds_entry(&chain, &kick), "member 1 never took the kick in");
    let k3 = s.keys.key(3);
    let mut pending_ticks = 0;
    let end = s.now / MS + 5_000;
    while (s.nodes[1].rejudge_pending().is_some() || Agreement::present(&s.nodes[1]).contains(&k3)) && s.now / MS < end
    {
        if let Some(r) = s.nodes[1].rejudge_pending() {
            pending_ticks += 1;
            let h = pe_seams::EntrySource::horizon(&s.nodes[1]);
            assert!(h.is_none_or(|h| h < r), "h {h:?} passed a frame not judged again yet ({r:?})");
        }
        let next = s.now / MS + 1;
        s.run(next);
    }
    eprintln!("the kick at {at:?}: frames judged again over {pending_ticks} ms of ticks");
    assert!(s.nodes[1].rejudge_pending().is_none(), "member 1 still has frames to judge again");
    assert!(pending_ticks >= 2, "judged again in one call: nothing spread over ticks");
    // The same served entries as member 2, which judged them all at once.
    let t = s.now / MS;
    s.run(t + 500);
    let top = s.final_frame(1).0.min(s.final_frame(2).0);
    let from = s.nodes[1].kept_from().max(s.nodes[2].kept_from()).0;
    let mut compared = 0;
    for f in from.max(at.0)..top {
        let (a, b) = (s.nodes[1].entries_at(Frame(f)), s.nodes[2].entries_at(Frame(f)));
        assert_eq!(a, b, "frame {f} served differently by member 1 (budgeted) and member 2");
        compared += 1;
    }
    assert!(compared > 0, "no frame compared");
}

/// (M2 F6, the present-set rows: a late `Admit`, Held then Served) Entries held for a kick are served once a late
/// `Admit` of their author, stamped below them, is folded in; those between the kick and the `Admit` stay held. n = 4
/// (seed 693), node 3 watching: member 2 is deaf (it never learns of its kick, so it keeps writing); member 0 kicks it
/// at s1; member 1, cut off, admits it again at s2 a few frames later. Node 3 holds member 2's entries above s1
/// (`Held`). Then node 3 alone is handed the `Admit` (nothing else of member 1's): it folds it in and serves member 2's
/// entries above s2 (`Served`, in its view); none in (s1, s2] is served.
#[test]
fn a_late_admit_serves_the_entries_a_kick_held_from_its_own_place() {
    use pe_seams::agree::HoldReason;
    let mut s = Sim::new(4, 693);
    s.run(1_000);
    let k2 = s.keys.key(2);
    s.deaf = Some((2, s.now / MS, i64::MAX));
    let _ = remove(&mut s, 0, 2, RemoveReason::Admin);
    let s1 = *s.submitted_at[0].last().unwrap();
    let t = s.now / MS;
    s.run(t + 100);
    s.cut_off = Some(1);
    let admit_id = admit(&mut s, 1, 2, 1);
    let s2 = *s.submitted_at[1].last().unwrap();
    assert!(s2 > s1, "the Admit after the kick: {s1:?} {s2:?}");
    let t = s.now / MS;
    s.run(t + 1_000);
    let held_of = |s: &Sim| -> Vec<EntryRef> {
        s.events[3]
            .iter()
            .filter_map(|e| match e {
                AgreeEvent::Held { entry, author, reason: HoldReason::NotMemberAtPlace } if *author == k2 => {
                    Some(*entry)
                }
                _ => None,
            })
            .collect()
    };
    let held = held_of(&s);
    assert!(!held.is_empty(), "node 3 held none of member 2's entries above the kick");
    // Only the `Admit` reaches node 3 (member 1 stays cut off): nothing else is linked at the frames above it, so
    // they are served only if the fold's change judges them again.
    let chain = pe_log::ChainKey { author: s.keys.key(1), chain: s.builders[1].chain() };
    let entry = s.nodes[1].entry_by_id(&chain, &admit_id).expect("member 1's Admit");
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![entry])));
    s.nodes[3].receive(s.keys.key(1), Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 500);
    assert!(s.nodes[3].holds_entry(&chain, &admit_id), "node 3 took the Admit in");
    let served: Vec<EntryRef> = s.events[3]
        .iter()
        .filter_map(|e| match e {
            AgreeEvent::Served { entry, author } if *author == k2 => Some(*entry),
            _ => None,
        })
        .collect();
    let stamp_of = |id: &EntryRef| {
        let j = s.submitted[2].iter().position(|x| x == id).expect("member 2's own entry");
        s.submitted_at[2][j]
    };
    let top = s.clock.frame_at(HostTime(s.now)).unwrap();
    let view: Vec<EntryRef> = (s1.0..=top.0)
        .flat_map(|f| s.nodes[3].entries_at(Frame(f)).unwrap_or(&[]).iter().map(|e| e.id()).collect::<Vec<_>>())
        .collect();
    let (above, between): (Vec<&EntryRef>, Vec<&EntryRef>) = held.iter().partition(|id| stamp_of(id) > s2);
    eprintln!(
        "kick at {s1:?}, Admit at {s2:?}: node 3 held {} ({} above the Admit), served {}",
        held.len(),
        above.len(),
        served.len()
    );
    assert!(!above.is_empty(), "no held entry above the Admit: nothing tested");
    for id in above {
        assert!(served.contains(id), "an entry above the Admit at {:?} never Served", stamp_of(id));
        assert!(view.contains(id), "an entry above the Admit isn't in node 3's view");
    }
    for id in between {
        assert!(!served.contains(id), "an entry between the kick and the Admit, at {:?}, was served", stamp_of(id));
        assert!(!view.contains(id), "an entry between the kick and the Admit is in node 3's view");
    }
}

/// (The full review's recovery finding 1, the readmission gap) The same run as above: member 2 kicked at s1, admitted
/// again at s2, writing throughout. Node 3 declares to the replica exactly the places of member 2's chain its member
/// filter holds (`EntrySource::held_on`): each entry between the kick and the `Admit` is a held place, each served one
/// above the `Admit` is not, and a held place lies strictly inside the chain's served span (served entries above it).
/// The declaration outlives the held frames' trim: the chain goes on past them for good.
#[test]
fn the_places_a_readmitted_member_s_chain_holds_are_declared_and_outlive_the_trim() {
    let mut s = Sim::new(4, 693);
    s.run(1_000);
    s.deaf = Some((2, s.now / MS, i64::MAX));
    let _ = remove(&mut s, 0, 2, RemoveReason::Admin);
    let s1 = *s.submitted_at[0].last().unwrap();
    let t = s.now / MS;
    s.run(t + 100);
    s.cut_off = Some(1);
    let admit_id = admit(&mut s, 1, 2, 1);
    let s2 = *s.submitted_at[1].last().unwrap();
    let t = s.now / MS;
    s.run(t + 1_000);
    let chain1 = pe_log::ChainKey { author: s.keys.key(1), chain: s.builders[1].chain() };
    let entry = s.nodes[1].entry_by_id(&chain1, &admit_id).expect("member 1's Admit");
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![entry])));
    s.nodes[3].receive(s.keys.key(1), Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 500);
    let chain2 = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    // Member 2's entries node 3 holds, with their seq and stamp.
    let mine: Vec<(u64, Frame)> = (s.submitted[2].iter().zip(&s.submitted_at[2]))
        .filter_map(|(id, at)| s.nodes[3].entry_by_id(&chain2, id).map(|e| (e.entry.seq, *at)))
        .collect();
    let between: Vec<u64> = mine.iter().filter(|(_, at)| *at > s1 && *at <= s2).map(|(q, _)| *q).collect();
    let above: Vec<u64> = mine.iter().filter(|(_, at)| *at > s2).map(|(q, _)| *q).collect();
    assert!(!between.is_empty() && !above.is_empty(), "between {between:?}, above {above:?}");
    assert!(between.iter().max() < above.iter().max(), "a held place inside the served span");
    let check = |s: &Sim, when: &str| {
        let n = &s.nodes[3];
        for q in &between {
            assert_eq!(n.held_on(&chain2.chain, q - 1, *q), 1, "{when}: seq {q} (between) is a held place");
        }
        for q in &above {
            assert_eq!(n.held_on(&chain2.chain, q - 1, *q), 0, "{when}: seq {q} (above the Admit) is served");
        }
        let top = above.iter().max().copied().unwrap_or(0);
        assert_eq!(n.held_on(&chain2.chain, 0, top), between.len() as u64, "{when}: exactly those");
    };
    check(&s, "after the Admit");
    let low = mine.iter().filter(|(_, at)| *at > s1 && *at <= s2).map(|(_, at)| *at).max().unwrap();
    // Node 3 keeps 1 s from here on, so the held frames leave its memory.
    s.nodes[3].set_keep_for_test(1.0, usize::MAX);
    let t = s.now / MS;
    s.run(t + 3_000);
    eprintln!("held places {between:?} (stamps to {low:?}); node 3 kept_from {:?}", s.nodes[3].kept_from());
    assert!(s.nodes[3].kept_from() > low, "the held frames were trimmed: nothing tested past the trim");
    check(&s, "past the trim");
}

/// The places of member 2's chain node 3 declares held, against its kick at `s1` and its `Admit` at `s2`: every entry
/// stamped between them, none stamped below the kick or above the `Admit`, up to its newest entry stamped below `to`,
/// which node 3 must have linked. An entry stamped at either frame goes by its place there, so it may be held or not.
fn assert_held_places(s: &Sim, s1: Frame, s2: Frame, to: Frame, when: &str) {
    let n = &s.nodes[3];
    let (chain, k2) = (s.builders[2].chain(), s.keys.key(2));
    // One chain, seqs from 1, in the order it wrote them.
    let mine: Vec<(u64, Frame)> =
        (1u64..).zip(s.submitted_at[2].iter().copied()).take_while(|(_, at)| *at < to).collect();
    let (top, top_at) = *mine.last().expect("member 2 wrote something");
    assert!(top_at > s2, "{when}: member 2 wrote nothing above its Admit at {s2:?}");
    // Linked up to there: `path_id` can't say so once the trim has pruned it.
    let linked = n.linked_seq(&pe_log::ChainKey { author: k2, chain });
    assert!(linked >= top, "{when}: linked to seq {linked} of {top} (path {:?})", n.path_id(&chain, &k2, top));
    let (mut between, mut edge) = (0, 0);
    for (q, at) in &mine {
        let held = n.held_on(&chain, q - 1, *q);
        if *at == s1 || *at == s2 {
            edge += held;
        } else {
            let out = *at > s1 && *at < s2;
            assert_eq!(held, u64::from(out), "{when}: seq {q} at {at:?}, kick {s1:?}, Admit {s2:?}");
            between += held;
        }
    }
    assert!(between > 0, "{when}: member 2 wrote nothing between the kick and the Admit");
    assert_eq!(n.held_on(&chain, 0, top), between + edge, "{when}: the count over the whole chain");
}

/// Runs until node 3 keeps nothing at or below `at` in memory.
fn run_past_the_trim(s: &mut Sim, at: Frame) {
    let end = s.now / MS + 10_000;
    while s.nodes[3].kept_from().0 <= at.0 + 30 && s.now / MS < end {
        let next = s.now / MS + 100;
        s.run(next);
    }
    assert!(s.nodes[3].kept_from().0 > at.0 + 30, "node 3 still keeps {at:?}");
}

/// (Recovery finding 1, @engine-architect's Medium 1) What a member wrote while out is a held place even when it links
/// below what node 3 keeps, where no view judges it. Member 2 is dark: kicked at s1 and admitted again at s2 meanwhile,
/// it goes on writing, and its backlog reaches node 3 once node 3 keeps nothing at or below s2 (`keep_s` 1 s). Red
/// before the places were marked at the link below `kept_from`: node 3 declared none.
#[test]
fn a_dark_member_s_backlog_from_while_it_was_out_is_declared_held_below_the_kept_frames() {
    let mut s = Sim::with(4, 694, |c| c.keep_s = 1.0);
    super::stamps::spill_all(&mut s);
    s.run(1_000);
    s.cut_off = Some(2);
    s.run(1_200);
    let _ = remove(&mut s, 0, 2, RemoveReason::Admin);
    let s1 = *s.submitted_at[0].last().unwrap();
    s.run(1_500);
    let _ = admit(&mut s, 0, 2, 1);
    let s2 = *s.submitted_at[0].last().unwrap();
    run_past_the_trim(&mut s, s2);
    s.cut_off = None;
    let to = s.clock.frame_at(HostTime(s.now)).unwrap();
    let t = s.now / MS;
    s.run(t + 3_000);
    assert_held_places(&s, s1, s2, to, "the backlog linked below the kept frames");
}

/// (Recovery finding 1, @engine-architect's Medium 1) A base taken while a member is out: node 3 re-bases above entries
/// member 2 wrote since its kick, with the base's head for its chain the last one served before the kick. They link
/// again below the base, where the base's table has member 2 out, so they are held places under what it writes once it
/// is admitted again. Red before the places were marked at the link below `kept_from`: the re-base clears the marks and
/// none came back.
#[test]
fn a_base_taken_while_a_member_is_out_declares_what_it_wrote_below_the_base() {
    let mut s = Sim::new(4, 695);
    s.run(1_000);
    s.deaf = Some((2, s.now / MS, i64::MAX));
    let _ = remove(&mut s, 0, 2, RemoveReason::Admin);
    let s1 = *s.submitted_at[0].last().unwrap();
    s.run(1_600);
    let j = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 12);
    assert!(j.0 > s1.0 + 12, "the base at {j:?} lies above some of what member 2 wrote since the kick at {s1:?}");
    let mut heads = super::admission::heads_below(&s, &[0, 1, 3], j);
    heads.extend(super::admission::heads_below(&s, &[2], s1));
    let table = Agreement::present_table(&s.nodes[0]);
    assert!(!table.contains(&s.keys.key(2)), "member 2 is out at the base");
    s.nodes[3].rebase(crate::JoinBase { frame: j, table, heads });
    s.run(1_900);
    let _ = admit(&mut s, 0, 2, 1);
    let s2 = *s.submitted_at[0].last().unwrap();
    s.run(3_000);
    let to = s.clock.frame_at(HostTime(2_800 * MS)).unwrap();
    assert_held_places(&s, s1, s2, to, "after a base taken while it was out");
}

/// (Recovery finding 1) A kick and an `Admit` that both arrive once what they judge is trimmed: member 0, cut off, kicks
/// member 2 at s1 and admits it again at s2, and node 3, which served and trimmed everything member 2 wrote meanwhile,
/// takes both in below its kept frames. The replica's re-run from s1 reads those frames back from the spill, without
/// what is held now, so the read declares the places. Red with the read not marking them: node 3 declared none.
#[test]
fn a_late_kick_below_the_kept_frames_declares_the_places_its_re_run_reads_without() {
    let mut s = Sim::with(4, 696, |c| c.keep_s = 1.0);
    super::stamps::spill_all(&mut s);
    s.run(1_000);
    s.cut_off = Some(0);
    let _ = remove(&mut s, 0, 2, RemoveReason::Admin);
    let s1 = *s.submitted_at[0].last().unwrap();
    s.run(1_300);
    let _ = admit(&mut s, 0, 2, 1);
    let s2 = *s.submitted_at[0].last().unwrap();
    run_past_the_trim(&mut s, s2);
    let to = s.nodes[3].kept_from();
    let (chain, all) = (s.builders[2].chain(), s.submitted_at[2].len() as u64);
    assert_eq!(s.nodes[3].held_on(&chain, 0, all), 0, "node 3 served everything member 2 wrote");
    s.cut_off = None;
    let t = s.now / MS;
    s.run(t + 2_000);
    // The re-run's read (`Replica`'s feed below `kept_from`), from the kick.
    for f in s1.0..to.0 {
        assert!(s.nodes[3].entries_spilled(Frame(f)).is_some(), "frame {f} doesn't read back");
    }
    assert_held_places(&s, s1, s2, to, "once the re-run read the frames back");
}

/// (The split-on-proof item) A `Remove{k, Split}` from an admin takes k out as a kick does, and every member's
/// `Kicked` carries its reason, so each tells it as a split; the removed member's own fold says so too.
#[test]
fn a_split_closes_the_member_as_a_kick_and_every_kicked_event_carries_the_reason() {
    let mut s = Sim::new(3, 611);
    s.run(1_000);
    let k2 = s.keys.key(2);
    let _ = remove(&mut s, 0, 2, RemoveReason::Split);
    let t = s.now / MS;
    s.run(t + 1_500);
    for i in 0..3 {
        let kicked: Vec<_> =
            s.events[i].iter().filter(|e| matches!(e, AgreeEvent::Kicked { member, .. } if *member == k2)).collect();
        assert!(
            matches!(kicked[..], [AgreeEvent::Kicked { undone: false, reason: RemoveReason::Split, .. }]),
            "member {i}: {kicked:?}"
        );
    }
    assert!(!Agreement::present(&s.nodes[0]).contains(&k2) && !Agreement::present(&s.nodes[1]).contains(&k2));
}
