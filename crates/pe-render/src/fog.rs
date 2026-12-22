//! The fog closing in (render.md 6): what an Enter plays before this machine is present in another domain. The app asks
//! for it over the world drawn now ([`Fog::close`]) and changes worlds once it is shut ([`Fog::shut`]); the presenter
//! draws it, by this machine's display clock ([`crate::present::Presenter::set_fog`]). The new world then comes out of
//! the same fog, as every world does (the reveal). It is display only: nothing simulated reads it.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long the fog takes to close in, and to recede if it is called off, in seconds of display time [I, to judge in
/// VR].
pub const CLOSE_SECS: f64 = 1.5;

/// Without a frame drawn for this long (a window that isn't drawn, a headset taken off), the fog counts as shut: nobody
/// sees the change of world.
pub const UNSEEN: Duration = Duration::from_millis(500);

/// The most display time one frame moves the fog on by, so a frame that comes late shows it closing, not closed.
const MAX_STEP: f64 = 0.1;

/// How much of the closing brings the fog to the white void's density (a veil of 1); the rest shuts it (2). About each
/// part's share of the logarithm of the density, from the home's mist on, so the fog comes nearer at an even pace.
const TO_VOID: f64 = 0.75;

/// The veil ([`crate::scene::Environment::veil`]) at `x` of the way closed, 0 to 1: eased at both ends, 2 when shut.
pub fn closing_veil(x: f64) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let s = x * x * (3.0 - 2.0 * x);
    (if s <= TO_VOID { s / TO_VOID } else { 1.0 + (s - TO_VOID) / (1.0 - TO_VOID) }) as f32
}

/// What the app and the presenter share: the world the fog is asked to close over, and how far it is.
#[derive(Debug)]
pub struct Fog {
    state: Mutex<State>,
    unseen: Duration,
}

impl Default for Fog {
    fn default() -> Self {
        Fog::with_unseen(UNSEEN)
    }
}

#[derive(Debug, Default)]
struct State {
    /// The world it closes over ([`crate::present::Batch::world`]), and since when. One that isn't the current world
    /// any more asks for nothing.
    asked: Option<(u64, Instant)>,
    /// The world a frame was drawn over with the fog shut, since it was asked for.
    shut: Option<u64>,
    /// When a presenter last drew a frame; `None` until one draws with this fog.
    drawn: Option<Instant>,
}

impl Fog {
    /// One that counts as shut without a frame drawn for `unseen` ([`UNSEEN`]; a test that draws none sets longer).
    pub fn with_unseen(unseen: Duration) -> Fog {
        Fog { state: Mutex::default(), unseen }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Close in over `world`, the one drawn now.
    pub fn close(&self, world: u64) {
        let mut s = self.state();
        (s.asked, s.shut) = (Some((world, Instant::now())), None);
    }

    /// Recede, where it closes or has closed.
    pub fn open(&self) {
        let mut s = self.state();
        (s.asked, s.shut) = (None, None);
    }

    /// Whether it is asked to close over `world`.
    pub fn closing(&self, world: u64) -> bool {
        self.state().asked.is_some_and(|(w, _)| w == world)
    }

    /// Whether the player sees nothing of `world` any more: a frame was drawn with the fog shut over it, or none is
    /// being drawn at all ([`UNSEEN`], or no presenter: a headless run).
    pub fn shut(&self, world: u64) -> bool {
        let s = self.state();
        let Some((_, since)) = s.asked.filter(|(w, _)| *w == world) else { return false };
        s.shut == Some(world) || s.drawn.is_none_or(|at| at.max(since).elapsed() >= self.unseen)
    }

    /// (The presenter) A frame of `world` is drawn, the fog shut in it or not.
    pub fn drew(&self, world: u64, shut: bool) {
        let mut s = self.state();
        s.drawn = Some(Instant::now());
        if shut && s.asked.is_some_and(|(w, _)| w == world) {
            s.shut = Some(world);
        }
    }
}

/// The presenter's side: how far the fog has closed, by the display clock.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Closing {
    x: f64,
    at: Option<pe_seams::HostTime>,
}

impl Closing {
    /// The veil at the display time `now`, closing in (`to_shut`) or receding.
    pub(crate) fn veil(&mut self, to_shut: bool, now: pe_seams::HostTime) -> f32 {
        let dt = self.at.replace(now).map_or(0.0, |at| now.secs_since(at).clamp(0.0, MAX_STEP));
        let step = dt / CLOSE_SECS;
        self.x = (if to_shut { self.x + step } else { self.x - step }).clamp(0.0, 1.0);
        closing_veil(self.x)
    }

    pub(crate) fn is_shut(&self) -> bool {
        self.x >= 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// It never thins on the way in, has no step a frame would show as a jump, and ends shut.
    #[test]
    fn the_fog_closes_in_evenly() {
        assert_eq!((closing_veil(0.0), closing_veil(1.0)), (0.0, 2.0));
        let mut last = 0.0;
        for i in 1..=1_000 {
            let v = closing_veil(f64::from(i) / 1_000.0);
            assert!(v >= last && v - last < 0.006, "at {i}: {last} to {v}");
            last = v;
        }
    }

    /// Shut only over the world it was asked for, once a frame of it was drawn shut; at once where nothing is drawn.
    #[test]
    fn the_fog_is_shut_once_a_frame_of_its_world_drew_it_so() {
        let f = Fog::with_unseen(Duration::from_secs(3_600));
        assert!(!f.shut(1), "not asked for");
        f.close(1);
        assert!(f.shut(1), "no presenter: nobody sees the change");
        f.drew(1, false);
        assert!(!f.shut(1), "a presenter draws, and it isn't shut yet");
        f.drew(2, true);
        assert!(!f.shut(1), "another world's frame");
        f.drew(1, true);
        assert!(f.shut(1) && !f.shut(2));
        f.drew(1, false);
        assert!(f.shut(1), "it stays shut until the world changes or it is called off");
        f.close(2);
        assert!(!f.shut(2) && !f.closing(1), "asked for again, it closes again");
        f.open();
        f.drew(2, true);
        assert!(!f.shut(2) && !f.closing(2), "called off");
        // A display that stops drawing: the change isn't held up for good.
        let f = Fog::with_unseen(Duration::from_millis(50));
        f.drew(3, false);
        f.close(3);
        std::thread::sleep(Duration::from_millis(60));
        assert!(f.shut(3), "no frame since it was asked for");
    }
}
