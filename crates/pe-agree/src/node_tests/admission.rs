//! v0.1.3 part 2, P2-2: admission never drops or refuses an entry its author signed (design note 5; the user's hard
//! condition 1a). Rows for each path that dropped or refused one, and for the transport's message limit.

use super::*;
use pe_seams::agree::SubmitError;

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
