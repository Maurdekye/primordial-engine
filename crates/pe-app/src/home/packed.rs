//! (`103-saved-to-merge-later.md`, 3) Signed actions packed: what each says by columns, and one signature for a whole run of them. As they come over the net, a signature of 64 bytes and three
//! ids of 32 make up most of an action, and there are 60 to 120 of them a second from everybody.
//!
//! - **A run** is what follows one another in one chain. Each action names the id of the one before it, and an id doesn't have the signature in it ([`Entry::id`]). So whoever signed the last one
//!   signed all of them, and the others' signatures and ids can go: the ids are worked out again. A run ends at a gap, where the next one names another id, and at each full second of stamps
//!   ([`SECOND`]).
//! - **A late action** is in a piece of its own, long after its second. So nothing goes by the order in the file.
//! - **What is packed is unpacked again** before anybody lets go of the original ([`pack`]). If that isn't the same to the bit, it is written as it came.
//! - **By columns:** what one kind of action says at one place is next to what the one before it said there, as the difference.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};

use bytes::Bytes;
use pe_seams::entry::Before;
use pe_seams::{
    ChainId, Class, DomainId, Entry, EntryRef, Frame, Hash, LineId, MemberKey, Signature, SignedEntry, Verifier,
};

/// A run ends where the next so many frames of stamps begin.
const SECOND: u64 = 60;
/// How a piece is written: each action by itself, as it came, or packed.
const AS_IT_CAME: u8 = 0;
const PACKED: u8 = 1;
/// No piece says more than this once it is unpacked.
const MOST: u64 = 256 << 20;
/// Each action counts as so much beside what it says, in a piece from somebody else ([`read_from_others`]): by itself, as it came, none is smaller. Packed it can be four bytes, or less.
const EACH: usize = 200;

/// Actions of one chain that follow one another, and the signature of the last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub entries: Vec<Entry>,
    pub sig: Signature,
}

impl Run {
    /// Whether each names the one before it, so that the signature stands for all of them.
    fn follows(&self) -> bool {
        self.entries.windows(2).all(|w| follows(&w[0], &w[0].id(), &w[1]))
    }

    /// Whether their author signed all of them, and whatever they carry is signed by those it is from.
    pub fn is_signed(&self, by: &dyn Verifier) -> bool {
        let Some(last) = self.entries.last() else { return false };
        let signed = |entry: &Entry| SignedEntry { entry: entry.clone(), sig: self.sig };
        self.follows()
            && signed(last).verify_itself(by)
            && self.entries.iter().all(|e| pe_seams::gov::carried_are_signed(&signed(e), by))
    }
}

/// `b` comes right after `a`, which has this id.
fn follows(a: &Entry, id: &EntryRef, b: &Entry) -> bool {
    (a.line, a.author, a.chain, a.domain) == (b.line, b.author, b.chain, b.domain)
        && a.seq.checked_add(1) == Some(b.seq)
        && a.stamp <= b.stamp
        && b.prev.as_ref() == Some(id)
}

/// The runs of these, each once.
pub(super) fn runs(mut all: Vec<SignedEntry>) -> Vec<Run> {
    all.sort_by_key(|e| (e.entry.author, e.entry.chain, e.entry.seq));
    all.dedup();
    let mut out: Vec<Run> = Vec::new();
    let mut last: Option<EntryRef> = None;
    for SignedEntry { entry, sig } in all {
        let id = entry.id();
        let goes_on = out.last_mut().zip(last).filter(|(r, last)| {
            let before = r.entries.last().expect("a run has one");
            before.stamp.0 / SECOND == entry.stamp.0 / SECOND && follows(before, last, &entry)
        });
        match goes_on {
            Some((r, _)) => {
                r.entries.push(entry);
                r.sig = sig;
            }
            None => out.push(Run { entries: vec![entry], sig }),
        }
        last = Some(id);
    }
    out
}

/// Each with its length, as they came: what [`pack`] begins with.
pub fn put(out: &mut Vec<u8>, e: &SignedEntry) {
    let b = e.encode();
    out.extend((b.len() as u64).to_le_bytes());
    out.extend(b);
}

pub(super) fn as_they_came(mut b: &[u8]) -> Option<Vec<SignedEntry>> {
    let mut all = Vec::new();
    while !b.is_empty() {
        let (n, rest) = b.split_first_chunk::<8>()?;
        let (one, rest) = rest.split_at_checked(usize::try_from(u64::from_le_bytes(*n)).ok()?)?;
        all.push(SignedEntry::decode(one).ok()?);
        b = rest;
    }
    Some(all)
}

/// A piece of what [`put`] wrote, ready for the disk. It takes some milliseconds: not in the tick.
pub fn pack(raw: &[u8]) -> Vec<u8> {
    let packed = as_they_came(raw).map(runs).and_then(|runs| {
        let out = packed(&runs)?;
        (read(&out).as_ref() == Some(&runs)).then_some(out)
    });
    packed.unwrap_or_else(|| {
        crate::err!(
            "saved actions: {} bytes of them are written as they came, since packed they wouldn't be the same",
            raw.len()
        );
        [&[AS_IT_CAME][..], raw].concat()
    })
}

fn packed(runs: &[Run]) -> Option<Vec<u8>> {
    let mut to = flate2::write::DeflateEncoder::new(vec![PACKED], flate2::Compression::new(6));
    to.write_all(&columns(runs)).ok()?;
    to.finish().ok()
}

/// These as a piece.
#[cfg(test)]
pub(super) fn of_runs(runs: &[Run]) -> Vec<u8> {
    packed(runs).expect("in memory")
}

/// The runs of a piece of this player's own. `None` if it is none. Whether they are signed isn't looked at ([`Run::is_signed`]).
pub fn read(piece: &[u8]) -> Option<Vec<Run>> {
    read_up_to(piece, (MOST, usize::MAX))
}

/// The same of a piece that somebody sent, with as much in it as `most` bytes of [`put`] can have. Without that a message of some hundred kilobytes could take all the memory there is, before any signature is
/// looked at (@chunks-reviewer).
pub fn read_from_others(piece: &[u8], most: usize) -> Option<Vec<Run>> {
    // The columns of a single action can be a little longer than the action itself.
    read_up_to(piece, ((most + most / 4) as u64, most))
}

/// `unpacked`: how many bytes the columns may have. `most`: how much the actions may come to, each with [`EACH`] and what it says.
fn read_up_to(piece: &[u8], (unpacked, most): (u64, usize)) -> Option<Vec<Run>> {
    let (how, rest) = piece.split_first()?;
    match *how {
        AS_IT_CAME if rest.len() > most => None,
        AS_IT_CAME => {
            let all = as_they_came(rest)?;
            Some(all.into_iter().map(|e| Run { entries: vec![e.entry], sig: e.sig }).collect())
        }
        PACKED => {
            let mut b = Vec::new();
            flate2::read::DeflateDecoder::new(rest).take(unpacked + 1).read_to_end(&mut b).ok()?;
            if b.len() as u64 > unpacked { None } else { from_columns(&b, most) }
        }
        _ => None,
    }
}

fn put_n(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// Which actions say the same things at the same places: those of one chain, of one class and length, that begin alike.
type Kind = (usize, u8, usize, u8);

/// The columns, each with its length in front:
/// - the ids that are named: lines, authors, chains, 32 bytes each;
/// - of each run: line, author and chain by their place there, domain, first number, how many, the id before it or the nonce, the signature;
/// - of each action: the stamp less the one before it; the class; the length of what it says; its first byte; its places;
/// - the rest of what they say, by kind, and in that byte by byte, each less the one before it.
fn columns(runs: &[Run]) -> Vec<u8> {
    let (mut names, mut index) = (Vec::new(), BTreeMap::new());
    let mut name = |id: [u8; 32]| {
        let n = index.len() as u64;
        *index.entry(id).or_insert_with(|| {
            names.extend(id);
            n
        })
    };
    let (mut heads, mut stamps, mut classes, mut lens, mut firsts, mut places) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut kinds: BTreeMap<Kind, Vec<&[u8]>> = BTreeMap::new();
    for r in runs {
        let Some(first) = r.entries.first() else { continue };
        let chain = name(first.chain.0.0);
        for n in [name(first.line.0.0), name(first.author.0), chain, first.domain.0, first.seq, r.entries.len() as u64]
        {
            put_n(&mut heads, n);
        }
        heads.push(u8::from(first.prev.is_some()) | u8::from(first.nonce.is_some()) << 1);
        first.prev.iter().for_each(|p| heads.extend(p.0.0));
        first.nonce.iter().for_each(|n| heads.extend(n));
        heads.extend(r.sig.0);
        let mut before = 0u64;
        for e in &r.entries {
            let by = e.stamp.0.wrapping_sub(before) as i64;
            put_n(&mut stamps, (by << 1 ^ by >> 63) as u64);
            before = e.stamp.0;
            classes.push(e.class as u8);
            put_n(&mut lens, e.payload.len() as u64);
            put_n(&mut places, e.places.len() as u64);
            for p in &e.places {
                put_n(&mut places, u64::from(p.place));
                put_n(&mut places, if p.last == 0 { 0 } else { e.seq.wrapping_sub(p.last) });
            }
            if let Some((first, rest)) = e.payload.split_first() {
                firsts.push(*first);
                kinds.entry((chain as usize, e.class as u8, e.payload.len(), *first)).or_default().push(rest);
            }
        }
    }
    let mut says = Vec::new();
    for ((_, _, len, _), rows) in &kinds {
        for at in 0..len - 1 {
            let mut before = 0u8;
            for r in rows {
                says.push(r[at].wrapping_sub(before));
                before = r[at];
            }
        }
    }
    let mut out = Vec::new();
    for c in [&names, &heads, &stamps, &classes, &lens, &firsts, &places, &says] {
        put_n(&mut out, c.len() as u64);
        out.extend(c);
    }
    out
}

struct Reads<'a>(&'a [u8]);

impl<'a> Reads<'a> {
    fn n(&mut self) -> Option<u64> {
        let mut out = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.take(1)?[0];
            out |= u64::from(b & 0x7f).checked_shl(shift).filter(|v| v >> shift == u64::from(b & 0x7f))?;
            if b < 0x80 {
                return Some(out);
            }
        }
        None
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(a)
    }

    fn arr<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
}

fn from_columns(b: &[u8], most: usize) -> Option<Vec<Run>> {
    let mut b = Reads(b);
    let mut column = || {
        let n = usize::try_from(b.n()?).ok()?;
        b.take(n).map(Reads)
    };
    let (names, mut heads, mut stamps, mut classes) = (column()?, column()?, column()?, column()?);
    let (mut lens, mut firsts, mut places, says) = (column()?, column()?, column()?, column()?);
    if !b.0.is_empty() {
        return None;
    }
    let (names, []) = names.0.as_chunks::<32>() else { return None };
    let name = |n: u64| names.get(usize::try_from(n).ok()?).copied();
    // What each says is put in at the end: only then is it known how many there are of each kind.
    let mut out: Vec<Run> = Vec::new();
    let mut kinds: BTreeMap<Kind, Vec<(usize, usize)>> = BTreeMap::new();
    let (mut total, mut weighs) = (0usize, 0usize);
    while !heads.0.is_empty() {
        let (line, author, chain) = (heads.n()?, heads.n()?, heads.n()?);
        let (domain, seq, count) = (DomainId(heads.n()?), heads.n()?, heads.n()?);
        let [flags] = heads.arr()?;
        let mut prev = if flags & 1 == 0 { None } else { Some(EntryRef(Hash(heads.arr()?))) };
        let mut nonce = if flags & 2 == 0 { None } else { Some(heads.arr()?) };
        let sig = Signature(heads.arr()?);
        if count == 0 || flags > 3 {
            return None;
        }
        let mut run = Run { entries: Vec::new(), sig };
        let mut stamp = 0u64;
        for i in 0..count {
            let by = stamps.n()?;
            stamp = stamp.wrapping_add((by >> 1) ^ (by & 1).wrapping_neg());
            let class = classes.arr::<1>()?[0];
            let len = usize::try_from(lens.n()?).ok()?;
            weighs = weighs.checked_add(EACH)?.checked_add(len).filter(|w| *w <= most)?;
            let seq = seq.checked_add(i)?;
            let mut at = Vec::new();
            for _ in 0..places.n().filter(|n| *n <= pe_seams::entry::MAX_PLACES as u64)? {
                let (place, back) = (u32::try_from(places.n()?).ok()?, places.n()?);
                at.push(Before { place, last: if back == 0 { 0 } else { seq.checked_sub(back)? } });
            }
            let mut payload = Vec::new();
            if len > 0 {
                // No more is made room for than there is.
                total = total.checked_add(len - 1).filter(|t| *t <= says.0.len())?;
                payload = vec![0; len];
                payload[0] = firsts.arr::<1>()?[0];
                kinds
                    .entry((usize::try_from(chain).ok()?, class, len, payload[0]))
                    .or_default()
                    .push((out.len(), run.entries.len()));
            }
            run.entries.push(Entry {
                line: LineId(Hash(name(line)?)),
                author: MemberKey(name(author)?),
                chain: ChainId(Hash(name(chain)?)),
                seq,
                prev: if i == 0 { prev.take() } else { None },
                nonce: if i == 0 { nonce.take() } else { None },
                domain,
                stamp: Frame(stamp),
                class: Class::from_u8(class)?,
                payload: Bytes::from(payload),
                places: at,
            });
        }
        out.push(run);
    }
    let done = [&stamps, &classes, &lens, &firsts, &places].iter().all(|c| c.0.is_empty());
    if !done || total != says.0.len() {
        return None;
    }
    let mut from = 0;
    for ((_, _, len, _), of) in &kinds {
        let mut rows: Vec<Vec<u8>> = of.iter().map(|(r, e)| out[*r].entries[*e].payload.to_vec()).collect();
        for at in 1..*len {
            let mut before = 0u8;
            for row in &mut rows {
                before = before.wrapping_add(says.0[from]);
                row[at] = before;
                from += 1;
            }
        }
        for ((r, e), row) in of.iter().zip(rows) {
            out[*r].entries[*e].payload = Bytes::from(row);
        }
    }
    // Each names the one before it, which can be said only now that all of that is there.
    for r in &mut out {
        for i in 1..r.entries.len() {
            r.entries[i].prev = Some(r.entries[i - 1].id());
        }
        r.entries.iter().all(|e| e.check_shape().is_ok()).then_some(())?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use pe_seams::test_util::{EntryBuilder, TestKeys};

    use super::*;

    /// So many seconds of a player who walks and moves their hands, and now and then edits something.
    fn acts(keys: &TestKeys, who: usize, seconds: u64) -> Vec<SignedEntry> {
        let mut b = EntryBuilder::new(keys, who);
        let mut all = Vec::new();
        for f in 0..seconds * 60 {
            let at = f as f32 / 60.0;
            let pose = [at.sin(), 1.6, at.cos(), 0.5].map(f32::to_le_bytes).concat();
            all.push(b.next(Class::Input, Frame(900 + f), Bytes::from([&[7u8][..], &pose].concat())));
            all.push(b.next(Class::Input, Frame(900 + f), Bytes::from([&[9u8][..], &pose, &pose].concat())));
            if f % 50 == 0 {
                all.push(b.next(Class::Edit, Frame(900 + f), Bytes::from(vec![f as u8; 300])));
            }
        }
        // Somebody pastes something large, and the last one says nothing.
        all.push(b.next(
            Class::Edit,
            Frame(899 + seconds * 60),
            Bytes::from((0..200_000u32).flat_map(u32::to_le_bytes).collect::<Vec<_>>()),
        ));
        all.push(b.next(Class::Input, Frame(900 + seconds * 60), Bytes::new()));
        all
    }

    fn raw(all: &[SignedEntry]) -> Vec<u8> {
        let mut out = Vec::new();
        all.iter().for_each(|e| put(&mut out, e));
        out
    }

    fn entries(runs: &[Run]) -> Vec<Entry> {
        runs.iter().flat_map(|r| r.entries.clone()).collect()
    }

    /// All of it comes back to the bit, in the order of the chains, with one signature a second that stands for all, and it is a fraction of the size. Red with a run that goes on over a gap, with a signature that
    /// isn't the last one's, and with nothing packed.
    #[test]
    fn what_is_packed_comes_back_and_one_signature_a_second_stands_for_all() {
        let keys = TestKeys::new(5, 2);
        let mut of = [acts(&keys, 0, 10), acts(&keys, 1, 10)];
        of.iter_mut().for_each(|a| a.sort_by_key(|e| e.entry.seq));
        assert!(of[0].iter().any(|e| e.entry.payload.len() > 64 << 10), "a large one");
        let is: Vec<Entry> = of.iter().flatten().map(|e| e.entry.clone()).collect();
        // As they come: both players' by turns, and some of them twice.
        let mut came: Vec<SignedEntry> = of[0].iter().zip(&of[1]).flat_map(|(a, b)| [b.clone(), a.clone()]).collect();
        came.extend(of[0][3..9].iter().cloned());
        let raw = raw(&came);
        let piece = pack(&raw);
        assert_eq!(piece[0], PACKED);
        // What somebody pastes gets only as small as it can by itself.
        came.retain(|e| e.entry.payload.len() < 64 << 10);
        let mut moves = Vec::new();
        came.iter().for_each(|e| put(&mut moves, e));
        let of_moves = pack(&moves).len();
        println!("{of_moves} of {}", moves.len());
        assert!(of_moves * 5 < moves.len(), "{of_moves} of {}", moves.len());
        let runs = read(&piece).expect("it reads");
        let mut back = entries(&runs);
        back.sort_by_key(|e| (e.author != keys.key(0), e.seq));
        assert_eq!(back, is);
        assert_eq!(runs.len(), 2 * 11, "one for each second and player");
        assert!(runs.iter().all(|r| r.is_signed(&keys)));
    }

    /// (@chunks-reviewer) A small piece with very many actions that say nothing isn't taken from somebody else: it would come to hundreds of times its size in memory. One's own is read. What an honest game sends is
    /// taken, also with the largest thing in it that somebody can do. Red without a limit for others.
    #[test]
    fn a_small_piece_from_others_can_t_become_a_huge_one() {
        let keys = TestKeys::new(5, 1);
        let most = (256 << 10) + pe_seams::entry::MAX_PAYLOAD + (64 << 10);
        let mut b = EntryBuilder::new(&keys, 0);
        let empty: Vec<SignedEntry> = (0..20_000).map(|_| b.next(Class::Input, Frame(900), Bytes::new())).collect();
        let piece = pack(&raw(&empty));
        assert!(piece[0] == PACKED && piece.len() < 8 << 10, "{} bytes", piece.len());
        assert_eq!(read(&piece).map(|r| entries(&r).len()), Some(20_000));
        assert_eq!(read_from_others(&piece, most), None);
        // As they came it is no smaller, and too large as well.
        assert_eq!(read_from_others(&[&[AS_IT_CAME][..], &raw(&empty)].concat(), most), None);
        let mut b = EntryBuilder::new(&keys, 0);
        let mut honest: Vec<SignedEntry> = Vec::new();
        while raw(&honest[honest.len().saturating_sub(1)..]).len() * honest.len() < 256 << 10 {
            honest.push(b.next(Class::Input, Frame(900 + honest.len() as u64), Bytes::from_static(b"moves")));
        }
        let mut n = 1u32;
        let large: Vec<u8> = std::iter::repeat_with(|| {
            n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (n >> 24) as u8
        })
        .take(pe_seams::entry::MAX_PAYLOAD)
        .collect();
        honest.push(b.next(Class::Edit, Frame(900 + honest.len() as u64), Bytes::from(large)));
        let piece = pack(&raw(&honest));
        assert_eq!(read_from_others(&piece, most).map(|r| entries(&r).len()), Some(honest.len()));
        // No lane takes more than two megabytes at once.
        assert!(piece.len() < 2 << 20, "{} bytes", piece.len());
    }

    /// Without some of them in the middle, those before the gap still have a signature, and so has whatever comes later by itself. Nothing says that a chain is whole that isn't.
    #[test]
    fn a_gap_ends_a_run() {
        let keys = TestKeys::new(5, 1);
        let mut all = acts(&keys, 0, 1);
        let gone: Vec<SignedEntry> = all.drain(20..23).collect();
        let runs = read(&pack(&raw(&all))).expect("it reads");
        assert_eq!(runs.iter().map(|r| r.entries.len()).collect::<Vec<_>>(), [20, all.len() - 21, 1]);
        assert!(runs.iter().all(|r| r.is_signed(&keys)));
        let late = read(&pack(&raw(&gone[1..2]))).expect("it reads");
        assert_eq!(late, [Run { entries: vec![gone[1].entry.clone()], sig: gone[1].sig }]);
        assert!(late[0].is_signed(&keys));
    }

    /// Nobody can put anything into a run or take anything out: another payload, another stamp, one left out, two swapped, somebody else's signature. Red with only the last one looked at.
    #[test]
    fn a_run_that_was_tampered_with_is_not_signed() {
        let keys = TestKeys::new(5, 2);
        let (own, others) = (acts(&keys, 0, 1), acts(&keys, 1, 1));
        let runs = |all: &[SignedEntry]| read(&pack(&raw(all))).expect("it reads");
        let good = runs(&own)[0].clone();
        assert!(good.is_signed(&keys) && good.entries.len() > 10, "it tests nothing");
        let with = |change: &dyn Fn(&mut Run)| {
            let mut r = good.clone();
            change(&mut r);
            r.is_signed(&keys)
        };
        assert!(!with(&|r| r.entries[3].payload = Bytes::from_static(b"other")));
        assert!(!with(&|r| r.entries[0].stamp = Frame(1)));
        assert!(!with(&|r| drop(r.entries.remove(4))));
        assert!(!with(&|r| r.entries.swap(4, 5)));
        assert!(!with(&|r| drop(r.entries.pop())), "the last one's is what is signed");
        assert!(!with(&|r| r.sig = runs(&others)[0].sig));
        assert!(!with(&|r| r.entries.clear()));
    }

    /// Two actions at the same place of a chain, which only a cheat signs: both stay, each with its signature.
    #[test]
    fn both_of_two_at_one_place_stay() {
        let keys = TestKeys::new(5, 1);
        let (all, other) = (acts(&keys, 0, 1), acts(&keys, 0, 2));
        // The same chain, and another last action at the same place.
        let mut twin = other[all.len() - 1].clone();
        assert_eq!((twin.entry.chain, twin.entry.seq), (all[0].entry.chain, all.len() as u64));
        twin.entry.payload = Bytes::from_static(b"twin");
        let twin = twin.entry.sign(&keys.signer(0));
        let mut both = all.clone();
        both.push(twin.clone());
        let runs = read(&pack(&raw(&both))).expect("it reads");
        assert_eq!(entries(&runs).len(), all.len() + 1);
        assert!(runs.iter().all(|r| r.is_signed(&keys)));
        assert!(entries(&runs).contains(&twin.entry));
    }

    /// Whatever is done to a piece, reading it gives an answer and never panics, and never one with more in it than there was room for.
    #[test]
    fn a_damaged_piece_never_panics() {
        let keys = TestKeys::new(5, 1);
        let mut all = acts(&keys, 0, 1);
        all.truncate(20);
        let runs = runs(all.clone());
        let plain = columns(&runs);
        for n in 0..plain.len() {
            assert_eq!(from_columns(&plain[..n], usize::MAX), None, "cut at {n}");
            for bit in [1, 0x80, 0xff] {
                let mut b = plain.clone();
                b[n] ^= bit;
                // Whatever still reads is another action, and nobody signed that.
                assert!(from_columns(&b, usize::MAX).is_none_or(|r| r != runs), "at {n}");
            }
        }
        let piece = pack(&raw(&all));
        for n in 0..piece.len() {
            let _ = read(&piece[..n]);
            let mut b = piece.clone();
            b[n] ^= 0x10;
            let _ = read(&b);
        }
        assert_eq!(read(&[AS_IT_CAME, 1, 0]), None);
        assert_eq!(read(&[2]), None);
    }
}
