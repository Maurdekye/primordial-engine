//! Voices in the audio callback (AV1; voice-design.md 6): each remote speaker's PCM, placed at their mouth with its
//! own Steam Audio binaural effect, on the voice bus.
//!
//! Real-time rules (@shader-reviewer): nothing here allocates or locks. The slots and their binaural effects exist
//! from the start (the Spatializer opens `DIRECT + VOICE_SLOTS` effects); the voice thread assigns a speaker to a slot
//! with a message the callback takes with `try_iter`; the speakers' PCM comes through SPSC rings; gains are atomics;
//! the mouths come through the presenter tap with `try_lock`, as the listener does.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Mutex, TryLockError};

use glam::Vec3 as Direction;
use pe_render::pose::{WorldPose, offset_vec};
use pe_seams::{MemberKey, Pos};
use pe_voice::ring::Consumer;

use super::mix::{BLOCK, DIRECT};
use super::phonon::{Spatializer, Vec3};

/// Speakers heard at once, each with its own binaural effect. More wait for a free slot.
pub(crate) const VOICE_SLOTS: usize = 8;
/// The slot messages' channel capacity.
pub(crate) const SLOT_MSGS: usize = 4 * VOICE_SLOTS;
/// The returns channel's: the slot messages' backlog plus what one tick of the voice thread can add.
pub(crate) const RETURNS: usize = SLOT_MSGS + 2 * VOICE_SLOTS;
/// The most mouths the tap hands over (S1: 5-8 players; room to spare).
pub(crate) const MAX_MOUTHS: usize = 32;
/// Full level within this distance, then inverse distance (voice-design.md 6).
const FULL_M: f32 = 1.5;
/// The user's ruling C5: proximity, fading out by about 40 m.
const FADE_FROM_M: f32 = 30.0;
const CUTOFF_M: f32 = 40.0;
/// A speaker without a head in the view plays centred at this level (ruling C7).
const CENTRED_GAIN: f32 = 0.7;

/// Each other player's mouth in the world, from the newest view (events.rs), for the callback.
pub(crate) type Mouths = Arc<Mutex<Vec<(MemberKey, Pos)>>>;

/// From the voice thread to the callback.
pub(crate) enum SlotMsg {
    Assign { slot: usize, member: MemberKey, pcm: Consumer, gain: Arc<AtomicU32> },
    Release { slot: usize },
}

/// A slot's contents. A released one goes back to the voice thread, which frees it there, never in the callback.
pub(crate) struct Slot {
    member: MemberKey,
    pcm: Consumer,
    /// Per-player volume times mute, as f32 bits.
    gain: Arc<AtomicU32>,
}

/// The callback's side of the voice bus.
pub(crate) struct VoiceBus {
    msgs: Receiver<SlotMsg>,
    /// Released slots, back to the voice thread (a bounded channel: its buffer is made up front).
    returns: SyncSender<Slot>,
    slots: [Option<Slot>; VOICE_SLOTS],
    mouths: Mouths,
    local: [(MemberKey, Pos); MAX_MOUTHS],
    local_len: usize,
    /// The voice-volume setting, as f32 bits.
    bus_gain: Arc<AtomicU32>,
    mono: [f32; BLOCK],
    wet: [f32; BLOCK * 2],
    pub(crate) underflow_blocks: u64,
    pub(crate) leaked_slots: u64,
}

impl VoiceBus {
    pub(crate) fn new(
        msgs: Receiver<SlotMsg>,
        returns: SyncSender<Slot>,
        mouths: Mouths,
        bus_gain: Arc<AtomicU32>,
    ) -> Self {
        Self {
            msgs,
            returns,
            slots: std::array::from_fn(|_| None),
            mouths,
            local: [(MemberKey([0; 32]), Pos::ORIGIN); MAX_MOUTHS],
            local_len: 0,
            bus_gain,
            mono: [0.0; BLOCK],
            wet: [0.0; BLOCK * 2],
            underflow_blocks: 0,
            leaked_slots: 0,
        }
    }

    /// Mixes one block of every assigned voice into `stereo` (planar: left then right, BLOCK each).
    pub(crate) fn render(&mut self, sdk: &Spatializer, listener: WorldPose, stereo: &mut [f32; BLOCK * 2]) {
        for msg in self.msgs.try_iter() {
            match msg {
                SlotMsg::Assign { slot, member, pcm, gain } if slot < VOICE_SLOTS => {
                    sdk.reset_binaural(DIRECT + slot);
                    if let Some(old) = self.slots[slot].replace(Slot { member, pcm, gain }) {
                        give_back(&self.returns, &mut self.leaked_slots, old);
                    }
                }
                SlotMsg::Release { slot } if slot < VOICE_SLOTS => {
                    if let Some(old) = self.slots[slot].take() {
                        give_back(&self.returns, &mut self.leaked_slots, old);
                    }
                }
                _ => {}
            }
        }
        match self.mouths.try_lock() {
            Ok(m) => {
                self.local_len = m.len().min(MAX_MOUTHS);
                self.local[..self.local_len].copy_from_slice(&m[..self.local_len]);
            }
            Err(TryLockError::WouldBlock) => {} // keep last block's mouths
            Err(TryLockError::Poisoned(_)) => {}
        }
        let bus = f32::from_bits(self.bus_gain.load(Ordering::Relaxed));
        let inverse = listener.rot.as_quat().inverse();
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(slot) = slot else { continue };
            let got = slot.pcm.pop(&mut self.mono);
            if got < BLOCK {
                self.underflow_blocks += 1;
            }
            if got == 0 {
                continue;
            }
            let gain = bus * f32::from_bits(slot.gain.load(Ordering::Relaxed));
            let mouth = self.local[..self.local_len].iter().find(|(m, _)| *m == slot.member).map(|(_, p)| *p);
            match mouth {
                Some(at) => {
                    let relative = offset_vec(at - listener.pos).as_vec3();
                    let g = gain * proximity(relative.length());
                    if g <= 0.0 {
                        continue;
                    }
                    for x in &mut self.mono {
                        *x *= g;
                    }
                    let direction = (inverse * relative).try_normalize().unwrap_or(Direction::NEG_Z);
                    sdk.binaural(
                        DIRECT + index,
                        Vec3::new(direction.x, direction.y, direction.z),
                        true,
                        &mut self.mono,
                        &mut self.wet,
                    );
                    for (out, w) in stereo.iter_mut().zip(self.wet.iter()) {
                        *out += *w;
                    }
                }
                None => {
                    let g = gain * CENTRED_GAIN;
                    for (i, x) in self.mono.iter().enumerate() {
                        stereo[i] += x * g;
                        stereo[BLOCK + i] += x * g;
                    }
                }
            }
        }
    }
}

/// Voice level by distance: full within `FULL_M`, inverse distance beyond, fading linearly to nothing between
/// `FADE_FROM_M` and `CUTOFF_M`.
pub(crate) fn proximity(distance_m: f32) -> f32 {
    if !distance_m.is_finite() || distance_m >= CUTOFF_M {
        return 0.0;
    }
    let level = if distance_m <= FULL_M { 1.0 } else { FULL_M / distance_m };
    let fade = if distance_m <= FADE_FROM_M { 1.0 } else { (CUTOFF_M - distance_m) / (CUTOFF_M - FADE_FROM_M) };
    level * fade
}

/// Hands a slot back to the voice thread, which frees it. The channel is sized never to be full (`RETURNS`); if it
/// were, the slot is leaked rather than freed on the audio callback.
fn give_back(returns: &SyncSender<Slot>, leaked: &mut u64, old: Slot) {
    if let Err(TrySendError::Full(old) | TrySendError::Disconnected(old)) = returns.try_send(old) {
        *leaked += 1;
        std::mem::forget(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proximity_is_full_near_inverse_beyond_and_gone_by_forty_metres() {
        assert_eq!(proximity(0.0), 1.0);
        assert_eq!(proximity(1.5), 1.0);
        assert!((proximity(3.0) - 0.5).abs() < 1e-6);
        assert!((proximity(30.0) - 0.05).abs() < 1e-6);
        assert!((proximity(35.0) - 1.5 / 35.0 * 0.5).abs() < 1e-6);
        assert_eq!(proximity(40.0), 0.0);
        assert_eq!(proximity(f32::NAN), 0.0);
        let mut last = 1.0;
        for d in 0..400 {
            let p = proximity(d as f32 / 10.0);
            assert!(p <= last, "not monotonic at {d}");
            last = p;
        }
    }
}
