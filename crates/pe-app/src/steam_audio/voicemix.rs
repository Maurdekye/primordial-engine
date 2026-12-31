//! Voices in the audio callback (AV1; voice-design.md 6): each remote speaker's PCM, placed at their mouth with its
//! own Steam Audio binaural effect, on the voice bus.
//!
//! Real-time rules (@shader-reviewer): nothing here allocates or locks. The slots and their binaural effects exist
//! from the start (the Spatializer opens `DIRECT + VOICE_SLOTS` effects); the voice thread assigns a speaker to a slot
//! with a message the callback takes with `try_iter`; the speakers' PCM comes through SPSC rings; gains are atomics;
//! the mouths come through the presenter tap with `try_lock`, as the listener does.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Mutex, TryLockError};

use glam::{DVec3, Vec3 as Direction};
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
/// A speaker without a head in the view plays centred at this level (ruling C7), unless they may just be far away ([`Around::part`]).
const CENTRED_GAIN: f32 = 0.7;

/// Where the voices come from, from the newest view (events.rs), for the callback.
#[derive(Default)]
pub(crate) struct Around {
    /// Each other player's mouth.
    pub(crate) mouths: Vec<(MemberKey, Pos)>,
    /// (Regions) Only what is near this player is here. Who has no head in it is farther away than any voice is heard, and so is
    /// silent.
    pub(crate) part: bool,
}

impl Around {
    /// As `view` shows them: about 8 cm ahead of and 7 cm below each head's centre.
    pub(crate) fn see(&mut self, view: &pe_seams::FrameView) {
        self.mouths.clear();
        self.part = view.places.as_ref().is_some_and(|p| p.ranged);
        for head in view.heads.iter().filter(|h| !h.own).take(MAX_MOUTHS) {
            let offset = pe_render::pose::quat(head.rotation) * DVec3::new(0.0, -0.07, -0.08);
            if let Ok(at) = head.pos.checked_add(pe_seams::Offset(offset.to_array())) {
                self.mouths.push((head.member, at));
            }
        }
    }
}

pub(crate) type Mouths = Arc<Mutex<Around>>;

/// A block of a speaker's voice counts as speech in [`Level`]'s means above this peak (-60 dBFS): the silence between
/// talkspurts would only dilute them.
const SPEECH_PEAK: f32 = 1e-3;

/// One speaker's volume, and how loud they were: the voice thread sets the gain and reads the rest for its log line, the
/// callback does the opposite. The sums only grow, and only the callback writes them.
#[derive(Default)]
pub(crate) struct Level {
    /// Per-player volume times mute, as f32 bits.
    gain: AtomicU32,
    /// Samples of speech so far, and their summed squares (f64 bits) as decoded and as played (every volume and the
    /// distance applied; before the binaural effect).
    samples: AtomicU64,
    decoded: AtomicU64,
    played: AtomicU64,
    /// How far away the last block was heard from, in metres (f32 bits); NaN when it played centred.
    distance: AtomicU32,
}

/// What a [`Level`] summed up to so far.
#[derive(Clone, Copy, Default)]
pub(crate) struct Heard {
    samples: u64,
    decoded: f64,
    played: f64,
}

impl Heard {
    /// RMS since `before`, in dBFS: as decoded, and as played. `None` when nothing was said since.
    pub(crate) fn since(&self, before: &Heard) -> Option<(f64, f64)> {
        let n = self.samples.checked_sub(before.samples).filter(|&n| n > 0)? as f64;
        let db = |sum: f64| 10.0 * (sum / n).max(1e-12).log10();
        Some((db(self.decoded - before.decoded), db(self.played - before.played)))
    }
}

impl Level {
    pub(crate) fn new(gain: f32) -> Self {
        Self { gain: AtomicU32::new(gain.to_bits()), ..Self::default() }
    }

    pub(crate) fn set_gain(&self, gain: f32) {
        self.gain.store(gain.to_bits(), Ordering::Relaxed);
    }

    fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    /// Whether what this speaker says can be heard here: not muted, and not out of earshot when last played.
    pub(crate) fn audible(&self) -> bool {
        self.gain() > 0.0 && self.distance_m().is_none_or(|d| proximity(d) > 0.0)
    }

    pub(crate) fn heard(&self) -> Heard {
        Heard {
            samples: self.samples.load(Ordering::Relaxed),
            decoded: f64::from_bits(self.decoded.load(Ordering::Relaxed)),
            played: f64::from_bits(self.played.load(Ordering::Relaxed)),
        }
    }

    /// How far away the speaker was last heard from; `None` when they played centred.
    pub(crate) fn distance_m(&self) -> Option<f32> {
        Some(f32::from_bits(self.distance.load(Ordering::Relaxed))).filter(|d| d.is_finite())
    }

    /// Takes a block's level: `block` as decoded, played `gain` times as loud from `distance_m` away.
    fn note(&self, block: &[f32], gain: f32, distance_m: f32) {
        self.distance.store(distance_m.to_bits(), Ordering::Relaxed);
        if block.iter().all(|x| x.abs() < SPEECH_PEAK) {
            return;
        }
        let sum: f64 = block.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        let add = |a: &AtomicU64, by: f64| {
            a.store((f64::from_bits(a.load(Ordering::Relaxed)) + by).to_bits(), Ordering::Relaxed);
        };
        add(&self.decoded, sum);
        add(&self.played, sum * f64::from(gain) * f64::from(gain));
        self.samples.store(self.samples.load(Ordering::Relaxed) + block.len() as u64, Ordering::Relaxed);
    }
}

/// From the voice thread to the callback.
pub(crate) enum SlotMsg {
    Assign { slot: usize, member: MemberKey, pcm: Consumer, level: Arc<Level> },
    Release { slot: usize },
}

/// A slot's contents. A released one goes back to the voice thread, which frees it there, never in the callback.
pub(crate) struct Slot {
    member: MemberKey,
    pcm: Consumer,
    level: Arc<Level>,
    /// Assigned, and its binaural effect still holds the last speaker's tail: reset before its first use.
    fresh: bool,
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
    /// The newest [`Around::part`].
    part: bool,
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
            part: false,
            bus_gain,
            mono: [0.0; BLOCK],
            wet: [0.0; BLOCK * 2],
            underflow_blocks: 0,
            leaked_slots: 0,
        }
    }

    /// Mixes one block of every assigned voice into `stereo` (planar: left then right, BLOCK each).
    pub(crate) fn render(&mut self, sdk: &Spatializer, listener: WorldPose, stereo: &mut [f32; BLOCK * 2]) {
        self.mix(Some((sdk, listener)), stereo);
    }

    /// [`VoiceBus::render`] before any view has drawn (VR still starting): there is nowhere to hear from yet, so every
    /// voice plays centred, as a speaker without a head does (ruling C7).
    pub(crate) fn render_unplaced(&mut self, stereo: &mut [f32; BLOCK * 2]) {
        self.mix(None, stereo);
    }

    fn mix(&mut self, placed: Option<(&Spatializer, WorldPose)>, stereo: &mut [f32; BLOCK * 2]) {
        for msg in self.msgs.try_iter() {
            match msg {
                SlotMsg::Assign { slot, member, pcm, level } if slot < VOICE_SLOTS => {
                    if let Some(old) = self.slots[slot].replace(Slot { member, pcm, level, fresh: true }) {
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
                self.local_len = m.mouths.len().min(MAX_MOUTHS);
                self.local[..self.local_len].copy_from_slice(&m.mouths[..self.local_len]);
                self.part = m.part;
            }
            Err(TryLockError::WouldBlock) => {} // keep last block's mouths
            Err(TryLockError::Poisoned(_)) => {}
        }
        let bus = f32::from_bits(self.bus_gain.load(Ordering::Relaxed));
        for (index, slot) in self.slots.iter_mut().enumerate() {
            let Some(slot) = slot else { continue };
            let got = slot.pcm.pop(&mut self.mono);
            if got < BLOCK {
                self.underflow_blocks += 1;
            }
            if got == 0 {
                continue;
            }
            let gain = bus * slot.level.gain();
            let mouth = self.local[..self.local_len].iter().find(|(m, _)| *m == slot.member).map(|(_, p)| *p);
            match placed.zip(mouth) {
                Some(((sdk, listener), at)) => {
                    let relative = offset_vec(at - listener.pos).as_vec3();
                    let g = gain * proximity(relative.length());
                    slot.level.note(&self.mono, g, relative.length());
                    if g <= 0.0 {
                        continue;
                    }
                    for x in &mut self.mono {
                        *x *= g;
                    }
                    if std::mem::take(&mut slot.fresh) {
                        sdk.reset_binaural(DIRECT + index);
                    }
                    let direction =
                        (listener.rot.as_quat().inverse() * relative).try_normalize().unwrap_or(Direction::NEG_Z);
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
                None if self.part && mouth.is_none() => slot.level.note(&self.mono, 0.0, CUTOFF_M),
                None => {
                    let g = gain * CENTRED_GAIN;
                    slot.level.note(&self.mono, g, f32::NAN);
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
    use std::sync::mpsc::sync_channel;

    /// A bus with one speaker, 0.5 loud, at `volume`.
    fn speaking(volume: f32) -> (VoiceBus, Arc<Level>, SyncSender<SlotMsg>, Receiver<Slot>) {
        let (tx, rx) = sync_channel(SLOT_MSGS);
        let (back, returned) = sync_channel(RETURNS);
        let bus = VoiceBus::new(rx, back, Mouths::default(), Arc::new(AtomicU32::new(1f32.to_bits())));
        let (producer, pcm) = pe_voice::ring::ring(BLOCK * 8);
        assert_eq!(producer.push(&[0.5; BLOCK * 4]), BLOCK * 4);
        let level = Arc::new(Level::new(volume));
        assert!(tx.send(SlotMsg::Assign { slot: 0, member: MemberKey([7; 32]), pcm, level: level.clone() }).is_ok());
        (bus, level, tx, returned)
    }

    /// The 12-21 test's silent first run: VR kept retrying, no view was ever drawn, and voices must be heard anyway.
    #[test]
    fn before_any_view_a_voice_plays_centred() {
        let (mut bus, level, _tx, _returned) = speaking(1.0);
        let mut out = [0.0; BLOCK * 2];
        bus.render_unplaced(&mut out);
        assert!(out.iter().all(|&x| (x - 0.5 * CENTRED_GAIN).abs() < 1e-6), "{:?}", &out[..4]);
        assert_eq!(level.distance_m(), None);
        assert!(bus.slots[0].as_ref().unwrap().fresh, "its binaural effect is still to be reset");
    }

    /// In a domain with a range, who has no head in the view is far away: silent, and not in the middle of this player's head. With
    /// the whole world here, or on its way, they are only still coming in, and are heard as before.
    #[test]
    fn a_far_player_s_voice_is_silent() {
        let place = |member, pos| pe_seams::view::HeadView {
            member,
            body: pe_seams::ObjectId::from_u128(1),
            pos,
            rotation: [0.0, 0.0, 0.0, 1.0],
            own: false,
            away: false,
        };
        let places = pe_seams::ViewPlaces {
            ends: Default::default(),
            me: Pos::ORIGIN,
            ranged: true,
            around: 2,
            cells: Default::default(),
            with_place: Default::default(),
        };
        let nothing = pe_seams::FrameView {
            frame: pe_seams::Frame(1),
            domain: pe_seams::DomainId(0),
            sim_time: pe_seams::HostTime(0),
            final_frame: None,
            health: pe_seams::Health::Agreed,
            local_rig: pe_seams::RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
            objects: Default::default(),
            effects: vec![],
            retracted: vec![],
            counters: Default::default(),
            changes: vec![],
            activations: vec![],
            activations_retracted: vec![],
            hits: vec![],
            hits_from: None,
            unlisted_corrections: None,
            heads: vec![],
            places: None,
        };
        let coming = pe_seams::ViewPlaces { ranged: false, ..places.clone() };
        let near = Some(MemberKey([7; 32]));
        for (part, head, heard) in
            [(Some(&places), None, false), (Some(&coming), None, true), (None, None, true), (Some(&places), near, true)]
        {
            let (mut bus, level, _tx, _returned) = speaking(1.0);
            let view = pe_seams::FrameView {
                heads: head.map(|m| place(m, Pos::ORIGIN)).into_iter().collect(),
                places: part.cloned(),
                ..nothing.clone()
            };
            bus.mouths.lock().unwrap().see(&view);
            let mut out = [0.0; BLOCK * 2];
            bus.render_unplaced(&mut out);
            assert_eq!(out.iter().any(|&x| x != 0.0), heard, "part {part:?}, head {head:?}");
            assert_eq!(level.audible(), heard);
        }
    }

    #[test]
    fn a_level_tells_what_was_decoded_and_what_was_played() {
        let (mut bus, level, _tx, _returned) = speaking(0.5);
        let start = level.heard();
        assert!(start.since(&start).is_none(), "nothing said yet");
        bus.render_unplaced(&mut [0.0; BLOCK * 2]);
        let (decoded, played) = level.heard().since(&start).unwrap();
        assert!((decoded - -6.02).abs() < 0.01, "decoded at {decoded}");
        let expected = 20.0 * f64::from(0.5 * 0.5 * CENTRED_GAIN).log10();
        assert!((played - expected).abs() < 0.01, "played at {played}, not {expected}");
        // Silence is no speech: it doesn't dilute the mean.
        let before = level.heard();
        level.note(&[0.0; BLOCK], 1.0, 2.0);
        assert!(level.heard().since(&before).is_none());
        assert_eq!(level.distance_m(), Some(2.0));
        assert!(level.audible());
        level.note(&[0.0; BLOCK], 0.0, CUTOFF_M);
        assert!(!level.audible(), "out of earshot");
        level.note(&[0.0; BLOCK], 1.0, 2.0);
        level.set_gain(0.0);
        assert!(!level.audible(), "muted");
    }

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
