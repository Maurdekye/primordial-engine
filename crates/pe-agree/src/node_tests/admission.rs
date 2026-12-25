//! v0.1.3 part 2, P2-2: admission never drops or refuses an entry its author signed (design note 5; the user's hard
//! condition 1a). Rows for each path that dropped or refused one, and for the transport's message limit.

use super::*;
use pe_seams::agree::SubmitError;

/// The table of a world from before `key` came in.
fn without(table: &GovTable, key: MemberKey) -> GovTable {
    let mut t = table.clone();
    t.set_rights(key, 0, Frame(0));
    t
}

/// pe-net's `L_msg` default: the largest Action message it carries (`LaneParams::l_msg`, 2 MiB). A larger one is refused
/// as too large, and an answer refused that way is asked for again for good (@shader-lang's pe-net audit, L5).
const L_MSG: usize = 2 << 20;

/// P2-2 (pe-net audit L5): member 2 is dark for 2 s while the others make a 64 KiB entry every frame, then catches up
/// through range answers. Every `Wire::Entries` message any member sends stays within `L_msg`, and member 2 catches up.
/// Red before: a range answer carried as many entries as the serving budget allowed, whatever their bytes.
#[test]
fn every_entries_message_fits_the_transports_message_limit() {
    let mut s = Sim::new(3, 2201);
    s.clock = Clock(60);
    s.payload_bytes = 64 << 10;
    s.per_frame = vec![Some((1, 0)), Some((1, 0)), None];
    s.down_from[2] = 1_000;
    s.run(3_000);
    s.down_from[2] = i64::MAX;
    s.run(7_000);
    let largest = s.largest_entries.clone();
    let finals: Vec<Frame> = (0..3).map(|i| s.final_frame(i)).collect();
    eprintln!("largest Entries message per member: {largest:?} B (L_msg {L_MSG}); final frames {finals:?}");
    assert!(largest.iter().all(|b| *b <= L_MSG), "an Entries message past L_msg: {largest:?}");
    assert!(finals[2].0 + 60 >= finals[0].0, "member 2 caught up: {finals:?}");
}

/// P2-2 (coordinator 11-30, after @fable-reviewer): a player's input is never refused by the own budget. Member 0 signs
/// 20 inputs every 50 ms at its present (400 a second, past its rate, as a machine stamping several inputs a frame
/// does) for 5 s: none is refused. An edit signed then is still refused OverRate (API and script callers try again).
/// Red before: inputs were refused OverRate once the burst was spent.
#[test]
fn a_players_inputs_are_never_refused_by_the_own_budget() {
    let mut s = Sim::new(2, 2203);
    s.every_ms = vec![0; 2];
    s.run(500);
    let mut refused = 0;
    let mut signed = 0;
    let mut p = Frame(present_frame(&s));
    for round in 0..100 {
        if round > 0 {
            let t = s.now / MS + 50;
            s.run(t);
            p = Frame(present_frame(&s));
        }
        for _ in 0..20 {
            let e = s.builders[0].next_unsigned(Class::Input, p, Bytes::from_static(b"hand"));
            match s.nodes[0].submit(e) {
                Ok(e) => {
                    signed += 1;
                    s.submitted[0].push(e.id());
                    s.submitted_at[0].push(p);
                }
                Err(err) => {
                    refused += 1;
                    eprintln!("refused: {err:?}");
                }
            }
        }
    }
    // At the last burst's stamp, with the budget spent by it.
    let edit = s.builders[0].next_unsigned(Class::Edit, p, Bytes::from_static(b"edit"));
    let edit = s.nodes[0].submit(edit);
    eprintln!("inputs signed {signed}, refused {refused}; the edit after: {:?}", edit.as_ref().map(|e| e.id()));
    assert_eq!(refused, 0, "a player's input refused");
    assert_eq!(edit.err(), Some(SubmitError::OverRate), "an edit past the own budget is still OverRate");
}

/// Every member keeps waiting entries on disk past `defer_bytes` of memory ([`crate::defer_store`] on a `SimFs`).
pub(super) fn defer_all(s: &mut Sim) {
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes
        .into_iter()
        .map(|n| {
            let mut fs = crate::store::SimFs::new();
            crate::store::Fs::create_dir_all(&mut fs, std::path::Path::new("d")).unwrap();
            let st = crate::defer_store::FsDeferStore::create(
                fs,
                std::path::Path::new("d"),
                crate::defer_store::DEFER_DISK_CAP,
            );
            n.with_defer_store(Box::new(st))
        })
        .collect();
}

/// P2-2 (the coordinator's ruling (c), condition 4): everything member 2 of 3 sends is held for 9 s while it keeps
/// signing two hands a frame (unpaced), then flushed at once, as a transport does after a stall. Under the outage
/// mark's longest setting (10 s, so no outage allowance: the flush waits for the token rate) and with 32 KiB of memory
/// per queue, the others keep most of it on
/// disk, shed none of it (an honest author never reaches its allowance), and everyone catches up. Red before: past
/// the pending cap and the queue the flush was dropped.
#[test]
fn an_honest_backlog_waits_on_disk_and_is_never_shed() {
    let mut s = Sim::with(3, 2205, |c| {
        c.defer_bytes = 32 << 10;
        c.outage_silence_s = 1_000.0;
    });
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); 3];
    defer_all(&mut s);
    s.run(1_000);
    s.holding = Some(2);
    s.run(10_000);
    s.release();
    let mut disk = [0u64; 3];
    for t in (10_100..=30_000).step_by(100) {
        s.run(t);
        for (i, d) in disk.iter_mut().enumerate() {
            *d = (*d).max(s.nodes[i].defer_disk_bytes().unwrap_or(0));
        }
    }
    let fin: Vec<Frame> = (0..3).map(|i| s.final_frame(i)).collect();
    let shed: Vec<u64> = (0..3).map(|i| s.nodes[i].shed_entries()).collect();
    eprintln!("9 s held, unpaced: peak bytes on disk {disk:?}; shed {shed:?}; final frames at 30 s {fin:?}");
    assert!(disk[0] > 0 && disk[1] > 0, "the backlog never reached the disk: {disk:?}");
    assert_eq!(shed, vec![0; 3], "an honest backlog was shed");
    assert!(fin.iter().all(|f| f.0 >= 60 * 28), "a member didn't catch up: {fin:?}");
    for i in 0..3 {
        assert!(s.events[i].iter().all(|e| !matches!(e, AgreeEvent::Refused { .. })), "member {i} refused");
    }
    s.assert_same_final_log();
}

/// P2-2 (condition 1): member 2 sends member 0 many entries that claim member 1 as their author but are signed with
/// member 2's key. Past member 2's check budget they wait in member 2's own unverified queue: member 1's allowance and
/// queue are untouched, and member 1's real entries are taken in at once. Red before: past the budget they were
/// dropped unchecked (`dropped_unchecked`), and nothing waited.
#[test]
fn forged_entries_wait_in_their_senders_queue_and_never_touch_the_claimed_author() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node(2207);
    let clock = Clock(60);
    let _ = node.tick(HostTime(0), &clock);
    // Member 1's entries with a broken signature: what a forger without member 1's key can send.
    let mut claims = EntryBuilder::new(&keys, 1);
    for i in 0..23_000u64 {
        let mut e = claims.next(Class::Input, Frame(i / 2), Bytes::from_static(b"x"));
        e.sig.0[0] ^= 1;
        let _ = node.receive(keys.key(2), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(0));
    }
    let (waiting, shed) = node.unchecked_state();
    eprintln!("forged: {waiting} waiting unverified in the forger's queue, {shed} shed");
    assert!(waiting > 0, "nothing waited past the forger's check budget: the test doesn't bite");
    assert_eq!(node.deferred_entries(), 0, "a forgery reached an author's queue");
    let held = node.held_entries();
    let mut real = EntryBuilder::new(&keys, 1);
    for i in 0..50u64 {
        let e = real.next(Class::Input, Frame(i), Bytes::from_static(b"y"));
        assert!(node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(0)).is_ok());
    }
    assert_eq!(node.held_entries(), held + 50, "member 1's real entries waited behind the forgeries");
    assert_eq!(node.shed_entries(), 0);
}

/// P2-2 (hard condition 1a): 2,000 entries packed eight a frame arrive at once from one author, past the old four-second
/// cap and its queue (`sized`). None is refused:
/// `receive` accepts every one and no `Refused` event comes (they wait, or are shed past the author's honest allowance
/// with their place kept). Red before: past the pending cap and the queue they were refused `RateExceeded`.
#[test]
fn a_flood_is_never_refused() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node_with(2209, sized);
    let mut b = EntryBuilder::new(&keys, 1);
    let mut errors = 0;
    for i in 0..2000u64 {
        let e = b.next(Class::Input, Frame(i / 8), Bytes::from_static(b"x"));
        if node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(0)).is_err() {
            errors += 1;
        }
    }
    let refused = node.events().iter().filter(|e| matches!(e, AgreeEvent::Refused { .. })).count();
    eprintln!("2,000 at once: {errors} receive errors, {refused} refused");
    assert_eq!((errors, refused), (0, 0), "a flood was refused");
}

/// P2-2 (@engine-architect's M1 and @fable-reviewer's F1 on a0cd073f7; condition 3): member 1 floods member 0 until
/// its waiting entries fill the deferred store's cap; then member 2 brings an honest backlog that also goes past
/// memory. At the cap the author furthest over its allowance sheds, member 1, until member 2's entries fit: none of
/// member 2's is shed. Red before: the cap counted released bytes and one shed freed none, so member 2's were shed.
#[test]
fn at_the_disk_cap_the_flooder_sheds_and_an_honest_backlog_is_kept() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node_with(2211, |c| {
        sized(c);
        c.defer_bytes = 2 << 10;
    });
    let one = EntryBuilder::new(&keys, 1).next(Class::Input, Frame(0), Bytes::from_static(b"x")).encode().len() as u64;
    let mut fs = crate::store::SimFs::new();
    crate::store::Fs::create_dir_all(&mut fs, std::path::Path::new("d")).unwrap();
    node = node.with_defer_store(Box::new(crate::defer_store::FsDeferStore::create_with(
        fs,
        std::path::Path::new("d"),
        400 * one,
        16 * one,
    )));
    let clock = Clock(60);
    let _ = node.tick(HostTime(3 * SEC), &clock);
    let at = HostTime(3 * SEC);
    // Member 1: entries packed 20 a frame, far past what the store holds.
    let mut flood = EntryBuilder::new(&keys, 1);
    for i in 0..3_000u64 {
        let e = flood.next(Class::Input, Frame(i / 20), Bytes::from_static(b"x"));
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
    }
    let full = node.defer_disk_bytes().unwrap_or(0);
    // Member 2: an honest backlog, two a frame over the last 2.5 s before the present.
    let mut honest = EntryBuilder::new(&keys, 2);
    for i in 0..300u64 {
        let e = honest.next(Class::Input, Frame(30 + i / 2), Bytes::from_static(b"x"));
        let _ = node.receive(keys.key(2), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
    }
    let shed = node.shed_authors();
    eprintln!("store full at {full} B (cap {} B); shed authors {:?}", 400 * one, shed.len());
    assert!(full + 20 * one >= 400 * one, "the flood never filled the store: the test doesn't bite");
    assert!(shed.contains(&keys.key(1)), "the flooder didn't shed");
    assert!(!shed.contains(&keys.key(2)), "an honest backlog was shed at the disk cap");
}

/// P2-2 (the coordinator's condition 2, @engine-architect's Q4): after a flood is shed, its hole is asked for again only
/// once the author's queue has drained below half of what it held, at most what there is room for, and never on the
/// timer alone. Red before: the range refetch asked for the dropped part on its timer while the queue was still full.
#[test]
fn a_shed_hole_is_asked_for_only_once_the_queue_has_room() {
    use crate::codec::{Wire, decode, encode};
    let (keys, mut node, _) = lone_node_with(2213, sized);
    let clock = Clock(60);
    let budget = super::sized_budget(60);
    let mut t = 3 * SEC;
    let _ = node.tick(HostTime(t), &clock);
    let mut flood = EntryBuilder::new(&keys, 1);
    let mut chain = None;
    for i in 0..3_000u64 {
        let e = flood.next(Class::Input, Frame(i / 20), Bytes::from_static(b"x"));
        chain.get_or_insert(e.entry.chain);
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(t));
    }
    let chain = chain.expect("a chain");
    let full = node.deferred_entries();
    let mut asks: Vec<(usize, u32)> = Vec::new();
    for _ in 0..200 {
        t += 100 * MS;
        for o in node.tick(HostTime(t), &clock) {
            if let Ok(Wire::FetchRange { author, chain: c, count, .. }) = decode(&o.bytes)
                && author == keys.key(1)
                && c == chain
            {
                asks.push((node.deferred_entries(), count));
            }
        }
    }
    eprintln!("queue held {full} after the flood; asks (waiting, count): {:?}", &asks[..asks.len().min(8)]);
    assert!(!asks.is_empty(), "the hole was never asked for again");
    for (waiting, count) in &asks {
        assert!(2 * waiting < full + budget.burst as usize, "asked with {waiting} of {full} still waiting");
        assert!((*count as usize) <= full + budget.burst as usize, "asked for {count}, past the room");
    }
}

/// P2-2 (P2-4 found it: an honest flush of about 35,000 entries stalled for good at one seq): the range index dropped each
/// chain's rows for entries stamped below `kept_from`, final or not, on the old rule that nobody asks that far back
/// (an entry there was late everywhere before P2-1). Since P2-1 an honest member back from a long dark spell is asked
/// for exactly those, and an index without them answers from a higher seq, so the hole never fills. With `keep_s` at
/// 2 s, everything member 2 sends from 1 s to 6 s is lost: the others fetch that stretch by range once it's back, and
/// every entry it signed is final everywhere. Red before: member 2's chain stayed final at its last entry before 1 s.
#[test]
fn an_entry_not_final_yet_is_served_by_range_however_old_its_stamp() {
    let mut s = Sim::with(3, 2451, |c| c.keep_s = 2.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); 3];
    s.mute = Some((2, 1_000, 6_000));
    s.run(20_000);
    s.per_frame = vec![None; 3];
    s.every_ms = vec![0; 3];
    s.run(40_000);
    let key = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    let last = s.submitted[2].len() as u64;
    // (M2 F6) Nothing is final: every member links member 2's whole chain.
    let linked: Vec<u64> = (0..2).map(|i| s.nodes[i].linked_seq(&key)).collect();
    eprintln!("member 2 signed {last}; linked at 0 and 1 {linked:?}");
    assert!(linked.iter().all(|h| *h == last), "member 2's entries aren't all linked: {linked:?} of {last}");
}

/// The longest time (ms) member `i`'s final frame stood still from `from_ms` to `until_ms`, sampled every 100 ms.
fn longest_stand_still(s: &mut Sim, i: usize, from_ms: i64, until_ms: i64) -> (i64, Vec<i64>) {
    let (mut last, mut since, mut longest) = (s.final_frame(i), from_ms, 0);
    let mut t = from_ms;
    while t < until_ms {
        t += 100;
        s.run(t);
        let f = s.final_frame(i);
        if f != last {
            longest = longest.max(t - 100 - since);
            (last, since) = (f, t);
        }
    }
    longest = longest.max(until_ms - since);
    (longest, (0..s.nodes.len()).map(|j| s.final_frame(j).0 as i64).collect())
}

/// @shader-lang's probe: three members at 120 Hz, two hands a frame each; member 1 is dark from 3 s to
/// 63 s and comes back with its whole backlog (about 14,400 entries, P2-2). Returns member 0's longest stand-still from
/// 62 s to 80 s (ms), the final frames at 80 s, and each member's faults, refusals and equivocations.
fn long_dark_return(f: impl Fn(&mut NodeConfig)) -> (i64, Vec<i64>, Vec<usize>) {
    let mut s = Sim::with(3, 504, f);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 3];
    s.partition = Some((1, 3_000, 63_000));
    s.run(62_000);
    let (still, finals) = longest_stand_still(&mut s, 0, 62_000, 80_000);
    let bad = (0..3)
        .map(|i| {
            s.events[i]
                .iter()
                .filter(|e| {
                    matches!(e, AgreeEvent::Fault(_) | AgreeEvent::Refused { .. } | AgreeEvent::Equivocation { .. })
                })
                .count()
        })
        .collect();
    (still, finals, bad)
}

/// v0.1.3: members 0 and 2 keep finalizing through member 1's return from a long dark, and nobody counts a fault.
/// Red before: every leader capped its cut at member 1's last-held stamp (about 3 s), below its parent's frame, so nobody
/// proposed until the cap's wait lapsed (about 30 s). [V, release] 1.5 s at most now; the stand-still left is the cap's
/// 1 s for a chain far below the parent, plus a view. Member 1's own catch-up isn't asserted here: it is the cliff fix's (its node rows).
#[test]
fn a_quorum_keeps_finalizing_when_a_member_returns_from_a_long_dark() {
    let (still, finals, bad) = long_dark_return(|_| {});
    eprintln!("member 0's longest stand-still {still} ms; final frames {finals:?} at 80 s; faults etc. {bad:?}");
    assert!(still <= 2_000, "member 0's final frame stood still {still} ms through member 1's return");
    assert_eq!(bad, [0, 0, 0], "a member counted a fault, a refusal or an equivocation across the return");
}

/// (Join alignment A1, C4 (b); @engine-architect) A joiner hands a donor its `Admit`. n = 3: member 0 admits key D
/// while node 1 is deaf, so node 1 doesn't hold the `Admit` and doesn't keep D: D's own messages are dropped there. D
/// sends node 1 the message `admit_message(D)` gives at node 0: node 1 takes it, links the `Admit`, and D is present
/// there, `Joined { by: member 0 }`. Anything else from D before that is dropped quietly. `last_heard` reads the members' latest messages, and nothing for D.
#[test]
fn a_joiner_hands_a_donor_its_admit() {
    for seed in [631u64, 632] {
        let mut s = Sim::new(3, seed);
        s.run(1_000);
        let d = MemberKey([0xD1; 32]);
        let t = s.now / MS;
        s.deaf = Some((1, t, t + 200));
        let a = s.clock.frame_at(HostTime(s.now)).unwrap();
        let payload = crate::node::Admit::new(d, pe_seams::ROLE_ADMIN).encode();
        let e = s.builders[0].next_unsigned(Class::Protocol, a, payload);
        let admit = s.nodes[0].submit(e).expect("own Admit refused");
        s.submitted[0].push(admit.id());
        s.submitted_at[0].push(a);
        s.run(t + 50);
        assert!(!Agreement::present(&s.nodes[1]).contains(&d), "seed {seed}: node 1 holds the Admit already");
        let (lane, bytes) = Agreement::admit_message(&s.nodes[0], d).expect("node 0 holds the Admit");
        let now = HostTime(s.now);
        assert!(Agreement::last_heard(&s.nodes[1], d).is_none());
        assert!(Agreement::last_heard(&s.nodes[1], s.keys.key(2)).is_some(), "seed {seed}: member 2 heard");
        s.nodes[1].receive(d, Lane::Protocol, b"garbage", now).expect("dropped quietly");
        assert!(!Agreement::present(&s.nodes[1]).contains(&d));
        s.nodes[1].receive(d, lane, &bytes, now).expect("the Admit taken");
        assert!(Agreement::present(&s.nodes[1]).contains(&d), "seed {seed}: D isn't present at node 1 after its Admit");
        let t = s.now / MS;
        s.run(t + 20);
        let by = s.keys.key(0);
        let joined = s.events[1].iter().any(
            |e| matches!(e, AgreeEvent::Joined { member, undone: false, by: b, full: false, .. } if *member == d && *b == by),
        );
        assert!(joined, "seed {seed}: node 1 reported no Joined by member 0");
    }
}

/// (Join alignment A1, C4 (b); @neon-reviewer's finding, @fable-reviewer's read) A joiner sends its own `Admit`, so it
/// must give it out: while it awaits its world (its fold is empty then) and after it starts from a base above the
/// `Admit` (its fold holds only what is above). n = 5 with keys 3 and 4 joining: member 0 admits key 4 as a plain
/// member and key 3. Node 3, awaiting its base, is handed the `Admit` and gives it out as node 0 does; handed a
/// later-stamped `Admit` of key 3 by member 1 as well, it gives out both (@fable-reviewer); and one by key 4, which its
/// welcome names but its genesis table doesn't, all three: before its base it judges no author (@neon-reviewer). Then
/// it starts from a base J above them, is handed a later-stamped `Admit` of key 3 forged by key 4, which has no right
/// to admit, and gives out member 0's, never the forgery (@neon-reviewer). Members 1 and 2 then each write a bloated
/// `Admit` of key 3 (600 KB): the message stays within an entries message's 1 MiB and still carries member 0's.
#[test]
fn a_joiner_gives_out_its_own_admit_before_and_after_its_base() {
    for seed in [671u64, 672] {
        let mut s = Sim::with_joiners(5, 3, seed);
        s.run(2_000);
        let (k3, k4) = (s.keys.key(3), s.keys.key(4));
        let _ = admit(&mut s, 0, 4, 2);
        let admit_id = admit(&mut s, 0, 3, 1);
        let t = s.now / MS;
        s.run(t + 1_500);
        let (lane, bytes) = Agreement::admit_message(&s.nodes[0], k3).expect("node 0 holds the Admit");
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        let j = Frame(present.0 - 30);
        let table = Agreement::present_table(&s.nodes[0]);
        assert!(table.contains(&k4), "seed {seed}: key 4 is a member");
        let mut cfg = s.base.clone();
        // The welcome's members: the genesis three and key 4.
        cfg.members = [0, 1, 2, 4].iter().map(|&i| s.keys.key(i)).collect();
        cfg.members.sort();
        s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
        s.builders[3] = EntryBuilder::new(&s.keys, 3);
        s.absent[3] = false;
        s.cut_off = Some(3);
        let now = HostTime(s.now);
        s.nodes[3].receive(s.keys.key(0), lane, &bytes, now).expect("the Admit taken");
        let chain = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
        assert!(s.nodes[3].holds_entry(&chain, &admit_id), "seed {seed}: node 3 holds its Admit");
        let given = |s: &Sim| Agreement::admit_message(&s.nodes[3], k3);
        assert_eq!(
            given(&s),
            Some((lane, bytes.clone())),
            "seed {seed}: awaiting its base, node 3 gives out its Admit"
        );
        let ids = |m: Option<(Lane, Vec<u8>)>| match m.map(|(_, b)| crate::codec::decode(&b)) {
            Some(Ok(crate::codec::Wire::Entries(es))) => es.iter().map(|e| e.id()).collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        let entries = |e: &pe_seams::SignedEntry| crate::codec::encode(&crate::codec::Wire::Entries(vec![e.clone()]));
        // A later-stamped `Admit` of key 3 by member 1 doesn't hide member 0's: node 3 gives out both.
        let at = s.clock.frame_at(HostTime(s.now)).unwrap();
        let payload = crate::node::Admit::new(k3, 1).encode();
        let later = s.nodes[1].submit(s.builders[1].next_unsigned(Class::Protocol, at, payload)).expect("member 1's");
        s.submitted[1].push(later.id());
        s.submitted_at[1].push(at);
        s.nodes[3].receive(s.keys.key(1), Lane::Action, &entries(&later), HostTime(s.now)).expect("taken");
        let both = ids(given(&s));
        assert!(both.contains(&admit_id) && both.contains(&later.id()), "seed {seed}: node 3 gives out {both:?}");
        // Key 4's, which node 3's genesis table names no admin: before its base node 3 judges no author.
        let at = s.clock.frame_at(HostTime(s.now)).unwrap();
        let unsigned = s.builders[4].next_unsigned(Class::Protocol, at, crate::node::Admit::new(k3, 1).encode());
        let early = s.builders[4].sign(unsigned);
        s.nodes[3].receive(k4, Lane::Action, &entries(&early), HostTime(s.now)).expect("taken");
        let all = ids(given(&s));
        let three = [admit_id, later.id(), early.id()];
        assert!(
            three.iter().all(|i| all.contains(i)),
            "seed {seed}: awaiting, node 3 gives out {all:?}, not {three:?}"
        );
        let t = s.now / MS;
        s.run(t + 200);
        s.cut_off = None;
        let heads = heads_below(&s, &[0, 1, 2], j);
        s.nodes[3].rebase(crate::JoinBase { frame: j, table, heads });
        s.builders[3] = EntryBuilder::new(&s.keys, 3);
        s.every_ms[3] = s.every_ms[0];
        let t = s.now / MS;
        s.run(t + 500);
        // Key 4, a plain member, forges a later-stamped `Admit` of key 3, handed to node 3.
        let at = s.clock.frame_at(HostTime(s.now)).unwrap();
        let payload = crate::node::Admit::new(k3, 1).encode();
        let unsigned = s.builders[4].next_unsigned(Class::Protocol, at, payload);
        let forged = s.builders[4].sign(unsigned);
        s.nodes[3].receive(k4, Lane::Action, &entries(&forged), HostTime(s.now)).expect("taken");
        let k4_chain = pe_log::ChainKey { author: k4, chain: s.builders[4].chain() };
        assert!(s.nodes[3].holds_entry(&k4_chain, &forged.id()), "seed {seed}: node 3 holds the forgery");
        let after = ids(given(&s));
        assert!(
            after.contains(&admit_id),
            "seed {seed}: from a base above it, node 3 gives out {after:?}, not member 0's {admit_id:?}",
        );
        assert!(!after.contains(&forged.id()), "seed {seed}: node 3 gives out key 4's forgery: {after:?}");
        // Bloated `Admit`s of key 3 by members 1 and 2, newer than member 0's, together past an entries message's
        // 1 MiB.
        for i in [1, 2] {
            let at = s.clock.frame_at(HostTime(s.now)).unwrap();
            let big = crate::node::Admit { request: vec![7u8; 600_000].into(), ..crate::node::Admit::new(k3, 1) };
            let e = s.nodes[i].submit(s.builders[i].next_unsigned(Class::Protocol, at, big.encode())).expect("taken");
            s.submitted[i].push(e.id());
            s.submitted_at[i].push(at);
        }
        let t = s.now / MS;
        s.run(t + 1_500);
        let (_, packed) = given(&s).expect("node 3 gives out its Admits");
        let carried = ids(given(&s));
        assert!(packed.len() <= 1 << 20, "seed {seed}: node 3's Admit message is {} bytes", packed.len());
        assert!(carried.contains(&admit_id), "seed {seed}: the bloated Admits pushed member 0's out: {carried:?}");
    }
}

/// Each genesis member's chain head stamped below `f`, from what it submitted (one chain each, seqs from 1).
pub(super) fn heads_below(s: &Sim, who: &[usize], f: Frame) -> Vec<pe_seams::ChainHead> {
    let mut heads = Vec::new();
    for &i in who {
        if let Some(idx) = s.submitted_at[i].iter().rposition(|at| *at < f) {
            heads.push(pe_seams::ChainHead {
                chain: s.builders[i].chain(),
                author: s.keys.key(i),
                seq: idx as u64 + 1,
                entry: s.submitted[i][idx],
            });
        }
    }
    heads
}

/// (Row 5 after the history fetch, @api-eng 9cba4600c; @engine-architect's ruling) A joiner re-bases
/// below its own base, to g under its `Admit`, with the entries between g and its old base missing from its log: n = 4
/// with key 3 a joiner. Member 0 admits key 3; node 3 starts from a base J above the `Admit` and runs. Then it re-bases
/// to g below the `Admit`. Its present set stays as before (its `Admit`, on member 0's chain above the gap, isn't lost:
/// no `Joined { undone }` for itself) while the chains re-link, the gap is fetched, and within 2 s every chain links
/// through to what it held, its present set holds itself and its settled frame (h) is current again.
#[test]
fn a_rebase_below_its_own_base_relinks_and_keeps_its_present_set() {
    // The third case is cut off past the stall limit (@engine-architect's M1 on 33f98dd8e): the stall is reported once
    // as a fault, and the present set still stays as before.
    for (seed, cut_ms) in [(651u64, 400i64), (652, 400), (653, 35_000)] {
        let mut s = Sim::with_joiners(4, 3, seed);
        s.run(2_000);
        let k3 = s.keys.key(3);
        let a = s.clock.frame_at(HostTime(s.now)).unwrap();
        let _ = admit(&mut s, 0, 3, 1);
        let t = s.now / MS;
        s.run(t + 1_500);
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        let j = Frame(present.0 - 30);
        let table = Agreement::present_table(&s.nodes[0]);
        assert!(table.contains(&k3), "seed {seed}: member 0 holds the Admit");
        let mut cfg = s.base.clone();
        cfg.members = (0..3).map(|i| s.keys.key(i)).collect();
        cfg.members.sort();
        s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
        s.builders[3] = EntryBuilder::new(&s.keys, 3);
        s.absent[3] = false;
        // Cut off while it awaits its base, so it holds nothing below its base (as pe-app's joiner, unlinked until its
        // import), and it fetches only from the base's heads up.
        s.cut_off = Some(3);
        let t = s.now / MS;
        s.run(t + 200);
        s.cut_off = None;
        let heads = heads_below(&s, &[0, 1, 2], j);
        s.nodes[3].rebase(crate::JoinBase { frame: j, table: table.clone(), heads });
        // Its input starts with its base (awaiting, its submits were refused `NoBase`, which stops the Sim's input).
        s.builders[3] = EntryBuilder::new(&s.keys, 3);
        s.every_ms[3] = s.every_ms[0];
        let t = s.now / MS;
        s.run(t + 1_500);
        let p3 = |s: &Sim| Agreement::present(&s.nodes[3]);
        assert!(p3(&s).contains(&k3) && p3(&s).len() == 4, "seed {seed}: node 3 after its join: {:?}", p3(&s));
        let h_join = s.final_frame(3);
        assert!(h_join > j, "seed {seed}: node 3's h {h_join:?} never passed its base {j:?}");
        // The re-base below: g under the Admit; the table there is the genesis members'.
        let g = Frame(a.0 - 20);
        let low = without(&table, k3);
        let heads = heads_below(&s, &[0, 1, 2], g);
        let events = s.events[3].len();
        let admit_chain = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
        let first_above_g = s.submitted_at[0].iter().position(|at| *at >= g).unwrap();
        assert!(
            !s.nodes[3].holds_entry(&admit_chain, &s.submitted[0][first_above_g]),
            "seed {seed}: the row needs node 3 to lack member 0's entries above g"
        );
        s.nodes[3].rebase(crate::JoinBase { frame: g, table: low, heads });
        let own_before = s.submitted[3].len();
        // Cut off for a while: the gap can't be fetched, and the present set stays as before meanwhile.
        s.cut_off = Some(3);
        let t = s.now / MS;
        s.run(t + cut_ms);
        assert!(p3(&s).contains(&k3), "seed {seed}: node 3 dropped itself while its gap was missing");
        // (@engine-architect) Nothing about the relink holds this member's own entries: it signs on.
        let own_during = s.submitted[3].len() - own_before;
        assert!(
            own_during * 2 >= (cut_ms as usize * 60 / 1000) / 2,
            "seed {seed}: node 3 signed {own_during} entries in {cut_ms} ms of relink"
        );
        // h doesn't claim the gap: it is no higher than where member 0's chain has relinked to (row 5's history feed).
        assert!(
            s.final_frame(3) < a,
            "seed {seed}: node 3's h {:?} claims the gap below the Admit at {a:?}",
            s.final_frame(3)
        );
        let stalled = s.events[3][events..]
            .iter()
            .filter(|e| matches!(e, AgreeEvent::Fault(f) if f.detail.starts_with("relink stalled")))
            .count();
        assert_eq!(stalled, usize::from(cut_ms > 30_000), "seed {seed}: relink stall faults after {cut_ms} ms cut off");
        s.cut_off = None;
        for i in 0..3 {
            let chain = pe_log::ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() };
            let first = s.submitted_at[i].iter().position(|at| *at >= g).unwrap();
            eprintln!(
                "seed {seed}: right after: chain of {i}: linked {} holds first above g {}",
                s.nodes[3].linked_seq(&chain),
                s.nodes[3].holds_entry(&chain, &s.submitted[i][first])
            );
        }
        assert!(p3(&s).contains(&k3), "seed {seed}: the re-base dropped node 3's own key before re-linking");
        let back = s.now / MS;
        let mut t = back;
        loop {
            t += 500;
            s.run(t);
            let now = s.clock.frame_at(HostTime(s.now)).unwrap();
            if (s.final_frame(3).0 + 120 >= now.0 && t >= back + 2_000) || t >= back + 30_000 {
                break;
            }
        }
        eprintln!("seed {seed}: node 3 current {} ms after it came back", t - back);
        let undone = s.events[3][events..]
            .iter()
            .any(|e| matches!(e, AgreeEvent::Joined { member, undone: true, .. } if *member == k3));
        let now = s.clock.frame_at(HostTime(s.now)).unwrap();
        for i in 0..3 {
            let chain = pe_log::ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() };
            eprintln!(
                "seed {seed}: node 3 chain of {i}: linked seq {} of {}",
                s.nodes[3].linked_seq(&chain),
                s.submitted[i].len()
            );
        }
        eprintln!("seed {seed}: node 3: present {} h {:?} at {now:?}; undone {undone}", p3(&s).len(), s.final_frame(3));
        assert!(!undone, "seed {seed}: node 3 told itself its admission was withdrawn");
        // The others took what node 3 signed during the relink.
        let own_chain = pe_log::ChainKey { author: k3, chain: s.builders[3].chain() };
        let during = s.submitted[3][own_before + own_during - 1];
        for i in 0..3 {
            assert!(
                s.nodes[i].holds_entry(&own_chain, &during),
                "seed {seed}: member {i} lacks node 3's relink entries"
            );
        }
        assert!(p3(&s).contains(&k3), "seed {seed}: node 3 lost its own key");
        assert!(s.final_frame(3).0 + 120 >= now.0, "seed {seed}: node 3's h {:?} is behind {now:?}", s.final_frame(3));
    }
}

/// (Row 5's ruling, coordinator, after @design-reviewer) The range serving budget: per requester 2 x the
/// sum of the present members' rate budgets with one author's burst, and a donor-wide bucket of the same size; the
/// smaller is served. n = 4: members 1, 2 and 3 each ask member 0 for a full answer every tick for 10 s. Member 0's
/// total stays within 2 x sum x t plus the bursts (the donor-wide bucket binds, not three requesters' worth), and one
/// requester alone gets that much too: a member re-fetching every author's history catches up.
#[test]
fn the_range_serving_budget_is_twice_the_rate_budgets_per_requester_and_per_donor() {
    let mut s = Sim::new(4, 661);
    s.run(500);
    let rate = s.base.rate_budget(60);
    let sum = rate.per_s * 4.0;
    let t0 = s.now;
    let ticks = 600i64;
    let mut total = 0usize;
    let mut alone = 0usize;
    for k in 0..ticks {
        let at = HostTime(t0 + k * SEC / 60);
        for r in 1..4 {
            total += s.nodes[0].may_serve(s.keys.key(r), crate::codec::MAX_FETCH, false, at);
        }
        // A fourth peer on member 1's node, asking alone: its own bucket and member 1's donor-wide one.
        alone += s.nodes[1].may_serve(s.keys.key(2), crate::codec::MAX_FETCH, false, at);
    }
    let secs = ticks as f64 / 60.0;
    let bound = 2.0 * sum * secs + 4.0 * rate.burst as f64;
    eprintln!(
        "sum of rate budgets {sum}/s; over {secs} s: donor served {total} (bound {bound}); one requester {alone}"
    );
    assert!((total as f64) <= bound, "the donor served {total} > {bound}");
    assert!((total as f64) >= 2.0 * sum * secs * 0.9, "the donor-wide bucket should be the binding one: {total}");
    assert!((alone as f64) >= 2.0 * sum * secs * 0.9, "one requester gets 2 x the sum: {alone}");
}

/// (Row 5's 180 s case, @engine-architect) A gap relinked below `kept_from` after a re-base reads back from the spill.
/// n = 4, key 3 a joiner with a spill and keep_s 1 s: it starts from a base J, runs long enough that its spill starts
/// at its first trim, then re-bases to g under its `Admit` with member 0's entries above g missing. Once relinked, with
/// `kept_from` well past the gap and no memory hold, every frame of the gap reads back from the spill with member 0's
/// entries in it. (The spill covers from the first trim, which runs while the node awaits its base, at genesis: a
/// re-base below the base stays inside it [V: green with no change to the spill].)
#[test]
fn a_gap_relinked_below_kept_from_after_a_rebase_reads_back_from_the_spill() {
    let seed = 671u64;
    let mut s = Sim::with_joiners(4, 3, seed);
    s.run(2_000);
    let k3 = s.keys.key(3);
    let a = s.clock.frame_at(HostTime(s.now)).unwrap();
    let _ = admit(&mut s, 0, 3, 1);
    let t = s.now / MS;
    s.run(t + 1_500);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let j = Frame(present.0 - 30);
    let table = Agreement::present_table(&s.nodes[0]);
    let mut cfg = s.base.clone();
    cfg.members = (0..3).map(|i| s.keys.key(i)).collect();
    cfg.members.sort();
    cfg.keep_s = 1.0;
    let spill = crate::spill::Spill::create(
        crate::store::SimFs::new(),
        std::path::Path::new("spill"),
        crate::spill::DEFAULT_CAP_BYTES,
    )
    .unwrap();
    s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now))
        .with_spill(Box::new(spill));
    // No memory hold below `kept_from`: only the spill can serve the gap (the hold's cap is what 180 s of history
    // overflows).
    s.nodes[3].held_cap = 0;
    s.builders[3] = EntryBuilder::new(&s.keys, 3);
    s.absent[3] = false;
    s.cut_off = Some(3);
    let t = s.now / MS;
    s.run(t + 200);
    s.cut_off = None;
    let heads = heads_below(&s, &[0, 1, 2], j);
    s.nodes[3].rebase(crate::JoinBase { frame: j, table: table.clone(), heads });
    s.every_ms[3] = s.every_ms[0];
    let t = s.now / MS;
    s.run(t + 3_000);
    assert!(s.nodes[3].kept_from() > j, "node 3's spill started: kept from {:?}", s.nodes[3].kept_from());
    let g = Frame(a.0 - 20);
    let low = without(&table, k3);
    let heads = heads_below(&s, &[0, 1, 2], g);
    s.nodes[3].rebase(crate::JoinBase { frame: g, table: low, heads });
    let t = s.now / MS;
    s.run(t + 4_000);
    let kept = s.nodes[3].kept_from();
    assert!(kept > j, "kept_from {kept:?} must be past the gap (below {j:?})");
    let k0 = s.keys.key(0);
    let mut frames_with_0 = 0;
    for f in g.0..j.0 {
        let v = pe_seams::EntrySource::entries_spilled(&s.nodes[3], Frame(f));
        assert!(v.is_some(), "frame {f} of the gap doesn't read back (kept from {kept:?})");
        frames_with_0 += usize::from(v.unwrap().iter().any(|e| e.entry.author == k0));
    }
    eprintln!("gap {g:?}..{j:?}: {frames_with_0} frames carry member 0's entries; kept from {kept:?}");
    assert!(frames_with_0 > 0, "the gap read back with none of member 0's entries");
}

/// (S1 finding 3, @shader-lang's runs: C on the laptop after a one-way outage) Entries waiting in this member's own
/// ingest queue are held for range asks: none is asked for again. Member 2 is cut off for 30 s, then its whole backlog
/// reaches member 0 at one instant, taken in one entry a tick (a 1 ns budget), while member 2's later entries and head
/// announcements queue behind it. Before the fix member 0 asked again for the queued seqs (92 % of C's range asks on
/// the laptop were for entries already in its queue), each answer adding copies behind them.
#[test]
fn entries_waiting_in_the_ingest_queue_are_not_asked_for_again() {
    let mut s = Sim::new(3, 683);
    s.run(1_000);
    let chain = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    let from = s.submitted[2].len();
    s.mute = Some((2, s.now / MS, s.now / MS + 30_000));
    let t = s.now / MS;
    s.run(t + 30_000);
    let backlog: Vec<pe_seams::SignedEntry> =
        (from..s.submitted[2].len()).filter_map(|j| s.nodes[2].entry_by_id(&chain, &s.submitted[2][j])).collect();
    assert!(backlog.len() > 500, "a backlog of {}", backlog.len());
    s.nodes[0].set_ingest_budget_for_test(1);
    // In messages of 100, as a burst of answers arrives, all at one instant.
    for part in backlog.chunks(100) {
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(part.to_vec())));
        s.nodes[0].receive(s.keys.key(2), Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    }
    assert!(s.nodes[0].ingest_queued() > 500, "the backlog waits in the queue: {}", s.nodes[0].ingest_queued());
    let asked = |s: &Sim| s.tally[0].get("fetch-entries").map_or(0, |t| t.0);
    let before = asked(&s);
    let mut ticks = 0;
    while s.nodes[0].ingest_queued() > 0 && ticks < 5_000 {
        let next = s.now / MS + 1;
        s.run(next);
        ticks += 1;
    }
    let during = asked(&s) - before;
    eprintln!(
        "{} entries queued, taken in over {ticks} ms of ticks; member 0's range asks meanwhile: {during}",
        backlog.len()
    );
    assert_eq!(s.nodes[0].ingest_queued(), 0, "the queue drains");
    assert!(
        ticks > 200,
        "the queue lasted {ticks} ticks: too short for a range ask to come due, so the row tests nothing"
    );
    assert_eq!(during, 0, "member 0 asked again for entries waiting in its own ingest queue");
    let last = backlog.last().unwrap().id();
    assert!(s.nodes[0].holds_entry(&chain, &last), "member 0 holds member 2's backlog through its last entry");
}

/// (Row 5's tick budget, @engine-architect) A burst of received entries is taken in over ticks, at most the ingest
/// budget a tick, in arrival order, and none is lost: member 2 is dark for 3 s, then its backlog reaches member 0 as one
/// message. With a 1 ns budget (one entry a tick) the message's receive returns with entries queued, each later tick takes in some, and
/// member 0 ends holding member 2's chain through its last entry.
#[test]
fn a_burst_of_received_entries_is_taken_in_over_ticks_under_the_ingest_budget() {
    let mut s = Sim::new(3, 681);
    s.run(1_000);
    let chain = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    let from = s.submitted[2].len();
    s.mute = Some((2, s.now / MS, s.now / MS + 3_000));
    let t = s.now / MS;
    s.run(t + 3_000);
    let backlog: Vec<pe_seams::SignedEntry> =
        (from..s.submitted[2].len()).filter_map(|j| s.nodes[2].entry_by_id(&chain, &s.submitted[2][j])).collect();
    assert!(backlog.len() > 30, "a backlog of {}", backlog.len());
    s.nodes[0].set_ingest_budget_for_test(1);
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(backlog.clone())));
    let at = HostTime(s.now);
    s.nodes[0].receive(s.keys.key(2), Lane::Action, &bytes, at).expect("taken");
    let queued = s.nodes[0].ingest_queued();
    assert!(queued > 0, "a 1 ns budget takes in a {}-entry burst at once", backlog.len());
    let mut ticks = 0;
    while s.nodes[0].ingest_queued() > 0 && ticks < 2_000 {
        let next = s.now / MS + 1;
        s.run(next);
        ticks += 1;
    }
    eprintln!("{} entries: {queued} queued after the receive, taken in over {ticks} ms of ticks", backlog.len());
    assert_eq!(s.nodes[0].ingest_queued(), 0, "the queue drains");
    let st = Agreement::stats(&s.nodes[0]);
    assert!(
        st.receive_decode_ns > 0 && st.receive_entries_ns > 0 && st.longest_entry_ns > 0,
        "receive's diagnostics count: {st:?}"
    );
    let last = backlog.last().unwrap().id();
    assert!(s.nodes[0].holds_entry(&chain, &last), "member 0 holds member 2's backlog through its last entry");
}

/// (Row 5's 180 s false withdrawal, @engine-architect's row) A joiner re-based below its own `Admit` folds the `Admit`
/// from its log, and keeps it folded when late entries link at the `Admit`'s frame after that frame left memory. n = 4,
/// 3 founders (seed 692): member 2 is cut off and writes an entry at the `Admit`'s frame a; joiner 3 (`keep_s` 1 s, a
/// spill) starts from an image above a, then re-bases at g below a (the history fetch) with a table that doesn't name
/// it. Once it keeps nothing at a, member 2 comes back and its entries from a link at member 3. No `Joined { me,
/// undone }`, and member 3 stays in its own present set. Red before the fix (the rebuild below `kept_from` dropped the
/// `Admit`, which nothing marks final since F6).
#[test]
fn a_joiner_re_based_below_its_admit_keeps_it_when_late_entries_link_at_its_frame() {
    let seed = 692u64;
    let mut s = Sim::with_joiners(4, 3, seed);
    s.run(2_000);
    let k3 = s.keys.key(3);
    let g = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 20);
    let low_heads = heads_below(&s, &[0, 1, 2], g);
    let before_cut = s.submitted[2].len();
    s.cut_off = Some(2);
    let _ = admit(&mut s, 0, 3, 1);
    let a = *s.submitted_at[0].last().unwrap();
    let late = s.builders[2].next_unsigned(Class::Input, a, Bytes::from_static(b"late at the Admit's frame"));
    let late = s.nodes[2].submit(late).expect("member 2's entry refused");
    s.submitted[2].push(late.id());
    s.submitted_at[2].push(a);
    let t = s.now / MS;
    s.run(t + 1_500);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let j = Frame(present.0 - 30);
    let table = Agreement::present_table(&s.nodes[0]);
    assert!(table.contains(&k3), "member 0 admitted member 3");
    let mut cfg = s.base.clone();
    cfg.members = (0..3).map(|i| s.keys.key(i)).collect();
    cfg.members.sort();
    cfg.keep_s = 1.0;
    let spill = crate::spill::Spill::create(
        crate::store::SimFs::new(),
        std::path::Path::new("spill"),
        crate::spill::DEFAULT_CAP_BYTES,
    )
    .unwrap();
    s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now))
        .with_spill(Box::new(spill));
    s.builders[3] = EntryBuilder::new(&s.keys, 3);
    s.absent[3] = false;
    // The image above a: member 2's chain at what the others hold of it (its head before the cut).
    let mut heads = heads_below(&s, &[0, 1], j);
    heads.push(pe_seams::ChainHead {
        chain: s.builders[2].chain(),
        author: s.keys.key(2),
        seq: before_cut as u64,
        entry: s.submitted[2][before_cut - 1],
    });
    s.nodes[3].rebase(crate::JoinBase { frame: j, table: table.clone(), heads });
    s.every_ms[3] = s.every_ms[0];
    let t = s.now / MS;
    s.run(t + 500);
    // The history fetch: a re-base at g, below the Admit, with the table there (no member 3).
    let low = without(&table, k3);
    s.nodes[3].rebase(crate::JoinBase { frame: g, table: low, heads: low_heads });
    let end = s.now / MS + 10_000;
    while s.nodes[3].kept_from().0 <= a.0 + 30 && s.now / MS < end {
        let next = s.now / MS + 100;
        s.run(next);
    }
    assert!(s.nodes[3].kept_from().0 > a.0 + 30, "member 3 still keeps the Admit's frame {a:?}");
    assert!(Agreement::present(&s.nodes[3]).contains(&k3), "member 3 isn't in its own present set after the re-base");
    s.cut_off = None;
    let chain = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    let end = s.now / MS + 5_000;
    while s.nodes[3].linked_seq(&chain) < late.entry.seq && s.now / MS < end {
        let next = s.now / MS + 10;
        s.run(next);
    }
    assert!(s.nodes[3].linked_seq(&chain) >= late.entry.seq, "member 3 never linked member 2's entry at a");
    let t = s.now / MS;
    s.run(t + 1_000);
    let undone =
        s.events[3].iter().any(|e| matches!(e, AgreeEvent::Joined { member, undone: true, .. } if *member == k3));
    assert!(!undone, "member 3 reported its own admission undone after late entries linked at its frame");
    assert!(Agreement::present(&s.nodes[3]).contains(&k3), "member 3 dropped out of its own present set");
}

/// (Row 5's tick budget [V: in the 180 s case one entry that filled a hole linked a 3-minute held tail in one call, 29
/// ms of a joiner's tick]) A held tail is linked over ticks, a chunk at a time under the tick's budget, and all of it
/// links. Member 2 is dark for 15 s; member 0 gets its backlog but the first entry, held behind that hole, then, with a 1
/// ns budget, the first entry: the tail links over several ticks, through its last entry.
/// Red before: the whole tail linked in the tick the hole filled.
#[test]
fn a_held_tail_behind_a_filled_hole_links_over_ticks_under_the_budget() {
    let mut s = Sim::new(3, 682);
    s.run(1_000);
    let chain = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    let from = s.submitted[2].len();
    s.mute = Some((2, s.now / MS, s.now / MS + 15_000));
    let t = s.now / MS;
    s.run(t + 15_000);
    let backlog: Vec<pe_seams::SignedEntry> =
        (from..s.submitted[2].len()).filter_map(|j| s.nodes[2].entry_by_id(&chain, &s.submitted[2][j])).collect();
    assert!(backlog.len() > 4 * 32, "a backlog of {}", backlog.len());
    let at = HostTime(s.now);
    for piece in backlog[1..].chunks(40) {
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(piece.to_vec())));
        s.nodes[0].receive(s.keys.key(2), Lane::Action, &bytes, at).expect("taken");
    }
    let before = s.nodes[0].linked_seq(&chain);
    assert!(before < backlog[0].entry.seq, "the tail waits behind the hole: linked {before}");
    s.nodes[0].set_ingest_budget_for_test(1);
    let first = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![backlog[0].clone()])));
    s.nodes[0].receive(s.keys.key(2), Lane::Action, &first, at).expect("taken");
    let last = backlog.last().unwrap().entry.seq;
    let mut ticks = 0;
    let mut steps = Vec::new();
    while s.nodes[0].linked_seq(&chain) < last && ticks < 1_000 {
        let next = s.now / MS + 1;
        s.run(next);
        ticks += 1;
        steps.push(s.nodes[0].linked_seq(&chain));
    }
    steps.dedup();
    eprintln!("{} entries behind the hole linked over {ticks} ticks: {steps:?}", backlog.len() - 1);
    assert_eq!(s.nodes[0].linked_seq(&chain), last, "the whole tail links");
    assert!(steps.len() >= 3, "linked in chunks over ticks, not at once: {steps:?}");
}

/// (Row 5's tick budget, @engine-architect: one budget for the tick) The messages in and the tick share one budget for
/// verifying and linking. Member 2 is dark for 30 s; member 0 holds its backlog behind the first entry, then takes that
/// entry with a 1 ms budget: linking spends the budget in the receive and parks the rest. The tick that follows has no
/// budget left, so it links only its one chunk (at least one, for progress), and the budget is fresh after it.
/// Red with the budget fresh at the tick's start (two budgets, receive's and the tick's): the tick linked many chunks.
#[test]
fn the_messages_in_and_the_tick_share_one_budget_for_verifying_and_linking() {
    let mut s = Sim::new(3, 683);
    s.run(1_000);
    let chain = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    let from = s.submitted[2].len();
    s.mute = Some((2, s.now / MS, s.now / MS + 30_000));
    let t = s.now / MS;
    s.run(t + 30_000);
    let backlog: Vec<pe_seams::SignedEntry> =
        (from..s.submitted[2].len()).filter_map(|j| s.nodes[2].entry_by_id(&chain, &s.submitted[2][j])).collect();
    let at = HostTime(s.now);
    for piece in backlog[1..].chunks(40) {
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(piece.to_vec())));
        s.nodes[0].receive(s.keys.key(2), Lane::Action, &bytes, at).expect("taken");
    }
    // A tick ends the tail's own intake budget.
    let next = s.now / MS + 1;
    s.run(next);
    let at = HostTime(s.now);
    let budget = 1_000_000;
    s.nodes[0].set_ingest_budget_for_test(budget);
    let first = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![backlog[0].clone()])));
    s.nodes[0].receive(s.keys.key(2), Lane::Action, &first, at).expect("taken");
    let after_receive = s.nodes[0].linked_seq(&chain);
    let spent = s.nodes[0].work_spent_for_test();
    assert!(s.nodes[0].relink_parked() > 0, "the tail ({} entries) linked within 1 ms: nothing tested", backlog.len());
    assert!(spent > budget, "the receive spent {spent} ns of the {budget} ns budget");
    // One tick of member 0's (the Sim's step ticks a member twice).
    let clock = s.clock;
    let _ = s.nodes[0].tick(HostTime(s.now), &clock);
    let after_tick = s.nodes[0].linked_seq(&chain);
    eprintln!(
        "{} entries: {after_receive} linked in the receive ({spent} ns), {after_tick} after the tick",
        backlog.len()
    );
    assert!(
        after_tick - after_receive <= 32,
        "the tick linked {} with the budget spent in the receive",
        after_tick - after_receive
    );
    assert!(after_tick > after_receive, "the tick links at least one chunk");
    assert_eq!(s.nodes[0].work_spent_for_test(), 0, "the next messages in start a fresh budget");
}

/// (M2 F6, the present-set rows: a no-row key leaves the served set, so the set digest, alone) A key with no row and
/// no `Admit` naming it (a stranger) signs entries at the present; member 0 gets them straight from it and relayed by
/// member 1. Member 0 links none and serves exactly what member 2 serves, which never saw them, at every frame they
/// are stamped: the served set, which the frame signatures' set digest is built from, is unchanged.
#[test]
fn a_no_row_key_s_entries_leave_the_served_set_unchanged() {
    let mut s = Sim::with_joiners(4, 3, 694);
    s.run(1_000);
    let stranger = s.keys.key(3);
    let mut b = EntryBuilder::new(&s.keys, 3);
    let chain = pe_log::ChainKey { author: stranger, chain: b.chain() };
    let mut stamps = Vec::new();
    for _ in 0..5 {
        let at = s.clock.frame_at(HostTime(s.now)).unwrap();
        let e = b.next(Class::Input, at, Bytes::from_static(b"no row"));
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e])));
        s.nodes[0].receive(stranger, Lane::Action, &bytes, HostTime(s.now)).expect("dropped quietly, no fault");
        s.nodes[0].receive(s.keys.key(1), Lane::Action, &bytes, HostTime(s.now)).expect("a relay isn't faulted");
        stamps.push(at);
        let t = s.now / MS;
        s.run(t + 50);
    }
    let t = s.now / MS;
    s.run(t + 1_000);
    assert_eq!(s.nodes[0].linked_seq(&chain), 0, "nothing of the stranger's chain linked");
    for f in &stamps {
        let (a, c) = (s.nodes[0].entries_at(*f), s.nodes[2].entries_at(*f));
        assert_eq!(a, c, "frame {f:?}: member 0 serves what member 2 serves");
        assert!(a.unwrap_or(&[]).iter().all(|e| e.entry.author != stranger), "frame {f:?}: a stranger's entry served");
    }
}

/// (M2 F6, seed 48 of `hostile_progress_over_160_seeds`) A member stamps an entry at `u64::MAX` (a member may stamp
/// anything), and a membership change below it then judges the frames above it again. The cursor walks up to that
/// frame and stops there: it neither overflows (a debug build would panic) nor wraps to frame 0 and judges forever (a
/// release build would hang in `receive`). (Stamp-ahead item) With `stamp_ahead_s` unbounded, so the entry takes
/// effect at once: with the default it is held back and never comes into the fold's frames (stamp_ahead.rs), and this
/// row keeps guarding the cursor's arithmetic for a member that sets no bound.
#[test]
fn an_entry_stamped_at_the_last_frame_ends_a_rejudge() {
    let mut s = Sim::with(3, 48, |c| c.stamp_ahead_s = f64::INFINITY);
    s.run(1_000);
    let wild = s.builders[1].next_unsigned(Class::Input, Frame(u64::MAX), vec![0u8; 8].into());
    let wild = s.nodes[1].submit(wild).expect("an entry stamped at the last frame");
    s.submitted[1].push(wild.id());
    s.submitted_at[1].push(Frame(u64::MAX));
    let t = s.now / MS;
    s.run(t + 100);
    let at = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = crate::node::Admit::new(MemberKey([0xD1; 32]), 1).encode();
    let e = s.builders[0].next_unsigned(Class::Protocol, at, payload);
    let admit = s.nodes[0].submit(e).expect("own Admit refused");
    s.submitted[0].push(admit.id());
    s.submitted_at[0].push(at);
    let t = s.now / MS;
    s.run(t + 200);
    for i in 0..3 {
        assert!(
            s.nodes[i].entries_at(Frame(u64::MAX)).is_some_and(|v| v.iter().any(|e| e.id() == wild.id())),
            "member {i}"
        );
        assert!(Agreement::present(&s.nodes[i]).contains(&MemberKey([0xD1; 32])), "member {i}: the Admit isn't folded");
    }
}

/// (M2 F6, @engine-architect's condition on 4af89dcf3) An admin stamps an `Admit` at the last frame (`u64::MAX`). It
/// opens nothing, since no frame follows it, and reading when the key's membership opened overflows nothing (a debug
/// build would panic in `opening_admit`). (Stamp-ahead item) With `stamp_ahead_s` unbounded, so the `Admit` is signed
/// and in effect at once: with the default, `submit` refuses it and the others hold it back (stamp_ahead.rs), and this
/// row keeps guarding the fold's arithmetic for a member that sets no bound.
#[test]
fn an_admit_stamped_at_the_last_frame_opens_nothing() {
    let mut s = Sim::with(3, 49, |c| c.stamp_ahead_s = f64::INFINITY);
    s.run(1_000);
    let d = MemberKey([0xD2; 32]);
    let e = s.builders[0].next_unsigned(Class::Protocol, Frame(u64::MAX), crate::node::Admit::new(d, 1).encode());
    let admit = s.nodes[0].submit(e).expect("an Admit stamped at the last frame");
    s.submitted[0].push(admit.id());
    s.submitted_at[0].push(Frame(u64::MAX));
    let t = s.now / MS;
    s.run(t + 300);
    for i in 0..3 {
        assert!(!Agreement::present(&s.nodes[i]).contains(&d), "member {i}: an Admit at the last frame opened D");
        assert_eq!(s.nodes[i].opening_admit_for_test(&d), None, "member {i}");
    }
}

/// (The split-on-proof item, @neon-reviewer's High on 169a46e78) A re-base to an earlier frame lowers the admission
/// floor this member's next-stamp frame reads, but never below a next-stamp frame it already announced: the others
/// keep that announcement, and an entry below it would be a `BrokenPromise` against an honest member. n = 4 (seed 672):
/// member 3 is admitted at `a`, starts from an image at `j`, a while after `a`, with its driver reporting nothing
/// stepped (its next-stamp frame is then its admission floor, `j`), announces it, and is re-based to `g`, below `a`,
/// where its `Admit` is in the fold (floor `a`). An entry it stamps between `a` and the announced frame is refused as
/// `BelowOwnStamp`, and nobody raises `BrokenPromise` for it. Red without the ratchet: the entry is signed, and the
/// others raise `BrokenPromise` for member 3.
#[test]
fn a_rebase_to_an_earlier_frame_never_takes_the_next_stamp_frame_below_an_announced_one() {
    let mut s = Sim::with_joiners(4, 3, 672);
    s.run(2_000);
    let k3 = s.keys.key(3);
    let _ = admit(&mut s, 0, 3, 1);
    let a = *s.submitted_at[0].last().unwrap();
    let t = s.now / MS;
    s.run(t + 1_500);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let j = Frame(present.0 - 30);
    let table = Agreement::present_table(&s.nodes[0]);
    let mut cfg = s.base.clone();
    cfg.members = (0..3).map(|i| s.keys.key(i)).collect();
    cfg.members.sort();
    s.nodes[3] = Node::awaiting_base(cfg, Box::new(s.keys.signer(3)), Box::new(s.keys.clone()), HostTime(s.now));
    s.builders[3] = EntryBuilder::new(&s.keys, 3);
    s.absent[3] = false;
    s.every_ms[3] = 0;
    // Its driver reports nothing stepped yet (the frame saturates at 0), as a joiner importing.
    s.reported[3] = Some(i64::MIN / 2);
    let heads = heads_below(&s, &[0, 1, 2], j);
    s.nodes[3].rebase(crate::JoinBase { frame: j, table: table.clone(), heads });
    let t = s.now / MS;
    s.run(t + 1_000);
    let ann = (s.nodes[0].announcements().into_iter().find(|h| h.author == k3)).expect("member 3 announced").next;
    assert!(ann >= j, "member 3 announced {ann:?}, below its base {j:?}");
    let g = Frame(a.0 - 20);
    let low = without(&table, k3);
    let heads = heads_below(&s, &[0, 1, 2], g);
    s.nodes[3].rebase(crate::JoinBase { frame: g, table: low, heads });
    // At `g` member 3's `Admit` is in the fold: its admission floor is `a` now, below the announced frame.
    let stamp = Frame(ann.0 - 10);
    eprintln!("Admit at {a:?}, bases {j:?} then {g:?}; announced {ann:?}; stamp {stamp:?}");
    assert!(a < stamp && stamp < ann, "the stamp {stamp:?} must lie between the Admit {a:?} and the announced {ann:?}");
    let e = s.builders[3].next_unsigned(Class::Input, stamp, Bytes::from(vec![3u8; 8]));
    let r = s.nodes[3].submit(e);
    if let Ok(e) = &r {
        s.submitted[3].push(e.id());
        s.submitted_at[3].push(stamp);
    }
    let t = s.now / MS;
    s.run(t + 1_000);
    for i in 0..3 {
        let broken: Vec<_> = s.events[i]
            .iter()
            .filter(|e| matches!(e, AgreeEvent::BrokenPromise { author, .. } if *author == k3))
            .collect();
        assert!(broken.is_empty(), "member {i} raised BrokenPromise for honest member 3: {broken:?}");
    }
    assert_eq!(r.err(), Some(pe_seams::agree::SubmitError::BelowOwnStamp));
}

/// n = 2: member 1 leaves, its process ends, and member 0 admits its key again. Returns the sim 1.5 s after that
/// `Admit`, with node 0's events since, and the `Admit`'s stamp.
fn left_and_admitted_again(seed: u64) -> (Sim, Frame) {
    let (s, _, at) = leaves_and_is_admitted_again(Sim::new(2, seed), seed, |_| {});
    (s, at)
}

/// The same in `s`, after `before`. With the stamp of the leave, too.
pub(super) fn leaves_and_is_admitted_again(
    mut s: Sim,
    seed: u64,
    before: impl FnOnce(&mut Sim),
) -> (Sim, Frame, Frame) {
    s.run(2_000);
    before(&mut s);
    let k1 = s.keys.key(1);
    let _ = leave(&mut s, 1);
    let left = *s.submitted_at[1].last().expect("the leave");
    let t = s.now / MS;
    s.run(t + 1_500);
    let gone = s.events[0].iter().any(|e| matches!(e, AgreeEvent::Left { member, undone: false, .. } if *member == k1));
    assert!(gone, "seed {seed}: node 0 saw member 1 leave");
    s.cut_off = Some(1);
    let t = s.now / MS;
    s.run(t + 1_000);
    s.events[0].clear();
    let _ = admit(&mut s, 0, 1, 1);
    let at = *s.submitted_at[0].last().unwrap();
    let t = s.now / MS;
    s.run(t + 1_500);
    let table = Agreement::present_table(&s.nodes[0]);
    assert!(table.contains(&k1), "seed {seed}: key 1 is a member again");
    (s, left, at)
}

/// Member 1's key in a new process: a fresh node from an image half a second back, whose heads are `held`'s chains as a
/// donor's log has them, and a chain of its own. It plays from now.
pub(super) fn restart_member_1(s: &mut Sim, held: &[usize], founders: &[usize]) {
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let j = Frame(present.0 - 30);
    let table = Agreement::present_table(&s.nodes[0]);
    let heads = heads_below(s, held, j);
    let mut cfg = s.base.clone();
    cfg.members = founders.iter().map(|i| s.keys.key(*i)).collect();
    cfg.members.sort();
    s.nodes[1] = Node::awaiting_base(cfg, Box::new(s.keys.signer(1)), Box::new(s.keys.clone()), HostTime(s.now));
    let old = s.builders[1].chain();
    s.builders[1] = EntryBuilder::restarted(&s.keys, 1, 1);
    assert_ne!(s.builders[1].chain(), old, "a new process starts a chain of its own");
    s.submitted[1].clear();
    s.submitted_at[1].clear();
    s.cut_off = None;
    s.nodes[1].rebase(crate::JoinBase { frame: j, table, heads });
    s.every_ms[1] = s.every_ms[0];
}

/// (12-21 two-player test, point 2) A member that leaves and joins again under the same key, as a fresh process (a new
/// chain), and then plays, doesn't hold h at its new admission. Its chain from the first membership stays in the log
/// (it is history), and its new node's announcements name only the new chain, so that old chain was never lifted past
/// the admission frame: in the test, settling stood still for 417 s, until the friend left again. Red before: node 0's h
/// stayed at the admission frame.
#[test]
fn a_member_rejoined_under_the_same_key_from_a_new_process_does_not_hold_h() {
    for seed in [681u64, 682] {
        let (mut s, at) = left_and_admitted_again(seed);
        restart_member_1(&mut s, &[0, 1], &[0]);
        let t = s.now / MS;
        s.run(t + 3_000);
        assert!(!s.submitted[1].is_empty(), "seed {seed}: the new node 1 made entries");
        let h = pe_seams::EntrySource::horizon(&s.nodes[0]).expect("an h");
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        eprintln!("seed {seed}: Admit at {at:?}, present {present:?}: node 0's h {h:?}");
        assert!(
            h.0 + 60 > present.0,
            "seed {seed}: node 0's h {h:?} stands {} frames behind the present {present:?} (Admit at {at:?})",
            present.0 - h.0
        );
    }
}

/// (@design-reviewer) Somebody let in 1.5 s ago has shown nothing yet, since they have no world. `h` stands at their admission
/// until they do; what others did is here for as long as ever, and a state of just now can be given to them. Once they
/// play, they count. Red if they count all along: a joiner would wait for itself.
#[test]
fn whoever_only_joins_does_not_hold_up_the_world_they_wait_for() {
    use pe_seams::EntrySource;
    let (mut s, at) = left_and_admitted_again(685);
    let present = |s: &Sim| s.clock.frame_at(HostTime(s.now)).expect("a frame");
    let (h, but) = (s.nodes[0].horizon(), s.nodes[0].horizon_for_joiner(at));
    assert!(h.is_some_and(|h| h.0 <= at.0 + 10), "h stands at the Admit, {at:?}: {h:?}");
    assert!(but.is_some_and(|f| f.0 + 30 > present(&s).0), "{but:?} at {:?}", present(&s));
    // A frame at which nobody was let in is no joiner's: a member who wants another world than its own waits for nothing.
    assert_eq!(s.nodes[0].horizon_for_joiner(at.next()), None);
    restart_member_1(&mut s, &[0, 1], &[0]);
    let t = s.now / MS;
    s.run(t + 3_000);
    s.cut_off = Some(1);
    let t = s.now / MS;
    s.run(t + 1_500);
    let (h, but) = (s.nodes[0].horizon(), s.nodes[0].horizon_for_joiner(at));
    assert!(but == h && h.is_some_and(|h| h.0 + 60 < present(&s).0), "{but:?} and {h:?} at {:?}", present(&s));
}

/// (@design-reviewer) Players who were there from the start were never let in: a member who names the game's first frame wants
/// another world than its own, and gets the newest. Red if the frame a membership opened at is enough.
#[test]
fn whoever_was_there_from_the_start_is_nobody_who_joins() {
    use pe_seams::EntrySource;
    let mut s = Sim::new(3, 686);
    s.run(2_000);
    assert!(s.nodes[0].horizon().is_some_and(|h| h.0 > 60), "everybody plays: {:?}", s.nodes[0].horizon());
    assert_eq!(s.nodes[0].horizon_for_joiner(s.base.genesis.at.frame), None);
}

/// (Point 2) The new `Admit` is news of its own: `Joined`, not the leave undone, which the players were told as "their
/// leave didn't take effect". And the member's silence counts from it, not from its first membership ("isn't responding
/// (304 s)" the moment it came back).
#[test]
fn a_key_admitted_again_is_told_as_joined_and_its_silence_starts_there() {
    let (s, at) = left_and_admitted_again(683);
    let k1 = s.keys.key(1);
    let news: Vec<_> = (s.events[0].iter())
        .filter(|e| matches!(e, AgreeEvent::Joined { .. } | AgreeEvent::Left { .. } | AgreeEvent::Kicked { .. }))
        .collect();
    let silent = Agreement::not_heard(&s.nodes[0]).members.iter().find(|(k, _)| *k == k1).map(|(_, f)| *f);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    eprintln!("told {news:?}; silent {silent:?} frames, {} since the Admit", present.0 - at.0);
    assert!(matches!(news.as_slice(), [AgreeEvent::Joined { undone: false, .. }]), "told {news:?}");
    assert!(silent.is_some_and(|f| f <= present.0 - at.0), "silent {silent:?} frames, admitted at {at:?}");
}

/// (Point 2, @engine-architect's question) An entry on the chain from before a kick, stamped below it, that reaches the
/// others only once h has passed it: it is taken as any departed author's late entry is, whether or not the key has been
/// admitted again since. Both of the others serve it at its frame, report the change from there, and h doesn't go back.
#[test]
fn a_late_entry_from_before_a_kick_is_taken_alike_with_the_key_back_or_gone() {
    for back in [false, true] {
        let mut s = Sim::new(3, 684);
        s.run(2_000);
        s.every_ms[1] = 0;
        let t = s.now / MS;
        s.run(t + 300);
        s.cut_off = Some(1);
        // Its last entry before the kick, which nobody got.
        let p = s.clock.frame_at(HostTime(s.now)).unwrap();
        let stamp = Frame(p.0 - 3);
        let late = s.builders[1].next(Class::Input, stamp, Bytes::from_static(b"late"));
        let payload = pe_seams::Remove { key: s.keys.key(1), reason: pe_seams::RemoveReason::Admin }.encode();
        let kick = s.builders[0].next_unsigned(Class::Protocol, p, payload);
        let kick = s.nodes[0].submit(kick).expect("own Remove refused");
        s.submitted[0].push(kick.id());
        s.submitted_at[0].push(p);
        let t = s.now / MS;
        s.run(t + 1_500);
        if back {
            let _ = admit(&mut s, 0, 1, 1);
            let t = s.now / MS;
            s.run(t + 1_500);
            restart_member_1(&mut s, &[0, 1, 2], &[0, 2]);
        }
        let t = s.now / MS;
        s.run(t + 3_000);
        let bytes = crate::codec::encode(&crate::codec::Wire::Entries(vec![late.clone()]));
        for (i, from) in [(0, 2), (2, 0)] {
            let h = pe_seams::EntrySource::horizon(&s.nodes[i]).expect("an h");
            assert!(h.0 > stamp.0 + 60, "back {back}: node {i}'s h {h:?} is past the entry at {stamp:?}");
            let _ = pe_seams::EntrySource::take_changed_from(&mut s.nodes[i]);
            let from = s.keys.key(from);
            s.nodes[i].receive(from, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
        }
        let t = s.now / MS;
        let before = [0, 2].map(|i| pe_seams::EntrySource::horizon(&s.nodes[i]).expect("an h"));
        let changed = [0, 2].map(|i| pe_seams::EntrySource::take_changed_from(&mut s.nodes[i]));
        s.run(t + 500);
        for (n, i) in [0usize, 2].into_iter().enumerate() {
            let served = pe_seams::EntrySource::entries_at(&s.nodes[i], stamp).map(|v| v.to_vec()).unwrap_or_default();
            let h = pe_seams::EntrySource::horizon(&s.nodes[i]).expect("an h");
            eprintln!("back {back}, node {i}: changed from {:?}, h {:?} -> {h:?}", changed[n], before[n]);
            assert!(served.iter().any(|e| e.id() == late.id()), "back {back}: node {i} serves it at {stamp:?}");
            assert_eq!(changed[n], Some(stamp), "back {back}: node {i} reports the change");
            assert!(h >= before[n], "back {back}: node {i}'s h went back");
        }
    }
}
