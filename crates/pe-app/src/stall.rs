//! The stall watch (v0.1.1, after the 2026-11-28 live test, where a joiner's game went silent with its link still
//! up and nothing in its log said whether a loop had frozen): a loop that makes no progress for [`STUCK_AFTER`]
//! says so in the log, naming the phase it is stuck in, and says again when it resumes.
//!
//! - **Beats:** each watched loop has a [`Beat`]: the time it entered its current phase and which phase that is, two
//!   relaxed atomic stores per phase ([`Beat::enter`]). The simulation loop beats at each step of its tick and at its
//!   wait ([`SIM`]); the frame loop, in the window or the headset, beats as pe-app's UI is called each drawn frame
//!   ([`FRAME`]), so its other phase is everything pe-render does between those calls. Nothing else changes: no
//!   lock, no allocation, no log line on the loops' own threads, and nothing that reaches the simulation's state.
//! - **The watcher** ([`watch`]), a thread of its own, reads the beats every [`POLL`]. A loop whose phase began
//!   [`STUCK_AFTER`] ago or more gets one line while it is still stuck, and another every [`REPEAT_EVERY`] it stays
//!   so: a loop that never comes back still leaves its phase in the log.
//! - **The resume:** a beat that finds its own previous phase began [`STUCK_AFTER`] ago or more records the gap, and
//!   the watcher writes it ("resumed after"). So a stall the watcher was too late to see (its thread starved under the
//!   same load) is still reported, with its length.
//! - **Off:** a loop that ends, or hasn't started, is off ([`Beat::off`]) and never reported: the frame loop between
//!   VR's tries, before the window, or after it closes.

use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicU8, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::time::{Duration, Instant};

/// How long a phase may last before its loop counts as stuck.
pub const STUCK_AFTER: Duration = Duration::from_secs(2);
/// How often a loop still stuck is reported again.
pub const REPEAT_EVERY: Duration = Duration::from_secs(30);
/// How often the watcher reads the beats.
pub const POLL: Duration = Duration::from_millis(250);

/// The simulation thread's steps (app.md 3), in [`SIM`]'s phase order.
pub mod sim_phase {
    pub const INGEST: u8 = 0;
    pub const INPUTS: u8 = 1;
    pub const AGREE: u8 = 2;
    pub const DRIVE: u8 = 3;
    pub const EVENTS: u8 = 4;
    pub const DIVERGE: u8 = 5;
    pub const PUBLISH: u8 = 6;
    pub const AFTER: u8 = 7;
    pub const WAIT: u8 = 8;
    // The parts of step 5b beside pe-diverge itself: with one name for all of them no log said which one it was.
    pub const WALK: u8 = 9;
    pub const RETURN: u8 = 10;
    pub const LEAP: u8 = 11;
    pub const THEIR_WORLD: u8 = 12;
    pub const IMAGES: u8 = 13;
}
const SIM_PHASES: &[&str] = &[
    "step 1, messages in",
    "step 2, the local hands and edits",
    "step 3, agreement's tick",
    "step 4, the replica (stepping, roots, finality)",
    "step 5a, events and the cut log",
    "step 5b, pe-diverge",
    "step 6, the view and the publish",
    "the loop's work after the tick",
    "step 7, the wait for the next frame",
    "step 5b, the places around the player",
    "step 5b, one world out of two after a time apart",
    "step 5b, going over to the others' part",
    "step 5b, the others' world as whoever comes back sees it",
    "step 5b, worlds given and taken as a whole",
];

/// The frame loop's phases, in [`FRAME`]'s order.
pub mod frame_phase {
    pub const UI: u8 = 0;
    pub const DRAW: u8 = 1;
    /// VR, after a drawn frame (pe-xr's `after_frame`): the XR loop until the next frame's UI.
    pub const XR_LOOP: u8 = 2;
    /// VR, the runtime asking for no frame or the session not running (the headset off or idle): beaten every turn
    /// of the XR loop, so only a loop stuck in it (such as a frame wait that never returns) is reported.
    pub const XR_IDLE: u8 = 3;
}
const FRAME_PHASES: &[&str] = &[
    "pe-app's menu and UI",
    "pe-render (the scene, the present, the window's or the headset's frame; or a window not drawn, such as minimised)",
    "the XR loop between drawn frames (an agent's view capture, the runtime's frame wait, pe-xr's input and views, the scene's build before the UI)",
    "the XR loop with the headset not drawing (the runtime asked for no frame, or the session isn't running)",
];

/// The simulation thread.
pub static SIM: Beat = Beat::new("the simulation loop", SIM_PHASES);
/// The frame loop: the window's, or the XR thread's in VR. A window the system doesn't draw (minimised) also stops
/// it, and is reported like a stall: the line names pe-render's phase, and the resume gives its length.
pub static FRAME: Beat = Beat::new("the frame loop", FRAME_PHASES);
/// The simulation loops of the domains connected in the background (domain browser M2, B1): kept, never watched. A
/// connected domain that falls behind diverges and catches up like any slow member (divergence.md 4.6), and its stall
/// isn't the present domain's. Every connected loop shares it, so its phases interleave from several threads: never
/// arm a watch on it (@engine-architect's Low).
pub static AWAY: Beat = Beat::new("a connected domain's simulation loop", SIM_PHASES);

/// Nanoseconds since the first call, plus one: 0 is kept for "off".
fn now_ns() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    let base = *BASE.get_or_init(Instant::now);
    u64::try_from(base.elapsed().as_nanos()).unwrap_or(u64::MAX - EPOCH_NS - 1) + 1 + EPOCH_NS
}

/// Where the watch's clock starts: tests start it an hour in, so a beat can be aged ([`Beat::began_ago`]) in a process
/// younger than the age.
#[cfg(test)]
const EPOCH_NS: u64 = 3_600_000_000_000;
#[cfg(not(test))]
const EPOCH_NS: u64 = 0;

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// One loop's heartbeat: when it entered its phase, which phase, and the last long gap it saw itself.
pub struct Beat {
    name: &'static str,
    phases: &'static [&'static str],
    /// [`now_ns`] at the phase's start, 0 while off.
    at: AtomicU64,
    phase: AtomicU8,
    /// A gap of [`STUCK_AFTER`] or more the beat saw between two phases, ns, until the watcher takes it (0: none).
    gap: AtomicU64,
    gap_phase: AtomicU8,
}

impl Beat {
    pub const fn new(name: &'static str, phases: &'static [&'static str]) -> Beat {
        Beat {
            name,
            phases,
            at: AtomicU64::new(0),
            phase: AtomicU8::new(0),
            gap: AtomicU64::new(0),
            gap_phase: AtomicU8::new(0),
        }
    }

    /// The loop enters `phase` now.
    pub fn enter(&self, phase: u8) {
        self.enter_at(phase, now_ns());
    }

    fn enter_at(&self, phase: u8, now: u64) {
        let before = self.at.swap(now, Relaxed);
        if before != 0 && now.saturating_sub(before) >= nanos(STUCK_AFTER) {
            self.gap_phase.store(self.phase.load(Relaxed), Relaxed);
            // Release, with the watcher's Acquire swap: the gap is read with the phase it was stuck in.
            self.gap.store(now - before, Release);
        }
        self.phase.store(phase, Relaxed);
    }

    /// The loop has ended, or paused on purpose: not watched until it enters a phase again.
    pub fn off(&self) {
        self.at.store(0, Relaxed);
    }

    /// (Tests) Its current phase began `ago` before now: a loop last beaten that long ago, without waiting.
    #[cfg(test)]
    pub(crate) fn began_ago(&self, ago: Duration) {
        self.at.store(now_ns() - nanos(ago), Relaxed);
    }

    /// How long the loop has been in its current phase, if it is watched and that is [`STUCK_AFTER`] or more: read by
    /// the frame loop to say on screen that the simulation isn't responding ([`crate::responding`]). One relaxed load.
    pub fn stuck(&self) -> Option<Duration> {
        self.stuck_at(now_ns())
    }

    fn stuck_at(&self, now: u64) -> Option<Duration> {
        let at = self.at.load(Relaxed);
        let d = now.saturating_sub(at);
        (at != 0 && d >= nanos(STUCK_AFTER)).then(|| Duration::from_nanos(d))
    }

    fn phase_name(&self, phase: u8) -> &'static str {
        self.phases.get(usize::from(phase)).copied().unwrap_or("an unknown phase")
    }
}

/// What the watcher remembers of one beat: the phase start it last reported as stuck, and when.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    reported: Option<u64>,
    last: u64,
}

/// The watcher's reading of `beats` at `now` (ns on [`now_ns`]'s clock): the lines to write.
fn check(beats: &[&Beat], seen: &mut [Seen], now: u64) -> Vec<String> {
    let secs = |ns: u64| ns as f64 / 1e9;
    let mut lines = Vec::new();
    for (b, s) in beats.iter().zip(seen.iter_mut()) {
        let gap = b.gap.swap(0, Acquire);
        if gap > 0 {
            let phase = b.phase_name(b.gap_phase.load(Relaxed));
            lines.push(format!("stall: {} resumed after {:.1} s stuck in {phase}", b.name, secs(gap)));
        }
        let at = b.at.load(Relaxed);
        let stuck = if at == 0 { 0 } else { now.saturating_sub(at) };
        if stuck < nanos(STUCK_AFTER) {
            continue;
        }
        let phase = b.phase_name(b.phase.load(Relaxed));
        if s.reported != Some(at) {
            lines.push(format!("stall: {} has made no progress for {:.1} s, in {phase}", b.name, secs(stuck)));
            *s = Seen { reported: Some(at), last: now };
        } else if now.saturating_sub(s.last) >= nanos(REPEAT_EVERY) {
            lines.push(format!("stall: {} still stuck after {:.0} s, in {phase}", b.name, secs(stuck)));
            s.last = now;
        }
    }
    lines
}

/// Diagnosis, never lands: the simulation thread's stack, again and again while one phase of its tick lasts longer than 400 ms.
/// The output goes to a file, since this process stands still while gdb reads it.
fn stacks(say: fn(&str)) {
    let me = std::process::id();
    let file = std::env::temp_dir().join(format!("pe-stack-{me}.txt"));
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let (at, phase) = (SIM.at.load(Relaxed), SIM.phase.load(Relaxed));
        let since = now_ns().saturating_sub(at);
        if at == 0 || phase == sim_phase::WAIT || since < 400_000_000 {
            continue;
        }
        let Ok(out) = std::fs::File::create(&file) else { continue };
        let done = std::process::Command::new("sudo")
            .args(["-n", "gdb", "-p", &me.to_string(), "-batch", "-nx", "-ex", "set print frame-arguments none"])
            .args(["-ex", "set debuginfod enabled off", "-ex", "thread apply all bt 60"])
            .stdin(std::process::Stdio::null())
            .stdout(out)
            .stderr(std::process::Stdio::null())
            .status();
        let text = std::fs::read(&file).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let sim = text.split("
Thread ").find(|t| t.lines().next().is_some_and(|l| l.contains("\"pe-sim\"")));
        say(&format!("STACK {} at {:.2} s, {done:?}, {} bytes:", SIM.phase_name(phase), since as f64 / 1e9, text.len()));
        for line in sim.unwrap_or("no thread pe-sim").lines().filter(|l| l.starts_with('#') || sim.is_none()) {
            say(&format!("STACK   {}", line.chars().take(260).collect::<String>()));
        }
    }
}

/// The beats pe-app watches.
pub static BEATS: [&Beat; 2] = [&SIM, &FRAME];

/// Starts the watcher over `beats`, writing each line through `say`, for the rest of the process.
pub fn watch(beats: &'static [&'static Beat], say: fn(&str)) {
    let _ = now_ns();
    if cfg!(target_os = "linux") {
        let _ = std::thread::Builder::new().name("pe-stacks".into()).spawn(move || stacks(say));
    }
    let run = move || {
        let mut seen = vec![Seen::default(); beats.len()];
        loop {
            std::thread::sleep(POLL);
            for line in check(beats, &mut seen, now_ns()) {
                say(&line);
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("pe-stall".into()).spawn(run) {
        say(&format!("stall: the watch didn't start ({e}); stalls won't be logged"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000_000;

    fn beat() -> &'static Beat {
        Box::leak(Box::new(Beat::new("the test loop", SIM_PHASES)))
    }

    /// The frame loop's reading of the simulation's beat (crate::responding): nothing while off or under 2 s in a
    /// phase, the time in it from 2 s.
    #[test]
    fn a_beat_is_stuck_from_two_seconds_in_one_phase() {
        let b = beat();
        assert_eq!(b.stuck_at(100 * S), None, "off");
        b.enter_at(sim_phase::DRIVE, 10 * S);
        assert_eq!(b.stuck_at(11 * S), None, "1 s");
        assert_eq!(b.stuck_at(12 * S), Some(Duration::from_secs(2)));
        assert_eq!(b.stuck_at(18 * S), Some(Duration::from_secs(8)));
        b.enter_at(sim_phase::EVENTS, 18 * S);
        assert_eq!(b.stuck_at(18 * S + S / 2), None, "moved on");
        b.off();
        assert_eq!(b.stuck_at(90 * S), None, "off again");
    }

    /// Whatever step 5b is stuck in, the log names that part. Red with a name missing or in another place of the list.
    #[test]
    fn each_part_of_step_5b_is_named() {
        let parts = [
            (sim_phase::DIVERGE, "pe-diverge"),
            (sim_phase::WALK, "the places around the player"),
            (sim_phase::RETURN, "one world out of two"),
            (sim_phase::LEAP, "going over to the others' part"),
            (sim_phase::THEIR_WORLD, "the others' world"),
            (sim_phase::IMAGES, "worlds given and taken as a whole"),
        ];
        for (phase, name) in parts {
            let (b, mut seen) = (beat(), [Seen::default()]);
            b.enter_at(phase, 10 * S);
            let lines = check(&[b], &mut seen, 13 * S);
            assert!(lines.len() == 1 && lines[0].contains("step 5b, ") && lines[0].contains(name), "{lines:?}");
        }
    }

    /// The pure reading: nothing while a phase is short or the loop is off; one line at the threshold naming the
    /// phase, none at the next poll, one again after [`REPEAT_EVERY`]; and the resume with its length.
    #[test]
    fn a_stuck_loop_is_reported_once_then_every_thirty_seconds_and_its_resume_with_its_length() {
        let b = beat();
        let mut seen = [Seen::default()];
        assert!(check(&[b], &mut seen, 100 * S).is_empty(), "off: never reported");
        b.enter_at(sim_phase::DRIVE, 10 * S);
        assert!(check(&[b], &mut seen, 11 * S).is_empty(), "1 s in a phase is no stall");
        let lines = check(&[b], &mut seen, 12 * S + S / 2);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("no progress for 2.5 s") && lines[0].contains("step 4, the replica"), "{lines:?}");
        assert!(check(&[b], &mut seen, 13 * S).is_empty(), "once per stall");
        let again = check(&[b], &mut seen, 43 * S);
        assert!(again.len() == 1 && again[0].contains("still stuck after 33 s"), "{again:?}");
        b.enter_at(sim_phase::EVENTS, 45 * S);
        let resumed = check(&[b], &mut seen, 45 * S + S / 4);
        assert_eq!(resumed.len(), 1, "{resumed:?}");
        assert!(resumed[0].contains("resumed after 35.0 s stuck in step 4, the replica"), "{resumed:?}");
        b.enter_at(sim_phase::PUBLISH, 46 * S);
        assert!(check(&[b], &mut seen, 47 * S).is_empty(), "running again: quiet");
        b.off();
        assert!(check(&[b], &mut seen, 90 * S).is_empty(), "off again: quiet");
    }

    /// A stall the watcher never saw while it lasted (its own thread late) is still reported when the loop resumes.
    #[test]
    fn a_stall_the_watcher_missed_is_reported_at_the_resume() {
        let b = beat();
        let mut seen = [Seen::default()];
        b.enter_at(sim_phase::WAIT, 5 * S);
        b.enter_at(sim_phase::INGEST, 8 * S);
        let lines = check(&[b], &mut seen, 8 * S + 1);
        assert_eq!(
            lines,
            vec!["stall: the test loop resumed after 3.0 s stuck in step 7, the wait for the next frame"]
        );
    }

    /// @engine-architect's M1: in VR with the headset off, the XR loop turns on, drawing nothing, and beats
    /// [`frame_phase::XR_IDLE`] each turn (vr.rs: `after_frame` of an undrawn frame, `run_xr`'s `Step::Idle`). 3 s
    /// of that is no stall; an XR loop truly stuck in it (a frame wait that never returns) is, and is named so.
    #[test]
    fn a_headset_not_drawing_is_no_stall_but_an_xr_loop_stuck_there_is() {
        let b: &'static Beat = Box::leak(Box::new(Beat::new("the frame loop", FRAME_PHASES)));
        let mut seen = [Seen::default()];
        b.enter_at(frame_phase::DRAW, S);
        let mut t = S;
        while t < 4 * S {
            t += S / 90;
            b.enter_at(frame_phase::XR_IDLE, t);
            assert!(check(&[b], &mut seen, t).is_empty(), "turning, not drawing: quiet at {t}");
        }
        let lines = check(&[b], &mut seen, t + 2 * S + S / 2);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("the headset not drawing"), "{lines:?}");
    }

    /// The acceptance test: a loop forced to stall 2.5 s in one phase, on real
    /// threads and the real clock, writes one stuck line naming that phase, and one resumed line with its length.
    #[test]
    fn a_forced_two_and_a_half_second_stall_writes_one_line_naming_its_phase() {
        use std::sync::Mutex;
        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static B: Beat = Beat::new("the test loop", SIM_PHASES);
        static BEATS: [&Beat; 1] = [&B];
        watch(&BEATS, |l| LINES.lock().unwrap().push(l.to_string()));
        B.enter(sim_phase::AGREE);
        std::thread::sleep(Duration::from_millis(2_500));
        B.enter(sim_phase::PUBLISH);
        // The watcher's next poll, with room for a loaded machine.
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until && !LINES.lock().unwrap().iter().any(|l| l.contains("resumed")) {
            std::thread::sleep(POLL);
        }
        B.off();
        let lines = LINES.lock().unwrap().clone();
        let stuck: Vec<_> = lines.iter().filter(|l| l.contains("no progress")).collect();
        let resumed: Vec<_> = lines.iter().filter(|l| l.contains("resumed after")).collect();
        assert!(stuck.len() <= 1, "at most one stuck line: {lines:?}");
        assert!(stuck.iter().all(|l| l.contains("step 3, agreement's tick")), "{lines:?}");
        assert_eq!(resumed.len(), 1, "{lines:?}");
        assert!(resumed[0].contains("stuck in step 3, agreement's tick"), "{lines:?}");
        let secs: f64 = resumed[0].split("after ").nth(1).and_then(|r| r.split(' ').next()).unwrap().parse().unwrap();
        assert!(secs >= 2.5, "{secs}");
        assert!(lines.len() == stuck.len() + resumed.len(), "nothing else: {lines:?}");
    }
}
