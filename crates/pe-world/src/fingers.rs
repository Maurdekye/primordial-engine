//! Recorded fingers (world-model.md 8.1, "Fingers"; stage (i)): a hand's finger bends, carried per pose by hand
//! inputs under their own tags ([`crate::input::Input::Hand`] and `BodyHand` with sets) and held, per hand, in the
//! root's input tables. Recorded and shown: nothing in the simulation reads them yet.
//!
//! A pack's sets travel as a section after its poses: a little-endian `u16` mask of the poses that carry a set, then
//! each set in pose order. A pose without one holds the set before it; an entry's first pose without one holds the
//! hand's. A section is written only when some pose carries a set, so every hand input and pack without fingers has
//! the bytes it always had.
//!
//! A hand goes only by its member's leave (no edit can remove one, alone or with an ancestor) or a put-back's copy;
//! both take its set, and `end_frame` also drops any set whose hand is gone.

/// One set of finger bends: the thumb's metacarpal, proximal and distal joints, then the proximal, intermediate and
/// distal joints of the index, middle, ring and little fingers, each toward the palm. Each byte is a value 0 to 254
/// for -0.5 to 2.5 rad ([`bend_of`]); 255 only in [`FINGERS_END`].
pub type FingerSet = [u8; FINGER_BYTES];

/// The bytes of one set.
pub const FINGER_BYTES: usize = 15;

/// The empty set, every byte 255: it ends the hand's fingers (tracking lost, a controller picked up), and the hand
/// has none until a set comes.
pub const FINGERS_END: FingerSet = [255; FINGER_BYTES];

/// The bend of value 0 and of value 254, rad.
pub const BEND_MIN: f32 = -0.5;
pub const BEND_MAX: f32 = 2.5;
/// The highest value: 254 steps of `(BEND_MAX - BEND_MIN) / 254`, about 0.68 degrees.
pub const BEND_TOP: u8 = 254;

/// The bend a value stands for, rad; `None` for 255.
pub fn bend_of(v: u8) -> Option<f32> {
    (v <= BEND_TOP).then(|| BEND_MIN + (BEND_MAX - BEND_MIN) * f32::from(v) / f32::from(BEND_TOP))
}

/// The value nearest a bend, clamped to the range; a non-finite bend is 0 rad's value.
pub fn quantise(rad: f32) -> u8 {
    let r = if rad.is_finite() { rad } else { 0.0 };
    let t = (r - BEND_MIN) / (BEND_MAX - BEND_MIN) * f32::from(BEND_TOP);
    t.round().clamp(0.0, f32::from(BEND_TOP)) as u8
}

/// A set is the empty set, or has no 255 at all.
pub fn set_valid(s: &FingerSet) -> bool {
    *s == FINGERS_END || s.iter().all(|&b| b <= BEND_TOP)
}

/// Writes the finger section of a pack whose poses carry `sets`, one per pose; nothing if none carries one.
pub(crate) fn write_section(out: &mut Vec<u8>, sets: &[Option<FingerSet>]) {
    let mask = sets.iter().enumerate().filter(|(_, s)| s.is_some()).fold(0u16, |m, (i, _)| m | (1 << i));
    if mask == 0 {
        return;
    }
    out.extend_from_slice(&mask.to_le_bytes());
    for s in sets.iter().flatten() {
        out.extend_from_slice(s);
    }
}

/// Reads a finger section for `n` poses (at most 16) from the front of `b`, returning one set or none per pose and
/// the bytes read; `None` for a mask of zero (that is a pack without fingers: one meaning, one encoding), a bit at or
/// past `n`, or too few bytes. Set values are checked when applied ([`set_valid`]).
pub(crate) fn read_section(b: &[u8], n: usize) -> Option<(Vec<Option<FingerSet>>, usize)> {
    let (m, mut rest) = b.split_first_chunk::<2>()?;
    let mask = u16::from_le_bytes(*m);
    if mask == 0 || n > 16 || (n < 16 && mask >> n != 0) {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        if mask & (1 << i) == 0 {
            out.push(None);
            continue;
        }
        let (s, r) = rest.split_first_chunk::<FINGER_BYTES>()?;
        out.push(Some(*s));
        rest = r;
    }
    Some((out, b.len() - rest.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_cover_the_range_and_255_is_none() {
        assert_eq!(bend_of(0), Some(BEND_MIN));
        assert_eq!(bend_of(BEND_TOP), Some(BEND_MAX));
        assert_eq!(bend_of(255), None);
        assert_eq!(quantise(BEND_MIN), 0);
        assert_eq!(quantise(BEND_MAX), BEND_TOP);
        assert_eq!(quantise(-9.0), 0);
        assert_eq!(quantise(9.0), BEND_TOP);
        assert_eq!(quantise(f32::NAN), quantise(0.0));
        for v in 0..=BEND_TOP {
            assert_eq!(quantise(bend_of(v).unwrap()), v, "value {v} round-trips");
        }
        assert!(set_valid(&FINGERS_END) && set_valid(&[0; 15]) && set_valid(&[BEND_TOP; 15]));
        let mut part = [0u8; 15];
        part[3] = 255;
        assert!(!set_valid(&part), "some but not all bytes 255");
    }

    #[test]
    fn a_section_round_trips_and_is_strict() {
        let a = [1u8; 15];
        let b = [2u8; 15];
        let sets = vec![Some(a), None, None, Some(b)];
        let mut v = Vec::new();
        write_section(&mut v, &sets);
        assert_eq!(v.len(), 2 + 30);
        assert_eq!(read_section(&v, 4), Some((sets, 32)));
        // No set, no bytes.
        let mut none = Vec::new();
        write_section(&mut none, &[None, None]);
        assert!(none.is_empty());
        // A zero mask, a bit past the poses, too few bytes: refused.
        assert_eq!(read_section(&[0, 0], 4), None);
        assert_eq!(read_section(&v, 3), None, "bit 3 past 3 poses");
        assert_eq!(read_section(&v[..20], 4), None);
        // Sixteen poses, all carrying sets.
        let all = vec![Some(a); 16];
        let mut w = Vec::new();
        write_section(&mut w, &all);
        assert_eq!(read_section(&w, 16), Some((all, 2 + 16 * 15)));
    }
}
