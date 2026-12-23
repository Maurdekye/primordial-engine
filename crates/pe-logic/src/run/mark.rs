//! What a system that runs only where something changed last saw on an object (docs/spec/logic.md 3.5b): a pure link
//! ([`link`]) or a system that waits for a change ([`when`]). It is world state, so every machine runs such a system on the
//! same objects.

use super::*;

/// What a system last saw on one object, as the world keeps it: `[u32; 4]`, all zero if it never looked there.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Mark {
    /// What it is for, never 0: another value says nothing. 0 for a link that has yet to run there, and waits.
    pub(super) of: u32,
    /// The frame of the last run, or of the first look if none: its place among those that take turns. So new objects
    /// get behind the ones that wait already, and can't keep them waiting for ever.
    pub(super) ran: u32,
    pub(super) seen: u64,
}

const MARK: usize = manifest::MARK as usize;

impl Mark {
    pub(super) fn read(row: Option<&[u8]>, at: usize) -> Mark {
        let Some(m) = row.and_then(|r| r.get(at..at + MARK)) else { return Mark::default() };
        let w = |k: usize| u32::from_le_bytes(m[4 * k..4 * k + 4].try_into().expect("four bytes"));
        Mark { of: w(0), ran: w(1), seen: u64::from(w(2)) | u64::from(w(3)) << 32 }
    }

    /// `row`, or a row of `size` zeros if there is none, with this mark at `at`.
    pub(super) fn write(self, row: Option<&[u8]>, size: usize, at: usize) -> Vec<u8> {
        let mut row = row.map_or_else(|| vec![0; size], <[u8]>::to_vec);
        let words = [self.of, self.ran, self.seen as u32, (self.seen >> 32) as u32];
        row[at..at + MARK].copy_from_slice(&words.map(u32::to_le_bytes).concat());
        row
    }
}

/// A hash of `parts` and where each ends. Two that differ and hash alike would leave a system at rest that is due, on every
/// machine.
pub(super) fn hash<const N: usize>(parts: [&[u8]; N]) -> u64 {
    parts.into_iter().fold(0, |h, part| {
        part.chunks(8).fold(mix64(h ^ part.len() as u64), |h, chunk| {
            let mut w = [0; 8];
            w[..chunk.len()].copy_from_slice(chunk);
            mix64(h ^ u64::from_le_bytes(w))
        })
    })
}

/// `object`'s stored row of `c`, if it has one, a per-player field as its plain read (7.4).
pub(super) fn own_row(
    c: ComponentId,
    object: ObjectId,
    store: &SimStore,
    per_player: Option<&Arc<dyn PerPlayer>>,
) -> Option<Vec<u8>> {
    let mut row = store.get_raw(c, object)?.to_vec();
    if let Some(at) = unseen(store.registry(), c) {
        row[at].fill(0);
    }
    if let (Some(w), Some(desc)) = (per_player, store.registry().get(c))
        && w.any(c)
    {
        feed::substitute(desc, object, &mut row, &**w);
    }
    Some(row)
}
