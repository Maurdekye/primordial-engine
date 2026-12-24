//! Scripted hands (the pull-ahead plan's T1): hand moves played from a named routine or a file, so a self-test can
//! sweep, grab, lift and throw with no person at the machine. They stand in for the desktop hand, in a window or
//! headless, and for A's VR hands in a desktop run. They never replace VR's ring while an XR session runs.
//!
//! A script is one line per step, `<left|right> <step>`, each hand's steps played in order and both hands at once
//! (`#` starts a comment):
//!
//! | step | what the hand does |
//! |---|---|
//! | `rest <s>` | moves to its rest pose, a little in front of the rig, over `s` seconds |
//! | `move <x> <y> <z> <s>` | moves to a rig-frame point (metres, +Y up, -Z forward) over `s` seconds |
//! | `reach <top\|first\|pile> <s>` | moves to a target's centre over `s` seconds, following it as it moves |
//! | `lift <dy> <s>` | rises `dy` metres over `s` seconds |
//! | `swing <vx> <vy> <vz> <s>` | moves at that rig-frame velocity for `s` seconds |
//! | `wait <s>` | holds still |
//! | `close`, `open` | the grasp: a close grabs what is in reach, an open lets go (app.md 3.1, step 2) |
//! | `drop` | the hand stops being tracked (an absent hand sends nothing, xr.md 5.5), through any `wait`s after it; the next other step brings it back where it was |
//!
//! The targets are the shared objects a hand could take: each one with a shape, hand-sized (a bounding radius of at
//! most [`HAND_SIZED`]) and within [`REACH_SPAN`] of the rig, that isn't a member's hand. In the ball pit those are
//! the balls. On the friend test's plane they're the spawned shapes, of every kind; the plane's floor is too big, and
//! its templates are parked 50 m below (friend-test K4). `top` is the highest target, `first` the one with the lowest
//! id (every member picks the same one, so two members running `share` reach for one object at once; a hold is one
//! member's, so the first close in agreed order takes it and the other's takes nothing or a neighbour), and `pile` the
//! targets' centre across, 0.25 m above the lowest one's centre. A target is chosen from the newest view when its step
//! starts, and the hand follows it until the step ends. A hand with no steps is absent. After its last step a hand
//! stays where it ended, as it ended.
//!
//! While the view has this member's own body (the plane, locomotion L3), the hands go in the body's frame, and pe-world
//! takes no hand past 4 m of it on an axis (`player::MAX_HAND_OFFSET`; pe-app sends none and counts it,
//! `SimStats::hands_out_of_reach`). So a target is then one within [`BODY_REACH`] of the rig's origin across the
//! floor, which leaves a routine's lift and swing room, and a hand is kept within [`BODY_RANGE`] of it: a reach that
//! follows a target out of range, one thrown away, stops at the edge (K4's R0' and R4', where a hand that went past
//! made no entries for seconds).
//!
//! The named routines are scripts in this format: [`ROUTINES`]. pe-app plays one from `--hands <routine|file>`, or
//! when `hands <routine|file>` is typed into its console; `hands stop` hands the hands back to the desktop. Each step
//! that starts says so in the log (`hands: right reach top: object 0x.. at ...`), so a checker can tie the world's
//! grabs and throws to the script.
//!
//! A script may also move the member's body, on lines `body <step>`, played in order beside the hands from the same
//! time 0. They stand in for the desktop's keys and look (`with_moves`), in a window or headless, and never for VR's
//! move ring. A script with no body lines leaves the desktop's locomotion as it was.
//!
//! | step | what the body does |
//! |---|---|
//! | `walk <x> <y> <s>` | holds the stick at `x` right, `y` forward (each -1 to 1, relative to the heading) for `s` seconds, then lets go |
//! | `turn <deg> <s>` | turns the heading `deg` degrees (positive to the left) at an even rate over `s` seconds |
//! | `jump` | one jump press |
//! | `wait <s>` | stands still |
//!
//! The heading and the jump presses start from the desktop's at the script's time 0 (headless: heading 0, facing -Z)
//! and are cumulative, so after the last step the body keeps the heading it ended with. Locomotion stays the script's
//! after its last step, the stick at rest, until `hands stop` hands it back to the desktop's keys. The head stands
//! over the rig's origin at the desktop's eye height, looking along the heading, and each body step that starts says
//! so in the log (`hands: body walk 0 1 for 2 s`).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use pe_render::present::FrameSlot;
use pe_seams::{
    FrameView, Hand, HandFeed, HandInput, HandSource, HostTime, MoveFeed, MoveInput, ObjectClass, ObjectId, Pos,
    RigPose,
};

/// The routines `--hands` and the console's `hands` know by name.
pub const ROUTINES: &[(&str, &str)] = &[
    ("idle", "right rest 0.5\n"),
    // Through the pile at ball height, side to side three times, open.
    (
        "sweep",
        "right reach pile 1.0\nright swing 1.5 0 0 0.6\nright swing -1.5 0 0 1.2\nright swing 1.5 0 0 1.2\n\
         right swing -1.5 0 0 0.6\nright rest 1.0\n",
    ),
    // The top ball: take it, lift it 0.6 m, hold it 2 s, let it fall. The hand stays still for 0.5 s after it opens:
    // a release carries the hand's velocity just after the opening (local.rs `throw_at`), so a hand that moved away
    // at once would throw the ball.
    (
        "grab",
        "right reach top 1.0\nright wait 0.2\nright close\nright wait 0.3\nright lift 0.6 1.0\nright wait 2.0\nright open\nright wait 0.5\nright rest 1.0\n",
    ),
    // The top ball, lifted and thrown forward and up at about 4.5 m/s; the swing goes on after the open, as a
    // throwing arm does, since the release carries the hand's velocity just after the opening.
    (
        "throw",
        "right reach top 1.0\nright wait 0.2\nright close\nright wait 0.3\nright lift 0.4 0.6\nright swing 0 2 -4 0.25\n\
         right open\nright swing 0 2 -4 0.1\nright rest 1.0\n",
    ),
    // Two hands on the top ball: the left closes on it, the right 0.1 s later (taking the hold), both lift it 0.3 m,
    // the right lets go and the left holds it 1 s more (the hand-over, local.rs `submit_hands`), then lets it fall.
    (
        "twohand",
        "left reach top 1.0\nleft wait 0.2\nleft close\nleft wait 0.4\nleft lift 0.3 1.0\nleft wait 2.0\nleft open\n\
         left wait 0.5\nleft rest 1.0\nright reach top 1.0\nright wait 0.3\nright close\nright wait 0.3\n\
         right lift 0.3 1.0\nright wait 1.0\nright open\nright wait 1.5\nright rest 1.0\n",
    ),
    // Both members at one ball: the lowest-id ball, closed on, lifted 0.3 m and held 4 s. Run it on each member at once:
    // a hold is one member's, so it is a contention test (K4's R0'): one member takes the ball, the other nothing or a
    // neighbour.
    (
        "share",
        "right reach first 1.5\nright wait 0.2\nright close\nright wait 0.3\nright lift 0.3 1.0\nright wait 4.0\nright open\nright wait 0.5\nright rest 1.0\n",
    ),
];

/// The scripted hands the console's `hands` command drives, once pe-app has set them up.
static CONSOLE: OnceLock<Arc<ScriptedHands>> = OnceLock::new();

/// Sets the hands the console's `hands` command drives (pe-app's main, once).
pub fn install(h: Arc<ScriptedHands>) {
    let _ = CONSOLE.set(h);
}

/// The hands the console drives, if pe-app has set them up.
pub fn installed() -> Option<Arc<ScriptedHands>> {
    CONSOLE.get().cloned()
}

/// Where a hand rests: in front of the rig, a little to its side, at about chest height (rig frame).
pub const REST: [[f32; 3]; 2] = [[-0.25, 1.1, -0.35], [0.25, 1.1, -0.35]];

/// The largest bounding radius a `reach` aims at, in metres: a ball (0.06 m) or a spawned shape (up to 0.17 m), never
/// a floor or a wall (about 1.4 m and up).
pub const HAND_SIZED: f32 = 0.5;
/// How far from the rig a `reach` looks, in metres: the whole pit or the plane around a player, never the plane's
/// templates, parked 50 m below its floor.
pub const REACH_SPAN: f64 = 10.0;
/// With the member's own body in the view: how far from the rig's origin across the floor a target may be, in metres:
/// the spawn row (2.5 m ahead, spread across) and a little more. A routine moves a hand up to 1.4 m past its target
/// (`throw`'s swing), so from a target past 2.5 m ahead the swing is stopped at [`BODY_RANGE`]'s edge, which is no
/// hold; the throw still carries the swing's reported velocity (@ballpit-viz's review of ce8f9b2f).
pub const BODY_REACH: f64 = 3.0;
/// With the member's own body in the view: how far a hand goes from the rig's origin, across the floor and up or down,
/// in metres. Inside pe-world's 4 m (`player::MAX_HAND_OFFSET`) on every axis, at any heading.
pub const BODY_RANGE: f32 = 3.9;

/// Which target a `reach` aims at (the balls in the pit; any spawned shape on the plane).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ball {
    Top,
    First,
    Pile,
}

/// One step of one hand.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Rest(f64),
    Move([f32; 3], f64),
    Reach(Ball, f64),
    Lift(f32, f64),
    Swing([f32; 3], f64),
    Wait(f64),
    Close,
    Open,
    Drop,
}

impl Step {
    fn secs(&self) -> f64 {
        match *self {
            Step::Rest(s)
            | Step::Move(_, s)
            | Step::Reach(_, s)
            | Step::Lift(_, s)
            | Step::Swing(_, s)
            | Step::Wait(s) => s,
            Step::Close | Step::Open | Step::Drop => 0.0,
        }
    }
}

/// One step of the body's locomotion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BodyStep {
    /// The stick, x right and y forward, held for the seconds.
    Walk([f32; 2], f64),
    /// Degrees to turn, positive to the left, over the seconds.
    Turn(f64, f64),
    Jump,
    Wait(f64),
}

impl BodyStep {
    fn secs(&self) -> f64 {
        match *self {
            BodyStep::Walk(_, s) | BodyStep::Turn(_, s) | BodyStep::Wait(s) => s,
            BodyStep::Jump => 0.0,
        }
    }
}

/// The body's locomotion `t` seconds into its steps: the stick, the turn so far in degrees, and the jump presses so
/// far. Before its first step and after its last the stick is at rest; the turn and the presses are cumulative.
pub fn body_at(steps: &[BodyStep], t: f64) -> ([f32; 2], f64, u32) {
    let (mut start, mut turned, mut jumps) = (0.0, 0.0, 0u32);
    for step in steps {
        if t < start {
            break;
        }
        let secs = step.secs();
        let into = t - start;
        match *step {
            BodyStep::Walk(stick, _) if into < secs => return (stick, turned, jumps),
            BodyStep::Turn(deg, _) if into < secs => return ([0.0; 2], turned + deg * into / secs, jumps),
            BodyStep::Turn(deg, _) => turned += deg,
            BodyStep::Jump => jumps += 1,
            BodyStep::Walk(..) | BodyStep::Wait(_) => {}
        }
        start += secs;
    }
    ([0.0; 2], turned, jumps)
}

/// A script: each hand's steps, left then right, and the body's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Script {
    pub name: String,
    pub hands: [Vec<Step>; 2],
    pub body: Vec<BodyStep>,
}

/// The script a routine's name or a file's path gives: a name in [`ROUTINES`] first, then a file.
pub fn load(what: &str) -> Result<Script, String> {
    if let Some((name, text)) = ROUTINES.iter().find(|(n, _)| *n == what) {
        return parse(name, text);
    }
    let text = std::fs::read_to_string(what).map_err(|e| {
        let names: Vec<&str> = ROUTINES.iter().map(|(n, _)| *n).collect();
        format!("`{what}` is neither a routine ({}) nor a readable file: {e}", names.join(", "))
    })?;
    parse(what, &text)
}

/// Reads a script (the module's format).
pub fn parse(name: &str, text: &str) -> Result<Script, String> {
    let mut s = Script { name: name.to_string(), ..Script::default() };
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let bad = |why: &str| format!("{name} line {}: `{line}`: {why}", n + 1);
        let w: Vec<&str> = line.split_whitespace().collect();
        let hand = match w[0] {
            "left" => 0,
            "right" => 1,
            "body" => 2,
            _ => return Err(bad("a line starts with `left`, `right` or `body`")),
        };
        let num = |i: usize| -> Result<f64, String> {
            let v: f64 =
                w.get(i).ok_or_else(|| bad("a number is missing"))?.parse().map_err(|_| bad("not a number"))?;
            if v.is_finite() { Ok(v) } else { Err(bad("not a finite number")) }
        };
        let secs = |i: usize| -> Result<f64, String> {
            let v = num(i)?;
            if (0.0..=3600.0).contains(&v) { Ok(v) } else { Err(bad("seconds run from 0 to 3600")) }
        };
        let v3 =
            |i: usize| -> Result<[f32; 3], String> { Ok([num(i)? as f32, num(i + 1)? as f32, num(i + 2)? as f32]) };
        if hand == 2 {
            let unit = |i: usize| -> Result<f32, String> {
                let v = num(i)?;
                if (-1.0..=1.0).contains(&v) { Ok(v as f32) } else { Err(bad("the stick runs from -1 to 1")) }
            };
            let (step, words) = match *w.get(1).ok_or_else(|| bad("the step is missing"))? {
                "walk" => (BodyStep::Walk([unit(2)?, unit(3)?], secs(4)?), 5),
                "turn" => (BodyStep::Turn(num(2)?, secs(3)?), 4),
                "jump" => (BodyStep::Jump, 2),
                "wait" => (BodyStep::Wait(secs(2)?), 3),
                _ => return Err(bad("unknown body step")),
            };
            if w.len() != words {
                return Err(bad(&format!("this step takes {} words", words)));
            }
            s.body.push(step);
            continue;
        }
        let (step, words) = match *w.get(1).ok_or_else(|| bad("the step is missing"))? {
            "rest" => (Step::Rest(secs(2)?), 3),
            "move" => (Step::Move(v3(2)?, secs(5)?), 6),
            "reach" => {
                let ball = match w.get(2).copied() {
                    Some("top") => Ball::Top,
                    Some("first") => Ball::First,
                    Some("pile") => Ball::Pile,
                    _ => return Err(bad("reach takes `top`, `first` or `pile`")),
                };
                (Step::Reach(ball, secs(3)?), 4)
            }
            "lift" => (Step::Lift(num(2)? as f32, secs(3)?), 4),
            "swing" => (Step::Swing(v3(2)?, secs(5)?), 6),
            "wait" => (Step::Wait(secs(2)?), 3),
            "close" => (Step::Close, 2),
            "open" => (Step::Open, 2),
            "drop" => (Step::Drop, 2),
            _ => return Err(bad("unknown step")),
        };
        if w.len() != words {
            return Err(bad(&format!("this step takes {} words", words)));
        }
        s.hands[hand].push(step);
    }
    if s.hands.iter().all(Vec::is_empty) && s.body.is_empty() {
        return Err(format!("{name}: no steps"));
    }
    Ok(s)
}

/// A hand's state between steps.
#[derive(Clone, Copy, Debug, PartialEq)]
struct HandState {
    at: [f32; 3],
    closed: bool,
    tracked: bool,
}

/// A step as it was started: where the hand was, and what a `reach` chose.
#[derive(Clone, Copy, Debug)]
struct Started {
    from: HandState,
    ball: Option<ObjectId>,
    /// A `reach pile`'s point, chosen once.
    point: Option<[f32; 3]>,
}

/// One hand's play of its steps.
#[derive(Debug, Default)]
struct Track {
    steps: Vec<Step>,
    /// The steps started so far, in order, each with its start time (seconds into the script).
    started: Vec<(f64, Started)>,
    /// Where the last started step ended, once its time has passed.
    ended: Option<HandState>,
    /// The hand's discontinuity counter: new at the script's start, and again when the hand comes back after a `drop`,
    /// so neither jump is read as motion or a throw.
    discontinuity: u32,
}

/// A script being played.
struct Play {
    script: Script,
    /// The host time of the first read after the script was set: its time 0.
    t0: Option<HostTime>,
    tracks: [Track; 2],
    /// The body steps logged as started so far.
    body_logged: usize,
    /// The desktop's heading and jump presses at the script's time 0, which the body's turns and presses add to, so
    /// a window's view doesn't snap and its body doesn't jump when a script takes over.
    body_base: Option<(u32, u32)>,
}

/// The scripted hands over the desktop hand: while a script plays, its hands; otherwise the desktop's.
pub struct ScriptedHands {
    slot: Arc<FrameSlot>,
    desktop: Arc<dyn HandFeed>,
    /// The desktop's locomotion, which a script with no body steps leaves as it is (`with_moves`).
    desktop_moves: Option<Arc<dyn MoveFeed>>,
    play: Mutex<Option<Play>>,
    /// The last discontinuity counter handed out (`Track::discontinuity`).
    bumps: AtomicU32,
}

impl ScriptedHands {
    pub fn new(slot: Arc<FrameSlot>, desktop: Arc<dyn HandFeed>) -> ScriptedHands {
        ScriptedHands { slot, desktop, desktop_moves: None, play: Mutex::new(None), bumps: AtomicU32::new(0) }
    }

    /// The scripted hands as the local player's locomotion too, over the desktop's: a script's body steps while it has
    /// any, `desktop` otherwise.
    pub fn with_moves(mut self, desktop: Arc<dyn MoveFeed>) -> ScriptedHands {
        self.desktop_moves = Some(desktop);
        self
    }

    /// Plays `script` from the next read on, replacing any script playing.
    pub fn start(&self, script: Script) {
        let n = self.bumps.fetch_add(1, Ordering::Relaxed) + 1;
        let tracks = [0, 1].map(|i| Track { steps: script.hands[i].clone(), discontinuity: n, ..Track::default() });
        crate::out!(
            "hands: playing `{}` ({} left steps, {} right, {} body)",
            script.name,
            tracks[0].steps.len(),
            tracks[1].steps.len(),
            script.body.len()
        );
        *self.play.lock().expect("the play") = Some(Play { script, t0: None, tracks, body_logged: 0, body_base: None });
    }

    /// Stops the script: the desktop hand answers again.
    pub fn stop(&self) {
        if self.play.lock().expect("the play").take().is_some() {
            crate::out!("hands: stopped; the desktop hand is back");
        }
    }

    /// The console's `hands` command: `hands <routine|file>` or `hands stop`. Returns what to say.
    pub fn on_command(&self, arg: &str) -> Result<(), String> {
        match arg.trim() {
            "" => Err("`hands` takes a routine, a script file or `stop`".to_string()),
            "stop" => {
                self.stop();
                Ok(())
            }
            what => load(what).map(|s| self.start(s)),
        }
    }

    /// Whether a script is set (playing or finished).
    pub fn playing(&self) -> bool {
        self.play.lock().expect("the play").is_some()
    }
}

impl HandFeed for ScriptedHands {
    fn hand_at(&self, hand: Hand, at: HostTime) -> Option<HandInput> {
        let mut guard = self.play.lock().expect("the play");
        let Some(play) = guard.as_mut() else {
            drop(guard);
            return self.desktop.hand_at(hand, at);
        };
        let t0 = *play.t0.get_or_insert(at);
        let t = (at.0 - t0.0) as f64 / 1e9;
        let i = usize::from(hand == Hand::Right);
        let view = self.slot.newest();
        let name = play.script.name.clone();
        let (state, velocity) = play.tracks[i].at(i, t.max(0.0), view.as_deref(), &name, &self.bumps)?;
        let position = if view.as_deref().is_some_and(own_body) { in_range(state.at) } else { state.at };
        state.tracked.then_some(HandInput {
            hand,
            source: HandSource::Desktop,
            sampled_at: at,
            tracked: true,
            pose: RigPose { position, orientation: [0.0, 0.0, 0.0, 1.0] },
            linear_velocity: Some(velocity),
            angular_velocity: Some([0.0; 3]),
            grip: if state.closed { 1.0 } else { 0.0 },
            closed: state.closed,
            discontinuity: play.tracks[i].discontinuity,
            fingers: None,
        })
    }
}

impl MoveFeed for ScriptedHands {
    fn move_at(&self, at: HostTime) -> Option<MoveInput> {
        let mut guard = self.play.lock().expect("the play");
        let Some(play) = guard.as_mut().filter(|p| !p.script.body.is_empty()) else {
            drop(guard);
            return self.desktop_moves.as_ref().and_then(|d| d.move_at(at));
        };
        let t0 = *play.t0.get_or_insert(at);
        let t = ((at.0 - t0.0) as f64 / 1e9).max(0.0);
        let desktop = &self.desktop_moves;
        let (base_heading, base_jumps) = *play.body_base.get_or_insert_with(|| {
            desktop.as_ref().and_then(|d| d.move_at(at)).map_or((0, 0), |m| (m.heading, m.jumps))
        });
        // Say each step that has started, in order.
        let mut start: f64 = play.script.body[..play.body_logged].iter().map(BodyStep::secs).sum();
        while let Some(step) = play.script.body.get(play.body_logged).filter(|_| t >= start) {
            crate::out!("hands: body {}", body_text(step));
            start += step.secs();
            play.body_logged += 1;
        }
        let (stick, turned, jumps) = body_at(&play.script.body, t);
        let turns = turned / 360.0;
        let heading = base_heading.wrapping_add(((turns - turns.floor()) * 4_294_967_296.0).round() as u64 as u32);
        Some(MoveInput {
            sampled_at: at,
            stick,
            stick_yaw: 0.0,
            heading,
            jumps: base_jumps.wrapping_add(jumps),
            // Level and straight ahead in the rig: the heading turns the rig itself (pe-render's desktop look).
            head: RigPose { position: [0.0, EYE_HEIGHT, 0.0], orientation: [0.0, 0.0, 0.0, 1.0] },
            tracked: true,
        })
    }
}

/// The eye height of a scripted body's head over the rig's origin, m: the desktop walker's (pe-render
/// `DesktopMoveSettings`).
const EYE_HEIGHT: f32 = 1.6;

/// A body step as the log says it.
fn body_text(step: &BodyStep) -> String {
    match *step {
        BodyStep::Walk([x, y], s) => format!("walk {x} {y} for {s} s"),
        BodyStep::Turn(deg, s) => format!("turn {deg} deg over {s} s"),
        BodyStep::Jump => "jump".to_string(),
        BodyStep::Wait(s) => format!("wait {s} s"),
    }
}

impl Track {
    /// The hand's state and velocity `t` seconds into the script; `None` while it has no steps. Starts each step
    /// whose time has come, in order, choosing its ball from `view`.
    fn at(
        &mut self,
        side: usize,
        t: f64,
        view: Option<&FrameView>,
        script: &str,
        bumps: &AtomicU32,
    ) -> Option<(HandState, [f32; 3])> {
        if self.steps.is_empty() {
            return None;
        }
        let rest = HandState { at: REST[side], closed: false, tracked: true };
        // Start every step whose time has come.
        loop {
            let k = self.started.len();
            let (start, from) = match self.started.last() {
                None => (0.0, rest),
                Some(&(s0, st)) => {
                    let step = self.steps[k - 1];
                    let end = s0 + step.secs();
                    if k == self.steps.len() || t < end {
                        break;
                    }
                    let ended = self.ended.unwrap_or_else(|| eval(step, &st, end - s0, view, side).0);
                    (end, ended)
                }
            };
            if k == self.steps.len() {
                break;
            }
            let step = self.steps[k];
            // A hand that comes back after a `drop` is tracked again, with a new discontinuity: it jumps, it didn't move.
            let from = if !from.tracked && !matches!(step, Step::Drop | Step::Wait(_)) {
                self.discontinuity = bumps.fetch_add(1, Ordering::Relaxed) + 1;
                HandState { tracked: true, ..from }
            } else {
                from
            };
            let st = begin(step, from, view);
            log_start(script, side, step, &st, view);
            self.started.push((start, st));
            self.ended = None;
        }
        let &(s0, st) = self.started.last()?;
        let step = self.steps[self.started.len() - 1];
        let (state, v) = eval(step, &st, (t - s0).min(step.secs()), view, side);
        if t - s0 >= step.secs() {
            self.ended.get_or_insert(state);
            return Some((self.ended.unwrap_or(state), [0.0; 3]));
        }
        Some((state, v))
    }
}

/// A step's start: its ball, chosen from `view`.
fn begin(step: Step, from: HandState, view: Option<&FrameView>) -> Started {
    match step {
        Step::Reach(Ball::Pile, _) => Started { from, ball: None, point: view.and_then(pile) },
        Step::Reach(which, _) => Started { from, ball: view.and_then(|v| pick(v, which)), point: None },
        _ => Started { from, ball: None, point: None },
    }
}

/// A step `s` seconds in (clamped to its length): the hand's state and its velocity.
fn eval(step: Step, st: &Started, s: f64, view: Option<&FrameView>, side: usize) -> (HandState, [f32; 3]) {
    let from = st.from;
    let along = |to: [f32; 3], secs: f64| -> (HandState, [f32; 3]) {
        let f = if secs <= 0.0 { 1.0 } else { (s / secs).clamp(0.0, 1.0) as f32 };
        let at = [0, 1, 2].map(|i| from.at[i] + (to[i] - from.at[i]) * f);
        let v = if secs <= 0.0 { [0.0; 3] } else { [0, 1, 2].map(|i| (to[i] - from.at[i]) / secs as f32) };
        (HandState { at, ..from }, v)
    };
    match step {
        Step::Rest(secs) => along(REST[side], secs),
        Step::Move(to, secs) => along(to, secs),
        Step::Reach(_, secs) => {
            let to = st.point.or_else(|| st.ball.and_then(|b| view.and_then(|v| rig_of(v, b)))).unwrap_or(from.at);
            along(to, secs)
        }
        Step::Lift(dy, secs) => along([from.at[0], from.at[1] + dy, from.at[2]], secs),
        Step::Swing(v, _) => {
            // A read earlier than the step's start (the input lead, a throw's samples) holds at the start.
            let k = s.max(0.0) as f32;
            (HandState { at: [0, 1, 2].map(|i| from.at[i] + v[i] * k), ..from }, v)
        }
        Step::Wait(_) => (from, [0.0; 3]),
        Step::Close => (HandState { closed: true, ..from }, [0.0; 3]),
        Step::Open => (HandState { closed: false, ..from }, [0.0; 3]),
        Step::Drop => (HandState { tracked: false, ..from }, [0.0; 3]),
    }
}

/// The view's targets: shared objects with a shape, at most [`HAND_SIZED`] across and within [`REACH_SPAN`] of the
/// rig, that aren't a member's hand; with the member's own body in the view, within [`BODY_REACH`] of the rig's
/// origin across the floor.
fn targets(v: &FrameView) -> impl Iterator<Item = &pe_seams::ViewObject> {
    let rig = v.local_rig.pos;
    let body = own_body(v);
    v.objects.iter().filter(move |o| {
        o.class == ObjectClass::World
            && o.hand_of.is_none()
            && o.shape.is_some()
            && o.radius <= HAND_SIZED
            && o.pos.dist2(&rig) <= REACH_SPAN * REACH_SPAN
            && (!body || {
                let [x, _, z] = to_rig(v, (o.pos - Pos::ORIGIN).0).map(f64::from);
                x * x + z * z <= BODY_REACH * BODY_REACH
            })
    })
}

/// Whether `v` has this member's own body (S5 v1.12's own `HeadView`): its hands then go in the body's frame.
fn own_body(v: &FrameView) -> bool {
    v.heads.iter().any(|h| h.own)
}

/// A rig-frame point kept within [`BODY_RANGE`] of the rig's origin across the floor and up or down. pe-app measures a
/// body-frame hand from the head's spot on the floor (`local::body_pose`), and for scripted hands the head stands over
/// the rig's origin (headless, or the desktop walker's [0, 1.6, 0]); they never run in VR, where it can stand away.
/// A turn about +Y keeps the distance across the floor, so both turned axes stay under 4 m at any heading.
fn in_range(at: [f32; 3]) -> [f32; 3] {
    let [x, y, z] = at;
    let across = (x * x + z * z).sqrt();
    let k = if across > BODY_RANGE { BODY_RANGE / across } else { 1.0 };
    [x * k, y.clamp(-BODY_RANGE, BODY_RANGE), z * k]
}

/// The target `which` names in `v`.
fn pick(v: &FrameView, which: Ball) -> Option<ObjectId> {
    let height = |o: &pe_seams::ViewObject| (o.pos - Pos::ORIGIN).0[1];
    match which {
        Ball::Top => targets(v).max_by(|a, b| height(a).total_cmp(&height(b))).map(|o| o.id),
        Ball::First => targets(v).min_by_key(|o| o.id.to_u128()).map(|o| o.id),
        Ball::Pile => None,
    }
}

/// The targets' centre in the rig frame, 0.25 m above the lowest one's centre.
fn pile(v: &FrameView) -> Option<[f32; 3]> {
    let (mut sum, mut low, mut n) = ([0.0f64; 3], f64::INFINITY, 0usize);
    for o in targets(v) {
        let p = (o.pos - Pos::ORIGIN).0;
        (0..3).for_each(|i| sum[i] += p[i]);
        low = low.min(p[1]);
        n += 1;
    }
    if n == 0 {
        return None;
    }
    let world = [sum[0] / n as f64, low + 0.25, sum[2] / n as f64];
    Some(to_rig(v, world))
}

/// `o`'s centre in the local rig's frame.
fn rig_of(v: &FrameView, o: ObjectId) -> Option<[f32; 3]> {
    let p = v.objects.iter().find(|x| x.id == o)?.pos;
    Some(to_rig(v, (p - Pos::ORIGIN).0))
}

/// A world point (absolute metres) in the local rig's frame: the inverse of local.rs's `world_pose`.
fn to_rig(v: &FrameView, world: [f64; 3]) -> [f32; 3] {
    let rig = &v.local_rig;
    let o = (rig.pos - Pos::ORIGIN).0;
    let d = [0, 1, 2].map(|i| (world[i] - o[i]) as f32);
    let q = rig.rotation;
    let r = crate::local::rotate([-q[0], -q[1], -q[2], q[3]], d);
    let s = if rig.scale.abs() > 1e-6 { rig.scale } else { 1.0 };
    r.map(|c| c / s)
}

fn log_start(script: &str, side: usize, step: Step, st: &Started, view: Option<&FrameView>) {
    let hand = ["left", "right"][side];
    let target = match step {
        Step::Reach(Ball::Pile, _) => match st.point {
            Some(p) => format!(": the pile at {:.2?} (rig)", p),
            None => ": no targets in view, so the hand stays".to_string(),
        },
        Step::Reach(_, _) => match (st.ball, st.ball.and_then(|b| view.and_then(|v| rig_of(v, b)))) {
            (Some(b), Some(p)) => format!(": object {:#034x} at {:.2?} (rig)", b.to_u128(), p),
            _ => ": no target in view, so the hand stays".to_string(),
        },
        _ => String::new(),
    };
    crate::out!("hands: {script}: {hand} {step:?}{target}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_routine_parses() {
        for (name, _) in ROUTINES {
            let s = load(name).expect(name);
            assert!(!s.hands[1].is_empty(), "{name} moves the right hand");
        }
    }

    #[test]
    fn a_script_reads_each_step_and_refuses_what_it_cannot_read() {
        let s = parse("t", "# a comment\nright move 0 1 -0.5 2 # inline\nleft wait 1\nright close\nleft drop\n")
            .expect("parsed");
        assert_eq!(s.hands[1], [Step::Move([0.0, 1.0, -0.5], 2.0), Step::Close]);
        assert_eq!(s.hands[0], [Step::Wait(1.0), Step::Drop]);
        for bad in [
            "middle close",
            "right fly 1",
            "right move 0 1 2",
            "right wait -1",
            "right wait x",
            "right close now",
            "right reach bottom 1",
            "",
        ] {
            assert!(parse("t", bad).is_err(), "`{bad}` refused");
        }
    }

    /// A feed whose desktop hand is never asked while a script plays.
    struct Never;
    impl HandFeed for Never {
        fn hand_at(&self, _: Hand, _: HostTime) -> Option<HandInput> {
            None
        }
    }

    fn secs(s: f64) -> HostTime {
        HostTime(1_000_000_000 + (s * 1e9) as i64)
    }

    /// A desktop locomotion that always walks forward with heading 7: what a script with no body steps hands back.
    struct Forward;
    impl MoveFeed for Forward {
        fn move_at(&self, at: HostTime) -> Option<MoveInput> {
            Some(MoveInput {
                sampled_at: at,
                stick: [0.0, 1.0],
                stick_yaw: 0.0,
                heading: 7,
                jumps: 3,
                head: RigPose { position: [0.0, 1.6, 0.0], orientation: [0.0, 0.0, 0.0, 1.0] },
                tracked: true,
            })
        }
    }

    #[test]
    fn body_lines_read_each_step_and_refuse_what_they_cannot_read() {
        let s = parse("t", "body walk 0 1 2\nbody turn 180 0.5\nbody jump\nbody wait 1\n").expect("a body-only script");
        assert_eq!(
            s.body,
            [BodyStep::Walk([0.0, 1.0], 2.0), BodyStep::Turn(180.0, 0.5), BodyStep::Jump, BodyStep::Wait(1.0)]
        );
        assert!(s.hands.iter().all(Vec::is_empty), "no hand steps");
        for bad in [
            "body walk 0 1.5 1",
            "body walk 0 1",
            "body turn 90",
            "body jump high",
            "body fly 1",
            "body wait -1",
            "body",
        ] {
            assert!(parse("t", bad).is_err(), "`{bad}` refused");
        }
    }

    #[test]
    fn the_body_walks_then_turns_at_an_even_rate_and_keeps_its_heading_after_the_last_step() {
        let steps = [BodyStep::Walk([0.5, 1.0], 2.0), BodyStep::Turn(90.0, 1.0), BodyStep::Jump, BodyStep::Wait(1.0)];
        assert_eq!(body_at(&steps, 0.0), ([0.5, 1.0], 0.0, 0));
        assert_eq!(body_at(&steps, 1.9), ([0.5, 1.0], 0.0, 0));
        assert_eq!(body_at(&steps, 2.5), ([0.0, 0.0], 45.0, 0), "halfway through the turn, the stick let go");
        assert_eq!(body_at(&steps, 3.0), ([0.0, 0.0], 90.0, 1), "the turn done, the jump pressed");
        assert_eq!(body_at(&steps, 100.0), ([0.0, 0.0], 90.0, 1), "after the last step");
        assert_eq!(body_at(&[], 1.0), ([0.0, 0.0], 0.0, 0));
    }

    #[test]
    fn body_steps_stand_in_for_the_desktops_locomotion_and_a_script_without_them_leaves_it() {
        let h = ScriptedHands::new(Arc::new(FrameSlot::new()), Arc::new(Never)).with_moves(Arc::new(Forward));
        assert_eq!(h.move_at(secs(0.0)).map(|m| m.heading), Some(7), "no script: the desktop's");
        h.start(parse("hands", "right close\n").expect("parsed"));
        assert_eq!(h.move_at(secs(0.0)).map(|m| m.heading), Some(7), "a script with no body steps: the desktop's");
        h.start(parse("body", "body walk 0 1 1\nbody turn 180 1\nbody jump\n").expect("parsed"));
        let m = h.move_at(secs(10.0)).expect("the body's");
        assert_eq!(
            (m.stick, m.heading, m.jumps),
            ([0.0, 1.0], 7, 3),
            "time 0 is the first read: walking from the desktop's"
        );
        let m = h.move_at(secs(11.5)).expect("the body's");
        assert_eq!((m.stick, m.heading, m.jumps), ([0.0, 0.0], 7 + (1 << 30), 3), "a quarter turn, half way through");
        let m = h.move_at(secs(13.0)).expect("the body's");
        assert_eq!((m.stick, m.heading, m.jumps), ([0.0, 0.0], 7 + (1 << 31), 4), "facing +Z, one jump");
        assert_eq!(m.head.orientation, [0.0, 0.0, 0.0, 1.0], "the heading turns the rig, not the head");
        h.stop();
        assert_eq!(h.move_at(secs(14.0)).map(|m| m.heading), Some(7), "stopped: the desktop's again");
        let alone = ScriptedHands::new(Arc::new(FrameSlot::new()), Arc::new(Never));
        assert_eq!(alone.move_at(secs(0.0)), None, "no desktop locomotion: none");
    }

    #[test]
    fn a_script_plays_its_steps_in_time_and_holds_its_last_pose() {
        let h = ScriptedHands::new(Arc::new(FrameSlot::new()), Arc::new(Never));
        assert!(h.hand_at(Hand::Right, secs(0.0)).is_none(), "no script: the desktop answers");
        h.start(
            parse("t", "right move 0.25 1.1 -1.35 1\nright close\nright lift 0.5 0.5\nright open\n").expect("parsed"),
        );
        let at = |s: f64| h.hand_at(Hand::Right, secs(s)).expect("tracked");
        let r0 = at(0.0);
        assert_eq!((r0.pose.position, r0.closed), (REST[1], false), "from rest");
        let mid = at(0.5);
        assert!((mid.pose.position[2] - -0.85).abs() < 1e-4, "half way: {:?}", mid.pose.position);
        assert!((mid.linear_velocity.expect("v")[2] - -1.0).abs() < 1e-4);
        let up = at(1.25);
        assert!(up.closed, "closed after the move");
        assert!((up.pose.position[1] - 1.35).abs() < 1e-4, "lifting: {:?}", up.pose.position);
        let end = at(5.0);
        assert!(!end.closed, "opened at the end");
        assert!((end.pose.position[1] - 1.6).abs() < 1e-4 && (end.pose.position[2] - -1.35).abs() < 1e-4);
        assert_eq!(end.linear_velocity, Some([0.0; 3]), "still after the last step");
        assert!(h.hand_at(Hand::Left, secs(1.0)).is_none(), "the left hand has no steps: absent");
        assert_eq!(end.discontinuity, 1, "a script's start is a discontinuity");
        h.stop();
        assert!(h.hand_at(Hand::Right, secs(6.0)).is_none(), "stopped: the desktop answers again");
    }

    #[test]
    fn a_dropped_hand_comes_back_with_a_new_discontinuity() {
        let h = ScriptedHands::new(Arc::new(FrameSlot::new()), Arc::new(Never));
        h.start(
            parse(
                "t",
                "right wait 1
right drop
right wait 1
right move 0 1 -1 1
",
            )
            .expect("parsed"),
        );
        let first = h.hand_at(Hand::Right, secs(0.0)).expect("tracked").discontinuity;
        assert!(h.hand_at(Hand::Right, secs(1.5)).is_none(), "dropped: absent");
        let back = h.hand_at(Hand::Right, secs(2.5)).expect("back after the drop");
        assert_ne!(back.discontinuity, first, "the jump back is a discontinuity");
        assert!(h.hand_at(Hand::Right, secs(1.5)).is_some_and(|r| r.tracked), "an earlier read holds the step's start");
    }

    #[test]
    fn a_swing_read_before_its_start_holds_at_the_start() {
        let h = ScriptedHands::new(Arc::new(FrameSlot::new()), Arc::new(Never));
        h.start(
            parse(
                "t",
                "right wait 1
right swing 0 0 -4 1
",
            )
            .expect("parsed"),
        );
        assert_eq!(
            h.hand_at(Hand::Right, secs(0.0)).expect("tracked").pose.position,
            REST[1],
            "time 0: the first read"
        );
        let at_start = h.hand_at(Hand::Right, secs(1.0)).expect("tracked").pose.position;
        let later = h.hand_at(Hand::Right, secs(1.5)).expect("tracked").pose.position;
        let earlier = h.hand_at(Hand::Right, secs(0.9)).expect("tracked").pose.position;
        assert_eq!(at_start, REST[1]);
        assert!((later[2] - (REST[1][2] - 2.0)).abs() < 1e-4);
        assert_eq!(earlier, REST[1], "no extrapolation backwards");
    }

    /// A shared object at `at` (metres from the origin) with `shape` and bounding radius `radius`.
    fn object(id: u128, at: [f64; 3], shape: Option<pe_seams::Shape>, radius: f32) -> pe_seams::ViewObject {
        pe_seams::ViewObject {
            id: ObjectId::from_u128(id),
            class: ObjectClass::World,
            pos: Pos::ORIGIN.checked_add(pe_seams::Offset(at)).expect("in range"),
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            shape,
            light: None,
            sound: None,
            drawn: None,
            face: None,
            file: None,
            radius,
            hand_of: None,
            body_of: None,
            held_by: None,
            grip: None,
            fingers: None,
            flags: pe_seams::ViewFlags::default(),
            version: None,
        }
    }

    /// The friend test's plane (pe-world `plane_on`): `reach` aims at the spawned shapes of every kind, never at the
    /// floor, the lamp, a member's hand or the templates parked 50 m below; and in the ball pit, at the balls only.
    #[test]
    fn a_reach_aims_at_any_spawned_shape_on_the_plane_and_at_the_balls_in_the_pit() {
        use pe_seams::Shape;
        let clock = crate::clock::LocalClock::new(HostTime(0), pe_seams::SimRate::new(60).expect("a rate"));
        let mut v = (*crate::standin::view_at(&clock, pe_seams::Frame(0))).clone();
        let half = |h: f32| Some(Shape::Box { half_extents: [h; 3] });
        let mut hand = object(1, [0.2, 1.1, -0.3], Some(Shape::Sphere { radius: 0.05 }), 0.05);
        hand.hand_of = Some((pe_seams::MemberKey::LOGIC, Hand::Right));
        let lamp = object(2, [0.0, 3.0, 0.0], None, 0.0);
        let floor = object(3, [0.0, -0.5, 0.0], Some(Shape::Box { half_extents: [10.0, 0.5, 10.0] }), 14.2);
        // The templates, 50 m below, each as small as what is spawned from it.
        let template_box = object(4, [-1.5, -49.9, 0.0], half(0.1), 0.17);
        let template_sphere = object(5, [-0.5, -49.9, 0.0], Some(Shape::Sphere { radius: 0.1 }), 0.1);
        // Spawned in front of the rig: a box, a capsule (the lowest id of the spawned shapes) and a stack's top box.
        let spawned_box = object(9, [0.0, 0.1, -1.0], half(0.1), 0.17);
        let capsule = object(7, [0.3, 0.17, -1.0], Some(Shape::Capsule { radius: 0.07, half_height: 0.1 }), 0.17);
        let stack_top = object(8, [-0.3, 0.55, -1.0], half(0.075), 0.13);
        v.objects = vec![hand, lamp, floor, template_box, template_sphere, capsule, stack_top, spawned_box].into();
        let ids = |v: &FrameView| targets(v).map(|o| o.id.to_u128()).collect::<Vec<_>>();
        assert_eq!(ids(&v), [7, 8, 9], "the spawned shapes only");
        assert_eq!(pick(&v, Ball::First), Some(ObjectId::from_u128(7)), "the lowest id: the capsule");
        assert_eq!(pick(&v, Ball::Top), Some(ObjectId::from_u128(8)), "the highest: the stack's top box");
        let p = pile(&v).expect("a pile");
        assert!((p[1] - (0.1 + 0.25) as f32).abs() < 1e-4 && (p[2] + 1.0).abs() < 1e-4, "above the lowest: {p:?}");
        // Nothing spawned yet: no target, so a reach holds still (never the templates).
        v.objects = v.objects.iter().filter(|o| o.id.to_u128() < 6).cloned().collect();
        assert_eq!((ids(&v), pick(&v, Ball::Top), pile(&v)), (vec![], None, None));
        // The ball pit: the balls, never its walls (about 1.4 m across) or its floor.
        let wall = object(10, [1.25, 0.6, 0.0], Some(Shape::Box { half_extents: [0.05, 0.6, 1.25] }), 1.38);
        let ball = object(11, [0.0, 0.06, -0.8], Some(Shape::Sphere { radius: 0.06 }), 0.06);
        v.objects = vec![wall, ball].into();
        assert_eq!(ids(&v), [11], "the ball only");
    }

    /// With the member's own body in the view (the plane), a reach aims only at shapes within [`BODY_REACH`] across the
    /// floor, and a hand that follows a target farther stays within [`BODY_RANGE`], inside pe-world's 4 m: K4's R4'a,
    /// where `share`'s lowest id was a shape thrown 7 m away, and neither member's hand made an entry for 6 s.
    #[test]
    fn with_a_body_a_reach_aims_within_reach_and_the_hand_stays_in_range() {
        use pe_seams::Shape;
        let clock = crate::clock::LocalClock::new(HostTime(0), pe_seams::SimRate::new(60).expect("a rate"));
        let mut v = (*crate::standin::view_at(&clock, pe_seams::Frame(0))).clone();
        let half = |h: f32| Some(Shape::Box { half_extents: [h; 3] });
        // The lowest id thrown 7 m away; the rest in the spawn row, 2.5 m in front.
        let thrown = object(5, [0.0, 0.1, -7.0], half(0.1), 0.17);
        let near = object(7, [0.3, 0.1, -2.5], half(0.1), 0.17);
        let top = object(8, [-0.3, 0.55, -2.5], half(0.075), 0.13);
        v.objects = vec![thrown, near, top].into();
        let ids = |v: &FrameView| targets(v).map(|o| o.id.to_u128()).collect::<Vec<_>>();
        assert_eq!(ids(&v), [5, 7, 8], "no body (the ball pit's way): everything within 10 m");
        v.heads = vec![pe_seams::HeadView {
            member: pe_seams::MemberKey([1; 32]),
            body: ObjectId::from_u128(99),
            pos: Pos::ORIGIN.checked_add(pe_seams::Offset([0.0, 1.6, 0.0])).expect("in range"),
            rotation: [0.0, 0.0, 0.0, 1.0],
            own: true,
            away: false,
        }];
        assert_eq!(ids(&v), [7, 8], "with a body: within 3 m across the floor");
        assert_eq!(pick(&v, Ball::First), Some(ObjectId::from_u128(7)), "share's lowest id is one in reach");
        // A hand sent past the range is kept at its edge, and only with a body.
        let slot = Arc::new(FrameSlot::new());
        let h = ScriptedHands::new(slot.clone(), Arc::new(Never));
        h.start(parse("t", "right move 0 1 -6 0.1\nright wait 5\n").expect("parsed"));
        let _ = h.hand_at(Hand::Right, secs(0.0));
        let no_body = h.hand_at(Hand::Right, secs(1.0)).expect("tracked").pose.position;
        assert!((no_body[2] + 6.0).abs() < 1e-4, "no view: where the script put it, {no_body:?}");
        slot.publish(Arc::new(v));
        let p = h.hand_at(Hand::Right, secs(2.0)).expect("tracked").pose.position;
        assert!((p[0] * p[0] + p[2] * p[2]).sqrt() <= BODY_RANGE + 1e-4 && p[2] < -3.8, "at the edge: {p:?}");
        assert!((p[1] - 1.0).abs() < 1e-4, "its height kept: {p:?}");
    }

    #[test]
    fn steps_whose_time_passed_unread_still_start_in_order() {
        let h = ScriptedHands::new(Arc::new(FrameSlot::new()), Arc::new(Never));
        h.start(parse("t", "right close\nright wait 0.1\nright open\nright wait 0.1\nright drop\n").expect("parsed"));
        assert!(h.hand_at(Hand::Right, secs(0.0)).expect("tracked").closed);
        assert!(h.hand_at(Hand::Right, secs(10.0)).is_none(), "skipped ahead to the drop: absent");
    }
}
