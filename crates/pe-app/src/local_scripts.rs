//! This machine's local scripts, on a thread of their own (docs/spec/logic.md 7.5): pe-replica's [`LocalHost`], fed the
//! newest predicted state by the simulation and the display's frames by the renderer.
//!
//! Nobody waits for it (DR5): both feeds leave their newest in a mailbox and go on, and a feed that comes while a pass
//! runs replaces the one before it. What a pass wrote is in the player's own values once it ends, for the publisher's
//! next sample and the next frame drawn.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use pe_logic::run::local::Placed;
use pe_render::placements::{Placement, Placements};
use pe_replica::local_values::SharedValues;
use pe_replica::logic::ModuleInbox;
use pe_replica::logic::local_host::{LocalHost, LocalNotes, MAX_MOVED, MAX_MOVED_BY_ALL, Moved};
use pe_seams::{FrameClock, Hash, HostTime, MemberKey, ObjectId};
use pe_world::WorldSnapshot;

#[derive(Default)]
struct Mail {
    state: Option<(Arc<WorldSnapshot>, HostTime)>,
    /// The newest display frame: when it was asked for, and the moment its pass runs for.
    frame: Option<(HostTime, HostTime)>,
    notes: LocalNotes,
    stop: bool,
    /// The moments the last two display frames are shown at, the newer first.
    shown: [Option<HostTime>; 2],
    /// The last passes' placements, each with the moment it was made for, the newest last.
    placed: VecDeque<(HostTime, Made)>,
}

/// One pass's placements as the renderer takes them, built once here so a frame only clones the `Arc`, and the script
/// of each.
#[derive(Clone, Default)]
struct Made {
    by: BTreeMap<ObjectId, Hash>,
    shown: Arc<Placements>,
}

impl Made {
    fn new(m: Moved) -> Made {
        let by = m.placed.iter().map(|(o, (script, _))| (*o, *script)).collect();
        let placed = m.placed.iter().map(|(o, (_, p))| (*o, shown_as(p))).collect();
        Made { by, shown: Arc::new(Placements { placed, under: m.under }) }
    }
}

/// A frame whose pass is late draws the newest placements made for one of this many frames before it, then none.
const REUSED_FOR: i64 = 3;
/// How many passes' placements are kept: those, this frame's and the next one's.
const KEPT: usize = REUSED_FOR as usize + 2;

impl Mail {
    /// The display's period, from its last two frames: from 2 ms (500 Hz) to 50 ms. None before there are two. A dropped
    /// frame doubles it once: that pass is made for a frame too late, and the next frame draws the older placements.
    fn period(&self) -> Option<i64> {
        let [Some(a), Some(b)] = self.shown else { return None };
        Some((a.0 - b.0).clamp(2_000_000, 50_000_000))
    }

    /// A display frame starts at `now`, to be shown at `shown`. Its pass is for the frame after it, so that one's
    /// placements are ready when it is drawn (logic.md 7.5).
    fn display_frame(&mut self, now: HostTime, shown: HostTime) {
        self.shown = [Some(shown), self.shown[0]];
        self.frame = Some((now, HostTime(shown.0 + self.period().unwrap_or(0))));
    }

    /// The placements for the frame shown last: the newest made for it or an earlier one, if not too old.
    fn placements(&self) -> Option<&Arc<Placements>> {
        let (shown, period) = (self.shown[0]?.0, self.period().unwrap_or(50_000_000));
        let (at, made) = self.placed.iter().rev().find(|(at, _)| at.0 <= shown + period / 2)?;
        (shown - at.0 <= REUSED_FOR * period + period / 2).then_some(&made.shown)
    }

    /// The scripts that faulted, in whichever pass, lose what they placed before. (A link under an object no longer
    /// placed moves nothing.)
    fn faulted(&mut self, scripts: &[Hash]) {
        for (_, m) in &mut self.placed {
            if m.by.values().any(|s| scripts.contains(s)) {
                m.by.retain(|_, s| !scripts.contains(s));
                let by = &m.by;
                Arc::make_mut(&mut m.shown).placed.retain(|o, _| by.contains_key(o));
            }
        }
    }

    /// A per-frame pass for `at` ended.
    fn made(&mut self, at: HostTime, made: Made) {
        self.placed.push_back((at, made));
        while self.placed.len() > KEPT {
            self.placed.pop_front();
        }
    }
}

#[derive(Default)]
struct Mailbox {
    mail: Mutex<Mail>,
    came: Condvar,
}

impl Mailbox {
    fn lock(&self) -> MutexGuard<'_, Mail> {
        self.mail.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The thread the display's frames go to: the present session's, if it runs one. One for the process, as the renderer
/// outlives sessions and shows one domain at a time.
static SHOWN: Mutex<Option<Arc<Mailbox>>> = Mutex::new(None);

/// The renderer starts a frame at `now`, to be shown at `shown`. It costs two short locks and never waits for a pass.
pub fn display_frame(now: HostTime, shown: HostTime) {
    let to = SHOWN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(b) = to {
        b.lock().display_frame(now, shown);
        b.came.notify_one();
    }
}

/// Where the local scripts place objects in the frame started last ([`display_frame`]): what the renderer asks once it
/// builds that frame's scene. It costs two short locks.
pub fn placements() -> Arc<Placements> {
    let from = SHOWN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(b) = from else { return Arc::default() };
    let m = b.lock();
    m.placements().cloned().unwrap_or_default()
}

/// The runner's placement as the renderer takes it.
fn shown_as(p: &Placed) -> Placement {
    use pe_logic::run::local::{Space, Takes};
    use pe_render::placements as r;
    let space = match p.space {
        Space::Own => r::Space::Own,
        Space::World(at) => r::Space::World(at),
        Space::Of(o, Takes::Position) => r::Space::Of(o, r::Takes::Position),
        Space::Of(o, Takes::Pose) => r::Space::Of(o, r::Takes::Pose),
        Space::Of(o, Takes::PoseAndScale) => r::Space::Of(o, r::Takes::PoseAndScale),
    };
    Placement { space, offset: p.offset, rotation: p.rotation, scale: p.scale }
}

/// The thread's handle. Dropping it stops the thread at the end of its pass, and waits for that.
pub struct LocalScripts {
    mailbox: Arc<Mailbox>,
    /// The last state fed had a local script: the next is fed even without one, so a removed script stops.
    fed: AtomicBool,
    thread: Option<JoinHandle<()>>,
}

impl LocalScripts {
    /// Starts the thread for player `me`: `inbox` is the session's module set, `values` the player's own values, and
    /// `clock` the session's.
    pub fn spawn(
        inbox: &ModuleInbox,
        me: MemberKey,
        values: SharedValues,
        clock: Arc<dyn FrameClock>,
    ) -> std::io::Result<LocalScripts> {
        let mailbox = Arc::new(Mailbox::default());
        let (b, inbox) = (mailbox.clone(), inbox.clone());
        let thread = std::thread::Builder::new()
            .name("local-scripts".into())
            .stack_size(inbox.thread_stack())
            .spawn(move || run(&b, LocalHost::new(&inbox, me, clock.rate_hz(), values), &*clock))?;
        Ok(LocalScripts { mailbox, fed: AtomicBool::new(false), thread: Some(thread) })
    }

    /// The display's frames come here from now on: this session's domain is the one shown.
    pub fn show(&self) {
        *SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.mailbox.clone());
    }

    /// The simulation's newest predicted state, at `now`. A world without a local script wakes nobody.
    pub fn state(&self, world: Arc<WorldSnapshot>, now: HostTime) {
        let some = world.modules().values().any(|m| m.local);
        if !self.fed.swap(some, Ordering::Relaxed) && !some {
            return;
        }
        self.mailbox.lock().state = Some((world, now));
        self.mailbox.came.notify_one();
    }

    /// What each local script does here, as of the last state ([`crate::scripts`] says it).
    pub fn notes(&self) -> LocalNotes {
        self.mailbox.lock().notes.clone()
    }
}

impl Drop for LocalScripts {
    fn drop(&mut self) {
        SHOWN.lock().unwrap_or_else(|e| e.into_inner()).take_if(|b| Arc::ptr_eq(b, &self.mailbox));
        self.mailbox.lock().stop = true;
        self.mailbox.came.notify_one();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(b: &Mailbox, mut host: LocalHost, clock: &dyn FrameClock) {
    // The scripts whose last pass moved too many objects: said once, until one moves fewer.
    let mut over: Vec<Hash> = Vec::new();
    loop {
        let (state, frame) = {
            let mut m = b.lock();
            while m.state.is_none() && m.frame.is_none() && !m.stop {
                m = b.came.wait(m).unwrap_or_else(|e| e.into_inner());
            }
            if m.stop {
                return;
            }
            (m.state.take(), m.frame.take())
        };
        // The state first, so the frame's pass runs over the newest one.
        let mut passes = Vec::new();
        let mut made = None;
        let stepped = state.is_some();
        if let Some((world, now)) = state {
            passes.extend(host.state(world, now, |f| clock.host_time_of(f)));
        }
        if let Some((now, shown)) = frame
            && let Some(pass) = host.display_frame(now, shown)
        {
            let moved = host.moved(&pass);
            for script in moved.over.iter().filter(|s| !over.contains(s)) {
                crate::out!(
                    "scripts: local script {} moves too many objects in the picture, those under what it places \
                     included (at most {MAX_MOVED} for one script and {MAX_MOVED_BY_ALL} for all); its placements \
                     are dropped until it moves fewer",
                    short(script)
                );
            }
            over.clone_from(&moved.over);
            made = Some((shown, Made::new(moved)));
            passes.push(pass);
        }
        // A step pass's faults too: a script that stopped leaves nothing in the picture.
        let faulted: Vec<Hash> = passes.iter().flat_map(|p| &p.faults).map(|(s, _, _)| *s).collect();
        if made.is_some() || !faulted.is_empty() {
            let mut m = b.lock();
            m.faulted(&faulted);
            if let Some((at, made)) = made {
                m.made(at, made);
            }
        }
        for p in &passes {
            for (script, system, why) in &p.dropped {
                crate::out!("scripts: local script {}'s {system}: {why}; the write was dropped", short(script));
            }
        }
        if stepped || passes.iter().any(|p| !p.faults.is_empty()) {
            let notes = host.notes();
            b.lock().notes = notes;
        }
    }
}

fn short(script: &pe_seams::Hash) -> String {
    crate::scripts::short(&script.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_logic::run::local::Space;

    const P: i64 = 10_000_000;

    fn made(object: u128, script: u8) -> Made {
        let p = Placed { space: Space::Own, offset: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3] };
        let (o, child) = (ObjectId::from_u128(object), ObjectId::from_u128(object + 1000));
        let placed = BTreeMap::from([(o, (Hash([script; 32]), p))]);
        Made::new(Moved { placed, under: BTreeMap::from([(child, o)]), over: vec![] })
    }

    fn drawn(m: &Mail) -> Option<Vec<u128>> {
        m.placements().map(|p| p.placed.keys().map(|o| o.to_u128()).collect())
    }

    /// A frame draws the placements made for its own moment, never the next one's; a late pass's frames draw the last
    /// ones for three frames, then none; and a script that faults loses what it placed at once.
    #[test]
    fn a_frame_draws_the_placements_made_for_it_and_bridges_a_late_pass_for_three_frames() {
        let mut m = Mail::default();
        m.display_frame(HostTime(0), HostTime(P));
        assert_eq!(m.frame, Some((HostTime(0), HostTime(P))), "no period known yet");
        m.display_frame(HostTime(P), HostTime(2 * P));
        assert_eq!(m.frame, Some((HostTime(P), HostTime(3 * P))), "one frame ahead");
        assert_eq!(drawn(&m), None);
        m.made(HostTime(2 * P), made(2, 1));
        m.made(HostTime(3 * P), made(3, 1));
        assert_eq!(drawn(&m), Some(vec![2]), "this frame's, not the next one's");
        for f in 3..=6 {
            m.display_frame(HostTime((f - 1) * P), HostTime(f * P));
            assert_eq!(drawn(&m), Some(vec![3]), "frame {f}");
        }
        m.display_frame(HostTime(6 * P), HostTime(7 * P));
        assert_eq!(drawn(&m), None, "four frames late");
        m.made(HostTime(7 * P), made(7, 1));
        assert_eq!(drawn(&m), Some(vec![7]));
        // The renderer may still hold the last frame's: a fault, in a step pass even, takes them from the next one.
        let held = m.placements().cloned().expect("the pass");
        m.faulted(&[Hash([1; 32])]);
        assert_eq!((drawn(&m), held.placed.len()), (Some(vec![]), 1), "its script faulted");
        m.made(HostTime(8 * P), made(8, 2));
        m.faulted(&[Hash([1; 32])]);
        m.display_frame(HostTime(7 * P), HostTime(8 * P));
        assert_eq!(drawn(&m), Some(vec![8]), "another's stay");
        assert!(m.placed.len() <= KEPT);
    }
}
