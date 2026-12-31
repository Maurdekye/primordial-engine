//! (Regions; replica.md 6.6) A replica that starts where nobody has the whole world: from what every part has
//! ([`World::common_bytes`]) and what lies in the largest cells, of a frame somebody stated, with the last action of every chain. No
//! place is here yet; the driver fetches the ones it wants as for anybody who walks ([`super::walking`]).
//!
//! It is asked for like a cell, the cube of everything, and checked like one: whoever gets it takes the hash of what they made
//! of it ([`pe_seams::Part::common_word`]). That a second member has the same is for the driver to find out before it goes in. Five
//! tables may differ from part to part: each has a hash of its own, which a second member's answer names one by one.
//!
//! **Or with the whole domain** ([`CellAsk::ALL`]): then one answer has everything that its giver has, all as of one frame, and nothing is missing afterwards. It is one
//! player's world, so everything is in it once, however old some of it is. Which places are old in it the giver says, since only they know who has been where
//! before that frame. Those that are a guess there come as they are, and are old too: a state of them from another frame could have something twice, or not at all.
//! What every part has is checked as ever; the rest is the giver's word, until somebody who is there or a hash says otherwise.

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL};
use pe_seams::cubes::EVERYTHING;
use pe_seams::presence::walking::{Came, CellAsk, Gave, Making, MayBeOld, NotTaken, Says, Wanted};
use pe_seams::{ChainId, GoesOn, LineId, Started};
use pe_world::World;
use pe_world::here::{CellState, Known, covers};

use super::cells::{Arrival, things_of};
use super::*;

/// Whether what is wanted is what every part has.
pub(super) fn is_common(w: &Wanted<'_>) -> bool {
    matches!(w.cells, [ask] if ask.cell == EVERYTHING && !ask.within)
}

fn put_long(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend(u32::try_from(bytes.len()).expect("a part of a world").to_le_bytes());
    out.extend_from_slice(bytes);
}

/// One hash over those of the tables that may differ from part to part, for the giver to sign.
fn of_apart(hashes: &[Hash; 5]) -> Hash {
    Hash::of("pe.start.apart.v1", &hashes.map(|h| h.0).concat())
}

/// One hash over the whole of an answer with everything, for its giver to sign.
fn of_all(bytes: &[u8]) -> Hash {
    Hash::of("pe.start.all.v1", bytes)
}

/// What an answer with everything has between what every part has and the things.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Beside {
    /// [`World::old_places`].
    old: Vec<(CellKey, bool, Frame)>,
    heard: GoesOn,
}

fn put_cell(out: &mut Vec<u8>, c: &CellKey) {
    out.extend(c.level.to_le_bytes());
    c.c.iter().for_each(|v| out.extend(v.to_le_bytes()));
}

impl Beside {
    /// `n u32 ‖ (cell ‖ within u8 ‖ frame u64) ‖ m u32 ‖ (member 32 ‖ frame u64) ‖ k u32 ‖ (cell) ‖ lacks u8`, with a cell as `level i32 ‖ c 3 x i128`.
    fn put(&self, out: &mut Vec<u8>) {
        out.extend(u32::try_from(self.old.len()).expect("the cells of a session").to_le_bytes());
        for (c, within, f) in &self.old {
            put_cell(out, c);
            out.push(u8::from(*within));
            out.extend(f.0.to_le_bytes());
        }
        out.extend(u32::try_from(self.heard.words.len()).expect("few members").to_le_bytes());
        for (m, f) in &self.heard.words {
            out.extend(m.0);
            out.extend(f.0.to_le_bytes());
        }
        out.extend(u32::try_from(self.heard.news.len()).expect("the cells of a session").to_le_bytes());
        self.heard.news.iter().for_each(|c| put_cell(out, c));
        out.push(u8::from(self.heard.lacks));
    }

    /// Only cells that a part's map may name, and no frame from `at` on: that would say that it is right.
    fn read(b: &mut &[u8], at: Frame) -> Option<Beside> {
        const PLACE: usize = 4 + 3 * 16;
        const CELL: usize = PLACE + 1 + 8;
        const MEMBER: usize = 32 + 8;
        let count = |b: &mut &[u8], each: usize| {
            let n = u32::from_le_bytes(take(b, 4)?.try_into().ok()?) as usize;
            (n <= b.len() / each).then_some(n)
        };
        let frame = |b: &mut &[u8]| Some(Frame(u64::from_le_bytes(take(b, 8)?.try_into().ok()?)));
        let cell = |b: &mut &[u8]| {
            let level = i32::from_le_bytes(take(b, 4)?.try_into().ok()?);
            let mut c = [0i128; 3];
            for v in &mut c {
                *v = i128::from_le_bytes(take(b, 16)?.try_into().ok()?);
            }
            Some(CellKey { level, c })
        };
        let mut out = Beside::default();
        for _ in 0..count(b, CELL)? {
            let c = cell(b)?;
            let within = take(b, 1)?[0];
            let f = frame(b)?;
            let fits = (MIN_LEVEL..pe_world::walk::ALL_FROM).contains(&c.level) && within < 2 && f < at;
            fits.then(|| out.old.push((c, within == 1, f)))?;
        }
        for _ in 0..count(b, MEMBER)? {
            let m = MemberKey(take(b, 32)?.try_into().ok()?);
            out.heard.words.insert(m, frame(b)?);
        }
        for _ in 0..count(b, PLACE)? {
            let c = cell(b)?;
            (MIN_LEVEL..=MAX_LEVEL).contains(&c.level).then(|| out.heard.news.insert(c))?;
        }
        out.heard.lacks = match take(b, 1)?[0] {
            0 => false,
            1 => true,
            _ => return None,
        };
        Some(out)
    }
}

/// The last action of every chain: `n u32 ‖ (chain 32 ‖ author 32 ‖ seq u64 ‖ entry)`.
fn put_heads(out: &mut Vec<u8>, heads: &[ChainHead]) {
    out.extend(u32::try_from(heads.len()).expect("few chains").to_le_bytes());
    for h in heads {
        out.extend(h.chain.0.0);
        out.extend(h.author.0);
        out.extend(h.seq.to_le_bytes());
        out.extend(h.entry.0.0);
    }
}

fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (a, rest) = b.split_at_checked(n)?;
    *b = rest;
    Some(a)
}

fn read_heads(b: &mut &[u8]) -> Option<Vec<ChainHead>> {
    const ONE: usize = 32 + 32 + 8 + 32;
    let n = u32::from_le_bytes(take(b, 4)?.try_into().ok()?) as usize;
    (n <= b.len() / ONE).then_some(())?;
    let mut heads = Vec::with_capacity(n);
    for _ in 0..n {
        let chain = ChainId(Hash(take(b, 32)?.try_into().ok()?));
        let author = MemberKey(take(b, 32)?.try_into().ok()?);
        let seq = u64::from_le_bytes(take(b, 8)?.try_into().ok()?);
        let entry = pe_seams::EntryRef(Hash(take(b, 32)?.try_into().ok()?));
        heads.push(ChainHead { chain, author, seq, entry });
    }
    heads.windows(2).all(|w| w[0].chain < w[1].chain).then_some(heads)
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// What every part has, as of the frame wanted, or the newest one for whoever asks for none. Also a no is of the frame wanted: with
    /// another one it is no answer to what was asked, and whoever waits for it takes this member for silent.
    pub(super) fn give_common(&self, w: &Wanted<'_>) -> Gave {
        let none = |word| Gave { at: w.at, ..Gave::none(1, word) };
        let at = match self.start_at(w.at) {
            Ok(at) => at,
            Err(word) => return none(word),
        };
        // One of the largest cells may have come in otherwise since.
        let is_anew = |c: CellKey| self.is_anew(at, &CellAsk { cell: c, within: false, have: None }, w.zone);
        if !w.only_hashes && self.state_of(at).is_some_and(|(world, _)| world.large_cells().into_iter().any(is_anew)) {
            return none(Says::NotYet);
        }
        let given = || -> Option<Gave> {
            let state = self.sig_heads.get(&at)?;
            let word = state.part.as_ref()?.common_word()?;
            let (world, _) = self.state_of(at)?;
            let apart = world.apart_hashes();
            let mut bytes = apart.map(|h| h.0).concat();
            if !w.only_hashes {
                put_heads(&mut bytes, &self.absolute_heads(state.vector.as_ref()?)?);
                put_long(&mut bytes, &world.common_bytes()?);
                let large: Vec<(CellKey, bool)> = world.large_cells().into_iter().map(|c| (c, false)).collect();
                bytes.extend(self.things_then(at, world.things_in(&large))?.to_bytes()?);
            }
            Some(Gave { at, says: vec![Says::Here(word)], set: state.digest, rest: of_apart(&apart), bytes })
        };
        given().unwrap_or_else(|| none(Says::NotWhole))
    }

    /// Of which frame somebody is given a start who wants one of `at`, or of the newest there is for 0; or why of none. The newest one is one before which everybody's actions are here:
    /// whoever starts has no state from before it, so whatever came later than that could go in nowhere (@engine-architect). But one [`WHOLE_WITHIN`] old may go in any case
    /// (@chunks-reviewer): whoever only joins holds the horizon at their admission until they have a world, and would wait for themselves, and nobody could join while somebody is
    /// silent. Whoever names a frame has it from somebody who chose it so, and wants this machine's word on it.
    ///
    /// Nor one that an end changes which its state doesn't name yet: whoever starts could step it only from their start on, and would go over to
    /// another world at once (case 27: a player who left and was back a second later).
    fn start_at(&self, at: Frame) -> Result<Frame, Says> {
        let old = self.rate.frames(WHOLE_WITHIN);
        let stays = |f: &Frame| self.is_before_every_new_end(*f);
        let may = |f: &Frame| {
            at > Frame(0)
                || (self.horizon.is_none_or(|h| *f <= h) || f.0.saturating_add(old) <= self.frame.0) && stays(f)
        };
        // Nor one of a world that lacks what a script did: whoever starts takes all of it for certain.
        let without = self.without_a_script_from();
        let mut whole = self.given_frames().filter(may).filter(|f| without.is_none_or(|w| *f <= w)).peekable();
        let newest = whole.peek().copied();
        let is = match at {
            Frame(0) => newest,
            at => whole.find(|f| *f == at),
        };
        is.ok_or(match newest {
            Some(f) if f >= at => Says::NotKept,
            _ if self.cant_tell_from(at) => Says::NotWhole,
            _ => Says::NotYet,
        })
    }

    /// Whether no end that the state kept of `f` doesn't name lies before it. Of one that isn't known yet: whether that had settled, for no end is
    /// ever put before what anybody has settled.
    fn is_before_every_new_end(&self, f: Frame) -> bool {
        let Some(now) = self.world.part_world() else { return true };
        let then = self.state_of(f).map(|(w, _)| w.ends()).unwrap_or_default();
        let is_new = |who: &MemberKey, begun: Frame| then.end(who, begun).is_none();
        (!now.waits_for_an_end() || self.open_since.is_some_and(|settled| f <= settled))
            && now.ends().iter().all(|(who, gap)| f <= gap.last || !is_new(&who, gap.begun))
    }

    /// [`Walks::give_all`](pe_seams::presence::walking::Walks::give_all). What came in as of that very frame since it was stated isn't in its state: that is old too, and
    /// no reason to give nothing, or whoever walks could hardly ever give anybody a start.
    pub(super) fn begin_all(
        &self,
        w: &Wanted<'_>,
        old: MayBeOld<'_>,
        own: (MemberKey, Frame),
        news: BTreeSet<CellKey>,
        lacks: bool,
    ) -> Result<Making, Gave> {
        let none = |word| Gave { at: w.at, ..Gave::none(1, word) };
        let at = self.start_at(w.at).map_err(none)?;
        let of = || {
            let state = self.sig_heads.get(&at)?;
            let word = state.part.as_ref()?.common_word()?;
            let heads = self.absolute_heads(state.vector.as_ref()?)?;
            let (given, (world, _)) = (self.given.get(&at)?, self.state_of(at)?);
            let anew = given.anew();
            let cell = |c: &CellKey, since: Frame| covers(anew, c) || (old.cell)(c, since);
            let lies_in = |c: &CellKey, cube: &CellKey| {
                let up = cube.level - c.level;
                up >= 0 && c.c.map(|v| v >> up.min(127)) == cube.c
            };
            let cube = |c: &CellKey, since: Frame| {
                covers(anew, c) || anew.keys().any(|a| lies_in(a, c)) || (old.cube)(c, since)
            };
            let floor = anew.keys().map(|c| c.level).chain([old.floor]).min().unwrap_or(old.floor);
            // By this very state: an answer that came since isn't in it, however old what it says is (@chunks-reviewer).
            let mut words = world.words().clone();
            words.insert(own.0, own.1);
            let old = world.old_places(at, MayBeOld { cell: &cell, cube: &cube, floor, ..old });
            Some((word, state.digest, heads, world.clone(), Arc::clone(&given.key.image), old, words))
        };
        let (word, set, heads, world, image, old, words) = of().ok_or_else(|| none(Says::NotWhole))?;
        let beside = Beside { old, heard: GoesOn { words, news, lacks } };
        Ok(Box::new(move || {
            let make = || -> Option<Vec<u8>> {
                let mut bytes = world.apart_hashes().map(|h| h.0).concat();
                put_heads(&mut bytes, &heads);
                put_long(&mut bytes, &world.common_bytes()?);
                beside.put(&mut bytes);
                bytes.extend(things_of(at, Some(&world), &image, world.all_placed())?.to_bytes()?);
                Some(bytes)
            };
            match make() {
                Some(bytes) => Gave { at, says: vec![Says::Here(word)], set, rest: of_all(&bytes), bytes },
                None => Gave { at, ..Gave::none(1, Says::NotWhole) },
            }
        }))
    }

    /// Whether this machine has come to `at` and has nothing that counts to give from there: something before it is lost, or what it stated is
    /// worked out again. "Not yet" would have whoever asks wait for a frame that never comes, and they need no word of somebody who can't tell
    /// (@engine-architect: a returning player saw nothing of the others for 26 s). Whoever asks for no frame in particular waits for the next one.
    fn cant_tell_from(&self, at: Frame) -> bool {
        let lost = || self.lacks_an_action() || self.open_loss().is_some_and(|l| l < at);
        let without = || self.without_a_script_from().is_some_and(|w| w < at);
        at > Frame(0) && (lost() || without() || self.sig_heads.range(at..).any(|(_, s)| s.part.is_some()))
    }

    /// [`Replica::start_in_part`].
    pub(super) fn start_common(
        &mut self,
        c: &Came<'_>,
        of: (LineId, Hash),
        source: &dyn EntrySource,
    ) -> Result<Started, NotTaken> {
        let prepare = self.aside.as_ref().ok_or(NotTaken::Whole)?.prepare;
        let p = prepare(self, c, of)?;
        self.go_over(p, source)
    }

    /// `p` becomes the live world, at its frame.
    fn go_over(&mut self, p: Prepared<W>, source: &dyn EntrySource) -> Result<Started, NotTaken> {
        let Prepared { mut r, cut, apart, heard } = p;
        let physics = || NotTaken::Wrong("physics that can't be made");
        let at = cut.at.frame;
        let root = r.take_root_at(at).ok_or_else(physics)?;
        r.handed_logs = self.logs_on();
        let handed = r.hand_over(root).ok_or_else(physics)?;
        let base = r.world.save();
        self.go_on_from(&cut, root, &base, handed, source).map_err(|_| physics())?;
        self.began = if heard.is_some() { Began::Whole } else { Began::Empty };
        self.loads = heard.as_ref().map(|_| Loads::default());
        self.began_lacking = heard.as_ref().is_some_and(|h| h.lacks);
        self.began_back = None;
        self.began_with = self.world.part_world().map(|w| w.presences()).unwrap_or_default();
        self.leave_out_places(source);
        self.read_lacked_members(source);
        Ok(Started { at, heads: cut.heads, apart, heard })
    }
}

/// A part of a world put together beside the live one, at its frame and not stepped yet.
pub(super) struct Prepared<W: WorldModel> {
    r: Box<ReplicaImpl<W>>,
    cut: Cut,
    apart: [Hash; 5],
    /// If all of the domain came.
    heard: Option<GoesOn>,
}

/// [`prepare`], for a replica that knows its world can be cloned.
pub(super) type Prepare<W> = fn(&ReplicaImpl<W>, &Came<'_>, (LineId, Hash)) -> Result<Prepared<W>, NotTaken>;

/// The part that somebody's answer for what every part has makes, if it is what they said: nothing else is in it yet. Or their whole domain, if that was asked for.
pub(super) fn prepare<W: WorldModel + Clone>(
    of: &ReplicaImpl<W>,
    c: &Came<'_>,
    (line, set): (LineId, Hash),
) -> Result<Prepared<W>, NotTaken> {
    let wrong = NotTaken::Wrong;
    let [(ask, Says::Here(word))] = c.cells else { return Err(wrong("not what was asked for")) };
    if ask.cell != EVERYTHING {
        return Err(wrong("not what was asked for"));
    }
    let all = ask.within;
    if all && of_all(c.bytes) != c.rest {
        return Err(wrong("not what its giver signed"));
    }
    let unread = || wrong("bytes that can't be read");
    let (said_apart, mut b) = c.bytes.split_at_checked(5 * 32).ok_or_else(unread)?;
    let heads = read_heads(&mut b).ok_or(wrong("chains that can't be read"))?;
    if digest_of(&heads) != set {
        return Err(wrong("other actions"));
    }
    let n = take(&mut b, 4).and_then(|n| n.try_into().ok()).map(u32::from_le_bytes).ok_or_else(unread)?;
    let common = take(&mut b, n as usize).ok_or_else(unread)?;
    let beside = if all { Some(Beside::read(&mut b, c.at).ok_or(wrong("places that can't be read"))?) } else { None };
    let mut world = of.world.clone();
    let saved = world.start(common).map_err(|e| match e {
        ImportError::RateMismatch { .. } => wrong("another rate"),
        ImportError::BadProof(0) => wrong("settings that can't be read"),
        ImportError::BadProof(_) => wrong("a table or an object that can't be read"),
        ImportError::RootMismatch { .. } => wrong("tables that don't go together"),
        ImportError::BadBlob(_) => wrong("contents that nothing names"),
        ImportError::MissingBlob(_) => wrong("contents that are missing"),
        _ => wrong("a world that can't be made"),
    })?;
    world.restore(&saved);
    let settings = world.settings();
    if settings.rate != of.rate {
        return Err(wrong("another rate"));
    }
    let physics = || wrong("physics that can't be made");
    let with = physics_config(of.config.physics, &settings, of.rate).map_err(|_| physics())?;
    let mut empty = PhysicsWorld::new(with).map_err(|_| physics())?;
    let image = empty.save_grouped(None).map_err(|_| physics())?.0;
    let mut r = Box::new(ReplicaImpl::over(world, of.config.clone(), empty));
    r.frame = c.at;
    let part = r.world.part_world().ok_or(wrong("a whole world"))?;
    // What is left are the things in the largest cells, or all there are.
    let a = Arrival::from_bytes(b, part, &image).map_err(|_| wrong("things that can't be read"))?;
    if a.at != c.at || part.store().frame() != c.at || !a.cells.is_empty() {
        return Err(wrong("of another frame"));
    }
    // Its steps count on from theirs.
    let (nothing, _) = a.image.only(&[]).map_err(|_| physics())?;
    r.physics.restore_keyframe(&Keyframe::Grouped(nothing)).map_err(|_| physics())?;
    if let Some(b) = &beside {
        // Every place is here, before anything goes in: nothing lies in one that is missing.
        let mut here = super::wakes::map_around(a.world.top_cubes(), part, c.at);
        let known = |within, since| Known { state: CellState::Whole { since }, within };
        b.old.iter().for_each(|&(cell, within, since)| here.set(cell, known(within, since)));
        r.world.set_here(here);
        let w = r.world.part_world_mut().ok_or(wrong("a whole world"))?;
        w.hold_all(c.at);
        w.begins_with_words(b.heard.words.clone());
    }
    r.put_arrival(&a).map_err(|_| physics())?;
    r.take_root_at(c.at).ok_or_else(physics)?;
    // By what is here now, whoever says what.
    if r.world.part().and_then(|p| p.common_word()) != Some(*word) {
        return Err(wrong("another hash"));
    }
    let apart = r.world.part_world().map(World::apart_hashes).ok_or(wrong("a whole world"))?;
    if !all && of_apart(&apart) != c.rest || apart.map(|h| h.0).concat() != said_apart {
        return Err(wrong("other scripts"));
    }
    let cut = Cut { at: CutRef { line, height: 0, frame: c.at }, heads };
    Ok(Prepared { r, cut, apart, heard: beside.map(|b| b.heard) })
}
