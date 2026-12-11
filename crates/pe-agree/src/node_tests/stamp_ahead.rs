//! (Stamp-ahead item, design note stamp-ahead-design-d2.md) An entry stamped more than `stamp_ahead_s` past this
//! member's present links in chain order as any entry does, but is held back: it takes no effect at its frame until
//! this member's present comes within `stamp_ahead_s` of its stamp. So a stamp near `u64::MAX` enters no arithmetic,
//! and a fast clock stays its owner's fault.

use super::*;

/// n = 4 (seed 571), 60 Hz. Member 3 is idle; node 0 is handed an entry of member 3's stamped 15 s past node 0's
/// present (beyond the 10 s default). It isn't in effect at its frame on arrival, nor 4 s later; once node 0's present
/// is within 10 s of its stamp, it is. Red before: it was in effect at its frame on arrival.
#[test]
fn an_entry_stamped_far_ahead_takes_effect_only_once_the_present_is_within_reach() {
    let mut s = Sim::new(4, 571);
    s.every_ms[3] = 0;
    s.run(1_000);
    let rate = u64::from(s.clock.0);
    let k3 = s.keys.key(3);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let stamp = Frame(present.0 + 15 * rate);
    let mut twin = s.builders[3].clone();
    let e = twin.next(Class::Input, stamp, Bytes::from(vec![9u8; 8]));
    let id = e.id();
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e])));
    s.nodes[0].receive(k3, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let in_effect = |s: &Sim| {
        pe_seams::EntrySource::entries_at(&s.nodes[0], stamp).is_some_and(|es| es.iter().any(|e| e.id() == id))
    };
    let t = s.now / MS;
    s.run(t + 100);
    assert!(!in_effect(&s), "in effect at its frame on arrival, 15 s ahead of the present");
    s.run(t + 4_000);
    assert!(!in_effect(&s), "in effect 11 s ahead of the present");
    s.run(t + 5_500);
    assert!(in_effect(&s), "not in effect once the present is within 10 s of its stamp");
}
