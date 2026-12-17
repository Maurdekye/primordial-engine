use std::collections::BTreeSet;
use std::net::SocketAddr;

use bytes::Bytes;
use pe_seams::agree::LEAVE;
use pe_seams::entry::Class;
use pe_seams::gov::{Admit, ROLE_ADMIN, Remove, RemoveReason};
use pe_seams::ids::{Frame, MemberKey};
use pe_seams::membership::Membership;
use pe_seams::test_util::{EntryBuilder, TestKeys};

use super::*;

fn key(n: u8) -> PeerId {
    MemberKey([n; 32])
}

fn addr(k: &PeerId) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, k.0[0]], 4433))
}

fn set(keys: &[PeerId]) -> BTreeSet<PeerId> {
    keys.iter().copied().collect()
}

/// Links as a test holds them: `linked` keys, every key at [`addr`].
fn view(linked: &BTreeSet<PeerId>) -> impl Fn(&PeerId) -> LinkView + '_ {
    move |k| LinkView { linked: linked.contains(k), addrs: vec![addr(k)] }
}

const ME: u8 = 1;

#[test]
fn a_key_that_leaves_is_closed_with_the_removed_refusal_and_refused_until_it_is_back() {
    let mut p = Presence::default();
    let linked = set(&[key(2), key(3)]);
    assert_eq!(p.update(key(ME), &set(&[key(ME), key(2), key(3)]), view(&linked)), vec![], "a first list: links exist");
    let acts = p.update(key(ME), &set(&[key(ME), key(3)]), view(&linked));
    assert_eq!(acts, vec![LinkAction::Close { peer: key(2), refusal: Refusal::removed() }]);
    assert!(Refusal::removed().is_removed());
    assert_eq!(p.refusal(&key(2), Handshake::Session), Some(Refusal::removed()));
    assert!(p.is_removed(&key(2)) && !p.is_removed(&key(3)));
    assert_eq!(p.refusal(&key(3), Handshake::Session), None, "a member");
    assert_eq!(p.members(), &set(&[key(3)]), "my own key is never on it");
}

#[test]
fn a_removed_key_back_on_the_list_is_dialled_at_once_from_its_last_addresses() {
    let mut p = Presence::default();
    let mut linked = set(&[key(2)]);
    p.update(key(ME), &set(&[key(2)]), view(&linked));
    p.update(key(ME), &set(&[]), view(&linked));
    linked.clear();
    // Its addresses are the ones kept at removal, whatever the caller now knows.
    let acts = p.update(key(ME), &set(&[key(2)]), |_| LinkView { linked: false, addrs: vec![] });
    assert_eq!(acts, vec![LinkAction::Dial { peer: key(2), addrs: vec![addr(&key(2))] }]);
    assert_eq!(p.refusal(&key(2), Handshake::Session), None);
    // Already linked when it comes back (its own dial reached me first): nothing more.
    p.update(key(ME), &set(&[]), view(&set(&[key(2)])));
    assert_eq!(p.update(key(ME), &set(&[key(2)]), view(&set(&[key(2)]))), vec![]);
}

/// @engine-architect's pin: a key that leaves and comes back within one batch (between two updates) was never
/// removed. No close; a dial only if nothing links it, and no backoff either way.
#[test]
fn a_key_that_leaves_and_comes_back_within_one_batch_is_not_closed() {
    let mut p = Presence::default();
    p.update(key(ME), &set(&[key(2)]), view(&set(&[key(2)])));
    assert_eq!(p.update(key(ME), &set(&[key(2)]), view(&set(&[key(2)]))), vec![], "linked: left alone");
    assert_eq!(
        p.update(key(ME), &set(&[key(2)]), view(&set(&[]))),
        vec![LinkAction::Dial { peer: key(2), addrs: vec![addr(&key(2))] }],
        "unlinked, with no redial: dialled"
    );
    assert_eq!(p.refusal(&key(2), Handshake::Session), None);
}

/// @engine-architect's pin: a key never on the list, and not on it now, is today's join rule's: neither refused nor
/// dialled. A key new to the list isn't dialled either: it joins.
#[test]
fn a_key_never_on_the_list_is_neither_refused_nor_dialled() {
    let mut p = Presence::default();
    p.update(key(ME), &set(&[key(2)]), view(&set(&[key(2)])));
    assert_eq!(p.refusal(&key(9), Handshake::Session), None);
    assert!(!p.is_removed(&key(9)));
    assert_eq!(p.update(key(ME), &set(&[key(2), key(9)]), view(&set(&[key(2)]))), vec![], "a joiner isn't dialled");
}

/// @engine-architect's Medium: removal is not a ban. A key removed by its Leave, or by a kick, that asks to join
/// again (an invite's token) gets the join rule's answer, not `removed`; its session handshakes stay refused until
/// its new `Admit` puts it back on the list.
#[test]
fn a_key_removed_by_leave_or_kick_that_asks_to_join_goes_to_the_join_rule() {
    let keys = TestKeys::new(2, 3);
    let me = keys.key(0);
    let mut fold = Membership::at(Frame(0), [(keys.key(0), ADMIN), (keys.key(1), PLAIN), (keys.key(2), PLAIN)]);
    let present = |m: &Membership| -> BTreeSet<PeerId> { m.table_at(Frame(41)).into_keys().collect() };
    let mut p = Presence::default();
    let all = set(&[keys.key(1), keys.key(2)]);
    p.update(me, &present(&fold), view(&all));
    let mut b1 = EntryBuilder::new(&keys, 1);
    let mut b0 = EntryBuilder::new(&keys, 0);
    fold.insert(&b1.next(Class::Protocol, Frame(5), Bytes::from_static(LEAVE)));
    fold.insert(&b0.next(Class::Protocol, Frame(6), Remove { key: keys.key(2), reason: RemoveReason::Admin }.encode()));
    let acts = p.update(me, &present(&fold), view(&all));
    assert_eq!(acts.len(), 2, "both closed: {acts:?}");
    let join = Hello { token: b"an invite id".to_vec(), ..hello() };
    let mesh = Hello { token: Vec::new(), ..hello() };
    assert_eq!(Handshake::of(&join), Handshake::Join);
    assert_eq!(Handshake::of(&mesh), Handshake::Session);
    for (k, how) in [(keys.key(1), "left"), (keys.key(2), "kicked")] {
        assert_eq!(p.refusal(&k, Handshake::of(&join)), None, "{how}: a join is the join rule's");
        assert_eq!(p.refusal(&k, Handshake::of(&mesh)), Some(Refusal::removed()), "{how}: a session link is refused");
    }
    // The join rule admits them again: back on the list, no longer refused; the join's own link covers them.
    fold.insert(&b0.next(Class::Protocol, Frame(9), Admit::new(keys.key(1), PLAIN).encode()));
    fold.insert(&b0.next(Class::Protocol, Frame(9), Admit::new(keys.key(2), PLAIN).encode()));
    assert_eq!(p.update(me, &present(&fold), view(&all)), vec![], "linked by their joins");
    for k in [keys.key(1), keys.key(2)] {
        assert_eq!(p.refusal(&k, Handshake::Session), None);
    }
}

fn hello() -> Hello {
    Hello {
        protocol: 1,
        build: Vec::new(),
        selftest: [0; 32],
        selftest_unix_s: 0,
        line: [0; 32],
        token: Vec::new(),
        addrs: Vec::new(),
        clock_ready: false,
        tag: [0; 4],
        meant: [0; 4],
    }
}

const ADMIN: u32 = ROLE_ADMIN | 1;
const PLAIN: u32 = 1;

/// Against F4b's fold (pe-seams `Membership`): over shuffled arrivals of a stream of admits, leaves, kicks and
/// departures by five keys, the present set after each arrival feeds [`Presence::update`], and the test applies its
/// actions to a set of links, letting each newcomer join by the join rule. After every arrival the links are exactly
/// the present set, and a key is refused exactly when it was on the list once and isn't now.
#[test]
fn the_links_follow_the_fold_s_present_set_over_shuffled_streams() {
    let keys = TestKeys::new(3, 5);
    let me = keys.key(0);
    let mut builders: Vec<EntryBuilder> = (0..5).map(|i| EntryBuilder::new(&keys, i)).collect();
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let mut stream = Vec::new();
    for _ in 0..60 {
        let author = rnd(5) as usize;
        let target = keys.key(rnd(5) as usize);
        let payload = match rnd(5) {
            0 => Bytes::from_static(LEAVE),
            1 => Admit::new(target, if rnd(2) == 0 { ADMIN } else { PLAIN }).encode(),
            2 => Remove { key: target, reason: RemoveReason::Admin }.encode(),
            3 => Remove { key: target, reason: RemoveReason::Departed }.encode(),
            _ => Bytes::from_static(b"not a membership entry"),
        };
        stream.push(builders[author].next(Class::Protocol, Frame(rnd(40)), payload));
    }
    let present = |m: &Membership| -> BTreeSet<PeerId> { m.table_at(Frame(41)).into_keys().collect() };
    let mut moved = 0usize;
    for _ in 0..50 {
        let mut order = stream.clone();
        for i in (1..order.len()).rev() {
            order.swap(i, rnd(i as u64 + 1) as usize);
        }
        let mut fold = Membership::at(Frame(0), [(keys.key(0), ADMIN), (keys.key(1), ADMIN), (keys.key(2), PLAIN)]);
        let mut p = Presence::default();
        let mut links: BTreeSet<PeerId> = present(&fold).into_iter().filter(|k| *k != me).collect();
        let mut ever: BTreeSet<PeerId> = links.clone();
        assert_eq!(p.update(me, &present(&fold), view(&links)), vec![]);
        for e in &order {
            fold.insert(e);
            let now = present(&fold);
            for a in p.update(me, &now, view(&links)) {
                moved += 1;
                match a {
                    LinkAction::Close { peer, refusal } => {
                        assert!(refusal.is_removed());
                        assert!(links.remove(&peer), "a close of a key with a link");
                    }
                    LinkAction::Dial { peer, addrs } => {
                        assert_eq!(addrs, vec![addr(&peer)]);
                        assert!(links.insert(peer), "a dial of a key with no link");
                    }
                }
            }
            // Newcomers join by the join rule.
            for k in now.iter().filter(|k| **k != me && !ever.contains(k)) {
                links.insert(*k);
            }
            ever.extend(now.iter().copied().filter(|k| *k != me));
            let want: BTreeSet<PeerId> = now.iter().copied().filter(|k| *k != me).collect();
            assert_eq!(links, want, "the links are the present set");
            for k in (0..5).map(|i| keys.key(i)).filter(|k| *k != me) {
                let gone = ever.contains(&k) && !now.contains(&k);
                assert_eq!(p.refusal(&k, Handshake::Session).is_some(), gone, "refused exactly when removed");
                assert_eq!(p.refusal(&k, Handshake::Join), None, "a join goes to the join rule");
            }
        }
    }
    assert!(moved > 0, "the streams close and dial links");
}

/// (The split-on-proof item) A key the session split from is refused for every handshake, a join's included, is
/// never dialled, and stays so when it leaves the list or is named on it again: unlike a removal, the way back is a
/// new session.
#[test]
fn a_split_key_is_refused_for_every_handshake_and_never_dialled() {
    let mut p = Presence::default();
    let linked = set(&[key(2)]);
    assert_eq!(p.update(key(ME), &set(&[key(ME), key(2)]), view(&linked)), vec![]);
    assert!(p.split(key(2)) && !p.split(key(2)), "new once");
    for ask in [Handshake::Session, Handshake::Join] {
        assert_eq!(p.refusal(&key(2), ask), Some(Refusal::split()), "{ask:?}");
    }
    assert!(p.is_split(&key(2)) && p.is_removed(&key(2)), "nothing dials it");
    let none = set(&[]);
    assert_eq!(p.update(key(ME), &set(&[key(ME)]), view(&none)), vec![], "its links are closed already");
    assert_eq!(p.update(key(ME), &set(&[key(ME), key(2)]), view(&none)), vec![], "named again: no dial");
    assert_eq!(p.refusal(&key(2), Handshake::Join), Some(Refusal::split()));
    assert_eq!(CloseCode::from_u64(10), Some(CloseCode::Split));
}
