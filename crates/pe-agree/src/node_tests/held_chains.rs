//! Chains a joiner doesn't ask for, since the others merge them and it waits to take their world (M3 A8, 1c-4;
//! [`pe_seams::Agreement::hold_fetch`]).

use super::*;
use crate::codec::{Wire, decode, encode};
use pe_log::ChainKey;
use pe_seams::ChainId;

/// Member 0 of two, started from a world at frame 240, with member 1's keys.
fn joiner(seed: u64) -> (TestKeys, Node) {
    joiner_with(seed, |_| Vec::new())
}

/// [`joiner`], whose world's heads `heads` gives.
fn joiner_with(seed: u64, heads: impl Fn(&TestKeys) -> Vec<pe_seams::ChainHead>) -> (TestKeys, Node) {
    let keys = TestKeys::new(seed, 2);
    let line = LineId::origin();
    let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
    let cfg = NodeConfig::new(line, keys.sorted_keys(), genesis);
    let table = GovTable::of_rights(Frame(240), keys.sorted_keys().into_iter().map(|k| (k, 1)));
    let base = crate::JoinBase { frame: Frame(240), table, heads: heads(&keys) };
    let node = Node::join_at(cfg, base, Box::new(keys.signer(0)), Box::new(keys.clone()), HostTime(0));
    (keys, node)
}

fn give(node: &mut Node, from: MemberKey, es: &[SignedEntry], ms: i64) {
    let bytes = Bytes::from(encode(&Wire::Entries(es.to_vec())));
    node.receive(from, Lane::Action, &bytes, HostTime(ms * MS)).expect("taken");
}

/// Two chains of one author, both with work below the base, the second stamped above the first: each is told of. Red with
/// one report an author: while the first is waited for, nobody hears of the second.
#[test]
fn each_chain_below_the_base_is_told_of() {
    let (keys, mut node) = joiner(9601);
    let one = keys.key(1);
    let (mut x, mut y) = (EntryBuilder::new(&keys, 1), EntryBuilder::restarted(&keys, 1, 1));
    let early = x.next(Class::Input, Frame(100), Bytes::from_static(b"x"));
    let later = y.next(Class::Input, Frame(150), Bytes::from_static(b"y"));
    give(&mut node, one, &[early], 5_000);
    give(&mut node, one, &[later], 5_020);
    let _ = Agreement::tick(&mut node, HostTime(5_040 * MS), &Clock(60));
    let told: Vec<_> = (node.events().into_iter())
        .filter_map(|e| match e {
            AgreeEvent::BelowBase { at, author, chain } => Some((at, author, chain)),
            _ => None,
        })
        .collect();
    assert_eq!(told, vec![(Frame(100), one, x.chain()), (Frame(150), one, y.chain())]);
}

fn none() -> std::collections::BTreeSet<MemberKey> {
    Default::default()
}

/// Member 1's chain X has a hole; its chain Y is whole. While X is held, nobody is asked for the hole, and the settled frame
/// with X left out is where Y reaches, though h itself waits at the hole. Let go, X is asked for.
#[test]
fn a_held_chain_is_not_asked_for_and_does_not_limit_the_bound() {
    let (keys, mut node) = joiner(9602);
    let one = keys.key(1);
    let clock = Clock(60);
    let (mut x, mut y) = (EntryBuilder::new(&keys, 1), EntryBuilder::restarted(&keys, 1, 1));
    let xs: Vec<SignedEntry> =
        (0..3u64).map(|i| x.next(Class::Input, Frame(260 + i), Bytes::from_static(b"x"))).collect();
    let on_y = y.next(Class::Input, Frame(900), Bytes::from_static(b"y"));
    Agreement::hold_fetch(&mut node, [x.chain()].into());
    Agreement::stepped(&mut node, Frame(1_000));
    give(&mut node, one, &[xs[0].clone(), xs[2].clone(), on_y], 17_000);
    let asks = |node: &mut Node, from: i64, to: i64| {
        let mut asked = 0;
        for ms in (from..to).step_by(20) {
            for o in Agreement::tick(node, HostTime(ms * MS), &clock) {
                let of_x = |w: &Wire| matches!(w, Wire::FetchRange { chain, .. } if *chain == x.chain());
                asked += usize::from(decode(&o.bytes).is_ok_and(|w| of_x(&w)));
            }
        }
        asked
    };
    assert_eq!(asks(&mut node, 17_020, 20_000), 0, "asked for a held chain");
    assert_eq!(node.linked_seq(&ChainKey { author: one, chain: xs[0].entry.chain }), 1, "the hole is still there");
    assert_eq!(EntrySource::horizon(&node), Some(Frame(260)), "h waits at the hole");
    assert_eq!(Agreement::horizon_but_held(&node, &none()), Some(Frame(900)));
    Agreement::hold_fetch(&mut node, Default::default());
    assert!(asks(&mut node, 20_000, 23_000) > 0, "nobody was asked once it was let go");
    assert_eq!(Agreement::horizon_but_held(&node, &none()), Some(Frame(260)));
}

/// (pe-app's rows of a joiner who takes a merged world) Member 1 has done nothing since before the base, whose heads name the
/// end of its chain; of the chain itself this member was only sent an old action. h goes by member 1's announcements, as for
/// any idle member. Red with a chain passed over for being in the log at all: h stands at the base for good, and a joiner
/// never asks for the next merged world.
#[test]
fn an_idle_member_whose_head_only_the_base_names_does_not_hold_h() {
    let chain = |keys: &TestKeys| {
        let mut x = EntryBuilder::new(keys, 1);
        (0..3u64).map(|i| x.next(Class::Input, Frame(100 + i), Bytes::from_static(b"x"))).collect::<Vec<_>>()
    };
    let head = |e: &SignedEntry| pe_seams::ChainHead {
        chain: e.entry.chain,
        author: e.entry.author,
        seq: e.entry.seq,
        entry: e.id(),
    };
    let (keys, mut node) = joiner_with(9605, |keys| vec![head(&chain(keys)[2])]);
    let one = keys.key(1);
    let xs = chain(&keys);
    let clock = Clock(60);
    Agreement::stepped(&mut node, Frame(1_000));
    give(&mut node, one, &xs[..1], 17_000);
    let mut h = crate::codec::Heads {
        author: one,
        next: Frame(1_000),
        back: Frame(0),
        chains: vec![head(&xs[2])],
        sig: pe_seams::Signature([0; 64]),
    };
    h.sig = pe_seams::Signer::sign(&keys.signer(1), &crate::codec::heads_signing_bytes(LineId::origin(), &h));
    let bytes = Bytes::from(encode(&Wire::Heads(h)));
    node.receive(one, Lane::Protocol, &bytes, HostTime(17_000 * MS)).expect("taken");
    let _ = Agreement::tick(&mut node, HostTime(17_020 * MS), &clock);
    let h = EntrySource::horizon(&node);
    assert!(h >= Some(Frame(1_000)), "h stands at {h:?}");
}

/// Somebody who was kicked by an action this member lacks signs nothing more, but is heard all the same. The frame a merged world is
/// asked at goes on without them. Red with them counted: it stays where they stopped, and whoever joined before the kick was known
/// asks for a world that nobody has any more.
#[test]
fn whoever_a_reported_kick_takes_out_does_not_limit_the_bound() {
    let (keys, mut node) = joiner(9606);
    let clock = Clock(60);
    let one = keys.key(1);
    let last = EntryBuilder::new(&keys, 1).next(Class::Input, Frame(260), Bytes::from_static(b"x"));
    for held in [vec![ChainId(Hash([7; 32]))], Vec::new()] {
        Agreement::hold_fetch(&mut node, held.into_iter().collect());
        Agreement::stepped(&mut node, Frame(1_000));
        give(&mut node, one, std::slice::from_ref(&last), 17_000);
        let _ = Agreement::tick(&mut node, HostTime(17_100 * MS), &clock);
        assert_eq!(Agreement::horizon_but_held(&node, &none()), Some(Frame(260)));
        let without = Agreement::horizon_but_held(&node, &[one].into());
        assert!(without > Some(Frame(900)), "{without:?}");
    }
    assert_eq!(EntrySource::horizon(&node), Some(Frame(260)), "h itself waits for the kick");
}

/// While chains are held back, a member nothing has come from for more than 3 s doesn't limit the frame a merged world is asked
/// at, though h itself waits for them; heard again, they do, and what they bring from below the base is told of. Red with every
/// member counted: a second player still away keeps this one from the world that has the first one's work.
#[test]
fn a_silent_member_does_not_limit_the_bound_while_chains_are_held() {
    let (keys, mut node) = joiner(9604);
    let clock = Clock(60);
    let mut x = EntryBuilder::new(&keys, 1);
    let one = x.next(Class::Input, Frame(260), Bytes::from_static(b"x"));
    Agreement::hold_fetch(&mut node, [ChainId(Hash([7; 32]))].into());
    Agreement::stepped(&mut node, Frame(1_000));
    give(&mut node, keys.key(1), &[one], 17_000);
    let _ = Agreement::tick(&mut node, HostTime(19_900 * MS), &clock);
    assert_eq!(Agreement::horizon_but_held(&node, &none()), Some(Frame(260)), "heard 2.9 s ago");
    let _ = Agreement::tick(&mut node, HostTime(20_100 * MS), &clock);
    let alone = Agreement::horizon_but_held(&node, &none());
    assert!(alone > Some(Frame(900)), "silent for 3.1 s: {alone:?}");
    assert_eq!(EntrySource::horizon(&node), Some(Frame(260)), "h waits for them");
    let again = x.next(Class::Input, Frame(400), Bytes::from_static(b"x"));
    give(&mut node, keys.key(1), &[again], 20_200);
    assert_eq!(Agreement::horizon_but_held(&node, &none()), Some(Frame(400)), "heard again");
    let old = EntryBuilder::restarted(&keys, 1, 1).next(Class::Input, Frame(150), Bytes::from_static(b"y"));
    give(&mut node, keys.key(1), &[old], 20_300);
    let _ = Agreement::tick(&mut node, HostTime(20_320 * MS), &clock);
    let told = |e: &AgreeEvent| matches!(e, AgreeEvent::BelowBase { at: Frame(150), .. });
    assert!(node.events().iter().any(told), "what they did while silent is told of");
}

/// What a world lacks of each chain, by its heads: past the head, over a hole too, and only from below the frame asked. A
/// chain it has to its end, or whose next action comes later than that, isn't named.
#[test]
fn what_a_world_lacks_of_each_chain_is_named_by_its_heads() {
    let (keys, mut node) = joiner(9603);
    let one = keys.key(1);
    let (mut x, mut y) = (EntryBuilder::new(&keys, 1), EntryBuilder::restarted(&keys, 1, 1));
    let xs: Vec<SignedEntry> =
        (0..4u64).map(|i| x.next(Class::Input, Frame(260 + 10 * i), Bytes::from_static(b"x"))).collect();
    let on_y = y.next(Class::Input, Frame(900), Bytes::from_static(b"y"));
    // The second action of X isn't here.
    give(&mut node, one, &[xs[0].clone(), xs[2].clone(), xs[3].clone(), on_y], 17_000);
    let _ = Agreement::tick(&mut node, HostTime(17_020 * MS), &Clock(60));
    let behind = |line: &[(ChainId, u64)], below: u64| -> Vec<(ChainId, u64, u64, u64, Frame)> {
        let all = Agreement::behind(&node, line, Frame(below)).into_iter();
        all.map(|b| (b.chain, b.first, b.have, b.last, b.from)).collect()
    };
    let (cx, cy) = (x.chain(), y.chain());
    let sorted = |mut v: Vec<(ChainId, u64, u64, u64, Frame)>| {
        v.sort();
        v
    };
    let whole = vec![(cx, 1, 1, 4, Frame(260)), (cy, 1, 1, 1, Frame(900))];
    assert_eq!(sorted(behind(&[], 1_000)), sorted(whole));
    assert_eq!(behind(&[], 900), vec![(cx, 1, 1, 4, Frame(260))], "Y's lies at 900");
    // Past the head, not here: at or above the head's stamp.
    assert_eq!(behind(&[(cx, 1), (cy, 1)], 1_000), vec![(cx, 2, 1, 4, Frame(260))]);
    // A world that has the missing one: the next is here, over the hole.
    assert_eq!(behind(&[(cx, 2), (cy, 1)], 1_000), vec![(cx, 3, 1, 4, Frame(280))]);
    assert!(behind(&[(cx, 2), (cy, 1)], 280).is_empty(), "its next comes at 280");
    assert!(behind(&[(cx, 4), (cy, 1)], 1_000).is_empty());
    // Receipts: nobody has said anything yet.
    assert!(!Agreement::vouched(&node, cx, one, 1, &Default::default()));
}

/// (Found by @world-chunks) Member 2 took a world, and member 1's work from its absence comes in below that world's frame, a
/// kick in it. What member 2 tells the others of that chain has the kick, and the frame its first action lies at. Red with
/// the kicks read from the fold, which takes in none below its base: a joiner that hears only of member 2 goes on counting the
/// kicked player.
#[test]
fn a_member_that_took_a_world_tells_of_the_kicks_below_it() {
    let mut s = Sim::with(3, 9604, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(super::own_chain::with_log).collect();
    s.partition = Some((1, 2_000, 6_000));
    s.run(3_000);
    let kick = super::remove::remove(&mut s, 1, 0, pe_seams::RemoveReason::Admin);
    s.run(5_800);
    let frame = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 30);
    let key = ChainKey { author: s.keys.key(1), chain: s.builders[1].chain() };
    let mut heads = super::admission::heads_below(&s, &[0, 2], frame);
    let has = s.nodes[0].linked_seq(&key);
    heads.push(pe_seams::ChainHead {
        chain: key.chain,
        author: key.author,
        seq: has,
        entry: s.submitted[1][has as usize - 1],
    });
    let line: Vec<(ChainId, u64)> = heads.iter().map(|h| (h.chain, h.seq)).collect();
    let table = Agreement::present_table(&s.nodes[0]);
    s.nodes[2].rebase_live(crate::JoinBase { frame, table, heads });
    s.run(7_500);
    let behind = Agreement::behind(&s.nodes[2], &line, frame);
    let of_it = behind.iter().find(|b| b.chain == key.chain).expect("member 1's chain is told of");
    assert_eq!((of_it.first, of_it.from <= s.submitted_at[1][has as usize]), (has + 1, true), "{:?}", of_it.from);
    assert_eq!(of_it.members.iter().map(|e| e.id()).collect::<Vec<_>>(), vec![kick]);
}
