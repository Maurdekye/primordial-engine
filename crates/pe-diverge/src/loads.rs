//! (Regions; divergence.md 4.5i) How a whole domain ([`CellAsk::ALL`]) goes to whoever starts with it: in parts, each named by what is in it. The giver's answer is the list
//! of them. Whoever starts asks for those that aren't here, a few at a time, and puts the answer together from them.
//!
//! - **What is here isn't sent again,** whoever it came from. If the giver leaves or stands still, another one's list is asked for, of their world and of a newer frame, and only what
//!   is in none of the parts that came goes over the line once more. It is one player's world all the same, and what its giver signed is the whole of it: parts of two
//!   givers' worlds are never mixed but where they are the same, byte for byte.
//! - **Where a part ends goes by its bytes** ([`InParts::of`]): something that differs changes the parts it lies in, and all after it are the same again.
//! - **Several parts go together, packed** ([`Group`]): the same names and hashes stand beside every component, and packed they are a fourth or less. A part is named by what is in it unpacked,
//!   so two givers' are the same however they packed them. What a message may unpack to stands in it, is never more than [`GROUP`], and unpacking ends there.
//! - **It leaves the line free for what the game sends** ([`Load::arrived`]): no more is asked for at once than comes in the time that the way there and back takes, and [`QUEUE`]
//!   on top. What the players do waits no longer than that behind it, at the giver's too, who may have others to send to over the same line.
//! - **How large a domain may be** goes by the memory of whoever starts with it ([`MOST`]), not by what one answer may bring.
//! - **The giver keeps its answer** for as long as parts of it are asked for ([`KEPT`]), and gives none of it more than about three times.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use bytes::Bytes;
use pe_seams::cubes::EVERYTHING;
use pe_seams::presence::Zone;
use pe_seams::presence::walking::{CellAsk, Says};
use pe_seams::statement::Short;
use pe_seams::{Frame, Hash, HostTime, LineId, MemberKey};

use crate::cells::{CellEvent, Cells, CellsProof, MAX_ANSWER, SILENT, SILENT_ALL};
use crate::msg::{Key, Msg};

/// The shortest and the longest part. On a line of a megabit a second the longest one takes a quarter of a second.
const LEAST: usize = 4 << 10;
pub(crate) const PART_MOST: usize = 32 << 10;
/// Past the shortest a part ends after 8 KB on average.
const BITS: u32 = 13;
/// The longest answer there is, 4 GB: about two million objects, for which whoever starts needs 8 GB while it is put together, and more once they stand in the world. Nothing in how it
/// goes over needs an end. There is one because a short list of parts that come again and again may stand for any length, and what it stands for is written
/// down before anybody can tell whether it is a domain. A machine that hasn't got the memory says so before anything of it comes ([`memory_for`]).
pub(crate) const MOST: usize = u32::MAX as usize;
const _: () = assert!(MOST / LEAST * (ENTRY + BEFORE_GROUP) <= MAX_ANSWER, "its list goes as one answer");
/// How many bytes before it say whether a part ends: older ones are shifted out of the sum.
const BEFORE: usize = 64;
/// The most that is packed together. Twice as much would save another twelfth, and what the players do would wait for it on a slow line.
pub(crate) const GROUP: usize = 64 << 10;
/// The most parts in a group.
pub(crate) const MOST_IN_GROUP: usize = GROUP / LEAST;
/// The most parts in one request.
pub(crate) const MAX_ASKED: usize = 256;
/// The most that is asked for at once.
const MOST_AT_ONCE: usize = 4 << 20;
/// For how long what is under way may stand on the line, past the way there and back, seconds.
const QUEUE: f64 = 0.1;
/// For how long a giver keeps what nobody asks for any more, and what came is kept once nobody starts here any more ([`Cells::still_starts`]).
const KEPT: Duration = Duration::from_secs(60);
/// One entry of a list: a part's name and its length; and what stands before those of a group: how many they are, and how long it is on the line.
const ENTRY: usize = 16 + 4;
const BEFORE_GROUP: usize = 1 + 4;

const SUMS: [u64; 256] = {
    let (mut all, mut x, mut i) = ([0u64; 256], 0u64, 0);
    while i < all.len() {
        x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        all[i] = z ^ (z >> 31);
        i += 1;
    }
    all
};

/// How long the first part of these is.
fn first_of(bytes: &[u8]) -> usize {
    let most = bytes.len().min(PART_MOST);
    let mut sum = 0u64;
    for (i, b) in bytes[..most].iter().enumerate().skip(LEAST - BEFORE) {
        sum = (sum << 1).wrapping_add(SUMS[usize::from(*b)]);
        if i >= LEAST && sum >> (u64::BITS - BITS) == 0 {
            return i;
        }
    }
    most
}

fn name_of(part: &[u8]) -> Short {
    Hash::of("pe-diverge/part/v1", part).into()
}

/// `None` if that doesn't make it shorter.
fn pack(bytes: &[u8]) -> Option<Bytes> {
    // The quickest there is: the slowest saves a tenth more.
    let packed = miniz_oxide::deflate::compress_to_vec(bytes, 1);
    (packed.len() < bytes.len()).then(|| packed.into())
}

/// `None` for what isn't packed, or doesn't come to exactly so many bytes. More than those are never written, whatever it would come to.
fn unpack(packed: &[u8], bytes: usize) -> Option<Bytes> {
    let all = miniz_oxide::inflate::decompress_to_vec_with_limit(packed, bytes).ok()?;
    (all.len() == bytes).then(|| all.into())
}

/// Parts that lie one after the other, and go together.
#[derive(Clone, Debug)]
struct Group {
    parts: usize,
    bytes: usize,
    /// Nothing for one that packing doesn't make shorter: it goes as it is.
    packed: Bytes,
}

impl Group {
    /// How long it is on the line; never longer than [`PART_MOST`].
    fn on_line(&self) -> usize {
        if self.packed.is_empty() { self.bytes } else { self.packed.len() }
    }
}

/// An answer cut into its parts, and these packed. It costs what there is in it, so it is made beside the game.
#[derive(Clone, Debug, Default)]
pub struct InParts {
    list: Vec<(Short, u32)>,
    groups: Vec<Group>,
    bytes: Bytes,
}

impl InParts {
    pub fn of(bytes: Bytes) -> InParts {
        let (mut list, mut from) = (Vec::new(), 0);
        while from < bytes.len() {
            let n = first_of(&bytes[from..]);
            list.push((name_of(&bytes[from..from + n]), n as u32));
            from += n;
        }
        let (mut groups, mut rest, mut from) = (Vec::new(), &list[..], 0);
        while !rest.is_empty() {
            let (mut parts, mut n) = (0, 0);
            while let Some((_, next)) = rest.get(parts)
                && n + *next as usize <= GROUP
                && parts < MOST_IN_GROUP
            {
                (parts, n) = (parts + 1, n + *next as usize);
            }
            let these;
            (these, rest) = rest.split_at(parts);
            match pack(&bytes[from..from + n]).filter(|p| p.len() < PART_MOST) {
                Some(packed) => groups.push(Group { parts, bytes: n, packed }),
                // Together they'd be too long for one message.
                None => {
                    let mut at = from;
                    for (_, n) in these {
                        let bytes = &bytes[at..at + *n as usize];
                        groups.push(Group { parts: 1, bytes: bytes.len(), packed: pack(bytes).unwrap_or_default() });
                        at += bytes.len();
                    }
                }
            }
            from += n;
        }
        InParts { list, groups, bytes }
    }

    /// How long the answer is.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// And how long on the line, without the list of its parts.
    pub fn on_line(&self) -> usize {
        self.groups.iter().map(Group::on_line).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn written(&self) -> Bytes {
        let mut out = Vec::with_capacity(self.list.len() * ENTRY + self.groups.len() * BEFORE_GROUP);
        let mut parts = self.list.iter();
        for g in &self.groups {
            out.push(g.parts as u8);
            out.extend((g.on_line() as u32).to_le_bytes());
            for (part, n) in parts.by_ref().take(g.parts) {
                out.extend(part.0);
                out.extend(n.to_le_bytes());
            }
        }
        out.into()
    }
}

/// The parts, and of each group how many it has and how long it is on the line. `None` for a list that nobody could have made of an answer that may come.
fn read(list: &[u8]) -> Option<(Vec<(Short, u32)>, Vec<(usize, usize)>)> {
    let (mut parts, mut groups, mut of, mut rest) = (Vec::new(), Vec::new(), 0, list);
    while let Some((n, more)) = rest.split_first() {
        let n = usize::from(*n);
        let (on_line, more) = more.split_first_chunk::<4>()?;
        let (these, more) = more.split_at_checked(n * ENTRY)?;
        let mut bytes = 0;
        for e in these.as_chunks::<ENTRY>().0 {
            let (part, n) = e.split_at(16);
            let n = u32::from_le_bytes(n.try_into().ok()?);
            if !(1..=PART_MOST).contains(&(n as usize)) {
                return None;
            }
            bytes += n as usize;
            parts.push((Short(part.try_into().ok()?), n));
        }
        let on_line = u32::from_le_bytes(*on_line) as usize;
        of += bytes;
        if n > MOST_IN_GROUP || bytes > GROUP || !(1..=bytes.min(PART_MOST)).contains(&on_line) || of > MOST {
            return None;
        }
        groups.push((n, on_line));
        rest = more;
    }
    Some((parts, groups))
}

/// Memory for an answer of so many bytes, or `None` if this machine hasn't got it: then the start fails, and not the game.
fn memory_for(bytes: usize) -> Option<Vec<u8>> {
    let mut all = Vec::new();
    all.try_reserve_exact(bytes).ok()?;
    Some(all)
}

/// What somebody is given.
#[derive(Clone, Debug)]
struct Giving {
    re: u32,
    /// Where the first of that name is: in which group, and from where to where in all of it.
    parts: BTreeMap<Short, (usize, usize, usize)>,
    /// How long each part of a group is, and the group packed.
    groups: Vec<(Vec<u32>, Bytes)>,
    bytes: Bytes,
    /// How much of it still goes, however often they ask.
    left: usize,
    /// When they last asked for something of it, or it was made.
    last: Option<HostTime>,
}

/// A part that was asked for.
#[derive(Clone, Copy, Debug)]
struct Asked {
    /// How much of what is under way goes with it: all that comes with the same message counts for the first part in it.
    on_line: usize,
    at: HostTime,
    /// How much had come by then.
    came: usize,
}

/// Parts of one group that aren't here, each named for the first time in the list.
#[derive(Clone, Debug)]
struct Lack {
    parts: Vec<Short>,
    on_line: usize,
}

/// A whole domain under way.
#[derive(Clone, Debug)]
struct Load {
    from: MemberKey,
    re: u32,
    at: Frame,
    zone: Zone,
    cells: Vec<(CellAsk, Says)>,
    proof: Option<CellsProof>,
    list: Vec<(Short, u32)>,
    /// How often each part is in it, and how long it is.
    often: BTreeMap<Short, (usize, u32)>,
    /// How long all of it is.
    of: usize,
    /// What isn't here and wasn't asked for yet.
    lacks: VecDeque<Lack>,
    /// How much of [`Self::of`] isn't here, unpacked; all else is counted as it goes over the line.
    lacking: usize,
    asked: BTreeMap<Short, Asked>,
    under_way: usize,
    came: usize,
    /// When something of it last came, or was asked for with nothing under way.
    last: HostTime,
    /// How long a part takes, the shortest and the last one, and how much comes in a second.
    least: f64,
    takes: Option<f64>,
    speed: f64,
    /// How much may be under way.
    room: usize,
}

impl Load {
    /// How much is to be under way goes by how fast it comes. As long as the line isn't full, what is asked for comes in the least time there is, so more is asked for each time. Once
    /// it is, what waits on it is [`QUEUE`] long, and stays so.
    fn arrived(&mut self, a: Asked, bytes: usize, now: HostTime) {
        self.under_way = self.under_way.saturating_sub(a.on_line);
        self.came += bytes;
        self.last = now;
        let took = now.secs_since(a.at).max(0.001);
        let speed = (self.came - a.came) as f64 / took;
        self.speed = if speed > self.speed { speed } else { self.speed * 0.9 + speed * 0.1 };
        (self.least, self.takes) = (self.least.min(took), Some(took));
        self.room = ((self.speed * (self.least + QUEUE)) as usize).clamp(PART_MOST, MOST_AT_ONCE);
    }

    /// For how long nothing may come. Little is lost by going on with somebody else, so not for much longer than it takes.
    fn patience(&self) -> Duration {
        let takes = self.takes.map_or(self.under_way as f64 / 8192.0, |t| 4.0 * t);
        SILENT + Duration::from_secs_f64(takes.min(12.0))
    }
}

/// What this member gives of its domain, and what it starts with.
#[derive(Clone, Debug, Default)]
pub(crate) struct Loads {
    giving: BTreeMap<MemberKey, Giving>,
    load: Option<Load>,
    /// All that came, of whatever list, and when the last of it did.
    parts: BTreeMap<Short, Bytes>,
    parts_at: Option<HostTime>,
    /// Asked for of somebody who then was given up: it may still come.
    late: BTreeSet<Short>,
    came: usize,
    /// How many times in a row the list didn't come in the time there was for it.
    no_list: u32,
}

impl Loads {
    /// How much of the domain is here, and how long it is.
    pub(crate) fn here(&self) -> Option<(usize, usize)> {
        self.load.as_ref().map(|l| (l.of - l.lacking.min(l.of), l.of))
    }

    /// How long whoever is asked may take to put it together: twice as long each time that wasn't enough. A domain of a million objects takes longer than
    /// one can wait for somebody who only hangs.
    pub(crate) fn patience(&self) -> Duration {
        SILENT_ALL * (1 << self.no_list.min(3))
    }

    pub(crate) fn no_list(&mut self) {
        self.no_list += 1;
    }

    /// Another one is asked for, or none any more. What came of this one stays.
    pub(crate) fn stop(&mut self) -> Option<Frame> {
        let l = self.load.take()?;
        self.late.extend(l.asked.into_keys());
        Some(l.at)
    }

    pub(crate) fn only_with(&mut self, members: &[MemberKey]) {
        self.giving.retain(|k, _| members.contains(k));
    }
}

impl Cells {
    /// [`Self::give`] of a whole domain: the answer names the parts, and they go as they are asked for.
    pub fn give_in_parts(
        &mut self,
        line: LineId,
        (asker, re, at): (MemberKey, u32, Frame),
        says: Vec<Says>,
        proof: Option<CellsProof>,
        all: InParts,
    ) {
        if !self.asked.contains(&(asker, re)) {
            return;
        }
        if !says.iter().any(|s| matches!(s, Says::Here(_))) {
            return self.give(line, (asker, re, at), says, proof, Bytes::new());
        }
        if all.bytes.len() > MOST {
            return self.give(line, (asker, re, at), vec![Says::NotWhole; says.len()], None, Bytes::new());
        }
        let list = all.written();
        let left = 3 * all.on_line() + PART_MOST;
        let (mut parts, mut groups, mut from) = (BTreeMap::new(), Vec::new(), 0);
        let mut each = all.list.into_iter();
        for g in all.groups {
            let mut lens = Vec::with_capacity(g.parts);
            for (part, n) in each.by_ref().take(g.parts) {
                parts.entry(part).or_insert((groups.len(), from, from + n as usize));
                from += n as usize;
                lens.push(n);
            }
            groups.push((lens, g.packed));
        }
        self.loads.giving.insert(asker, Giving { re, parts, groups, bytes: all.bytes, left, last: None });
        self.give(line, (asker, re, at), says, proof, list);
    }

    /// `asker` wants these parts of the answer to their request `re`. Of each group what is shorter goes: all of it packed, or these alone as they are. Nothing is packed now, since the game waits
    /// for this. A message without anything in it says that this member doesn't keep it any more.
    pub(crate) fn on_parts_asked(&mut self, (asker, re): (MemberKey, u32), at: Key, parts: &[Short], now: HostTime) {
        let mut give = |lens, bytes| self.out.push((asker, Msg::PartsGiven { at, root: Hash::ZERO, re, lens, bytes }));
        let Some(g) = self.loads.giving.get_mut(&asker).filter(|g| g.re == re) else {
            return give(Vec::new(), Bytes::new());
        };
        g.last = Some(now);
        let mut wanted = BTreeMap::<usize, BTreeSet<(usize, usize)>>::new();
        for (group, from, to) in parts.iter().filter_map(|p| g.parts.get(p)) {
            wanted.entry(*group).or_default().insert((*from, *to));
        }
        let mut too_often = false;
        for (group, these) in wanted {
            let (lens, packed) = &g.groups[group];
            let alone: usize = these.iter().map(|(from, to)| to - from).sum();
            let (lens, bytes) = if !packed.is_empty() && packed.len() < alone {
                (lens.clone(), packed.clone())
            } else {
                let mut all = Vec::with_capacity(alone);
                these.iter().for_each(|(from, to)| all.extend_from_slice(&g.bytes[*from..*to]));
                (these.iter().map(|(from, to)| (to - from) as u32).collect(), all.into())
            };
            too_often |= g.left < bytes.len();
            if too_often {
                break;
            }
            g.left -= bytes.len();
            give(lens, bytes);
        }
        if too_often {
            self.loads.giving.remove(&asker);
        }
    }

    /// Somebody's list of a whole domain is here. `false` if it isn't one.
    pub(crate) fn begin_load(
        &mut self,
        (from, re, at): (MemberKey, u32, Frame),
        (zone, cells, proof): (Zone, Vec<(CellAsk, Says)>, Option<CellsProof>),
        list: &[u8],
        now: HostTime,
    ) -> bool {
        let Some((list, groups)) = read(list) else { return false };
        self.loads.stop();
        self.loads.no_list = 0;
        let of = list.iter().map(|(_, n)| *n as usize).sum();
        // Better now than once all of it has come.
        if memory_for(of).is_none() {
            return false;
        }
        let (mut lacks, mut lacking, mut often) = (VecDeque::new(), 0, BTreeMap::new());
        let mut each = list.iter();
        for (n, on_line) in groups {
            let (mut parts, mut alone) = (Vec::new(), 0);
            for (part, n) in each.by_ref().take(n) {
                let (times, len) = often.entry(*part).or_insert((0, *n));
                *times += 1;
                let here = self.loads.parts.get(part).map(Bytes::len);
                if *len != *n || here.is_some_and(|here| here != *n as usize) {
                    // The same part can't be longer in one place than in another: put together it would be longer than there is memory for.
                    return false;
                }
                if here.is_none() {
                    lacking += *n as usize;
                    if *times == 1 {
                        parts.push(*part);
                        alone += *n as usize;
                    }
                }
            }
            if !parts.is_empty() {
                lacks.push_back(Lack { parts, on_line: on_line.min(alone) });
            }
        }
        // Of lists that nobody goes on with any more only so much is kept.
        if self.loads.parts.values().map(Bytes::len).sum::<usize>() > of.max(MAX_ANSWER) {
            self.loads.parts.retain(|p, _| often.contains_key(p));
        }
        self.loads.load = Some(Load {
            from,
            re,
            at,
            zone,
            cells,
            proof,
            list,
            often,
            of,
            lacks,
            lacking,
            asked: BTreeMap::new(),
            under_way: 0,
            came: 0,
            last: now,
            least: f64::INFINITY,
            takes: None,
            speed: 0.0,
            room: PART_MOST,
        });
        self.is_loaded();
        true
    }

    /// Parts came, so long, packed if they are shorter than that. `false` if nobody asked for any of them.
    pub(crate) fn on_parts(
        &mut self,
        (from, re): (MemberKey, u32),
        (lens, bytes): (&[u32], &Bytes),
        now: HostTime,
    ) -> bool {
        let of_this = self.loads.load.as_ref().is_some_and(|l| (l.from, l.re) == (from, re));
        if lens.is_empty() {
            if of_this {
                self.load_failed();
            }
            return of_this;
        }
        // Unpacking is work, and nobody has that done who wasn't asked for anything.
        if !of_this && self.loads.late.is_empty() {
            return false;
        }
        let of: usize = lens.iter().map(|n| *n as usize).sum();
        let all = if bytes.len() == of { Some(bytes.clone()) } else { unpack(bytes, of) };
        let Some(all) = all else { return false };
        let (mut at, mut kept, mut asked) = (0, Vec::new(), None::<Asked>);
        for n in lens {
            let bytes = all.slice(at..at + *n as usize);
            at += bytes.len();
            let part = name_of(&bytes);
            let mut wanted = self.loads.late.remove(&part);
            if let Some(l) = &mut self.loads.load {
                if let Some(a) = l.asked.remove(&part) {
                    if l.often.get(&part).is_none_or(|(_, n)| *n as usize != bytes.len()) {
                        // Their list isn't what it was made of.
                        self.load_failed();
                        return false;
                    }
                    let before = asked.map_or(0, |a| a.on_line);
                    asked = Some(Asked { on_line: before + a.on_line, ..a });
                    wanted = true;
                } else if wanted {
                    // Of somebody who was given up, and nobody else was asked for it yet.
                    l.lacks.iter_mut().for_each(|g| g.parts.retain(|p| *p != part));
                    l.lacks.retain(|g| !g.parts.is_empty());
                }
                if wanted {
                    let often = l.often.get(&part).map_or(0, |(times, _)| *times);
                    l.lacking = l.lacking.saturating_sub(often * bytes.len());
                }
            }
            // The rest only goes along with what was asked for, and is here.
            if wanted {
                kept.push((part, bytes));
            }
        }
        let (wanted_any, some) = (!kept.is_empty(), kept.len() < lens.len());
        for (part, bytes) in kept {
            // A slice would keep all that was unpacked with it.
            let bytes = if some { Bytes::copy_from_slice(&bytes) } else { bytes };
            self.loads.parts.insert(part, bytes);
        }
        if let (Some(l), Some(a)) = (&mut self.loads.load, asked) {
            l.arrived(a, bytes.len(), now);
        }
        if wanted_any {
            self.loads.came += bytes.len();
            self.loads.parts_at = Some(now);
            self.is_loaded();
        }
        wanted_any
    }

    /// Somebody still starts here: what came is kept, however long nobody gives anything more. On a slow line it is minutes' worth (@chunks-reviewer).
    pub fn still_starts(&mut self, now: HostTime) {
        if let Some(t) = &mut self.loads.parts_at {
            *t = now;
        }
    }

    /// How much has come in parts, of all that were ever asked for, as it went over the line.
    pub fn came_in_parts(&self) -> usize {
        self.loads.came
    }

    /// All of it is here: the answer is put together.
    fn is_loaded(&mut self) {
        let Some(l) = self.loads.load.take_if(|l| l.lacks.is_empty() && l.asked.is_empty()) else { return };
        let Some(mut all) = memory_for(l.of) else {
            self.events.push(CellEvent::Nobody { cell: EVERYTHING, at: l.at, silent: false });
            return;
        };
        l.list.iter().filter_map(|(p, _)| self.loads.parts.get(p)).for_each(|b| all.extend_from_slice(b));
        let Load { from, at, zone, cells, proof, .. } = l;
        self.events.push(CellEvent::Came { from, at, zone, cells, proof, arrival: all.into() });
    }

    /// It doesn't come from them any more.
    fn load_failed(&mut self) {
        if let Some(at) = self.loads.stop() {
            self.events.push(CellEvent::Nobody { cell: EVERYTHING, at, silent: false });
        }
    }

    /// Asks for what is lacking, as much as the line takes, and gives up whoever stands still.
    pub(crate) fn load_on(&mut self, line: LineId, now: HostTime) {
        self.loads.giving.retain(|_, g| now <= g.last.get_or_insert(now).plus(KEPT));
        let Some(l) = &mut self.loads.load else {
            if self.loads.parts_at.is_some_and(|t| now > t.plus(KEPT)) {
                self.loads.parts_at = None;
                self.loads.parts.clear();
                self.loads.late.clear();
            }
            return;
        };
        if !l.asked.is_empty() && now > l.last.plus(l.patience()) {
            return self.load_failed();
        }
        let mut parts = Vec::new();
        while parts.len() + MOST_IN_GROUP <= MAX_ASKED
            && l.under_way < l.room
            && let Some(g) = l.lacks.pop_front()
        {
            if l.asked.is_empty() {
                l.last = now;
            }
            l.under_way += g.on_line;
            let mut on_line = g.on_line;
            for part in g.parts {
                l.asked.insert(part, Asked { on_line: std::mem::take(&mut on_line), at: now, came: l.came });
                parts.push(part);
            }
        }
        if !parts.is_empty() {
            let msg = Msg::PartsAsk { at: Key::new(line, l.at), root: Hash::ZERO, re: l.re, parts };
            self.out.push((l.from, msg));
        }
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::Pos;
    use pe_seams::presence::{Centres, ORDINARY};

    use super::*;
    use crate::msg::Part;

    const LINE: LineId = LineId(Hash([7; 32]));
    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const ME: MemberKey = MemberKey([3; 32]);
    const F: Frame = Frame(120);

    fn s(secs: f64) -> HostTime {
        HostTime((secs * 1e9) as i64)
    }

    /// So many bytes that look like nothing in particular.
    fn world(seed: u64, n: usize) -> Vec<u8> {
        let mut x = seed;
        let mut next = || {
            x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (x >> 56) as u8
        };
        (0..n).map(|_| next()).collect()
    }

    /// So many bytes that look like a domain's: things one after the other, most of whose bytes are the same in each.
    fn things(seed: u64, n: usize) -> Vec<u8> {
        let (same, own) = (world(99, 170), world(seed, n / 200 * 30));
        own.as_chunks::<30>().0.iter().flat_map(|own| [&same[..], own].concat()).collect()
    }

    fn near() -> Zone {
        Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY).expect("a place"), cells: 1 }
    }

    /// Two who hold a domain, and one who starts with it over a line that carries so many bytes a second, `way` seconds long each way. All that is on the line at the
    /// same time waits for each other.
    struct Line {
        me: Cells,
        others: BTreeMap<MemberKey, (Cells, Bytes, Frame)>,
        carries: f64,
        way: f64,
        now: f64,
        free: f64,
        on_it: Vec<(f64, MemberKey, Msg)>,
        /// Who stands still until when: what they are asked waits.
        still: BTreeMap<MemberKey, f64>,
        /// The longest that anything waited for what was before it on the line.
        waited: f64,
    }

    impl Line {
        fn new(carries: f64, way: f64, worlds: [(MemberKey, Vec<u8>, Frame); 2]) -> Line {
            let others = worlds.into_iter().map(|(k, w, f)| (k, (Cells::default(), Bytes::from(w), f))).collect();
            let (on_it, still) = (Vec::new(), BTreeMap::new());
            Line { me: Cells::default(), others, carries, way, now: 0.0, free: 0.0, on_it, still, waited: 0.0 }
        }

        fn asks(&mut self, whom: MemberKey) {
            let at = self.others[&whom].2;
            self.me.ask_all(LINE, whom, (at, &near()), s(self.now));
        }

        /// A sixtieth of a second.
        fn step(&mut self) -> Vec<CellEvent> {
            self.now += 1.0 / 60.0;
            for (to, m) in self.me.tick(LINE, s(self.now)) {
                // What it asks for is short.
                self.on_it.push((self.now + self.way, to, m));
            }
            let (now, due): (f64, Vec<_>) = (self.now, self.on_it.extract_if(.., |(t, ..)| *t <= self.now).collect());
            for (t, k, m) in due {
                match m {
                    Msg::CellsReply { at, re, part, says, proof, bytes, .. } => {
                        assert!(self.me.on_reply(k, (re, at.frame), part, (says, proof), &bytes, s(now)));
                    }
                    Msg::PartsGiven { re, lens, bytes, .. } => {
                        self.me.on_parts((k, re), (&lens, &bytes), s(now));
                    }
                    m if self.still.get(&k).is_some_and(|until| now < *until) => self.on_it.push((t, k, m)),
                    m => {
                        let (c, world, f) = self.others.get_mut(&k).expect("one of them");
                        match m {
                            Msg::CellsRequest { re, zone, cells, .. } => {
                                c.on_request(ME, (re, *f, zone), (cells, Vec::new()), (false, false, false), 0);
                                let says = vec![Says::Here(Hash([9; 32]))];
                                c.give_in_parts(LINE, (ME, re, *f), says, None, InParts::of(world.clone()));
                            }
                            Msg::PartsAsk { at, re, parts, .. } => c.on_parts_asked((ME, re), at, &parts, s(now)),
                            m => panic!("{m:?}"),
                        }
                    }
                }
            }
            for (k, (c, ..)) in &mut self.others {
                for (_, m) in c.tick(LINE, s(self.now)) {
                    let begins = self.free.max(self.now);
                    self.waited = self.waited.max(begins - self.now);
                    self.free = begins + m.encode().expect("a message").len() as f64 / self.carries;
                    self.on_it.push((self.free + self.way, *k, m));
                }
            }
            self.me.events()
        }

        /// Until something happens; no longer than `secs`.
        fn until(&mut self, secs: f64) -> Vec<CellEvent> {
            let end = self.now + secs;
            while self.now < end {
                let events = self.step();
                if !events.is_empty() {
                    return events;
                }
            }
            Vec::new()
        }

        fn whole_from(&mut self, whom: MemberKey, secs: f64) {
            let events = self.until(secs);
            let [CellEvent::Came { from, at, cells, arrival, .. }] = &events[..] else { panic!("{events:?}") };
            let (_, world, f) = &self.others[&whom];
            assert_eq!((from, at, &cells[..]), (&whom, f, &[(CellAsk::ALL, Says::Here(Hash([9; 32])))][..]));
            assert!(arrival == world, "the giver's world and no other");
        }
    }

    /// The parts are the answer, and none is too long or, but for the last one, too short. Something that is put in, taken out or changed changes the parts around it, and none after them.
    /// Red with parts of a fixed length.
    #[test]
    fn what_differs_changes_only_the_parts_around_it() {
        let was = world(1, 1 << 20);
        let of = |bytes: &[u8]| InParts::of(Bytes::copy_from_slice(bytes)).list;
        let list = of(&was);
        assert_eq!(list.iter().map(|(_, n)| *n as usize).sum::<usize>(), was.len());
        assert!(list.iter().rev().skip(1).all(|(_, n)| (LEAST..=PART_MOST).contains(&(*n as usize))));
        assert!((50..200).contains(&list.len()), "{}", list.len());
        assert_eq!(read(&InParts::of(was.clone().into()).written()).map(|(parts, _)| parts), Some(list.clone()));
        let named: BTreeSet<Short> = list.iter().map(|(p, _)| *p).collect();
        let mut other = was.clone();
        other.splice(700_000..700_100, []);
        other[500_000] ^= 1;
        other.splice(100_000..100_000, world(2, 77));
        let new = of(&other).iter().filter(|(p, _)| !named.contains(p)).count();
        assert!((3..=9).contains(&new), "{new} parts are new");
        assert_eq!((of(&[]), of(&[1, 2])), (Vec::new(), vec![(name_of(&[1, 2]), 2)]));
        for wrong in [&[0u8; 19][..], &[0; 20], &[0xff; 20]] {
            assert_eq!(read(wrong), None);
        }
    }

    /// The giver leaves half way. The other one's world is a little different and of a newer frame, and it is that one that comes. But only what isn't here goes over the line once more.
    /// Red with what came thrown away.
    #[test]
    fn what_came_isnt_sent_again_if_the_giver_leaves() {
        let theirs = world(1, 2 << 20);
        let mut newer = theirs.clone();
        newer.splice(1000..1050, world(3, 90));
        newer.splice(1_500_000..1_500_010, world(4, 10));
        let mut l = Line::new(1e6, 0.05, [(A, theirs, F), (B, newer.clone(), Frame(180))]);
        l.asks(A);
        while l.me.all_loads().is_none_or(|(here, of)| here < of / 2) {
            assert!(l.step().is_empty() && l.now < 5.0);
        }
        l.still.insert(A, f64::INFINITY);
        l.asks(B);
        l.whole_from(B, 5.0);
        let came = l.me.came_in_parts();
        assert!(came < newer.len() + 200_000, "{came} bytes came for {}", newer.len());
    }

    /// Things have most of their bytes in common, and less than a third of them goes over the line. If the giver leaves half way, the other one's parts fit all the same, though what is around
    /// them is packed otherwise. Red with nothing packed, and with parts named by what they are packed.
    #[test]
    fn what_is_alike_goes_packed() {
        let theirs = things(1, 4 << 20);
        let mut newer = theirs.clone();
        newer.splice(1000..1050, world(3, 90));
        newer.splice(3_000_000..3_000_010, world(4, 10));
        for leaves in [false, true] {
            let mut l = Line::new(1e6, 0.05, [(A, theirs.clone(), F), (B, newer.clone(), Frame(180))]);
            l.asks(A);
            if leaves {
                while l.me.all_loads().is_none_or(|(here, of)| here < of / 2) {
                    assert!(l.step().is_empty() && l.now < 5.0);
                }
                l.still.insert(A, f64::INFINITY);
                l.asks(B);
            }
            l.whole_from(if leaves { B } else { A }, 5.0);
            let came = l.me.came_in_parts();
            println!("{came} bytes came for {}", theirs.len());
            assert!(came < theirs.len() / 3, "{came} bytes came for {}", theirs.len());
        }
    }

    /// MEASUREMENT: how long the giver takes to cut and pack, beside its game, and whoever starts to unpack and check, in the game's own thread.
    #[test]
    #[ignore = "a measurement: run alone, in release"]
    fn what_packing_costs() {
        for (what, bytes) in [("alike", things(1, 64 << 20)), ("nothing alike", world(1, 64 << 20))] {
            let t = std::time::Instant::now();
            let all = InParts::of(bytes.into());
            let cut = t.elapsed();
            let t = std::time::Instant::now();
            let mut parts = 0;
            for g in all.groups.iter().filter(|g| !g.packed.is_empty()) {
                let is = unpack(&g.packed, g.bytes).expect("as long as it says");
                parts += usize::from(name_of(&is) != Short([0; 16]));
            }
            println!(
                "PACK {what}: {} MB, {} on the line, {} groups; cut and packed in {cut:?}, {parts} unpacked and hashed in {:?}",
                all.len() >> 20,
                all.on_line(),
                all.groups.len(),
                t.elapsed()
            );
        }
    }

    /// If only a few parts are missing, not all that is packed with them comes along: what is shorter goes. And each message is short, whatever is in it. Red with all of a group each time.
    #[test]
    fn of_a_group_what_is_shorter_goes() {
        let (mut c, all) = (Cells::default(), InParts::of(things(1, 300_000).into()));
        c.on_request(ME, (5, F, near()), (vec![CellAsk::ALL], Vec::new()), (false, false, false), 0);
        c.give_in_parts(LINE, (ME, 5, F), vec![Says::Here(Hash([9; 32]))], None, all.clone());
        c.tick(LINE, s(0.0));
        let mut goes = |parts: &[(Short, u32)]| {
            let names: Vec<Short> = parts.iter().map(|(p, _)| *p).collect();
            c.on_parts_asked((ME, 5), Key::new(LINE, F), &names, s(1.0));
            let out = c.tick(LINE, s(1.0));
            let [(_, Msg::PartsGiven { lens, bytes, .. })] = &out[..] else { panic!("{out:?}") };
            assert!(bytes.len() <= PART_MOST);
            (lens.len(), bytes.len())
        };
        let g = &all.groups[0];
        assert!(
            g.parts > 2 && g.packed.len() < g.bytes / 3,
            "{} parts, {} of {} bytes",
            g.parts,
            g.packed.len(),
            g.bytes
        );
        assert_eq!(goes(&all.list[..g.parts]), (g.parts, g.packed.len()));
        let short = all.list[..g.parts].iter().min_by_key(|(_, n)| *n).expect("a part");
        let goes_alone = (short.1 as usize) <= g.packed.len();
        let is = if goes_alone { (1, short.1 as usize) } else { (g.parts, g.packed.len()) };
        assert_eq!(goes(&[*short]), is);
        for n in [1, 1 << 20] {
            let of = InParts::of(world(1, n).into());
            assert!(of.groups.iter().all(|g| g.on_line() <= PART_MOST) && of.on_line() == n);
        }
    }

    /// A short message that would unpack to more than it says, or to less, is nothing, and so is one that somebody sends who wasn't asked. Red with what it unpacks to not looked at.
    #[test]
    fn nothing_unpacks_to_more_than_it_says() {
        let all = vec![0u8; 20 << 20];
        let bomb = pack(&all).expect("shorter");
        assert!(bomb.len() < 1 << 18);
        for says in [1, PART_MOST, GROUP, all.len() - 1, all.len() + 1] {
            assert_eq!(unpack(&bomb, says), None, "{says}");
        }
        assert_eq!(unpack(&world(1, 1000), 5000), None);
        let little = pack(&all[..GROUP]).expect("shorter");
        assert_eq!(unpack(&little, GROUP).as_deref(), Some(&all[..GROUP]));
        let mut me = Cells::default();
        assert!(!me.on_parts((A, 1), (&[PART_MOST as u32; 2], &little), s(0.0)));
        assert_eq!(me.came_in_parts(), 0);
    }

    /// The giver stands still for twenty seconds. After a few it is said that it doesn't come from them, and what somebody else has goes on from there. With nobody else, the same one goes on once
    /// they are back, and what they send twice does no harm. Red with a giver waited for as long as for one who puts the answer together.
    #[test]
    fn a_giver_who_stands_still_isnt_waited_for() {
        for other in [B, A] {
            let theirs = world(1, 1 << 20);
            let mut l = Line::new(1e6, 0.05, [(A, theirs.clone(), F), (B, theirs, F)]);
            l.asks(A);
            while l.me.all_loads().is_none_or(|(here, of)| here < of / 2) {
                assert!(l.step().is_empty() && l.now < 5.0);
            }
            let from = l.now;
            l.still.insert(A, from + 20.0);
            let events = l.until(30.0);
            assert!(matches!(events[..], [CellEvent::Nobody { cell: EVERYTHING, .. }]), "{events:?}");
            assert!((3.0..6.0).contains(&(l.now - from)), "after {} s", l.now - from);
            assert_eq!(l.me.all_loads(), None);
            if other == A {
                while l.now < from + 20.0 {
                    assert!(l.step().is_empty());
                }
            }
            l.asks(other);
            l.whole_from(other, 5.0);
            assert!(l.me.came_in_parts() < (1 << 20) + 200_000, "{}", l.me.came_in_parts());
        }
    }

    /// A domain longer than any other answer may be comes whole, though the same stands in it many times and goes over the line once. What is still missing is counted right all the while.
    /// A list that stands for more than there may be is none, however short it is. Red with the limit of any other answer, and with each part counted once.
    #[test]
    fn a_domain_may_be_longer_than_any_other_answer() {
        let all = world(1, 1 << 20).repeat(70);
        assert!(all.len() > MAX_ANSWER);
        let mut l = Line::new(12.5e6, 0.02, [(A, all, F), (B, Vec::new(), F)]);
        l.asks(A);
        let (mut most, mut events) = (0, Vec::new());
        while events.is_empty() {
            assert!(l.now < 10.0);
            events = l.step();
            most = l.me.all_loads().map_or(most, |(here, _)| here);
        }
        let [CellEvent::Came { arrival, .. }] = &events[..] else { panic!("{events:?}") };
        assert!(arrival == &l.others[&A].1);
        assert!(l.me.came_in_parts() < 3 << 20, "{}", l.me.came_in_parts());
        assert!(most > arrival.len() / 2, "{most}");

        let n = (PART_MOST as u32).to_le_bytes();
        let one = [&[1][..], &n, &[7; 16], &n].concat();
        assert!(read(&one.repeat(MOST / PART_MOST)).is_some());
        assert_eq!(read(&one.repeat(MOST / PART_MOST + 1)), None);
    }

    /// Whoever has a very large domain takes longer to put it together than one waits for somebody who only hangs: so next time they are waited for longer. Red with the same wait each time.
    #[test]
    fn a_giver_who_takes_long_is_waited_for_longer_next_time() {
        let mut l = Line::new(1e6, 0.05, [(A, world(1, 100_000), F), (B, Vec::new(), F)]);
        l.still.insert(A, 40.0);
        let mut waits = Vec::new();
        for _ in 0..2 {
            let from = l.now;
            l.asks(A);
            let events = l.until(100.0);
            waits.push(l.now - from);
            // What was asked first is answered to nobody.
            l.on_it.clear();
            if matches!(events[..], [CellEvent::Came { .. }]) {
                break;
            }
        }
        assert!((15.0..20.0).contains(&waits[0]) && (20.0..30.0).contains(&waits[1]), "{waits:?}");
    }

    /// The only giver is out of reach for longer than anything is kept, while somebody starts with their domain: what came is still here when they are back. Once nobody starts any more it
    /// goes. Red with it thrown away after a minute.
    #[test]
    fn what_came_is_kept_while_somebody_still_starts() {
        for starts in [true, false] {
            let mut l = Line::new(1e6, 0.05, [(A, world(1, 1 << 20), F), (B, Vec::new(), F)]);
            l.asks(A);
            while l.me.all_loads().is_none_or(|(here, of)| here < of / 2) {
                assert!(l.step().is_empty() && l.now < 5.0);
            }
            let back = l.now + 90.0;
            l.still.insert(A, back);
            while l.now < back {
                if starts {
                    l.me.still_starts(s(l.now));
                }
                l.step();
            }
            l.asks(A);
            l.whole_from(A, 5.0);
            let twice = l.me.came_in_parts().saturating_sub(1 << 20);
            assert_eq!(twice < 200_000, starts, "{twice} bytes came once more");
        }
    }

    /// Whatever the line carries, a short one or a long one, it is used, and what the players do meanwhile waits for a few tenths of a second at most behind what is loaded. Red with all of it
    /// sent at once: on a line of a megabit that is a minute.
    #[test]
    fn a_load_leaves_the_line_free_and_uses_it() {
        // Bytes a second, seconds each way, how long the domain is, how much of the line is to be used at least, and how long something may wait.
        for (carries, way, n, used, waits) in [
            (125e3, 0.03, 1 << 20, 0.8, 0.4),
            (125e3, 0.12, 1 << 20, 0.7, 0.4),
            (1.25e6, 0.06, 8 << 20, 0.7, 0.3),
            (12.5e6, 0.005, 32 << 20, 0.7, 0.3),
            (12.5e6, 0.1, 48 << 20, 0.4, 0.3),
        ] {
            let mut l = Line::new(carries, way, [(A, world(1, n), F), (B, Vec::new(), F)]);
            l.asks(A);
            l.whole_from(A, 60.0);
            let is = n as f64 / carries / l.now;
            println!("{carries} bytes a second, {way} s: {:.1} s, {is:.2} of the line, waits {:.2} s", l.now, l.waited);
            assert!(is > used, "{carries}, {way}: only {is:.2} of the line is used");
            assert!(l.waited < waits, "{carries}, {way}: something waits for {:.2} s", l.waited);
        }
    }

    /// Nobody gets the same again and again, what nobody asks for any more isn't kept, and whoever asks then hears so. A wrong list is no load.
    #[test]
    fn a_giver_isnt_used_up() {
        let (mut c, all) = (Cells::default(), InParts::of(world(1, 100_000).into()));
        let names: Vec<Short> = all.list.iter().map(|(p, _)| *p).collect();
        let at = Key::new(LINE, F);
        let begin = |c: &mut Cells, now: f64| {
            c.on_request(ME, (5, F, near()), (vec![CellAsk::ALL], Vec::new()), (false, false, false), 0);
            c.give_in_parts(LINE, (ME, 5, F), vec![Says::Here(Hash([9; 32]))], None, all.clone());
            c.tick(LINE, s(now));
        };
        let mut asks = |c: &mut Cells, re: u32, now: f64| -> Vec<usize> {
            c.on_parts_asked((ME, re), at, &names, s(now));
            let one = |(_, m): (MemberKey, Msg)| match m {
                Msg::PartsGiven { bytes, .. } => bytes.len(),
                m => panic!("{m:?}"),
            };
            c.tick(LINE, s(now)).into_iter().map(one).collect()
        };
        begin(&mut c, 0.0);
        assert_eq!(asks(&mut c, 4, 1.0), [0], "another answer");
        let mut sum = 0;
        for n in 0..10 {
            sum += asks(&mut c, 5, 2.0 + f64::from(n)).iter().sum::<usize>();
        }
        assert!((300_000..=300_000 + PART_MOST).contains(&sum), "{sum}");
        begin(&mut c, 20.0);
        assert_eq!(asks(&mut c, 5, 70.0).iter().sum::<usize>(), 100_000);
        c.tick(LINE, s(131.0));
        assert_eq!(asks(&mut c, 5, 131.0), [0]);

        let mut me = Cells::default();
        me.ask_all(LINE, A, (F, &near()), s(0.0));
        let out = me.tick(LINE, s(0.0));
        let [(_, Msg::CellsRequest { re, .. })] = &out[..] else { panic!("{out:?}") };
        let (says, wrong) = (vec![Says::Here(Hash([9; 32]))], Bytes::from_static(&[0; 20]));
        me.on_reply(A, (*re, F), Part::ONLY, (says.clone(), None), &wrong, s(0.1));
        assert!(matches!(me.events()[..], [CellEvent::Nobody { cell: EVERYTHING, .. }]));
        // The same part, longer the second time: what is put together would be of any length.
        let group = |n: u32| [&[1][..], &1u32.to_le_bytes(), &[7; 16], &n.to_le_bytes()].concat();
        me.ask_all(LINE, A, (F, &near()), s(1.0));
        let out = me.tick(LINE, s(1.0));
        let [(_, Msg::CellsRequest { re, .. })] = &out[..] else { panic!("{out:?}") };
        me.on_reply(A, (*re, F), Part::ONLY, (says, None), &[group(9), group(8)].concat().into(), s(1.1));
        assert!(matches!(me.events()[..], [CellEvent::Nobody { cell: EVERYTHING, .. }]));
    }
}
