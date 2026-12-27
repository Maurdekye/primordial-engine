//! What members tell each other of things that come near them, on its way through the node (regions, step 3).

use std::sync::Arc;

use super::*;
use crate::codec::{Pair, Part, Wire, encode};
use pe_seams::acting::{ActAt, ActPlaces, ActsOf, ActsThere, AskActs};
use pe_seams::statement::Lack;
use pe_seams::told::{AboutActs, Carries, Heard, MAX_SOUGHT, MAX_STATE, Said, Seen, State, Told, state_hash};
use pe_seams::{CellKey, ChainId, FaultKind, ObjectId};

fn sim(n: u32, seed: u64) -> Sim {
    let mut s = Sim::with(n, seed, |c| c.state_every = 18);
    s.run(1_000);
    s
}

fn state(n: u8, bytes: usize) -> Arc<[u8]> {
    vec![n; bytes].into()
}

fn thing(n: u8, bytes: usize, sent: bool) -> Told {
    let state = state(n, bytes);
    let said = Some(Said { hash: state_hash(&state), open: false, large: state.len() > MAX_STATE });
    Told {
        at: Frame(100 + u64::from(n)),
        what: ObjectId::from_u128(n.into()),
        said,
        state: sent.then_some(state),
        leap: None,
        apart: false,
    }
}

/// What `i` heard from each teller, put together.
fn told(s: &mut Sim, i: usize) -> Vec<(usize, Option<Frame>, Vec<Told>)> {
    let mut out: Vec<(usize, Option<Frame>, Vec<Told>)> = Vec::new();
    for h in s.nodes[i].take_heard() {
        let Heard::Told { teller, anew, told } = h else { panic!("{h:?}") };
        let who = (0..s.nodes.len()).find(|&j| s.keys.key(j) == teller).expect("one of them");
        match out.last_mut().filter(|(w, ..)| *w == who && anew.is_none()) {
            Some((.., all)) => all.extend(told),
            None => out.push((who, anew, told)),
        }
    }
    out
}

/// It arrives whole and only where it is for, in pieces if it is much. What was only named can be asked for.
#[test]
fn what_is_told_arrives_and_a_state_that_was_only_named_is_asked_for() {
    let mut s = sim(3, 41);
    let (one, two) = (s.keys.key(1), s.keys.key(2));
    let some = vec![thing(1, 900, true), thing(2, 40, false), Told { said: None, state: None, ..thing(3, 1, false) }];
    s.nodes[0].tell(one, None, some.clone());
    s.run(1_500);
    assert_eq!(told(&mut s, 1), [(0, None, some)]);
    assert!(told(&mut s, 2).is_empty() && told(&mut s, 1).is_empty());

    let hash = state_hash(&state(2, 40));
    s.nodes[1].ask_states(s.keys.key(0), &[hash]);
    s.run(2_000);
    assert_eq!(s.nodes[0].take_heard(), [Heard::Asked { by: one, hashes: vec![hash] }]);
    let found = State { at: Frame(102), what: ObjectId::from_u128(2), bytes: state(2, 40) };
    s.nodes[0].send_states(one, vec![found.clone()]);
    s.run(2_500);
    assert_eq!(s.nodes[1].take_heard(), [Heard::States(vec![found])]);

    // Four hundred groups of 1 KB, all of what is told from there on: they count together, once all pieces are there.
    let many: Vec<Told> = (0..400u32).map(|n| Told { at: Frame(n.into()), ..thing(n as u8, 1_000, true) }).collect();
    s.nodes[0].tell(two, Some(Frame(7)), many.clone());
    s.nodes[0].tell(two, Some(Frame(9)), vec![]);
    s.run(3_500);
    let heard = s.nodes[2].take_heard();
    assert_eq!(heard.len(), 2);
    let anew: Vec<Frame> =
        heard.iter().filter_map(|h| if let Heard::Told { anew, .. } = h { *anew } else { None }).collect();
    assert!(anew.len() == 2 && anew.contains(&Frame(7)) && anew.contains(&Frame(9)), "{anew:?}");
    let mut all: Vec<Told> =
        heard.into_iter().flat_map(|h| if let Heard::Told { told, .. } = h { told } else { vec![] }).collect();
    all.sort_by_key(|t| t.at);
    assert_eq!(all, many);
}

/// What is told anew takes the place of all from that frame on, so it counts only once all parts are there, whatever comes first: else what the later parts name would be taken back, and put in again (case 44,
/// `l44-753c`: all since then was stepped again for that, without end). What was told by itself meanwhile is newer and stays. No part counts twice. Red with each part counted as it comes, and with what came meanwhile
/// left out.
#[test]
fn what_is_told_anew_counts_once_all_parts_are_there() {
    let mut s = sim(2, 47);
    let (zero, one) = (s.keys.key(0), s.keys.key(1));
    let part = |id, nr, told: &[Told]| {
        let part = Some(Part { id, nr, of: 3 });
        encode(&Wire::Told { teller: zero, to: one, anew: Some(Frame(101)), part, told: told.to_vec() })
    };
    let word = |n: u8, state: u8| Told { at: Frame(100 + u64::from(n)), ..thing(state, 10, false) };
    let word = |n: u8, state: u8| Told { what: ObjectId::from_u128(n.into()), ..word(n, state) };
    let come = |s: &mut Sim, bytes: &[u8]| {
        let at = HostTime(s.now);
        assert_eq!(s.nodes[1].receive(zero, Lane::Protocol, bytes, at), Ok(()));
        told(s, 1)
    };
    // One of an earlier time never gets whole.
    assert_eq!(come(&mut s, &part(8, 1, &[word(4, 40)])), []);
    assert_eq!(come(&mut s, &part(9, 2, &[word(5, 50)])), []);
    let new = [word(2, 21), word(6, 60)];
    let by_itself = Wire::Told { teller: zero, to: one, anew: None, part: None, told: new.to_vec() };
    assert_eq!(come(&mut s, &encode(&by_itself)), [(0, None, new.to_vec())], "that counts at once");
    assert_eq!(come(&mut s, &part(9, 0, &[word(1, 10), word(2, 20)])), []);
    assert_eq!(come(&mut s, &part(9, 0, &[word(1, 10), word(2, 20)])), [], "a second time");
    let all = vec![word(1, 10), word(2, 21), word(3, 30), word(5, 50), word(6, 60)];
    assert_eq!(come(&mut s, &part(9, 1, &[word(3, 30)])), [(0, Some(Frame(101)), all)]);
    for (id, nr) in [(9, 1), (9, 2), (8, 0), (8, 2)] {
        assert_eq!(come(&mut s, &part(id, nr, &[word(7, 70)])), [], "{id} {nr}");
    }
}

/// A question where things are goes to one member and comes back with their name, in pieces if it is long. Whoever can't be
/// reached isn't among those to ask.
#[test]
fn where_things_are_is_asked_and_answered() {
    let mut s = sim(3, 45);
    let (zero, one, two) = (s.keys.key(0), s.keys.key(1), s.keys.key(2));
    let ids: Vec<ObjectId> = (1..=MAX_SOUGHT as u128 + 3).map(ObjectId::from_u128).collect();
    s.nodes[0].ask_where(one, &ids);
    s.run(1_500);
    let asked = s.nodes[1].take_heard();
    let of = |h: &Heard| if let Heard::Sought { by, ids } = h { (*by == zero).then_some(ids.len()) } else { None };
    let mut n: Vec<Option<usize>> = asked.iter().map(of).collect();
    n.sort_unstable();
    assert_eq!(n, [Some(3), Some(MAX_SOUGHT)]);
    let cell = pe_seams::CellKey { level: -5, c: [1, -2, 3] };
    let all = vec![(ids[0], Some(Seen { cell, at: Frame(9) })), (ids[1], None)];
    s.nodes[1].say_where(zero, all.clone());
    s.run(2_000);
    assert_eq!(s.nodes[0].take_heard(), [Heard::Seen { from: one, all }]);
    assert!(s.nodes[2].take_heard().is_empty());
    assert_eq!(s.nodes[0].reached(), [one, two].into());
    s.links_down = vec![(0, 1, 2_000, 60_000), (1, 0, 2_000, 60_000)];
    s.run(12_000);
    assert_eq!(s.nodes[0].reached(), [two].into());
}

/// A state no message can carry is only named.
#[test]
fn a_state_too_large_for_a_message_is_only_named() {
    let mut s = sim(2, 42);
    let large = thing(1, MAX_STATE + 1, true);
    s.nodes[0].tell(s.keys.key(1), None, vec![large.clone()]);
    s.run(1_500);
    assert_eq!(told(&mut s, 1), [(0, None, vec![Told { state: None, ..large }])]);
}

/// Between two who don't reach each other a third one passes it on, once it was asked to. Nobody else speaks for the teller.
#[test]
fn a_third_one_passes_on_what_is_told_over_a_dead_link() {
    let mut s = sim(3, 43);
    let (zero, one, two) = (s.keys.key(0), s.keys.key(1), s.keys.key(2));
    s.links_down = vec![(0, 1, 1_000, 60_000), (1, 0, 1_000, 60_000)];
    s.run(4_000);
    s.nodes[0].tell(one, None, vec![thing(1, 100, true)]);
    s.run(5_000);
    assert_eq!(told(&mut s, 1), [(0, None, vec![thing(1, 100, true)])]);
    assert!(told(&mut s, 2).is_empty(), "it only passed it on");
    // The third says something in the name of somebody whose link is fine.
    let at = HostTime(s.now);
    let false_one =
        encode(&Wire::Told { teller: one, to: two, anew: None, part: None, told: vec![thing(5, 10, true)] });
    assert_eq!(s.nodes[2].receive(zero, Lane::Protocol, &false_one, at), Ok(()));
    assert!(told(&mut s, 2).is_empty());
}

/// Where everybody has everything nobody tells anything: it is a fault.
#[test]
fn telling_is_a_fault_where_nobody_has_a_part() {
    let mut s = Sim::new(2, 44);
    s.run(1_000);
    let (zero, one, at) = (s.keys.key(0), s.keys.key(1), HostTime(s.now));
    let all = [
        Wire::Told { teller: zero, to: one, anew: None, part: None, told: vec![thing(1, 10, true)] },
        Wire::States(vec![]),
        Wire::FetchStates(vec![]),
        Wire::Sought(vec![]),
        Wire::Seen(vec![]),
        Wire::Counts(s.nodes[0].own_counts(Frame(1))),
        Wire::Numbered { author: zero, to: one, pair: Pair::default(), entries: vec![], named: vec![] },
        Wire::FetchNumbers { author: one, by: zero, pair: Pair::default(), ranges: vec![(1, 1)] },
        Wire::FetchActs(AskActs { nr: 0, from: Frame(0), to: Frame(9), places: ActPlaces::Both { wide: false } }),
        Wire::Acts(ActsThere { nr: 0, upto: Frame(9), acts: vec![] }),
    ];
    for w in all {
        let r = s.nodes[1].receive(zero, Lane::Protocol, &encode(&w), at);
        assert!(matches!(r, Err(ref f) if f.kind == FaultKind::Protocol), "{w:?}: {r:?}");
    }
    assert!(s.nodes[1].take_heard().is_empty() && s.nodes[1].take_about_acts().is_empty());
}

/// One asks another which entries act where both are, and gets the answer. What they lack of it they ask for by its place.
#[test]
fn which_actions_there_are_is_asked_and_answered() {
    let mut s = sim(2, 45);
    let (zero, one) = (s.keys.key(0), s.keys.key(1));
    let cell = CellKey { level: -5, c: [1, 0, -2] };
    let places = ActPlaces::In(vec![Lack { cell, within: true }]);
    let ask = AskActs { nr: 3, from: Frame(10), to: Frame(50), places };
    s.nodes[0].ask_acts(one, ask.clone());
    s.run(1_500);
    assert_eq!(s.nodes[1].take_about_acts(), [AboutActs::Asked { by: zero, ask }]);
    let chain = ChainId(Hash([7; 32]));
    let there =
        ActsThere { nr: 3, upto: Frame(40), acts: vec![ActsOf { author: one, chain, runs: vec![(3, 9), (12, 12)] }] };
    s.nodes[1].answer_acts(zero, there.clone());
    s.run(2_000);
    assert_eq!(s.nodes[0].take_about_acts(), [AboutActs::Answered { by: one, there }]);
    // Its own entries are here, and what nobody made isn't.
    let (key, seq, _) = s.nodes[0].own_entries()[0];
    let at = ActAt { author: key.author, chain: key.chain, seq };
    assert!(s.nodes[0].has_act(&at) && !s.nodes[0].has_act(&ActAt { chain, ..at }));
}
