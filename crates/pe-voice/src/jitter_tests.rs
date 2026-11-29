use super::*;
use crate::packet::Source;

const MS: u64 = 1_000_000;

fn pkt(epoch: u8, frame: u64, opus: &[u8]) -> VoicePacket<'_> {
    VoicePacket { source: Source::Mic, epoch, frame, opus }
}

/// A speech packet whose first byte names its frame, so a test can tell which one played.
fn speech(frame: u64) -> [u8; 4] {
    [frame as u8, (frame >> 8) as u8, 0xaa, 0x55]
}

fn kind(p: &Pull) -> &'static str {
    match p.frame {
        Frame::Opus(b) if b.len() <= 2 => "dtx",
        Frame::Opus(_) => "opus",
        Frame::Fec(_) => "fec",
        Frame::Conceal => "conceal",
        Frame::Silence => "silence",
    }
}

#[test]
fn a_clean_stream_plays_every_frame_after_the_start_delay() {
    let mut jb = JitterBuffer::new();
    let mut played = Vec::new();
    // Frame k arrives at 10 ms + 20k ms; pulls run every 20 ms from t = 0.
    for step in 0..200u64 {
        let t = step * 20 * MS;
        if step < 150 {
            jb.push(t + 10 * MS, &pkt(0, step, &speech(step)));
        }
        let p = jb.pull(t + 15 * MS);
        if let Frame::Opus(b) = p.frame {
            played.push(u64::from(b[0]) | u64::from(b[1]) << 8);
        }
    }
    assert_eq!(played, (0..150).collect::<Vec<_>>());
    assert_eq!(jb.stats.concealed, CONCEAL_LIMIT.into(), "only the tail after the last frame");
    assert_eq!((jb.stats.late, jb.stats.skipped, jb.stats.inserted, jb.stats.talkspurts), (0, 0, 0, 1));
    assert!(!jb.active());
}

#[test]
fn a_lost_frame_is_recovered_from_the_next_packets_fec() {
    let mut jb = JitterBuffer::new();
    let mut kinds = Vec::new();
    for step in 0..30u64 {
        let t = step * 20 * MS;
        if step != 10 {
            jb.push(t, &pkt(0, step, &speech(step)));
        }
        kinds.push(kind(&jb.pull(t + 5 * MS)));
    }
    assert_eq!(jb.stats.fec, 1);
    assert_eq!(jb.stats.concealed, 0);
    assert_eq!(kinds.iter().filter(|k| **k == "fec").count(), 1);
}

#[test]
fn a_burst_loss_conceals_then_stops_and_the_next_speech_reanchors() {
    let mut jb = JitterBuffer::new();
    for step in 0..100u64 {
        let t = step * 20 * MS;
        if !(20..40).contains(&step) {
            jb.push(t, &pkt(0, step, &speech(step)));
        }
        jb.pull(t + 5 * MS);
    }
    assert_eq!(jb.stats.concealed, u64::from(CONCEAL_LIMIT), "concealed up to the limit, then stopped");
    assert_eq!(jb.stats.talkspurts, 2, "the speech after the gap anchored a new talkspurt");
}

#[test]
fn reordered_packets_play_in_order() {
    let mut jb = JitterBuffer::new();
    let mut order = Vec::new();
    for step in 0..40u64 {
        let t = step * 20 * MS;
        // Frames 10 and 11 swap places.
        let frame = match step {
            10 => 11,
            11 => 10,
            s => s,
        };
        jb.push(t, &pkt(0, frame, &speech(frame)));
        if let Frame::Opus(b) = jb.pull(t + 5 * MS).frame {
            order.push(u64::from(b[0]));
        }
    }
    let sorted = {
        let mut s = order.clone();
        s.sort();
        s
    };
    assert_eq!(order, sorted);
    assert_eq!(jb.stats.late, 0);
}

#[test]
fn a_frame_behind_playout_is_late_and_dropped() {
    let mut jb = JitterBuffer::new();
    for step in 0..20u64 {
        jb.push(step * 20 * MS, &pkt(0, step, &speech(step)));
        jb.pull(step * 20 * MS + 5 * MS);
    }
    jb.push(400 * MS, &pkt(0, 3, &speech(3)));
    assert_eq!(jb.stats.late, 1);
}

#[test]
fn a_hostile_frame_index_reanchors_and_playout_continues() {
    let mut jb = JitterBuffer::new();
    for step in 0..20u64 {
        jb.push(step * 20 * MS, &pkt(0, step, &speech(step)));
        jb.pull(step * 20 * MS + 5 * MS);
    }
    let far = 1u64 << 40;
    jb.push(400 * MS, &pkt(0, far, &speech(1)));
    assert_eq!(jb.stats.reanchors_far, 1);
    // The stream goes on from the new index and plays.
    let mut played = 0;
    for i in 1..40u64 {
        let t = 400 * MS + i * 20 * MS;
        jb.push(t, &pkt(0, far + i, &speech(i)));
        played += usize::from(kind(&jb.pull(t + 5 * MS)) == "opus");
    }
    assert!(played > 30, "played {played}");
}

#[test]
fn a_frame_ahead_of_the_window_but_within_a_second_is_dropped() {
    let mut jb = JitterBuffer::new();
    for step in 0..10u64 {
        jb.push(step * 20 * MS, &pkt(0, step, &speech(step)));
        jb.pull(step * 20 * MS + 5 * MS);
    }
    // 30 frames (600 ms) ahead of playout: past the 16-frame window, inside D + 1 s.
    jb.push(200 * MS, &pkt(0, 40, &speech(40)));
    assert_eq!((jb.stats.ahead, jb.stats.reanchors_far), (1, 0));
}

#[test]
fn dtx_packets_never_start_a_talkspurt() {
    let mut jb = JitterBuffer::new();
    for i in 0..10u64 {
        jb.push(i * 400 * MS, &pkt(0, i * 20, &[0x78]));
        assert_eq!(kind(&jb.pull(i * 400 * MS + MS)), "silence");
    }
    assert_eq!((jb.stats.dtx_ignored, jb.stats.talkspurts), (10, 0));
    assert!(!jb.active());
}

#[test]
fn a_new_epoch_reanchors() {
    let mut jb = JitterBuffer::new();
    for step in 0..20u64 {
        jb.push(step * 20 * MS, &pkt(0, step, &speech(step)));
        jb.pull(step * 20 * MS + 5 * MS);
    }
    // The mic reopened: epoch 1 starts again at frame 0, which would be "late" in epoch 0.
    jb.push(400 * MS, &pkt(1, 0, &speech(0)));
    assert_eq!((jb.stats.talkspurts, jb.stats.late), (2, 0));
    // A wrapped epoch (63 -> 0) is just another change.
    jb.push(420 * MS, &pkt(63, 0, &speech(0)));
    jb.push(440 * MS, &pkt(0, 0, &speech(0)));
    assert_eq!(jb.stats.talkspurts, 4);
}

/// A deterministic network: per-frame extra delay in [0, jitter), loss as a fraction in thousandths.
struct Net {
    x: u64,
}

impl Net {
    fn next(&mut self) -> u64 {
        self.x ^= self.x << 13;
        self.x ^= self.x >> 7;
        self.x ^= self.x << 17;
        self.x
    }
}

struct Run {
    stats: Stats,
    /// Mouth-to-playout delay of each frame played as Opus, in ms.
    delays: Vec<u64>,
    final_target: u64,
}

/// Simulates `seconds` of a sender whose clock runs at (1 + ppm / 1e6) times the receiver's, with speech in
/// `talk` ms then silence in `quiet` ms (DTX: one 1-byte packet each 400 ms), base delay 20 ms, uniform jitter
/// below `jitter_ms`, and `loss` per thousand. The receiver pulls every 20 ms on its own clock.
fn simulate(seconds: u64, ppm: i64, jitter_ms: u64, loss: u64, talk: u64, quiet: u64, seed: u64) -> Run {
    let mut net = Net { x: seed | 1 };
    let mut arrivals: Vec<(u64, u64, bool)> = Vec::new(); // (arrival ns, frame, dtx)
    let frames = seconds * 1000 / FRAME_MS;
    // A sender clock running fast (ppm > 0) finishes each 20 ms frame sooner on the receiver's clock.
    let period_ns = |k: u64| -> u64 { ((k as i128 * FRAME_NS as i128 * 1_000_000) / (1_000_000 + ppm as i128)) as u64 };
    let cycle = talk + quiet;
    for k in 0..frames {
        let ms_in_cycle = (k * FRAME_MS) % cycle.max(1);
        let talking = quiet == 0 || ms_in_cycle < talk;
        let dtx_beat = !talking && (ms_in_cycle - talk).is_multiple_of(400);
        if !talking && !dtx_beat {
            continue;
        }
        if net.next() % 1000 < loss {
            continue;
        }
        let jitter = if jitter_ms == 0 { 0 } else { net.next() % (jitter_ms * MS) };
        arrivals.push((period_ns(k) + 20 * MS + jitter, k, !talking));
    }
    arrivals.sort();
    let mut jb = JitterBuffer::new();
    let mut delays = Vec::new();
    let mut next_arrival = 0;
    let pulls = frames + 100;
    for i in 0..pulls {
        let t = i * FRAME_NS + 7 * MS;
        while next_arrival < arrivals.len() && arrivals[next_arrival].0 <= t {
            let (at, frame, dtx) = arrivals[next_arrival];
            let s = speech(frame);
            let opus: &[u8] = if dtx { &[0x78] } else { &s };
            let bytes = [opus, &frame.to_le_bytes()].concat();
            let opus = if dtx { &bytes[..1] } else { &bytes[..] };
            jb.push(at, &pkt(0, frame, opus));
            next_arrival += 1;
        }
        let p = jb.pull(t);
        if let Frame::Opus(b) = p.frame
            && b.len() > 2
        {
            let frame = u64::from_le_bytes(b[4..12].try_into().unwrap());
            delays.push((t - period_ns(frame)) / MS);
        }
    }
    Run { stats: jb.stats, delays, final_target: jb.target_ns() }
}

fn percentile(v: &[u64], p: usize) -> u64 {
    let mut v = v.to_vec();
    v.sort_unstable();
    v[(v.len() - 1) * p / 100]
}

#[test]
fn jitter_raises_the_target_and_keeps_late_frames_rare() {
    let r = simulate(120, 0, 80, 0, 3_000, 1_000, 7);
    let speech_frames = r.delays.len() as u64 + r.stats.late + r.stats.fec + r.stats.concealed;
    assert!(r.final_target >= 70 * MS && r.final_target <= 110 * MS, "target {} ms", r.final_target / MS);
    assert!(r.stats.late * 100 < speech_frames * 2, "late {} of {speech_frames}", r.stats.late);
    assert!(percentile(&r.delays, 50) < 160, "p50 delay {} ms", percentile(&r.delays, 50));
}

#[test]
fn without_jitter_the_target_stays_at_its_floor() {
    let r = simulate(60, 0, 0, 0, 3_000, 1_000, 3);
    assert_eq!(r.final_target, D_MIN_NS);
    assert_eq!(r.stats.late, 0);
    // Each talkspurt ends with the concealment run that stops it, and nothing else is concealed.
    assert_eq!(r.stats.concealed, r.stats.talkspurts * u64::from(CONCEAL_LIMIT));
}

#[test]
fn five_percent_loss_is_mostly_recovered_by_fec() {
    let r = simulate(120, 0, 10, 50, 3_000, 1_000, 11);
    let lost = r.stats.fec + r.stats.concealed - r.stats.talkspurts * u64::from(CONCEAL_LIMIT);
    assert!(r.stats.fec * 100 > lost * 80, "fec {} of {lost} lost frames", r.stats.fec);
}

#[test]
fn a_fast_sender_clock_is_shed_by_skips_and_delay_stays_bounded() {
    // Ten minutes of continuous speech, the sender 200 ppm fast: 120 ms of surplus. A skip comes once the excess
    // has held SKIP_EXCESS_NS for a second, so about (120 - 60) / 20 = 3 skips, and the delay never grows past the
    // start's by more than the excess and a frame.
    let r = simulate(600, 200, 0, 0, 1, 0, 5);
    assert!((2..=5).contains(&r.stats.skipped), "skipped {}", r.stats.skipped);
    assert_eq!(r.stats.inserted, 0);
    let start = r.delays[..50].iter().copied().max().unwrap();
    let max = *r.delays.iter().max().unwrap();
    assert!(max <= start + SKIP_EXCESS_NS / MS + 20, "max delay {max} ms, at the start {start} ms");
}

#[test]
fn a_slow_sender_clock_is_absorbed_by_insertions_not_silence() {
    // Ten minutes of continuous speech, the sender 200 ppm slow: 120 ms short.
    let r = simulate(600, -200, 0, 0, 1, 0, 9);
    assert!((4..=9).contains(&r.stats.inserted), "inserted {}", r.stats.inserted);
    assert_eq!(r.stats.skipped, 0);
    assert_eq!(r.stats.talkspurts, 1, "playout never ran dry mid-speech");
    assert!(r.stats.concealed <= u64::from(CONCEAL_LIMIT), "concealed {}", r.stats.concealed);
}

#[test]
fn an_outage_burst_does_not_leave_a_standing_delay() {
    let mut jb = JitterBuffer::new();
    let mut delays = Vec::new();
    for step in 0..600u64 {
        let t = step * 20 * MS + 7 * MS;
        // Frames 100..150 (one second) are held by the network and arrive together at the end.
        let mut deliver = |frame: u64| jb.push(t, &pkt(0, frame, &speech(frame)));
        match step {
            100..150 => {}
            150 => (100..=150).for_each(&mut deliver),
            s => deliver(s),
        }
        if let Frame::Opus(b) = jb.pull(t).frame {
            let frame = u64::from(b[0]) | u64::from(b[1]) << 8;
            delays.push(t / MS - frame * 20);
        }
    }
    assert!(jb.stats.late > 30, "most of the held second is late: {}", jb.stats.late);
    let tail = &delays[delays.len() - 100..];
    assert!(tail.iter().all(|&d| d < 20 + D_START_NS / MS + 40), "tail delays {tail:?}");
}

#[test]
fn every_pull_is_bounded_and_nothing_panics_on_hostile_input() {
    let mut jb = JitterBuffer::new();
    let mut net = Net { x: 0xfeed };
    for i in 0..200_000u64 {
        let t = i * MS;
        let frame = match net.next() % 6 {
            0 => net.next(),
            1 => net.next() % 64,
            _ => i / 20 + net.next() % 40,
        } & crate::packet::MAX_FRAME;
        let epoch = (net.next() % 3) as u8;
        let len = 1 + (net.next() % 1276) as usize;
        let bytes = vec![(i % 251) as u8; len];
        jb.push(t, &pkt(epoch, frame, &bytes));
        if i % 20 == 0 {
            let _ = jb.pull(t);
        }
    }
    assert!(jb.stats.received == 200_000);
}

#[test]
fn a_restart_drops_what_is_buffered_and_the_next_packet_anchors_afresh() {
    // A speaker past the slots: its buffer fills while nothing pulls it, and when it gets a slot it restarts.
    let mut jb = JitterBuffer::new();
    for f in 0..10u64 {
        jb.push(f * 20 * MS, &pkt(0, f, &speech(f)));
    }
    assert!(jb.active());
    let (target, received) = (jb.target_ns(), jb.stats.received);
    jb.restart();
    assert!(!jb.active(), "nothing buffered");
    assert_eq!((jb.target_ns(), jb.stats.received), (target, received), "target and stats are kept");
    let mut played = Vec::new();
    for step in 0..40u64 {
        let t = 1_000 * MS + step * 20 * MS;
        if step < 20 {
            jb.push(t, &pkt(0, 50 + step, &speech(50 + step)));
        }
        if let Frame::Opus(b) = jb.pull(t + 5 * MS).frame {
            played.push(u64::from(b[0]) | u64::from(b[1]) << 8);
        }
    }
    assert_eq!(played, (50..70).collect::<Vec<_>>(), "none of the stale frames 0-9 plays");
}
