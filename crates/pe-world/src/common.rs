//! (Regions) What every part of a world has, as bytes: a machine that has nothing starts with it (world-model.md 3.5c). Members,
//! rights and settings, the scripts and which versions of them there are, and the objects that lie in no cell. Every place of
//! the world it makes is "not here yet"; what lies in one comes with its cell.
//!
//! **None of it is only the giver's word:** all of it is the same in every part, what guests have made too
//! ([`World::count_in`]), and has a hash that every member states ([`pe_seams::Part::common_word`]).
//!
//! What marks where members arrive is in every part, too, and isn't in the hash: its own cell has it.

use std::collections::BTreeSet;
use std::sync::Arc;

use pe_core::ObjectId;
use pe_core::coords::CellKey;
use pe_seams::cubes::EVERYTHING;
use pe_seams::{Cut, CutImport, CutRef, Frame, Hash, ImportError, LeafKey, Record};
use pe_sim::ComponentId;

use crate::components::Name;
use crate::here::Here;
use crate::tree::{table, table_record};
use crate::walk::ALL_FROM;
use crate::world::World;

const VERSION: u8 = 1;
const MALFORMED: ImportError = ImportError::BadProof(0);

fn put_long(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend(u32::try_from(bytes.len()).expect("a part of a world").to_le_bytes());
    out.extend_from_slice(bytes);
}

fn put_all<T: AsRef<[u8]>>(out: &mut Vec<u8>, all: &[T]) {
    out.extend(u32::try_from(all.len()).expect("a part of a world").to_le_bytes());
    all.iter().for_each(|b| put_long(out, b.as_ref()));
}

fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (a, rest) = b.split_at_checked(n)?;
    *b = rest;
    Some(a)
}

fn long<'a>(b: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = u32::from_le_bytes(take(b, 4)?.try_into().ok()?);
    take(b, n as usize)
}

fn all<'a>(b: &mut &'a [u8]) -> Option<Vec<&'a [u8]>> {
    let n = u32::from_le_bytes(take(b, 4)?.try_into().ok()?) as usize;
    // Each takes four bytes at least, so no count makes room for more than there is.
    (n <= b.len() / 4).then(|| (0..n).map(|_| long(b)).collect()).flatten()
}

impl World {
    /// `version u8 ‖ frame u64 ‖ the settings ‖ every table's rows that name no object ‖ the scripts' sources ‖ the objects'
    /// records ‖ their blobs`. It costs what lies in no cell, whatever else is here. `None` while what marks where members arrive
    /// is only a guess here.
    pub fn common_bytes(&self) -> Option<Vec<u8>> {
        if self.open().arrivals.is_some() {
            return None;
        }
        let mut out = vec![VERSION];
        out.extend(self.store().frame().0.to_le_bytes());
        put_long(&mut out, &self.config_bytes());
        let tables: Vec<Vec<u8>> =
            (0..table::COUNT as u8).map(|t| table_record(&self.entries_of_no_object(t))).collect();
        put_all(&mut out, &tables);
        let sources: Vec<_> =
            crate::inline::archive_refs(self).iter().map(|r| self.blobs().get(r)).collect::<Option<_>>()?;
        put_all(&mut out, &sources);
        let mut ids: BTreeSet<ObjectId> = self.placeless().into_iter().chain(self.gone_from_nowhere()).collect();
        ids.extend(self.arrival_objects());
        let (records, blobs) = self.records_of(ids);
        put_all(&mut out, &records);
        put_all(&mut out, &blobs);
        Some(out)
    }

    /// The world that [`Self::common_bytes`] are of, with nothing else in it and every place missing. This one is empty, at the
    /// session's rate. Nothing here is proven: whoever asked for it compares its hash with what others state.
    pub fn from_common(&self, bytes: &[u8]) -> Result<World, ImportError> {
        let mut b = bytes;
        let read = |b: &mut &[u8]| {
            (take(b, 1)? == [VERSION]).then_some(())?;
            Some(Frame(u64::from_le_bytes(take(b, 8)?.try_into().ok()?)))
        };
        let frame = read(&mut b).ok_or(MALFORMED)?;
        let config = long(&mut b).ok_or(MALFORMED)?;
        let tables = all(&mut b).filter(|t| t.len() == table::COUNT).ok_or(MALFORMED)?;
        let sources = all(&mut b).ok_or(MALFORMED)?;
        let records = all(&mut b).ok_or(MALFORMED)?;
        let blobs = all(&mut b).ok_or(MALFORMED)?;
        if !b.is_empty() {
            return Err(MALFORMED);
        }
        let record = |key, bytes: &[u8]| Record { key, bytes: bytes.to_vec().into(), proof: Vec::new() };
        let mut common = vec![record(LeafKey::Config, config)];
        common.extend((0u8..).zip(tables).map(|(t, bytes)| record(LeafKey::Table(t), bytes)));
        let import = CutImport {
            cut: Cut { at: CutRef { line: self.line(), height: 0, frame }, heads: Vec::new() },
            target_root: Hash::ZERO,
            records: common,
            absent: Vec::new(),
            physics: None,
            blobs: sources.iter().map(|s| s.to_vec().into()).collect(),
        };
        let mut w = self.import_common(&import)?.from_records(frame, &records, &blobs)?;
        w.set_here(Here::only_from(ALL_FROM));
        Ok(w)
    }

    /// This world, with what belongs to no place as `from` has it: two sides of a session were apart, and what that comes to for both was
    /// worked out elsewhere. `from` is of the same session and frame. What marks where members arrive stays as it is here: it lies in a
    /// cell. Refused for another registry, or if this world has data of a script that has another version there ([`Self::has_another_version`]): one came or changed meanwhile.
    pub fn with_common_of(&self, from: &World) -> Result<World, ImportError> {
        // What goes in below may know other types ([`Self::put_in`]), but the list of scripts comes from the other side as a whole, and its types with it.
        if !self.knows_the_same_types(from) || self.has_another_version(from) {
            return Err(crate::import::mismatch());
        }
        let inputs = crate::input::InputTables { pushes: from.inputs.pushes.clone(), ..(*self.inputs).clone() };
        // All that belongs to no object is the other's, whatever is added to a world later on; what does is named here.
        let mut w = World {
            store: self.store.clone(),
            claims: Arc::clone(&self.claims),
            tombstones: Arc::clone(&self.tombstones),
            happened: self.happened.clone(),
            inputs: Arc::new(inputs),
            per_player: Arc::new(self.per_player.with_no_object_of(&from.per_player)),
            bodies: self.bodies.clone(),
            physics_global: self.physics_global,
            motion_at: self.motion_at,
            digests: self.digests,
            rows_of: self.rows_of.clone(),
            brought_back: Arc::clone(&self.brought_back),
            stage_start: None,
            stage_counts: None,
            counted: Arc::default(),
            cut_base: None,
            last_tree: Default::default(),
            near: self.near.clone(),
            here: self.here.clone(),
            open: Arc::clone(&self.open),
            followed: self.followed.clone(),
            drawn_with: self.drawn_with.clone(),
            ..from.clone()
        };
        let of = |w: &World| -> Vec<ObjectId> { w.placeless().into_iter().chain(w.gone_from_nowhere()).collect() };
        w.put_in(from, &of(self).into_iter().chain(of(from)).collect())?;
        Ok(w)
    }

    /// Whether this world has data of a script or shader that both know, but in another version in `from`: where nobody works it out again it would stay under the version that no longer runs, and
    /// the thing would be dead for good (@world-model). The registries don't tell if somebody put an earlier source back, since they only grow. One that is missing in either is another matter:
    /// a removal counts as done to all that it touched, and its places come from the other side. It costs the scripts.
    fn has_another_version(&self, from: &World) -> bool {
        let has_data = |types: &Vec<ComponentId>| {
            // In a part: only what is here can stay as it was here. Any other place comes from somebody whom this player is one with, and for whom the script has the same version as here by then.
            let live = types.iter().any(|c| self.store.rows(*c).next().is_some());
            // In a part: as above.
            live || self.tombstones.with(types).next().is_some()
        };
        self.modules.keys().chain(self.idle.keys()).any(|a| match (self.data_of(a), from.data_of(a)) {
            (Some(own), Some(theirs)) => own != theirs && has_data(&own.1),
            _ => false,
        })
    }

    /// Why this part can't say what every part has ([`pe_seams::Part::common_word`]), for the log: what of it is a guess, and since when.
    pub fn common_is_open(&self) -> Option<String> {
        let (open, places) = (self.open(), self.places());
        let mut why: Vec<String> =
            open.arrivals.iter().map(|f| format!("where members arrive, since frame {}", f.0)).collect();
        for (cell, since) in open.cells.iter().filter(|(c, _)| c.level >= ALL_FROM) {
            let there = open.things.iter().filter(|(x, _)| places.cell(**x) == Some(*cell));
            let named = |x: &ObjectId| {
                let text = self.store().get::<Name>(*x).and_then(|n| self.blobs().get(&n.text));
                text.map(|t| String::from_utf8_lossy(&t).into_owned()).unwrap_or_default()
            };
            let of: Vec<String> = there
                .map(|(x, f)| format!("{:032x} \"{}\" since frame {}", x.to_u128(), named(x), f.0))
                .take(4)
                .collect();
            let level = cell.level;
            why.push(format!("the cell {:?} of level {level}, since frame {} [{}]", cell.c, since.0, of.join(", ")));
        }
        (!why.is_empty()).then(|| why.join("; "))
    }

    /// The cells of [`ALL_FROM`] and above that hold anything: every machine has what lies in them.
    pub fn large_cells(&self) -> Vec<CellKey> {
        let large = |c: &CellKey| c.level >= ALL_FROM && *c != EVERYTHING;
        self.cells_that_hold(&|c| c.level >= ALL_FROM, &large).into_iter().map(|(c, _)| c).collect()
    }
}

#[cfg(test)]
mod tests {
    use pe_core::MemberKey;
    use pe_core::coords::{Offset, Pos};
    use pe_seams::Part;
    use pe_sim::Transform;

    use super::*;
    use crate::{BlobStore, GENESIS, perm};

    const ME: MemberKey = MemberKey([1; 32]);

    fn pos(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range")
    }

    /// A pit with boxes in it, of cells, with `more` members.
    fn world(more: u8) -> World {
        let mut w = crate::preset::plane_on(crate::preset::m1_line(), 7, BlobStore::default(), pos(0.0));
        for i in 0..=more {
            w.set_member(MemberKey([i + 1; 32]), perm::ADMIN | perm::EDITOR);
        }
        w.set_sim_range(2).expect("a settings object");
        // As the first step takes it over.
        let (reach, all) = (w.sim_range(), w.members.keys().copied().collect::<Vec<_>>());
        w.present.at.set_reach(reach, all, Frame(0));
        for n in 0..100u128 {
            let id = ObjectId::from_u128(0xb0_0000 + n);
            w.create(id, None, ME, GENESIS).expect("made");
            w.insert(id, Transform::at(pos(n as f64 * 40.0))).expect("placed");
        }
        w
    }

    fn empty(of: &World) -> World {
        let mut w = World::new(0, BlobStore::default());
        w.set_rate(of.rate());
        w.go_by_cell(of.goes_by_cell());
        w
    }

    /// What comes out has the same word as every other part, all that belongs to no place, and none of the boxes. A member more or a
    /// setting changed is another word. Red with a table left out.
    #[test]
    fn a_world_starts_with_what_belongs_to_no_place() {
        let w = world(2);
        let bytes = w.common_bytes().expect("nothing is a guess");
        println!("{} bytes", bytes.len());
        // Everybody has the domain's settings: they lie in no cell, though they have a place.
        let settings = w.settings_object().expect("the preset's");
        assert!(w.store().has::<Transform>(settings) && w.places().cell(settings).is_none());
        assert!(bytes.len() < 64 << 10);
        let got = empty(&w).from_common(&bytes).expect("as it was given");
        assert!(got.in_parts() && !got.here().is_all());
        let word = |w: &World| w.parts().expect("a world of cells").common_word().expect("nothing is a guess");
        assert_eq!(got.common_hash(), w.common_hash());
        assert_eq!(got.placeless(), w.placeless());
        assert_eq!(got.arrival_objects(), w.arrival_objects());
        assert!(!got.store().exists(ObjectId::from_u128(0xb0_0000)));
        assert_eq!(got.presences(), w.presences());
        assert_eq!(
            (got.settings_object(), got.access(), got.shape_limit()),
            (Some(settings), w.access(), w.shape_limit())
        );
        assert_ne!(word(&w), word(&world(3)), "one member more");
        let mut other = world(2);
        other.set_sim_range(3).expect("a settings object");
        assert_ne!(word(&w), word(&other), "another setting");
        // What it gives on is what it got.
        assert_eq!(got.common_bytes(), Some(bytes));
    }

    /// Whoever isn't sure of something that every part has says no word on it, and what it is. A smaller cell that is a guess is none of that.
    #[test]
    fn whoever_can_t_say_what_every_part_has_says_why() {
        let w = world(2);
        assert_eq!(w.common_is_open(), None);
        let cell = |level| pos(3.0).cell(level).expect("a cell");
        let word = |w: &World| w.parts().expect("a world of cells").common_word();
        let mut small = world(2);
        small.open_cells([cell(ALL_FROM - 1)].into(), Frame(7));
        assert_eq!((small.common_is_open(), word(&small)), (None, word(&w)));
        let mut large = world(2);
        large.open_cells([cell(ALL_FROM)].into(), Frame(8));
        let why = large.common_is_open().expect("it is open");
        assert!(why.contains("the cell") && why.contains("since frame 8") && word(&large).is_none(), "{why}");
        let mut arrivals = world(2);
        arrivals.mark_arrivals(Frame(9));
        let why = arrivals.common_is_open().expect("it is open");
        assert!(why.contains("where members arrive, since frame 9") && word(&arrivals).is_none(), "{why}");
    }

    /// Two worlds of one session that went apart: what comes out has the one's boxes and the other's members, rights, settings and
    /// presences, to the hash that all state, and nothing else of the other. Red with a setting's rows left as they were.
    #[test]
    fn a_world_takes_what_belongs_to_no_place_from_another() {
        let (mut mine, mut other) = (world(2), world(2));
        let [here, there] = [0xb0_0001, 0xb0_0002].map(ObjectId::from_u128);
        mine.delete_for_test(here, Frame(0));
        mine.set_sim_range(4).expect("a settings object");
        other.set_member(MemberKey([9; 32]), perm::EDITOR);
        other.set_sim_range(3).expect("a settings object");
        other.delete_for_test(there, Frame(0));
        assert_ne!(mine.common_hash(), other.common_hash());
        let got = mine.with_common_of(&other).expect("one registry");
        assert_eq!((got.common_hash(), got.apart_hashes()), (other.common_hash(), other.apart_hashes()));
        assert_eq!((got.sim_range(), got.members.len()), (other.sim_range(), other.members.len()));
        assert!(!got.store().exists(here) && got.store().exists(there));
        let boxes = |w: &World| w.store().objects().filter(|x| w.places().cell(*x).is_some()).collect::<Vec<_>>();
        assert_eq!(boxes(&got), boxes(&mine));
        assert!(boxes(&mine).iter().all(|x| got.same_object(&mine, *x)));
    }

    /// Two worlds that went apart with a script, of which one put an earlier source back. They know the same types, and still neither takes what belongs to no place from the other if it has data of
    /// the script, on a live thing or a deleted one. If nothing here has it, if it is the same on both sides or if one side removed it, it does. Red without `has_another_version`.
    #[test]
    fn a_world_with_another_version_of_a_script_takes_nothing() {
        let asset = [7; 32];
        let archives: [&[u8]; 2] = [b"an earlier source", b"a later source"];
        let kind = crate::script::Kind::Shared;
        let on = ObjectId::from_u128(0xb0_0001);
        // Its script runs with the source `v`, and both worlds have had both.
        let with = |v: usize, has: bool| {
            let mut w = world(2);
            let [mine, other] = [v, 1 - v].map(|n| w.blobs().put(archives[n]));
            let [tag, other_tag] = [mine, other].map(|b| crate::script::tag_desc(&Hash(b.hash)));
            w.register_script(&asset, &Hash(other.hash), &[other_tag], kind).expect("a new type");
            let by = crate::script::Author { key: ME, guest: false };
            w.add_idle_script(asset, mine, kind, std::slice::from_ref(&tag), &[], None, by).expect("a new one");
            has.then(|| w.store.insert_raw(tag.id(), on, &[]).expect("registered"));
            w
        };
        let types = |w: &World| w.store.registry().iter().map(|d| d.id()).collect::<Vec<_>>();
        let (earlier, later) = (with(0, true), with(1, true));
        // One that the other side has never heard of, also where nothing has its data.
        let never = world(2);
        assert!(never.with_common_of(&with(1, false)).is_err(), "a script came on the other side alone");
        assert!(with(1, false).with_common_of(&never).is_err(), "a script came on this side alone");
        assert_eq!(types(&earlier), types(&later), "the list doesn't tell");
        assert!(later.with_common_of(&earlier).is_err() && earlier.with_common_of(&later).is_err(), "another version");
        let mut deleted = later.clone();
        deleted.delete_for_test(on, Frame(0));
        assert!(deleted.with_common_of(&earlier).is_err(), "it may come back");
        assert!(with(1, false).with_common_of(&earlier).is_ok(), "nothing has it here");
        assert!(later.with_common_of(&with(1, true)).is_ok(), "the same version");
        let mut removed = later.clone();
        let plan = removed.removal(&asset, ME).expect("it is there");
        removed.remove_script(&asset, &plan, crate::world::GENESIS).expect("nothing holds it");
        assert_eq!(types(&removed), types(&later), "its types stay");
        assert!(
            later.with_common_of(&removed).is_ok() && removed.with_common_of(&later).is_ok(),
            "one side removed it"
        );
    }

    /// Bytes that are cut short, or of another make, make no world.
    #[test]
    fn what_can_t_be_read_makes_no_world() {
        let w = world(0);
        let bytes = w.common_bytes().expect("nothing is a guess");
        let e = empty(&w);
        for n in (0..bytes.len()).step_by(97) {
            assert!(e.from_common(&bytes[..n]).is_err(), "{n} bytes");
        }
        let mut other = bytes.clone();
        other[0] = 9;
        assert!(e.from_common(&other).is_err());
        other[0] = VERSION;
        other.push(0);
        assert!(e.from_common(&other).is_err(), "something behind it");
    }
}
