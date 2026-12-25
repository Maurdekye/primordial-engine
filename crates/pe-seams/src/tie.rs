//! Two sides have the same place or the same domain differently, with the same actions, and nobody outranks the other: no player
//! is asked, a fixed rule decides (divergence.md 4.3a). Both sides come to the same by themselves, whatever arrives first.
//!
//! - **What counts** goes by the states alone ([`counts`]): not by who has one, how many there are, or who asks first.
//! - **It is compared at one frame,** which both work out from the same signed statements ([`decides_at`]). With the newest frame of
//!   each, one could find the other's lower and the other the first one's, and they would only swap.

use crate::{Frame, Hash, Hasher, MemberKey, ObjectId};

/// How long a difference stands before anything is done about it, in seconds: whatever is still on its way has had its time.
pub const STANDS_S: u64 = 5;
/// The seconds at which states are compared: each multiple of this many.
pub const EVERY_S: u64 = 10;

/// Whose version counts among sides that are tied: the one with this hash, the lowest. `None` without any.
pub fn counts(sides: impl IntoIterator<Item = Hash>) -> Option<Hash> {
    sides.into_iter().min_by_key(|h| h.0)
}

/// Whose version of a thing counts among those who have it equally well as of `at`, a frame that all of them know: whoever has the lowest hash of their key with
/// that and `what`, the thing it is about if it's about one. Nobody has the edge for good, as with the lowest key (@chunks-reviewer).
pub fn whose(at: Frame, what: Option<ObjectId>, among: impl IntoIterator<Item = MemberKey>) -> Option<MemberKey> {
    let rank = |m: &MemberKey| {
        let mut h = Hasher::new("pe.tie.whose.v1");
        h.write(&m.0).write_u64(at.0).write(&what.map_or(0, |x| x.to_u128()).to_le_bytes());
        h.finish().0
    };
    among.into_iter().min_by_key(rank)
}

/// How many steps lie between two such frames, at `hz` steps a second. `every`: how many between two frames whose state is signed,
/// since only those are compared.
fn between(hz: u32, every: u64) -> u64 {
    (EVERY_S * u64::from(hz.max(1))).next_multiple_of(every.max(1))
}

/// The frame at which it is decided about a difference that began at `since`: the first of them once it has stood for [`STANDS_S`].
pub fn decides_at(since: Frame, hz: u32, every: u64) -> Frame {
    let step = between(hz, every);
    Frame(since.0.saturating_add(STANDS_S * u64::from(hz)).div_ceil(step).saturating_mul(step))
}

/// The next one after `last`, if a side has no state of that frame any more.
pub fn next_after(last: Frame, hz: u32, every: u64) -> Frame {
    let step = between(hz, every);
    Frame((last.0 / step + 1).saturating_mul(step))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same counts in whatever order the sides are named, and with one of them named twice.
    /// Red: whichever is named first.
    #[test]
    fn the_lowest_counts_in_any_order() {
        let h = |n: u8| Hash([n; 32]);
        assert_eq!(counts([h(3), h(2), h(9)]), Some(h(2)));
        assert_eq!(counts([h(2), h(9), h(3), h(2)]), Some(h(2)));
        assert_eq!(counts([]), None);
        // The first byte weighs most.
        let (mut a, mut b) = ([0; 32], [0; 32]);
        (a[0], b[31]) = (1, 255);
        assert_eq!(counts([Hash(a), Hash(b)]), Some(Hash(b)));
    }

    /// The same in any order, and not the same one for every frame or thing. Red with the lowest key.
    #[test]
    fn nobody_has_the_edge_for_good() {
        let k = |n: u8| MemberKey([n; 32]);
        let at = |f: u64, x: Option<u128>| {
            let one = whose(Frame(f), x.map(ObjectId::from_u128), [k(1), k(2), k(3)]);
            assert_eq!(one, whose(Frame(f), x.map(ObjectId::from_u128), [k(3), k(1), k(2), k(1)]));
            one.expect("one of them")
        };
        let of = |all: Vec<MemberKey>| all.into_iter().collect::<std::collections::BTreeSet<_>>().len();
        assert_eq!(of((0..60).map(|n| at(n * 360, None)).collect()), 3);
        assert_eq!(of((0..60).map(|n| at(360, Some(n))).collect()), 3);
        assert_eq!(whose(Frame(1), None, []), None);
    }

    /// Every ten seconds, and never before it has stood for five. Where no state is signed every ten seconds, at the next frame at
    /// which one is.
    #[test]
    fn it_is_decided_at_a_frame_both_come_to() {
        let at = |s: u64, f: u64| decides_at(Frame(s * 60 + f), 60, 120).0;
        assert_eq!([at(0, 0), at(5, 0), at(5, 1), at(14, 59)], [600, 600, 1200, 1200]);
        assert_eq!([next_after(Frame(600), 60, 120).0, next_after(Frame(1199), 60, 120).0], [1200, 1200]);
        assert_eq!((decides_at(Frame(0), 60, 128).0, next_after(Frame(640), 60, 128).0), (640, 1280));
    }
}
