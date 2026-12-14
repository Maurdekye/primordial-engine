//! v0.1.3 part 2, P2-1 (design note 2.3 and 5; S2 v1.15, S3 v1.20): no entry is late. An entry stamped below the
//! final frame that no final cut includes yet is pending: it is applied at its stamp (`entries_at`), the change is
//! reported however deep it is (`take_changed_from`), and the first cut that passes it makes it final at its stamp.
//! Nothing is voided as `Late`, and `submit` never refuses `TooLate`. The history horizon comes from each present
//! chain's contiguous prefix.

use super::*;

/// The entries member `i`'s final log holds at frame `f`: what `entries_for_cut` answers for its final cut.
/// (M2 F6) Member `i`'s served entries at frame `f` (from memory, or the spill below what it keeps).
fn final_ids(s: &Sim, i: usize, f: Frame) -> Vec<EntryRef> {
    let n = &s.nodes[i];
    n.entries_at(f)
        .map(|v| v.to_vec())
        .or_else(|| n.entries_spilled(f))
        .unwrap_or_default()
        .iter()
        .map(|e| e.id())
        .collect()
}

/// Every entry `author` submitted with a stamp below `below` is in member `i`'s final log at its stamp. Returns how
/// many were checked.
fn assert_final_at_stamps(s: &Sim, i: usize, author: usize, below: Frame, what: &str) -> usize {
    let mut by_frame: BTreeMap<Frame, Vec<EntryRef>> = BTreeMap::new();
    let kept = s.nodes[i].kept_from();
    for (id, f) in s.submitted[author].iter().zip(&s.submitted_at[author]) {
        if *f < below && *f >= kept {
            by_frame.entry(*f).or_default().push(*id);
        }
    }
    let mut n = 0;
    for (f, ids) in by_frame {
        let fin = final_ids(s, i, f);
        for id in ids {
            assert!(fin.contains(&id), "{what}: member {i} lacks {author}'s entry {id:?} at its stamp {f:?}");
            n += 1;
        }
    }
    n
}

#[test]
fn a_late_author_is_applied_at_its_stamps_everywhere() {
    // Member 3 stamps its entries 60 frames (1 s) in the past, so a final cut's frame has passed each stamp before
    // any cut can include it. Under stamps alone each is final at its stamp, the same at every member.
    let mut s = Sim::new(4, 5);
    s.stamp_lag[3] = 60;
    s.behind[3] = 60;
    s.run(4_000);
    s.assert_same_final_log();
    for i in 0..4 {
        assert_eq!(s.voids(i), Vec::new(), "member {i} voided entries");
    }
    // `every_ms` members don't record stamps: look the entries up in member 0's final log.
    let low = (0..4).map(|i| s.final_frame(i)).min().unwrap();
    let fin: Vec<EntryRef> = (0..low.0).flat_map(|f| final_ids(&s, 0, Frame(f))).collect();
    let theirs = &s.submitted[3];
    assert!(theirs.len() > 40, "member 3 submitted only {}", theirs.len());
    let held = theirs.iter().filter(|e| fin.contains(e)).count();
    // Its last second's entries may still be above the lowest final frame or in flight.
    assert!(held + 60 >= theirs.len(), "only {held} of member 3's {} entries are final", theirs.len());
}

/// (The split-on-proof item) This member's settled frame (what "final" became) never passes its own next-stamp frame,
/// which its announcements count it from, so `submit` refuses an own entry stamped below the settled frame as
/// `BelowOwnStamp` (it would break the promise those announcements make), and signs one at the next-stamp frame. Before
/// the item this row signed an own entry 20 frames below the settled frame (P2-1, "accepted at submit"); an entry
/// below the settled frame now comes only from a promise-breaker, and is still applied at its stamp
/// (node_tests/hostile.rs, `a_contradicted_announcement_does_not_carry_h_past_the_hole`).
#[test]
fn an_own_entry_below_the_settled_frame_is_refused_as_below_own_stamp() {
    // Member 2 of 3 has signed nothing yet.
    let mut s = Sim::new(3, 7);
    s.every_ms[2] = 0;
    s.run(2_000);
    let ff = s.final_frame(2);
    let next = s.nodes[2].own_next();
    eprintln!("settled frame {ff:?}, own next-stamp frame {next:?}");
    assert!(ff.0 > 30, "settled frame {ff:?}");
    assert!(ff <= next, "the settled frame {ff:?} passed the own next-stamp frame {next:?}");
    let saved = s.builders[2].clone();
    let e = s.builders[2].next_unsigned(Class::Input, Frame(ff.0 - 20), Bytes::from_static(b"late"));
    assert_eq!(s.nodes[2].submit(e).err(), Some(pe_seams::agree::SubmitError::BelowOwnStamp));
    s.builders[2] = saved;
    let e = s.builders[2].next_unsigned(Class::Input, next, Bytes::from_static(b"next"));
    let signed = s.nodes[2].submit(e).expect("at the own next-stamp frame");
    s.run(4_000);
    s.assert_same_final_log();
    for i in 0..3 {
        assert!(final_ids(&s, i, next).contains(&signed.id()), "member {i}: not final at its stamp");
        assert_eq!(s.voids(i), Vec::new());
    }
}

/// n members at 120 Hz, two hands a frame and an edit every 10 frames each; member `n - 1` loses every message to or
/// from it in `dark` windows (ms). Returns the sim.
fn dark_run(n: u32, seed: u64, dark: &[(i64, i64)], loss: Option<i64>, run_ms: i64) -> Sim {
    let mut s = Sim::with(n, seed, |_| {});
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); n as usize];
    s.edit_every = vec![10; n as usize];
    let k = n as usize - 1;
    s.loss = loss.map(|l| (k, l));
    for &(a, b) in dark {
        s.run(a);
        s.partition = Some((k, a, b));
    }
    s.run(run_ms);
    s
}

#[test]
fn a_dark_members_backlog_is_final_at_its_stamps_after_repeated_unfilled_waits() {
    // The window the coordinator named for the M2 landing (ruling (a)): member 2 of 3 is dark three times for 6 s, so
    // the others' waits for its claimed backlog run out unfilled and are halved, and cuts pass its stamps before its
    // entries arrive. Before P2-1 these end void as `Late`; now each is final at its stamp at every member.
    // With 20 % loss on member 2's links as well, every member fills its holes in the others' chains one entry per
    // round trip, walking back from the head, so after a dark window catch-up takes far longer than the run [V, seed
    // 72: member 2 at final height 4 while the others passed 260, and the run past 50 minutes as its unfinal stretch
    // grew]. That case is part 2's hole fetch (P2-3, a range per hole), and its red.
    for seed in [71, 72] {
        let s = dark_run(3, seed, &[(3_000, 9_000), (12_000, 18_000), (21_000, 27_000)], None, 45_000);
        // (M2 F6) No cut passes anything: the backlog is served at its stamps once it arrives, the same everywhere.
        let low = (0..3).map(|i| s.final_frame(i)).min().unwrap();
        eprintln!("seed {seed}: lowest settled frame {low:?}");
        for i in 0..3 {
            assert_eq!(s.voids(i), Vec::new(), "seed {seed}: member {i} voided entries");
        }
        s.assert_same_final_log();
        // Its entries stamped up to 3 s before the end are final everywhere (the last 3 s may still be on their way).
        let below = Frame(low.0.min(120 * 42));
        let n = (0..3).map(|i| assert_final_at_stamps(&s, i, 2, below, &format!("seed {seed}"))).min().unwrap();
        assert!(n > 5_000, "seed {seed}: only {n} of member 2's entries checked");
    }
}

#[test]
fn a_late_arrival_is_served_at_its_stamp_and_reported_below_the_final_frame() {
    // Member 2 of 3 is dark from 1 s to 3 s: members 0 and 1 go on finalizing. When it returns, its entries from the
    // dark window reach member 0 stamped below member 0's final frame: they are in `entries_at` at their stamps at
    // once (pending), and the change is reported there.
    let mut s = Sim::new(3, 9);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    s.run(1_000);
    s.partition = Some((2, 1_000, 3_000));
    s.run(3_000);
    // (M2 F6) While member 2 is dark the settled frame stands still at members 0 and 1 (it holds h): its entries then
    // arrive below what they have served, at the present they reached.
    let ff = s.clock.frame_at(HostTime(s.now)).unwrap();
    assert!(ff.0 > 120, "members 0 and 1 go on while 2 is dark: present {ff:?}");
    let _ = s.nodes[0].take_changed_from();
    let dark: Vec<(EntryRef, Frame)> = s.submitted[2]
        .iter()
        .zip(&s.submitted_at[2])
        .filter(|(_, f)| f.0 >= 70 && f.0 < 170)
        .map(|(e, f)| (*e, *f))
        .collect();
    assert!(dark.len() > 50);
    let lowest = dark.iter().map(|d| d.1).min().unwrap();
    let mut changed: Option<Frame> = None;
    let mut served_at = None;
    for _ in 0..100 {
        s.run(s.now / MS + 10);
        if let Some(c) = s.nodes[0].take_changed_from() {
            changed = Some(changed.map_or(c, |x| x.min(c)));
        }
        let (e, f) = dark[0];
        if s.nodes[0].entries_at(f).is_some_and(|v| v.iter().any(|x| x.id() == e)) {
            served_at = Some(s.now / MS);
            break;
        }
    }
    let at = served_at.expect("member 2's first dark entry never reached member 0's entries_at");
    let c = changed.expect("no change reported");
    assert!(c <= lowest, "change reported from {c:?}, above the dark entry's stamp {lowest:?}");
    assert!(c < ff, "change {c:?} should be below the present {ff:?} at the return");
    eprintln!("served at {at} ms; change from {c:?}; final frame then {ff:?}");
    s.run(8_000);
    s.assert_same_final_log();
    for i in 0..3 {
        assert_eq!(s.voids(i), Vec::new(), "member {i} voided entries");
        assert_final_at_stamps(&s, i, 2, Frame(170), "after the return");
    }
}

#[test]
fn the_horizon_is_the_lowest_contiguous_prefix_and_never_goes_back() {
    let mut s = Sim::new(3, 13);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    // No chain has an entry yet: each member counts from the line's first frame (@fable-reviewer's Low on 67e61e31b,
    // which found `None` here, so the replica ran no re-runs while a member never input).
    assert_eq!(s.nodes[0].horizon(), Some(Frame(0)), "no chain has an entry yet");
    s.run(1_000);
    let h1 = s.nodes[0].horizon().expect("every present chain has entries");
    // Below every author's highest linked stamp (about 60 here), and not far below.
    assert!(h1.0 > 30 && h1.0 <= 60, "horizon {h1:?} at 1 s");
    // Member 2 dark: its chain's prefix at member 0 stops, so the horizon stops with it.
    s.partition = Some((2, 1_000, 3_000));
    s.run(2_900);
    let h2 = s.nodes[0].horizon().unwrap();
    assert!(h2 >= h1, "the horizon went back: {h1:?} -> {h2:?}");
    assert!(h2.0 <= 66, "the horizon passed member 2's hole: {h2:?}");
    // It comes back: the hole is filled, and the horizon moves on.
    s.run(6_000);
    let h3 = s.nodes[0].horizon().unwrap();
    assert!(h3.0 > 300, "horizon {h3:?} after member 2's return");
}

/// Give every member of `s` a spill on an in-memory file system (P2-8).
pub(super) fn spill_all(s: &mut Sim) {
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes
        .into_iter()
        .map(|n| {
            let spill = crate::spill::Spill::create(
                crate::store::SimFs::new(),
                std::path::Path::new("spill"),
                crate::spill::DEFAULT_CAP_BYTES,
            )
            .unwrap();
            n.with_spill(Box::new(spill))
        })
        .collect();
}

#[test]
fn frames_trimmed_from_memory_read_back_from_the_spill_as_they_were_served() {
    // P2-8: with keep_s 2 s, frames older than that leave memory; the spill gives back the same set and order.
    let mut s = Sim::with(3, 1801, |c| c.keep_s = 2.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_all(&mut s);
    s.run(2_500);
    let ids = |v: &[pe_seams::SignedEntry]| v.iter().map(|e| e.id()).collect::<Vec<_>>();
    let before: Vec<(Frame, Vec<EntryRef>)> =
        (30..90).map(|f| (Frame(f), ids(s.nodes[0].entries_at(Frame(f)).expect("kept at 2.5 s")))).collect();
    assert!(before.iter().map(|(_, v)| v.len()).sum::<usize>() > 100);
    s.run(7_000);
    let kept = s.nodes[0].kept_from();
    assert!(kept.0 > 90, "frames 30-90 still kept from {kept:?}");
    for (f, want) in before {
        assert_eq!(s.nodes[0].entries_at(f), None, "frame {f:?} still in memory");
        let got = s.nodes[0].entries_spilled(f).map(|v| ids(&v));
        assert_eq!(got, Some(want), "frame {f:?} from the spill");
    }
    assert_eq!(s.nodes[0].entries_spilled(kept), None, "at kept_from, entries_at answers");
    assert_eq!(s.nodes[0].stats().spill_misses, 0);
    // Without a spill, a frame below kept_from has nothing to give: counted, so the app tells the player (P2-8).
    let mut bare = Sim::with(3, 1803, |c| c.keep_s = 1.0);
    bare.run(3_000);
    assert!(bare.nodes[0].kept_from().0 > 10);
    assert_eq!(bare.nodes[0].entries_spilled(Frame(10)), None);
    assert_eq!(bare.nodes[0].stats().spill_misses, 1);
    assert_eq!(s.nodes[0].spill_state().map(|(_, broken)| broken), Some(false));
}

#[test]
fn a_dark_members_entries_final_below_kept_from_are_served_from_the_spill() {
    // P2-8, the case @fable-reviewer's M1 found: member 2 dark for 4 s, playing on, with keep_s 1 s. Its entries reach
    // the others stamped below what they keep in memory and become final there: before the spill, nobody could serve
    // them. Now each is in its frame's entries_spilled at every member, and the frame isn't served from memory.
    let mut s = Sim::with(3, 1802, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_all(&mut s);
    s.run(1_000);
    s.partition = Some((2, 1_000, 5_000));
    s.run(9_000);
    let dark: Vec<(EntryRef, Frame)> = s.submitted[2]
        .iter()
        .zip(&s.submitted_at[2])
        .filter(|(_, f)| f.0 >= 70 && f.0 < 230)
        .map(|(e, f)| (*e, *f))
        .collect();
    assert!(dark.len() > 100);
    for i in 0..2 {
        assert!(s.nodes[i].kept_from().0 > 300, "member {i} still keeps the dark frames in memory");
        for (e, f) in &dark {
            assert_eq!(s.nodes[i].entries_at(*f), None);
            let got = s.nodes[i].entries_spilled(*f).expect("frame not covered by the spill");
            assert!(got.iter().any(|x| x.id() == *e), "member {i}: member 2's entry at {f:?} isn't in the spill");
        }
    }
    for i in 0..3 {
        assert_eq!(s.voids(i), Vec::new(), "member {i} voided entries");
    }
}

#[test]
fn after_a_dark_window_on_a_lossy_link_the_holes_fill_fast_enough_to_catch_up() {
    // v0.1.3 P2-3: member 2 of 3 is dark from 2 s to 5 s, and loses 20 % of everything to or from it throughout. The
    // range refetch asked only a chain's lowest hole per round, so its scattered one- and two-entry holes filled one
    // per round trip: 35-60 entries a second against the 250 a second each author makes, and member 2 never caught
    // up [V: final frame 24-48 at 10 s against the others' 1,056-1,068]. Asking every hole in a round, it catches up.
    // (M2 F6) Seed 73 too: without asking the author's holes again when it is back, a hole both others lost held
    // their h at frame 229 to the end [V], its asks backed off to 8 s apart and the author's answers lost.
    for seed in [71u64, 72, 73] {
        // At 16 s: since v0.1.3 P2-2 member 2 signs every frame's hands while dark (no backlog gate), so it brings
        // about twice the backlog back; seed 71 caught up by 12 s and seed 72 was still 1.4 s behind then [V], against
        // 10 s for both before.
        let s = dark_run(3, seed, &[(2_000, 5_000)], Some(200), 16_000);
        let fin: Vec<Frame> = (0..3).map(|i| s.final_frame(i)).collect();
        eprintln!("seed {seed}: final frames at 16 s {fin:?}");
        assert!(fin.iter().all(|f| f.0 >= 120 * 14), "seed {seed}: a member's finality didn't catch up: {fin:?}");
        assert_eq!((0..3).map(|i| s.voids(i).len()).sum::<usize>(), 0, "seed {seed}: voids");
    }
}

/// P2-3 (design note 2.3): member 2 of 3 stops making entries at 1 s but stays connected. Its chain is held through
/// its head everywhere, and its announcements name that head with its next-stamp frame (its replica's stepped frame),
/// so the others' horizon follows the present instead of staying at member 2's last stamp.
#[test]
fn an_idle_authors_announcements_let_the_horizon_pass_its_last_stamp() {
    let mut s = Sim::with(3, 1901, |_| {});
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    s.run(1_000);
    s.per_frame[2] = None;
    s.every_ms[2] = 0;
    let last = *s.submitted_at[2].last().expect("member 2 made entries");
    s.run(4_000);
    let p = present_frame(&s);
    for i in 0..3 {
        let h = s.nodes[i].horizon().expect("a horizon");
        eprintln!("member {i}: horizon {h:?} at present {p}; member 2's last stamp {last:?}");
        assert!(h.0 + 40 >= p, "member {i}: horizon {h:?} at present {p}, member 2's last stamp {last:?}");
    }
}

/// P2-3 (design note 5, the lost tail): n = 4 with members 2 and 3 down from 2 s, so no cut is made (quorum 3). The
/// last 0.3 s of member 0's entries are lost on its link to member 1, and member 0 makes none after. Member 1 fetches
/// them within a second. A guard, not a red: the timeouts of a stalled view carry heads too, so without announcements
/// the tail filled by 3,300 ms here, against 3,200 ms with them [V, seed 1902].
#[test]
fn a_lost_tail_in_a_stall_is_fetched_once_its_author_announces_its_head() {
    let mut s = Sim::with(4, 1902, |_| {});
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)), Some((1, 0)), None, None];
    s.every_ms = vec![0; 4];
    s.down_from = vec![i64::MAX, i64::MAX, 2_000, 2_000];
    s.link_down = Some((0, 1, 2_700, 3_000));
    s.run(3_000);
    s.per_frame[0] = None;
    assert_eq!(s.submitted_at[0].last().map(|f| f.0 / 6), Some(30), "member 0 was making entries to the end");
    let tail: Vec<(EntryRef, Frame)> =
        s.submitted[0].iter().zip(&s.submitted_at[0]).filter(|(_, f)| f.0 >= 162).map(|(e, f)| (*e, *f)).collect();
    assert!(tail.len() >= 10, "{} entries in the tail", tail.len());
    let held = |s: &Sim| {
        tail.iter().filter(|(e, f)| s.nodes[1].entries_at(*f).is_some_and(|v| v.iter().any(|x| x.id() == *e))).count()
    };
    let mut filled_at = None;
    for t in (3_100..=6_000).step_by(100) {
        s.run(t);
        if filled_at.is_none() && held(&s) == tail.len() {
            filled_at = Some(t);
        }
    }
    eprintln!("member 1 holds {} of member 0's {} tail entries; all from {filled_at:?} ms", held(&s), tail.len());
    assert!(filled_at.is_some_and(|t| t <= 4_000), "the tail filled at {filled_at:?} ms (lost until 3,000 ms)");
}

/// P2-3 (@fable-reviewer and @engine-architect on e69000341): an honest author stamps a lead ahead of its present
/// (pe-app's stamp-ahead, up to 3 s), so its next-stamp frame sits that far past a receiver's present. Member 2 of 3
/// stamps 1.5 s ahead: no receiver faults it, and nobody's horizon passes its present plus the frame tolerance. Then
/// every member stamps 1.5 s ahead, so each one's own next-stamp frame no longer bounds its horizon and the tolerance
/// does: the horizon reaches the present plus the tolerance and no further.
#[test]
fn a_next_stamp_frame_a_lead_ahead_is_no_fault_and_counts_only_to_the_present() {
    for leads in [[0, 0, 90], [90, 90, 90]] {
        let (worst, faults, last) = lead_ahead_run(leads, |_| {});
        eprintln!("leads {leads:?}: horizon at most {worst} frames past the present; faults {faults:?}");
        assert!(faults.is_empty(), "leads {leads:?}: {faults:?}");
        assert!(worst <= LEAD_TOLERANCE, "leads {leads:?}: a horizon {worst} frames past the present");
        // Its entries still reach the others and are final at their stamps.
        assert!(last.0 > 60, "leads {leads:?}: final {last:?}");
    }
}

/// The control (`HorizonRuleOff`): with no frame tolerance, a member's horizon follows the others' leads past its
/// present when every member stamps 1.5 s ahead [V: 89 frames, against 6 with the rule].
#[cfg(feature = "mutants")]
#[test]
fn without_the_horizon_rule_a_horizon_follows_the_leads_past_the_present() {
    let (worst, _, _) = lead_ahead_run([90, 90, 90], |c| c.mutation = Some(crate::mutants::Mutation::HorizonRuleOff));
    eprintln!("HorizonRuleOff: horizon at most {worst} frames past the present");
    assert!(worst > LEAD_TOLERANCE, "the control didn't bite: a horizon at most {worst} frames past the present");
}

/// `frame_tolerance_s` (0.1 s) at 60 Hz, in frames.
const LEAD_TOLERANCE: i64 = 6;

/// n = 3 at 60 Hz (seed 1903), a hand a frame each, member `i` stamping `leads[i]` frames ahead of its present, for
/// 3 s; `f` adjusts every member's config. Returns the most any member's horizon passed the present (frames), the
/// faults raised, and member 0's final frame.
fn lead_ahead_run(leads: [u64; 3], f: impl Fn(&mut NodeConfig)) -> (i64, Vec<pe_seams::agree::Fault>, Frame) {
    let mut s = Sim::with(3, 1903, f);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    s.stamp_lead = leads.to_vec();
    let mut worst = 0i64;
    for t in (200..=3_000).step_by(100) {
        s.run(t);
        let p = present_frame(&s) as i64;
        for i in 0..3 {
            let h = s.nodes[i].horizon().expect("a horizon").0 as i64;
            worst = worst.max(h - p);
        }
    }
    let faults = (0..3)
        .flat_map(|i| {
            s.events[i].iter().filter_map(|e| if let AgreeEvent::Fault(f) = e { Some(f.clone()) } else { None })
        })
        .collect();
    (worst, faults, s.final_frame(0))
}

/// P2-3 (@fable-reviewer's M1 on 0abe2c891): an author that signs a wild announcement, its real chain at seq
/// `u64::MAX` and a next-stamp frame at the maximum, while gaps sit below on a lossy link. The frame counts only up
/// to the receiver's present plus the frame tolerance, the seq is asked for within the refetch's bounds, nothing
/// overflows (a debug build would panic), and the members lied to finalize as before.
#[test]
fn a_signed_wild_announcement_is_bounded_and_overflows_nothing() {
    let mut s = Sim::with(3, 1904, |_| {});
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    s.loss = Some((1, 150));
    s.run(1_500);
    let line = Agreement::line(&s.nodes[0]);
    let first = s.submitted[1][0];
    let at = s.submitted_at[1][0];
    let chain = (0..3)
        .find_map(|i| s.nodes[i].entries_at(at).and_then(|v| v.iter().find(|e| e.id() == first).map(|e| e.entry.chain)))
        .expect("member 1's first entry is held somewhere");
    let p = present_frame(&s);
    for (k, next) in [(0, u64::MAX), (1, p), (2, p + 1)] {
        let mut h = crate::codec::Heads {
            author: s.keys.key(1),
            next: Frame(next),
            chains: vec![pe_seams::ChainHead {
                chain,
                author: s.keys.key(1),
                seq: u64::MAX,
                entry: EntryRef(Hash([9; 32])),
            }],
            sig: pe_seams::Signature([0; 64]),
        };
        h.sig = pe_seams::Signer::sign(&s.keys.signer(1), &crate::codec::heads_signing_bytes(line, &h));
        let bytes = crate::codec::encode(&crate::codec::Wire::Heads(h));
        let to = if k == 2 { 2 } else { 0 };
        let r = Agreement::receive(
            &mut s.nodes[to],
            s.keys.key(1),
            Lane::Protocol,
            &bytes,
            HostTime(s.now + k * 200_000_000),
        );
        assert!(r.is_ok(), "announcement {k}: {r:?}");
    }
    s.run(4_500);
    // Finality goes on for the members that were lied to. The liar's own stalls [V, seed 1904: final height 9 at
    // frame 84 against 216 at a present of 270; without the announcements all three are within the cut lag]: it is
    // asked for seqs it never made, within the refetch's bounds. Not looked into further: only a member that signs a
    // false head meets it.
    eprintln!("finals {:?} at present {}", (0..3).map(|i| s.final_frame(i)).collect::<Vec<_>>(), present_frame(&s));
    for i in [0, 2] {
        assert!(s.final_frame(i).0 + 120 >= present_frame(&s), "member {i} final {:?}", s.final_frame(i));
        let h = s.nodes[i].horizon().expect("a horizon");
        assert!(h.0 <= present_frame(&s) + 6, "member {i}: horizon {h:?} past the present");
    }
}

/// P2-6' (v0.1.3's join guard, the user's U3 (b), S3 v1.23): member 2 of 3 goes mute from 2 s to 5 s, still making
/// entries, which reach the others only after it comes back. While it is mute the others await it at a frame past its
/// last delivered stamp (an inviter would hold its `Admit`); the live members are never awaited half a second after a
/// frame; and member 2 isn't awaited soon after it comes back.
#[test]
fn a_mute_member_is_awaited_past_its_last_stamp_and_live_ones_are_not() {
    let mut s = Sim::with(3, 1904, |_| {});
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    s.mute = Some((2, 2_000, 5_000));
    let others = [s.keys.key(0), s.keys.key(1)];
    let silent = s.keys.key(2);
    s.run(1_000);
    let live_at = Frame(present_frame(&s));
    s.run(1_500);
    for i in 0..3 {
        assert_eq!(s.nodes[i].awaited(live_at), Vec::<MemberKey>::new(), "member {i} at {live_at:?}, all live");
    }
    s.run(3_000);
    let mute_at = Frame(present_frame(&s));
    s.run(4_500);
    for i in 0..2 {
        assert_eq!(s.nodes[i].awaited(mute_at), vec![silent], "member {i} at {mute_at:?}, member 2 mute");
    }
    assert!(others.iter().all(|k| !s.nodes[2].awaited(mute_at).contains(k)), "member 2 hears the others");
    let mut back = None;
    for t in (5_100..=7_000).step_by(100) {
        s.run(t);
        if back.is_none() && (0..2).all(|i| s.nodes[i].awaited(mute_at).is_empty()) {
            back = Some(t);
        }
    }
    eprintln!("member 2 no longer awaited at {mute_at:?} from {back:?} ms (mute until 5,000 ms)");
    assert!(back.is_some_and(|t| t <= 6_500), "member 2 still awaited at {back:?}");
}

/// P2-6' (@fable-reviewer's M3 on 7a8443a6c): member 2 of 3 is live but never makes an entry (a player just admitted,
/// standing still). Its announcements name no chain, so it counts from their next-stamp frame: it isn't awaited a second
/// after a frame, and doesn't hold the horizon at its admission. Red before: awaited for good, horizon at frame 0.
#[test]
fn a_live_member_that_has_signed_nothing_is_not_awaited() {
    let mut s = Sim::with(3, 1905, |_| {});
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)), Some((1, 0)), None];
    s.every_ms = vec![0; 3];
    s.run(2_000);
    let at = Frame(present_frame(&s));
    s.run(3_000);
    assert!(s.submitted[2].is_empty(), "member 2 made no entry");
    for i in 0..2 {
        let h = s.nodes[i].horizon().expect("a horizon");
        eprintln!("member {i}: awaited at {at:?}: {:?}; horizon {h:?}", s.nodes[i].awaited(at));
        assert_eq!(s.nodes[i].awaited(at), Vec::<MemberKey>::new(), "member {i} at {at:?}");
        assert!(h >= at, "member {i}'s horizon {h:?} below {at:?}");
    }
}
