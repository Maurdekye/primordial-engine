//! M2 F5 piece B (design note 6.1 step 2): a member passes on the signed head announcements it holds, so a joiner,
//! which isn't a member and gets none itself, can pick its donor ([`crate::donor`]).

use super::*;

/// Member 0 of 3 holds every member's latest announcement, each as its author signed it, and its own, signed now.
/// Member 2 goes mute from 2 s to 5 s: member 0 still holds its last announcement from before, with a lower
/// next-stamp frame than the others', so a joiner that dials member 0 at 4 s tries member 2 last.
#[test]
fn a_member_passes_on_the_signed_announcements_a_joiner_picks_its_donor_by() {
    let mut s = Sim::with(3, 2511, |_| {});
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    s.mute = Some((2, 2_000, 5_000));
    s.run(4_000);
    let line = Agreement::line(&s.nodes[0]);
    let all: Vec<MemberKey> = (0..3).map(|i| s.keys.key(i)).collect();
    let anns = s.nodes[0].announcements();
    let mut authors: Vec<MemberKey> = anns.iter().map(|h| h.author).collect();
    authors.sort();
    assert_eq!(authors, s.keys.sorted_keys(), "one announcement per member");
    for h in &anns {
        let ok = pe_seams::Verifier::verify(&s.keys, &h.author, &crate::codec::heads_signing_bytes(line, h), &h.sig);
        assert!(ok, "{:?}'s announcement as signed", h.author);
    }
    let own = anns.iter().find(|h| h.author == s.keys.key(0)).unwrap();
    assert_eq!(own.next, s.nodes[0].own_next(), "member 0's own, signed now");
    let next_of = |i: usize| anns.iter().find(|h| h.author == s.keys.key(i)).unwrap().next;
    let p = present_frame(&s);
    eprintln!("present {p}; next-stamp frames {:?}", (0..3).map(next_of).collect::<Vec<_>>());
    assert!(next_of(2) + 60 <= next_of(1).min(next_of(0)), "the mute member's is the oldest");
    let order = crate::donor::donors(line, &all, s.keys.key(0), &anns, &s.keys, Frame(p + 60));
    assert_eq!(order.len(), 3);
    assert_eq!(order[2], s.keys.key(2), "the mute member last: {order:?}");
}
