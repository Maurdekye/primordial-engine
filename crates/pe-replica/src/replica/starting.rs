//! (Regions; replica.md 6.6) A replica that starts where nobody has the whole world: from what every part has
//! ([`World::common_bytes`]) and what lies in the largest cells, of a frame somebody stated, with the last action of every chain. No
//! place is here yet; the driver fetches the ones it wants as for anybody who walks ([`super::walking`]).
//!
//! It is asked for like a cell, the cube of everything, and checked like one: whoever gets it takes the hash of what they made
//! of it ([`pe_seams::Part::common_word`]). That a second member has the same is for the driver to find out before it goes in. Five
//! tables may differ from part to part: each has a hash of its own, which a second member's answer names one by one.

use pe_core::coords::CellKey;
use pe_seams::cubes::EVERYTHING;
use pe_seams::presence::walking::{Came, CellAsk, Gave, NotTaken, Says, Wanted};
use pe_seams::{ChainId, LineId, Started};
use pe_world::World;

use super::cells::Arrival;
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
        let newest = self.given_frames().next();
        let at = match w.at {
            Frame(0) => newest,
            at => self.given_frames().find(|f| *f == at),
        };
        let Some(at) = at else {
            return none(match newest {
                Some(f) if f >= w.at => Says::NotKept,
                _ if self.cant_tell_from(w.at) => Says::NotWhole,
                _ => Says::NotYet,
            });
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

    /// Whether this machine has come to `at` and has nothing that counts to give from there: something before it is lost, or what it stated is
    /// worked out again. "Not yet" would have whoever asks wait for a frame that never comes, and they need no word of somebody who can't tell
    /// (@engine-architect: a returning player saw nothing of the others for 26 s). Whoever asks for no frame in particular waits for the next one.
    fn cant_tell_from(&self, at: Frame) -> bool {
        let lost = || self.lacks_an_action() || self.open_loss().is_some_and(|l| l < at);
        at > Frame(0) && (lost() || self.sig_heads.range(at..).any(|(_, s)| s.part.is_some()))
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
        let Prepared { mut r, cut, apart } = p;
        let physics = || NotTaken::Wrong("physics that can't be made");
        let at = cut.at.frame;
        let root = r.take_root_at(at).ok_or_else(physics)?;
        r.handed_logs = self.logs_on();
        let handed = r.hand_over(root).ok_or_else(physics)?;
        let base = r.world.save();
        self.go_on_from(&cut, root, &base, handed, source).map_err(|_| physics())?;
        self.began_empty = true;
        self.leave_out_places(source);
        self.read_lacked_members(source);
        Ok(Started { at, heads: cut.heads, apart })
    }
}

/// A part of a world put together beside the live one, at its frame and not stepped yet.
pub(super) struct Prepared<W: WorldModel> {
    r: Box<ReplicaImpl<W>>,
    cut: Cut,
    apart: [Hash; 5],
}

/// [`prepare`], for a replica that knows its world can be cloned.
pub(super) type Prepare<W> = fn(&ReplicaImpl<W>, &Came<'_>, (LineId, Hash)) -> Result<Prepared<W>, NotTaken>;

/// The part that somebody's answer for what every part has makes, if it is what they said: nothing else is in it yet.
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
    let unread = || wrong("bytes that can't be read");
    let (said_apart, mut b) = c.bytes.split_at_checked(5 * 32).ok_or_else(unread)?;
    let heads = read_heads(&mut b).ok_or(wrong("chains that can't be read"))?;
    if digest_of(&heads) != set {
        return Err(wrong("other actions"));
    }
    let n = take(&mut b, 4).and_then(|n| n.try_into().ok()).map(u32::from_le_bytes).ok_or_else(unread)?;
    let common = take(&mut b, n as usize).ok_or_else(unread)?;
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
    // What is left are the things in the largest cells.
    let a = Arrival::from_bytes(b, part, &image).map_err(|_| wrong("large things that can't be read"))?;
    if a.at != c.at || part.store().frame() != c.at || !a.cells.is_empty() {
        return Err(wrong("of another frame"));
    }
    // Its steps count on from theirs.
    let (nothing, _) = a.image.only(&[]).map_err(|_| physics())?;
    r.physics.restore_keyframe(&Keyframe::Grouped(nothing)).map_err(|_| physics())?;
    r.put_arrival(&a).map_err(|_| physics())?;
    r.take_root_at(c.at).ok_or_else(physics)?;
    // By what is here now, whoever says what.
    if r.world.part().and_then(|p| p.common_word()) != Some(*word) {
        return Err(wrong("another hash"));
    }
    let apart = r.world.part_world().map(World::apart_hashes).ok_or(wrong("a whole world"))?;
    if of_apart(&apart) != c.rest || apart.map(|h| h.0).concat() != said_apart {
        return Err(wrong("other scripts"));
    }
    let cut = Cut { at: CutRef { line, height: 0, frame: c.at }, heads };
    Ok(Prepared { r, cut, apart })
}
