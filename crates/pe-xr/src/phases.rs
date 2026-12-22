//! Frame-phase timing for the diagnostic log (spec 10.3): how long each step of a display frame took on the CPU, so a
//! frame that runs long shows where it waited. The session times each step of `XrSession::frame` and, with
//! `PE_XR_LOG=1`, writes one line every [`WINDOW`] with each step's median, 95th percentile and maximum, and one line
//! for the whole run at teardown. A frame over budget (at least [`OVER_BUDGET`] display periods, so a refresh was
//! missed) also gets a line of its own with each step's time and its Unix time, up to [`OVER_LINES_PER_S`] a second,
//! so a hitch can be matched against the tick trace (the 12-21 test's point 14, @engine-architect). It never changes
//! what the session does.

use std::time::{Duration, Instant};

/// The steps of a display frame, in order (spec 3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Between the end of one frame and the start of the next: the loop's events and state changes.
    Outside,
    /// `xrWaitFrame`.
    Wait,
    /// `xrBeginFrame`.
    Begin,
    /// Actions, hands, pointers, locomotion and the space correction, before any image is touched.
    Input,
    /// `xrAcquireSwapchainImage` (colour and depth), less the waits.
    Acquire,
    /// `xrWaitSwapchainImage` (colour and depth): the runtime handing the image back.
    ImageWait,
    /// `xrLocateViews` and the own hands at the display time.
    Locate,
    /// The sink's drawing (pe-app's scene build and pe-render's recording and submit).
    Render,
    /// `xrReleaseSwapchainImage` (colour and depth).
    Release,
    /// `xrEndFrame`.
    End,
    /// The sink's work after the frame (captures).
    After,
}

impl Phase {
    pub const ALL: [Phase; 11] = [
        Phase::Outside,
        Phase::Wait,
        Phase::Begin,
        Phase::Input,
        Phase::Acquire,
        Phase::ImageWait,
        Phase::Locate,
        Phase::Render,
        Phase::Release,
        Phase::End,
        Phase::After,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Phase::Outside => "outside",
            Phase::Wait => "wait",
            Phase::Begin => "begin",
            Phase::Input => "input",
            Phase::Acquire => "acquire",
            Phase::ImageWait => "image_wait",
            Phase::Locate => "locate",
            Phase::Render => "render",
            Phase::Release => "release",
            Phase::End => "end",
            Phase::After => "after",
        }
    }
}

const N: usize = Phase::ALL.len();

/// How often a window's line is written.
pub const WINDOW: Duration = Duration::from_secs(5);

/// A step at or over this counts as slow in the run's line.
pub const SLOW: Duration = Duration::from_millis(5);

/// A frame at or over this many display periods is over budget: the runtime showed a refresh without a new image.
pub const OVER_BUDGET: f64 = 1.5;

/// The most over-budget frames given a line of their own each second; the window's line counts them all.
pub const OVER_LINES_PER_S: u32 = 10;

/// One frame's times, filled as the frame runs.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTimes {
    pub(crate) d: [Duration; N],
    /// The whole of `XrSession::frame`, from before `xrWaitFrame` to after the sink's after-frame work.
    pub(crate) total: Duration,
}

impl FrameTimes {
    pub fn add(&mut self, phase: Phase, d: Duration) {
        self.d[phase as usize] += d;
    }

    /// Moves `d` of `from`'s time to `to` (an image wait the backend timed inside the acquire).
    pub fn split(&mut self, from: Phase, to: Phase, d: Duration) {
        let d = d.min(self.d[from as usize]);
        self.d[from as usize] -= d;
        self.d[to as usize] += d;
    }
}

/// The run's totals for one step.
#[derive(Clone, Copy, Debug, Default)]
struct RunPhase {
    sum: Duration,
    max: Duration,
    slow: u64,
}

/// The windows' samples and the run's totals.
#[derive(Debug)]
pub struct Phases {
    on: bool,
    window_start: Option<Instant>,
    window: Vec<FrameTimes>,
    run: [RunPhase; N],
    run_total: RunPhase,
    run_frames: u64,
    /// When the last frame ended, for [`Phase::Outside`].
    last_end: Option<Instant>,
    /// The runtime's display period ([`Phases::set_period`]); no frame is over budget without one.
    period: Option<Duration>,
    /// The last over-budget frame's line, until [`Phases::take_over_line`] takes it.
    over_line: Option<String>,
    /// The window's over-budget frames, and how many of them got a line.
    window_over: u64,
    window_over_logged: u64,
    /// The second the over-budget lines are being counted in, and how many it gave.
    over_second: Option<Instant>,
    over_in_second: u32,
}

impl Phases {
    pub fn new(on: bool) -> Self {
        Phases {
            on,
            window_start: None,
            window: Vec::new(),
            run: [RunPhase::default(); N],
            run_total: RunPhase::default(),
            run_frames: 0,
            last_end: None,
            period: None,
            over_line: None,
            window_over: 0,
            window_over_logged: 0,
            over_second: None,
            over_in_second: 0,
        }
    }

    /// The runtime's predicted display period (`xrWaitFrame`'s); zero leaves it unknown.
    pub fn set_period(&mut self, period: Duration) {
        self.period = (!period.is_zero()).then_some(period);
    }

    /// The line of the last frame that ran over budget, if it got one and nothing has taken it yet.
    pub fn take_over_line(&mut self) -> Option<String> {
        self.over_line.take()
    }

    pub fn on(&self) -> bool {
        self.on
    }

    /// The time since the last frame ended, for a frame starting at `start` (zero for the first frame).
    pub fn outside(&self, start: Instant) -> Duration {
        self.last_end.map_or(Duration::ZERO, |e| start.saturating_duration_since(e))
    }

    /// A frame that ran from `start` to `end`. Returns the window's line when a window has passed.
    pub fn frame(&mut self, mut t: FrameTimes, start: Instant, end: Instant) -> Option<String> {
        if !self.on {
            return None;
        }
        t.total = end.saturating_duration_since(start);
        self.last_end = Some(end);
        for (r, d) in self.run.iter_mut().zip(t.d) {
            r.sum += d;
            r.max = r.max.max(d);
            r.slow += u64::from(d >= SLOW);
        }
        self.run_total.sum += t.total;
        self.run_total.max = self.run_total.max.max(t.total);
        self.run_total.slow += u64::from(t.total >= SLOW);
        self.run_frames += 1;
        // The gap before the frame counts too: a hitch outside `XrSession::frame` delays the next `xrWaitFrame` and
        // misses a refresh as surely as one inside it (@design-reviewer's Low 1 on fix F).
        let span = t.total + t.d[Phase::Outside as usize];
        if let Some(period) = self.period
            && span.as_secs_f64() >= OVER_BUDGET * period.as_secs_f64()
        {
            self.window_over += 1;
            let second = *self.over_second.get_or_insert(start);
            if start.saturating_duration_since(second) >= Duration::from_secs(1) {
                self.over_second = Some(start);
                self.over_in_second = 0;
            }
            if self.over_in_second < OVER_LINES_PER_S {
                self.over_in_second += 1;
                self.window_over_logged += 1;
                self.over_line = Some(over_line(&t, span, period));
            }
        }
        self.window.push(t);
        let since = *self.window_start.get_or_insert(start);
        if end.saturating_duration_since(since) < WINDOW {
            return None;
        }
        let line = format!(
            "{}, over budget {} ({} logged)",
            window_line(&self.window, end.saturating_duration_since(since)),
            self.window_over,
            self.window_over_logged
        );
        (self.window_over, self.window_over_logged) = (0, 0);
        self.window.clear();
        self.window_start = Some(end);
        Some(line)
    }

    /// The whole run's line, at teardown: each step's mean and maximum, and how many frames it took [`SLOW`] or more.
    pub fn run_line(&self) -> Option<String> {
        if !self.on || self.run_frames == 0 {
            return None;
        }
        let n = self.run_frames as f64;
        let one = |name: &str, r: &RunPhase| format!("{name} {:.2}/{:.2}/{}", ms(r.sum) / n, ms(r.max), r.slow);
        let mut parts: Vec<String> = Phase::ALL.iter().map(|p| one(p.name(), &self.run[*p as usize])).collect();
        parts.push(one("frame", &self.run_total));
        Some(format!(
            "frame phases over the run, {} frames, ms mean/max/frames >= {} ms: {}",
            self.run_frames,
            SLOW.as_millis(),
            parts.join(", ")
        ))
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// The median, 95th percentile and maximum of `v`, in milliseconds.
fn spread(mut v: Vec<Duration>) -> (f64, f64, f64) {
    v.sort_unstable();
    let at = |q: f64| ms(v[((v.len() - 1) as f64 * q).round() as usize]);
    (at(0.5), at(0.95), ms(v[v.len() - 1]))
}

/// An over-budget frame's line: its time with the gap before it, the period, its Unix time and each step's time.
fn over_line(t: &FrameTimes, span: Duration, period: Duration) -> String {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let parts: Vec<String> = Phase::ALL.iter().map(|p| format!("{} {:.2}", p.name(), ms(t.d[*p as usize]))).collect();
    format!(
        "frame over budget: {:.2} ms with the gap before it, against a {:.2} ms display period, at Unix time \
         {:.3}; ms: {}",
        ms(span),
        ms(period),
        unix.as_secs_f64(),
        parts.join(", ")
    )
}

fn window_line(frames: &[FrameTimes], span: Duration) -> String {
    let one = |name: &str, v: Vec<Duration>| {
        let (p50, p95, max) = spread(v);
        format!("{name} {p50:.2}/{p95:.2}/{max:.2}")
    };
    let mut parts: Vec<String> =
        Phase::ALL.iter().map(|p| one(p.name(), frames.iter().map(|f| f.d[*p as usize]).collect())).collect();
    parts.push(one("frame", frames.iter().map(|f| f.total).collect()));
    format!(
        "frame phases over {} frames ({:.1} s), ms p50/p95/max: {}",
        frames.len(),
        span.as_secs_f64(),
        parts.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn off_records_nothing_and_writes_nothing() {
        let mut p = Phases::new(false);
        let base = Instant::now();
        let mut t = FrameTimes::default();
        t.add(Phase::Render, Duration::from_millis(50));
        assert_eq!(p.frame(t, base, at(base, 6000)), None);
        assert_eq!(p.run_line(), None);
    }

    /// One frame of `total_ms` starting at `start_ms`, with `render_ms` of it in the render.
    fn one(p: &mut Phases, base: Instant, start_ms: u64, total_ms: u64, render_ms: u64) -> Option<String> {
        let mut t = FrameTimes::default();
        t.add(Phase::Render, Duration::from_millis(render_ms));
        p.frame(t, at(base, start_ms), at(base, start_ms + total_ms))
    }

    /// (12-21 point 14) A frame of 1.5 display periods or more gets a line of its own, with each step and its Unix
    /// time; one under it gets none, and neither does any frame before the period is known.
    #[test]
    fn a_frame_over_budget_gets_its_own_line_with_each_step() {
        let mut p = Phases::new(true);
        let base = Instant::now();
        one(&mut p, base, 0, 30, 25);
        assert_eq!(p.take_over_line(), None, "no period known yet");
        p.set_period(Duration::from_micros(8_333));
        one(&mut p, base, 40, 12, 3);
        assert_eq!(p.take_over_line(), None, "12 ms is under 1.5 periods of 8.3 ms");
        one(&mut p, base, 60, 30, 25);
        let l = p.take_over_line().expect("30 ms is over budget");
        let head = "frame over budget: 30.00 ms with the gap before it, against a 8.33 ms display period, at Unix \
                    time ";
        assert!(l.starts_with(head), "{l}");
        assert!(l.contains("; ms: outside 0.00, wait 0.00, "), "{l}");
        assert!(l.contains("render 25.00"), "{l}");
        assert_eq!(p.take_over_line(), None, "taken once");
    }

    /// (@design-reviewer's Low 1) A gap outside the frame that misses a refresh makes the frame over budget, though
    /// the frame itself was short; the line shows the gap as `outside`.
    #[test]
    fn a_gap_outside_the_frame_that_misses_a_refresh_is_over_budget_too() {
        let mut p = Phases::new(true);
        p.set_period(Duration::from_micros(8_333));
        let base = Instant::now();
        let mut t = FrameTimes::default();
        t.add(Phase::Outside, Duration::from_millis(20));
        t.add(Phase::Render, Duration::from_millis(3));
        p.frame(t, at(base, 20), at(base, 25));
        let l = p.take_over_line().expect("20 ms outside and 5 ms inside is over budget");
        assert!(l.starts_with("frame over budget: 25.00 ms with the gap before it, "), "{l}");
        assert!(l.contains("; ms: outside 20.00, "), "{l}");
    }

    /// At most `OVER_LINES_PER_S` lines a second; the window's line counts every over-budget frame and how many got
    /// one.
    #[test]
    fn over_budget_lines_are_capped_per_second_and_the_window_counts_them_all() {
        let mut p = Phases::new(true);
        p.set_period(Duration::from_micros(8_333));
        let base = Instant::now();
        let (mut lines, mut windows) = (0, Vec::new());
        // 30 over-budget frames of 20 ms in the first 0.6 s, then 8 ms frames to the window's end and past it.
        let mut t0 = 0;
        for _ in 0..30 {
            if let Some(w) = one(&mut p, base, t0, 20, 15) {
                windows.push(w);
            }
            lines += usize::from(p.take_over_line().is_some());
            t0 += 20;
        }
        while t0 < 5_100 {
            if let Some(w) = one(&mut p, base, t0, 8, 2) {
                windows.push(w);
            }
            lines += usize::from(p.take_over_line().is_some());
            t0 += 8;
        }
        assert_eq!(lines, OVER_LINES_PER_S as usize, "capped in the first second");
        assert_eq!(windows.len(), 1, "{windows:?}");
        assert!(windows[0].ends_with(", over budget 30 (10 logged)"), "{}", windows[0]);
    }

    #[test]
    fn a_window_line_comes_after_five_seconds_with_each_step() {
        let mut p = Phases::new(true);
        let base = Instant::now();
        let mut lines = Vec::new();
        // 100 frames 55 ms apart, each spending 50 ms in the render and 2 ms waiting for the image.
        for i in 0..100u64 {
            let (start, end) = (at(base, i * 55), at(base, i * 55 + 53));
            let mut t = FrameTimes::default();
            t.add(Phase::Outside, p.outside(start));
            t.add(Phase::Acquire, Duration::from_millis(2));
            t.split(Phase::Acquire, Phase::ImageWait, Duration::from_millis(2));
            t.add(Phase::Render, Duration::from_millis(50));
            if let Some(l) = p.frame(t, start, end) {
                lines.push(l);
            }
        }
        // The window closes at the first frame ending 5 s or more after the first began: frame 90, at 5,003 ms. The
        // next would close at 10,003 ms, past the last frame.
        assert_eq!(lines.len(), 1, "{lines:?}");
        let l = &lines[0];
        // The gap between frames is 2 ms, and zero before the first.
        assert!(l.starts_with("frame phases over 91 frames (5.0 s), ms p50/p95/max: outside 2.00/2.00/2.00, "), "{l}");
        assert!(l.contains("render 50.00/50.00/50.00"), "{l}");
        assert!(l.contains("acquire 0.00/0.00/0.00, image_wait 2.00/2.00/2.00"), "{l}");
        assert!(l.contains("frame 53.00/53.00/53.00"), "{l}");
        let run = p.run_line().unwrap();
        assert!(run.starts_with("frame phases over the run, 100 frames, ms mean/max/frames >= 5 ms: "), "{run}");
        assert!(run.contains("render 50.00/50.00/100"), "{run}");
        assert!(run.contains("image_wait 2.00/2.00/0"), "{run}");
        assert!(run.contains("frame 53.00/53.00/100"), "{run}");
    }

    #[test]
    fn a_split_never_takes_more_than_the_step_had() {
        let mut t = FrameTimes::default();
        t.add(Phase::Acquire, Duration::from_millis(1));
        t.split(Phase::Acquire, Phase::ImageWait, Duration::from_millis(3));
        assert_eq!(
            (t.d[Phase::Acquire as usize], t.d[Phase::ImageWait as usize]),
            (Duration::ZERO, Duration::from_millis(1))
        );
    }
}
