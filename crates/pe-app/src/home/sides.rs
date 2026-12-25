//! (Regions, step 4) The two versions of some cells, kept before two histories are joined (app.md 4.1a): what those had
//! there who come back, as of the end of their history, and what is here. So whoever says yes can put the place back to either.
//!
//! - **Both are on the disk before the yes is signed** ([`pe_world::agreed`]), so a yes says both. If one can't be written, neither
//!   stays, nothing is signed and nothing joined.
//! - **What a stop leaves:** a version that still says that a merge is under way goes at the next start ([`Versions::cut_off`]), since
//!   nothing was signed then. Both stop saying so before [`save`] returns.
//! - **What is here has its end with the yes,** and that comes after it was saved. Once the yes is settled its state takes the place
//!   of the one before ([`Kept::ours_ended`]).
//! - **Each is a saved version like any,** with the cells it is of in a file beside it ([`Cells`]): lasting ids, whole piles, and
//!   later versions of the game read it.

use std::io;
use std::sync::Arc;

use pe_seams::presence::{read_cell, write_cell};
use pe_seams::{CellKey, Hash, LineId, MemberKey, ObjectId};

use super::merging::State;
use super::versions::{About, Keeper, Place, Version, Versions, Whose};
use super::{Settings, unix_s};

/// The file with the cells a version is of.
const FILE: &str = "place.bin";
const MAGIC: [u8; 5] = *b"PEPL\x01";

/// What one side had in the cells.
pub struct Side {
    /// A world and its physics with nothing in it but what lies there, whole things and whole piles, as of the side's end.
    pub state: State,
    pub people: Vec<(MemberKey, String)>,
    /// When it ended, in seconds since 1970 by this PC's clock: to show.
    pub until: u64,
    /// What it had removed since the parting: whoever puts the place back has to take it out.
    pub removed: Vec<ObjectId>,
}

/// Which cells a version is of, and what else it takes to put the place back to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cells {
    /// In order, each once.
    pub cells: Vec<CellKey>,
    /// The step at which the two parted, and the one at which this side ended ([`pe_world::World::steps`]).
    pub parted: u64,
    pub ended: u64,
    pub removed: Vec<ObjectId>,
}

impl Cells {
    /// `"PEPL" 1 ‖ parted u64 ‖ ended u64 ‖ how many u32 ‖ the cells ‖ how many u32 ‖ the ids, u128 each ‖ the hash of all that 32`.
    fn to_bytes(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend(self.parted.to_le_bytes());
        out.extend(self.ended.to_le_bytes());
        out.extend((self.cells.len() as u32).to_le_bytes());
        self.cells.iter().for_each(|c| write_cell(&mut out, c));
        out.extend((self.removed.len() as u32).to_le_bytes());
        self.removed.iter().for_each(|x| out.extend(x.to_u128().to_le_bytes()));
        let hash = Hash::plain(&out);
        out.extend(hash.0);
        out
    }

    fn from_bytes(bytes: &[u8]) -> Option<Cells> {
        fn arr<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
            let (a, rest) = b.split_first_chunk::<N>()?;
            *b = rest;
            Some(*a)
        }
        // How many follow, each of `least` bytes or more, so that no number makes room for more than there is.
        fn count(b: &mut &[u8], least: usize) -> Option<usize> {
            let n = u32::from_le_bytes(arr(b)?) as usize;
            (n <= b.len() / least).then_some(n)
        }
        let (all, hash) = bytes.split_last_chunk::<32>()?;
        (Hash::plain(all).0 == *hash).then_some(())?;
        let mut b = all;
        (arr(&mut b)? == MAGIC).then_some(())?;
        let (parted, ended) = (u64::from_le_bytes(arr(&mut b)?), u64::from_le_bytes(arr(&mut b)?));
        let cells = (0..count(&mut b, 4)?).map(|_| read_cell(&mut b)).collect::<Option<Vec<_>>>()?;
        let id = |b: &mut &[u8]| Some(ObjectId::from_u128(u128::from_le_bytes(arr(b)?)));
        let removed = (0..count(&mut b, 16)?).map(|_| id(&mut b)).collect::<Option<Vec<_>>>()?;
        let sorted = cells.is_sorted_by(|a, b| a < b) && removed.is_sorted_by(|a, b| a < b);
        (b.is_empty() && sorted).then_some(Cells { cells, parted, ended, removed })
    }

    /// Those of the version `v`; `None` if it isn't one of a place, or the file is damaged.
    pub fn of(versions: &Versions, v: &Version) -> Option<Cells> {
        Cells::from_bytes(&std::fs::read(versions.store(v).dir().join(FILE)).ok()?)
    }
}

/// Why the two can't be kept. Nothing of them is on the disk then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unkept {
    /// The disk is full.
    Full,
    Other(String),
}

impl From<io::Error> for Unkept {
    fn from(e: io::Error) -> Unkept {
        match e.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Unkept::Full,
            _ => Unkept::Other(e.to_string()),
        }
    }
}

/// The place and the domain it is in.
pub struct Site<'a> {
    pub settings: &'a Settings,
    /// The line and the seed the session's world was built with.
    pub built: (LineId, u64),
    pub cells: Vec<CellKey>,
    /// The step at which the two parted.
    pub parted: u64,
    /// What the place is called: its largest named thing.
    pub name: String,
}

/// One version of a place, on the disk and still open.
struct One {
    keeper: Keeper,
    cells: Cells,
}

impl One {
    fn new(versions: &Versions, site: &Site<'_>, pair: [u8; 16], whose: Whose, s: &Side) -> io::Result<One> {
        let mut cells = Cells {
            cells: site.cells.clone(),
            parted: site.parted,
            ended: s.state.world.steps(),
            removed: s.removed.clone(),
        };
        cells.cells.sort_unstable();
        cells.cells.dedup();
        cells.removed.sort_unstable();
        cells.removed.dedup();
        let place = Some(Place { name: site.name.clone(), pair, until: s.until });
        let about = About { whose, saved: 0, people: s.people.clone(), merging: true, missing: 0, place };
        let bytes = cells.to_bytes();
        let files = [(FILE, &bytes[..])];
        let (world, physics) = (&s.state.world, s.state.physics.as_ref());
        let keeper = versions.create_with(site.settings, about, site.built, world, physics, &files)?;
        Ok(One { keeper, cells })
    }

    /// `s` is of the same side: a later end of it, or the cells `more` as well. What the version has of others stays.
    fn goes_on(&mut self, s: &Side, more: &[CellKey]) -> io::Result<()> {
        let mut cells = self.cells.clone();
        cells.ended = s.state.world.steps();
        cells.cells.extend(more);
        cells.cells.sort_unstable();
        cells.cells.dedup();
        cells.removed.extend(&s.removed);
        cells.removed.sort_unstable();
        cells.removed.dedup();
        self.keeper.save(&s.state.world, s.state.physics.as_ref(), &s.people, true)?;
        self.keeper.put(FILE, &cells.to_bytes())?;
        self.keeper.ended(s.until)?;
        self.cells = cells;
        Ok(())
    }
}

/// Both versions of a place, whole on the disk.
pub struct Kept {
    theirs: One,
    ours: One,
}

/// Keeps both sides' versions of the place, for an admin who then signs the yes. An error leaves nothing of them.
pub fn save(versions: &Versions, site: &Site<'_>, theirs: &Side, ours: &Side) -> Result<Kept, Unkept> {
    save_by(versions, theirs, ours, |pair, whose, s| One::new(versions, site, pair, whose, s))
}

/// [`save`], where `one` writes a side as one of a pair.
fn save_by(
    versions: &Versions,
    theirs: &Side,
    ours: &Side,
    one: impl Fn([u8; 16], Whose, &Side) -> io::Result<One>,
) -> Result<Kept, Unkept> {
    let mut pair = [0; 16];
    getrandom::fill(&mut pair).map_err(|_| Unkept::Other("no randomness from the OS".into()))?;
    let theirs = one(pair, Whose::Others, theirs)?;
    let both = one(pair, Whose::Own, ours).map(|ours| Kept { theirs, ours });
    let mut both = match both {
        Ok(both) => both,
        Err(e) => {
            // The first one says that a merge is under way, so it goes at the next start if it can't now.
            gone(versions, pair);
            return Err(e.into());
        }
    };
    // From here on they stay, whatever happens: the yes may be signed as soon as this returns.
    let done = both.ours.keeper.merging(false).and_then(|()| both.theirs.keeper.merging(false));
    if let Err(e) = done {
        drop(both);
        gone(versions, pair);
        return Err(e.into());
    }
    Ok(both)
}

/// Keeps what this player did apart, if the session ends before any admin has said yes.
pub fn save_own(versions: &Versions, site: &Site<'_>, own: &Side) -> Result<Version, Unkept> {
    let mut pair = [0; 16];
    getrandom::fill(&mut pair).map_err(|_| Unkept::Other("no randomness from the OS".into()))?;
    let mut one = One::new(versions, site, pair, Whose::Own, own)?;
    one.keeper.merging(false)?;
    Ok(one.keeper.version)
}

/// Removes what there is of a pair. What can't be is told of in the console alone.
fn gone(versions: &Versions, pair: [u8; 16]) {
    let of = |l: &super::versions::Listed| l.about.place.as_ref().is_some_and(|p| p.pair == pair);
    for l in versions.list().unwrap_or_default().iter().filter(|l| of(l)) {
        if let Err(e) = versions.delete(&l.version) {
            crate::err!("versions: one of a place that isn't needed couldn't be removed: {e}");
        }
    }
}

impl Kept {
    /// The yes is settled, and `ours` is what was here at its frame: from now on that is this side's end. If it can't be written, the
    /// state from just before the yes stays.
    pub fn ours_ended(&mut self, ours: &Side) -> Result<(), Unkept> {
        Ok(self.ours.goes_on(ours, &[])?)
    }

    /// More cells had to be worked out than were known at the yes. `theirs` and `ours` have those alone, as they were.
    pub fn grew(&mut self, cells: &[CellKey], theirs: &Side, ours: &Side) -> Result<(), Unkept> {
        self.theirs.goes_on(theirs, cells)?;
        Ok(self.ours.goes_on(ours, cells)?)
    }

    /// The versions of those who came back, and of what was here.
    pub fn versions(&self) -> [Version; 2] {
        [self.theirs.keeper.version, self.ours.keeper.version]
    }
}

/// Now, for [`Side::until`].
pub fn now() -> u64 {
    unix_s()
}

/// The world's state for a side, from a world with nothing in it but what lies in the place.
pub fn state(world: &pe_world::World, physics: Option<Arc<pe_physics::Keyframe>>) -> State {
    State { world: world.snapshot(world.frame()), physics }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;

    use pe_seams::{Frame, Pos};
    use pe_world::World;
    use pe_world::content::Content;
    use pe_world::here::{CellState, Here, Known};

    use super::super::versions::Health;
    use super::*;

    const LINE: LineId = LineId(Hash([4; 32]));
    const ANA: MemberKey = MemberKey([2; 32]);
    /// Cells of 32 m.
    const LEVEL: i32 = -5;

    fn cell(p: Pos) -> CellKey {
        p.cell(LEVEL).expect("in range")
    }

    fn place(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(pe_seams::Offset([x, 1.0, 1.0])).expect("in range")
    }

    /// `n` boxes in a row along x, 10 m apart, the first moved by `by`.
    fn boxes(n: u32, by: f64) -> World {
        let mut c = pe_world::test_util::big_home(n, 0, 0);
        for k in 0..n {
            assert!(c.move_top(k, f64::from(k) * 10.0 + if k == 0 { by } else { 0.0 }, 1.0));
        }
        pe_world::preset::home::home_on(LINE, 5, pe_world::BlobStore::default(), Pos::ORIGIN, &c).unwrap().world
    }

    /// What of `w` lies in the cells, as a machine has it that has nothing else.
    fn part(w: &World, cells: &[CellKey]) -> World {
        let of: Vec<(CellKey, bool)> = cells.iter().map(|c| (*c, true)).collect();
        let mut ids: BTreeSet<ObjectId> = w.things_in(&of);
        ids.extend(w.gone_in(&of));
        let mut p = w.part(ids).expect("the same registry");
        let mut here = Here::only_from(0);
        for (c, within) in of {
            here.set(c, Known { state: CellState::Whole { since: Frame(1) }, within });
        }
        p.set_here(here);
        p
    }

    fn side(w: &World, cells: &[CellKey], who: &str) -> Side {
        let state = state(&part(w, cells), None);
        Side { state, people: vec![(ANA, who.into())], until: 1000, removed: Vec::new() }
    }

    /// Where the boxes are along x, in whole metres.
    fn shown(c: &Content) -> Vec<i64> {
        let mut x: Vec<i64> = c
            .tops()
            .filter_map(|t| c.top_view(t))
            .filter(|v| v.pos[2] == 1.0)
            .map(|v| v.pos[0].round() as i64)
            .collect();
        x.sort_unstable();
        x
    }

    struct Disk {
        dir: PathBuf,
        versions: Versions,
        settings: Settings,
    }

    impl Disk {
        fn new(name: &str) -> Disk {
            let dir = std::env::temp_dir().join(format!("pe-sides-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let settings = Settings { domain: Some([7; 16]), ..Settings::default() };
            Disk { versions: Versions::at(dir.clone()), dir, settings }
        }

        fn site(&self, cells: &[CellKey]) -> Site<'_> {
            Site {
                settings: &self.settings,
                built: (LINE, 5),
                cells: cells.into(),
                parted: 40,
                name: "Harbour gate".into(),
            }
        }

        fn has(&self, v: &Version) -> Vec<i64> {
            let (content, _, health) = self.versions.open(v).unwrap();
            assert_eq!(health, Health::Whole);
            shown(&content)
        }
    }

    impl Drop for Disk {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// Both sides are kept, each with what lay in the cells and nothing else, by the name of the place, and they say which cells they
    /// are of. Once the yes is settled what is here is as of then, and cells that had to be worked out as well are added. Nothing
    /// of it says that a merge was cut off.
    #[test]
    fn both_versions_of_a_place_are_kept() {
        let d = Disk::new("both");
        let (theirs, ours) = (boxes(12, 3.0), boxes(12, 6.0));
        let near = [cell(place(1.0))];
        let mut kept =
            save(&d.versions, &d.site(&near), &side(&theirs, &near, "Ana"), &side(&ours, &near, "Sam")).ok().unwrap();
        let [a, b] = kept.versions();
        assert_eq!((d.has(&a), d.has(&b)), (vec![3, 10, 20, 30], vec![6, 10, 20, 30]));
        let list = d.versions.list().unwrap();
        assert_eq!(list.len(), 2);
        let of = |v: Version| list.iter().find(|l| l.version == v).unwrap().about.clone();
        let (theirs_is, ours_is) = (of(a), of(b));
        assert_eq!((theirs_is.whose, ours_is.whose), (Whose::Others, Whose::Own));
        let (p, q) = (theirs_is.place.unwrap(), ours_is.place.unwrap());
        assert_eq!((p.name.as_str(), p.pair, p.until), ("Harbour gate", q.pair, 1000));
        assert!(!theirs_is.merging && !ours_is.merging);
        let cells = Cells::of(&d.versions, &a).unwrap();
        assert_eq!((&cells.cells[..], cells.parted, cells.ended), (&near[..], 40, theirs.steps()));

        // Until the yes something else was moved here, and that one box went.
        let mut later = boxes(12, 9.0);
        later.set_frame(Frame(77));
        kept.ours_ended(&Side { until: 1002, removed: vec![ObjectId::from_u128(9)], ..side(&later, &near, "Sam") })
            .unwrap();
        assert_eq!(d.has(&b), [9, 10, 20, 30]);
        let ended = Cells::of(&d.versions, &b).unwrap();
        assert_eq!((ended.ended, &ended.removed[..]), (later.steps(), &[ObjectId::from_u128(9)][..]));
        assert_eq!(d.has(&a), [3, 10, 20, 30], "theirs ended before");

        let more = [cell(place(70.0))];
        kept.grew(&more, &side(&theirs, &more, "Ana"), &side(&later, &more, "Sam")).unwrap();
        assert_eq!((d.has(&a), d.has(&b)), (vec![3, 10, 20, 30, 70, 80, 90], vec![9, 10, 20, 30, 70, 80, 90]));
        assert_eq!(Cells::of(&d.versions, &a).unwrap().cells.len(), 2);
        drop(kept);
        assert_eq!(d.versions.cut_off().unwrap(), 0);
        assert_eq!(d.versions.list().unwrap().len(), 2, "they stay until somebody deletes them");
    }

    /// If one of the two can't be written, neither stays. What a stop leaves half done goes at the next start without a word, since
    /// nothing was signed; and both once they are done stay. Red with the first one left behind.
    #[test]
    fn it_is_both_or_neither() {
        let d = Disk::new("neither");
        let near = [cell(place(1.0))];
        let w = boxes(5, 3.0);
        let nowhere = Settings { domain: None, ..Settings::default() };
        let site = Site { settings: &nowhere, ..d.site(&near) };
        assert!(matches!(
            save(&d.versions, &site, &side(&w, &near, "Ana"), &side(&w, &near, "Sam")),
            Err(Unkept::Other(_))
        ));
        assert_eq!(d.versions.list().unwrap(), []);

        // The first is there, and the second fails.
        let site = d.site(&near);
        let one = |pair, whose, s: &Side| match whose {
            Whose::Own => Err(io::Error::other("the disk is gone")),
            _ => One::new(&d.versions, &site, pair, whose, s),
        };
        let kept = save_by(&d.versions, &side(&w, &near, "Ana"), &side(&w, &near, "Sam"), one);
        assert!(matches!(kept, Err(Unkept::Other(_))));
        assert_eq!(d.versions.list().unwrap(), []);
        let one = One::new(&d.versions, &d.site(&near), [1; 16], Whose::Others, &side(&w, &near, "Ana")).unwrap();
        drop(one);
        assert_eq!(d.versions.list().unwrap().len(), 1);
        gone(&d.versions, [2; 16]);
        assert_eq!(d.versions.list().unwrap().len(), 1, "another pair's");
        gone(&d.versions, [1; 16]);
        assert_eq!(d.versions.list().unwrap(), []);

        let one = One::new(&d.versions, &d.site(&near), [3; 16], Whose::Others, &side(&w, &near, "Ana")).unwrap();
        assert_eq!(d.versions.cut_off().unwrap(), 0);
        assert_eq!(d.versions.list().unwrap().len(), 1, "it is still at it");
        drop(one);
        let own = save_own(&d.versions, &d.site(&near), &side(&w, &near, "Ana")).ok().unwrap();
        assert_eq!(d.versions.cut_off().unwrap(), 0, "nobody is told");
        let left: Vec<Version> = d.versions.list().unwrap().iter().map(|l| l.version).collect();
        assert_eq!(left, [own]);
    }

    /// The file with the cells comes back from its bytes, and a damaged one is none.
    #[test]
    fn the_cells_are_written_one_way() {
        let c = Cells {
            cells: vec![CellKey { level: -5, c: [-3, 0, 9] }, CellKey { level: 2, c: [1, 1, 1] }],
            parted: 7,
            ended: 99,
            removed: vec![ObjectId::from_u128(3), ObjectId::from_u128(1 << 90)],
        };
        let b = c.to_bytes();
        assert_eq!(Cells::from_bytes(&b), Some(c));
        assert_eq!(Cells::from_bytes(&Cells::default().to_bytes()), Some(Cells::default()));
        for n in 0..b.len() {
            assert_eq!(Cells::from_bytes(&b[..n]), None, "cut at {n}");
            let mut other = b.clone();
            other[n] ^= 4;
            assert_eq!(Cells::from_bytes(&other), None, "byte {n}");
        }
    }
}
