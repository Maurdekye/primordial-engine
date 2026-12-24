//! The quiet click of a key on the in-game keyboard: heard by the player who types, on this machine only.
//!
//! The menu counts the presses; the audio callback sees the count change and makes the click itself. Its side neither
//! allocates nor locks, as the other sounds' (`steam_audio::worldsound`).

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicU32, Ordering};

/// Keys pressed in this run. It may wrap: only a change of it counts.
static PRESSED: AtomicU32 = AtomicU32::new(0);

/// How long a click sounds, in seconds, and its loudest sample before the game's sound level.
const LENGTH_S: f32 = 0.014;
const LEVEL: f32 = 0.12;

/// A key was pressed: one click.
pub fn press() {
    PRESSED.fetch_add(1, Ordering::Relaxed);
}

/// The presses so far, for [`Click::add`].
pub fn pressed() -> u32 {
    PRESSED.load(Ordering::Relaxed)
}

/// The callback's side: the click that sounds now.
pub struct Click {
    rate: f32,
    seen: u32,
    /// Samples since it began; `None` while silent.
    at: Option<u32>,
}

impl Click {
    /// Silent until `pressed` changes from what it is now.
    pub fn new(rate: u32, pressed: u32) -> Click {
        Click { rate: rate as f32, seen: pressed, at: None }
    }

    /// Adds the click to a block, the same in both ears. A new press begins it again; two within a block are one.
    pub fn add(&mut self, pressed: u32, left: &mut [f32], right: &mut [f32]) {
        if std::mem::replace(&mut self.seen, pressed) != pressed {
            self.at = Some(0);
        }
        for (l, r) in left.iter_mut().zip(right) {
            let Some(at) = self.at else { return };
            let t = at as f32 / self.rate;
            if t >= LENGTH_S {
                self.at = None;
                return;
            }
            // It starts and ends at nothing, so neither end adds a crack of its own.
            let shape = (t * 2_000.0).min(1.0) * (-t * 320.0).exp() * (1.0 - t / LENGTH_S);
            let x = LEVEL * shape * (0.7 * (TAU * 1_900.0 * t).sin() + 0.3 * (TAU * 3_100.0 * t).sin());
            *l += x;
            *r += x;
            self.at = Some(at + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One press is one click, quiet, over within its length whatever the blocks' size, and then silence.
    #[test]
    fn a_press_clicks_once_and_ends() {
        let mut c = Click::new(48_000, 7);
        let mut block = |pressed: u32| {
            let (mut l, mut r) = ([0.0f32; 128], [0.0f32; 128]);
            c.add(pressed, &mut l, &mut r);
            assert_eq!(l, r);
            l.iter().fold(0.0f32, |a, x| a.max(x.abs()))
        };
        assert_eq!(block(7), 0.0, "nothing was pressed");
        let first = block(8);
        assert!(first > 0.02 && first <= LEVEL, "{first}");
        let blocks = (LENGTH_S * 48_000.0 / 128.0).ceil() as usize;
        (0..blocks).for_each(|_| assert!(block(8) <= LEVEL));
        assert_eq!(block(8), 0.0, "the held key clicks once");
        assert!(block(9) > 0.02, "the next press");
    }
}
