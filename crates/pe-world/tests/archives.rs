//! A state import carries the world's script source archives (logic.md 4.1a; D11): every machine builds every script
//! itself, so a joiner needs the archive of each version it will run or vote on, not only the modules table's rows.

use bytes::Bytes;
use pe_core::Hash;
use pe_seams::{Cut, CutImport, CutRef, DomainId, ImportError, LeafKey, PhysicsImage, Tree};
use pe_world::test_util::five_kinds;
use pe_world::tree::table;
use pe_world::{BlobRef, BlobStore, World};

const D: DomainId = DomainId(0);

/// Every object and table of `w`, its config, and the blobs `Tree::export_blobs` gives for them.
fn import_of(w: &World, keys: &[LeafKey]) -> CutImport {
    let t = w.tree(D);
    CutImport {
        cut: Cut { at: CutRef { line: w.line(), height: 0, frame: w.frame() }, heads: Vec::new() },
        target_root: t.root(),
        records: t.export(keys),
        absent: Vec::new(),
        physics: Some(PhysicsImage { domain: D, frame: w.frame(), global: w.physics_global(), bytes: Bytes::new() }),
        blobs: t.export_blobs(keys),
    }
}

fn all_keys(w: &World) -> Vec<LeafKey> {
    let mut keys: Vec<LeafKey> = w.store().objects().iter().map(|&id| LeafKey::Object(id)).collect();
    keys.extend((0..table::COUNT as u8).map(LeafKey::Table));
    keys.push(LeafKey::Config);
    keys
}

/// The archives the fixture's modules table names: its current row's and its pending commit's.
fn archives(w: &World) -> Vec<BlobRef> {
    let mut v: Vec<BlobRef> = w.modules().values().map(|m| m.source).collect();
    v.extend(w.pending().values().map(|p| p.source));
    v
}

/// A machine that has never seen the world: its own blob store, so nothing it needs is there already.
fn stranger() -> World {
    World::new(1, BlobStore::default())
}

#[test]
fn a_joiner_gets_every_archive_the_modules_table_names() {
    let w = five_kinds();
    let imp = import_of(&w, &all_keys(&w));
    for r in archives(&w) {
        assert!(imp.blobs.iter().any(|b| BlobRef::of(b) == r), "the donor exports {r:?}");
    }
    let got = stranger().import(D, &imp).expect("the import");
    assert_eq!(got.root_hash(D), w.root_hash(D));
    for r in archives(&w) {
        assert_eq!(got.blobs().get(&r).as_deref(), w.blobs().get(&r).as_deref(), "the joiner holds {r:?}");
    }
}

#[test]
fn an_import_without_an_archive_is_refused() {
    let w = five_kinds();
    for r in archives(&w) {
        let mut imp = import_of(&w, &all_keys(&w));
        imp.blobs.retain(|b| BlobRef::of(b) != r);
        assert_eq!(stranger().import(D, &imp).err(), Some(ImportError::MissingBlob(Hash(r.hash))), "{r:?}");
    }
    // A machine that holds the archives already needs none of them sent.
    let mut imp = import_of(&w, &all_keys(&w));
    let all = archives(&w);
    imp.blobs.retain(|b| !all.contains(&BlobRef::of(b)));
    let shared = World::new(1, w.blobs().clone());
    assert_eq!(shared.import(D, &imp).expect("the import").root_hash(D), w.root_hash(D));
}

#[test]
fn archives_travel_only_with_the_modules_table() {
    let w = five_kinds();
    let keys: Vec<LeafKey> = all_keys(&w).into_iter().filter(|k| *k != LeafKey::Table(table::MODULES)).collect();
    let blobs = w.tree(D).export_blobs(&keys);
    for r in archives(&w) {
        assert!(!blobs.iter().any(|b| BlobRef::of(b) == r), "{r:?} is not exported without the modules table");
    }
    // An archive sent with an import that doesn't carry the modules table is one it doesn't need.
    let mut imp = import_of(&w, &keys);
    let extra = Bytes::copy_from_slice(&w.blobs().get(&archives(&w)[0]).expect("the fixture's archive"));
    let at = imp.blobs.partition_point(|b| BlobRef::of(b).hash < BlobRef::of(&extra).hash);
    imp.blobs.insert(at, extra);
    assert_eq!(World::new(1, w.blobs().clone()).import(D, &imp).err(), Some(ImportError::BadBlob(at)));
}
