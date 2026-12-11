//! (M2 F6) A served entry's back-stamped void (the v0.1.3 sliced final read-out rows went with the vote).

use super::*;

/// The publish's changed-frame test ((i-2)): an entry served pending, then void as back-stamped by its cut, isn't
/// final, so its frame's view drops it at the publish. Member 2 is idle; two entries of its chain are made by hand,
/// the second stamped below the first, and reach every member.
#[test]
fn a_served_entry_its_cut_voids_as_back_stamped_leaves_the_frames_view() {
    for seed in [2111u64, 2112] {
        let mut s = Sim::new(3, seed);
        s.per_frame[2] = None;
        s.every_ms[2] = 0;
        s.run(1_000);
        let p = s.clock.frame_at(HostTime(s.now)).unwrap();
        let first = s.builders[2].next(Class::Input, p, Bytes::from_static(b"first"));
        let back = s.builders[2].next(Class::Input, Frame(p.0 - 10), Bytes::from_static(b"back"));
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![first, back.clone()])));
        let from = s.keys.key(2);
        for i in 0..3 {
            let _ = s.nodes[i].receive(from, Lane::Action, &bytes, HostTime(s.now));
        }
        let (f, id) = (back.entry.stamp, back.id());
        let served = |s: &Sim, i: usize| s.nodes[i].entries_at(f).is_some_and(|v| v.iter().any(|e| e.id() == id));
        // (M2 F6) No cut judges it later: it is judged as it links, so it is void at once and never served.
        for i in 0..2 {
            assert_eq!(s.nodes[i].void_reason(&id), Some(VoidReason::BackStamped), "seed {seed}: member {i}");
            assert!(!served(&s, i), "seed {seed}: member {i} still serves the back-stamped entry at {f:?}");
        }
    }
}
