//! Scripts in the world (world-model.md 7.9, 9.2a; slice D): the tag, `Register` and `CommitScript`, re-keying, the
//! modules table, the logic stages' hooks and import.

use std::collections::BTreeSet;

use bytes::Bytes;
use pe_core::{Frame, Hash, ObjectId, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, CutImport, DomainId, Outcome, PhysicsImage, Reason, SignedEntry, Tree};
use pe_sim::{ColorSpace, ComponentDesc, ComponentId, FieldDesc, FieldKind, LinkType, Transform};
use pe_world::components::{Active, Folder, Hand, Light, SimSize, ids};
use pe_world::content::Content;
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::here::Here;
use pe_world::preset::home::{Home, home_on};
use pe_world::savelog;
use pe_world::script::{
    Author, IdleScript, Kind, MARKS_NAME, MAX_REKEY_ROWS, MAX_SCRIPTS, ModuleRow, Ran, STOPS_NAME, TAG_NAME,
    attest_window, pack_source, quorum, script_component_id, tag_desc,
};
use pe_world::test_util::stand_at;
use pe_world::{
    BlobRef, BlobStore, Blocked, BuildFailure, Claim, Footprint, FrameEnd, LogicReport, VoidKind, Voided, World, perm,
};

const LAMP: u128 = 100;
const HAND: u128 = 101;

/// An object's id is a hash: far above any number, or a saved home gives it another one.
fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128((1 << 100) + n)
}

/// Blink's fields in source version `src`: 1 and 2 have `period` and `phase` as f32 (2 adds `red`); 3 retypes `phase`
/// as f64 (a loss); 4 drops `phase` (a loss); 6 adds `tint`, a colour (3.6); 8 and 9 hold links (3.6a).
fn blink_fields(src: u8) -> Vec<FieldDesc> {
    let f32f = |n: &str, at| FieldDesc::new(n, FieldKind::F32, at, 1);
    match src {
        1 => vec![f32f("period", 0), f32f("phase", 4)],
        2 | 5 => vec![f32f("period", 0), f32f("phase", 4), f32f("red", 8)],
        3 => vec![
            f32f("period", 0),
            FieldDesc::new("_pad", FieldKind::U8, 4, 4),
            FieldDesc::new("phase", FieldKind::F64, 8, 1),
        ],
        6 => vec![f32f("period", 0), FieldDesc::new("tint", FieldKind::F32, 4, 3).with_color(ColorSpace::LinearSrgb)],
        // `most` is 64 bytes, all a publish carries; `over` is 68.
        7 => vec![
            f32f("period", 0),
            FieldDesc::new("most", FieldKind::F32, 4, 16),
            FieldDesc::new("over", FieldKind::F32, 68, 17),
        ],
        // `skin` takes a picture in 8, a mesh in 9; `owner` is any object.
        8 | 9 => vec![
            FieldDesc::new("skin", FieldKind::BlobRef, 0, 1).with_link(if src == 8 {
                LinkType::Texture2D
            } else {
                LinkType::Mesh
            }),
            FieldDesc::new("owner", FieldKind::ObjectRef, 40, 1),
        ],
        _ => vec![f32f("period", 0)],
    }
}

/// Source version `src`'s archive (logic.md 4.1a): a crate whose `lib.rs` names the version.
fn archive(src: u8) -> bytes::Bytes {
    let lib = format!("// blink, source version {src}\n");
    let files: [(&str, &[u8]); 1] = [("src/lib.rs", lib.as_bytes())];
    pack_source(&files).unwrap().into()
}

/// V, source version `src`'s hash.
fn v_of(src: u8) -> Hash {
    Hash(BlobRef::of(&archive(src)).hash)
}

fn blink(src: u8) -> ComponentDesc {
    let id = script_component_id(&v_of(src), "Blink", blink_fields(src)).unwrap();
    ComponentDesc::new(id, "Blink", blink_fields(src)).unwrap()
}

fn tag(src: u8) -> ComponentId {
    tag_desc(&v_of(src)).id()
}

fn commit_to(target: AssetTarget, base: Option<pe_seams::Version>, src: u8, toolchain: u8) -> Transaction {
    tx(vec![
        Op::Register { components: vec![tag_desc(&v_of(src)), blink(src)], modes: vec![] },
        Op::commit_script(target, base, archive(src), Hash([toolchain; 32]), Hash([2; 32]), Hash([3; 32]), 1),
    ])
}

/// A commit to the existing asset `asset`.
fn commit(asset: [u8; 32], base: Option<pe_seams::Version>, src: u8, toolchain: u8) -> Transaction {
    commit_to(AssetTarget::Existing(asset), base, src, toolchain)
}

/// A new asset's first version: its id is derived from the entry that carries it (7.9).
fn first(src: u8, toolchain: u8) -> Transaction {
    commit_to(AssetTarget::New(0), None, src, toolchain)
}

/// The id of the asset created by member `i`'s `seq`-th entry, as `New(0)`.
fn asset_of(i: usize, seq: u64) -> [u8; 32] {
    let keys = TestKeys::new(1, 3);
    let mut b = EntryBuilder::new(&keys, i);
    let e = (0..seq).map(|_| b.next(Class::Edit, Frame(1), Bytes::new())).last().expect("seq >= 1");
    let e = &e.entry;
    pe_world::script::asset_created(e.line, e.author, e.chain, e.seq, 0)
}

/// The tests' asset: the one A's first entry creates.
fn asset() -> [u8; 32] {
    asset_of(0, 1)
}

/// The asset a commit names: an existing one, or for a new one the tests' asset.
fn named(t: AssetTarget) -> [u8; 32] {
    match t {
        AssetTarget::Existing(a) => a,
        AssetTarget::New(_) => asset(),
    }
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

struct Fx {
    a: EntryBuilder,
    b: EntryBuilder,
    w: World,
}

fn fx() -> Fx {
    let keys = TestKeys::new(1, 3);
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys.key(0), perm::EDITOR);
    w.set_member(keys.key(1), perm::EDITOR);
    w.create(oid(LAMP), None, keys.key(0), pe_world::GENESIS).unwrap();
    w.insert(oid(LAMP), Transform::at(Pos::ORIGIN)).unwrap();
    w.create(oid(HAND), None, keys.key(0), pe_world::GENESIS).unwrap();
    w.insert(oid(HAND), Transform::at(Pos::ORIGIN)).unwrap();
    w.insert(oid(HAND), Hand { owner: keys.key(0), ..Hand::default() }).unwrap();
    Fx { a: EntryBuilder::new(&keys, 0), b: EntryBuilder::new(&keys, 1), w }
}

fn run(w: &mut World, b: &mut EntryBuilder, t: &Transaction) -> (Outcome, Footprint) {
    let e: SignedEntry = b.next(Class::Edit, Frame(1), Bytes::from(t.encode()));
    w.apply_edit(Frame(1), &e)
}

fn ok(r: &(Outcome, Footprint)) {
    assert!(matches!(r.0, Outcome::Applied { .. }), "refused: {:?}", r.0);
}

fn refused(r: &(Outcome, Footprint)) -> Reason {
    match &r.0 {
        Outcome::Refused { reason, .. } => reason.clone(),
        a => panic!("applied: {a:?}"),
    }
}

fn set(id: u128, c: ComponentId, bytes: Vec<u8>) -> Op {
    Op::SetRow { id: Target::Existing(oid(id)), row: Row { component: c, instance: 0, bytes } }
}

fn f32s(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn row(w: &World, c: ComponentId) -> Option<Vec<u8>> {
    w.store().get_raw(c, oid(LAMP)).map(<[u8]>::to_vec)
}

fn run_at(w: &mut World, b: &mut EntryBuilder, t: &Transaction, at: u64) -> (Outcome, Footprint) {
    let e: SignedEntry = b.next(Class::Edit, Frame(at), Bytes::from(t.encode()));
    w.apply_edit(Frame(at), &e)
}

/// The attestation of `t`'s commit (its asset, V and author module).
fn attest_of(t: &Transaction) -> Transaction {
    let Some(Op::CommitScript { script, source, author_module, .. }) = t.ops.last() else { panic!("no commit") };
    tx(vec![Op::AttestBuild { script: named(*script), version: Hash(source.hash), module: *author_module }])
}

/// Lands commit `t` at frame 1 (logic.md 6.2a): one member commits it, the other attests, and the frame ends, which
/// activates it. Returns the commit's outcome and what the frame's end did.
fn land(f: &mut Fx, by_b: bool, t: &Transaction) -> ((Outcome, Footprint), FrameEnd) {
    let (by, other) = if by_b { (&mut f.b, &mut f.a) } else { (&mut f.a, &mut f.b) };
    let r = run(&mut f.w, by, t);
    if matches!(r.0, Outcome::Applied { .. }) {
        ok(&run(&mut f.w, other, &attest_of(t)));
    }
    let end = f.w.end_frame(Frame(1));
    (r, end)
}

/// The re-key report of the one activation `end` holds.
fn rekeyed(end: &FrameEnd) -> pe_world::RekeyReport {
    assert_eq!(end.activated.len(), 1, "{end:?}");
    end.activated[0].2.clone().expect("a re-key report")
}

/// A void of `asset()`'s commit `pv`, as `end_frame` reports it.
fn void(
    pv: pe_seams::Version,
    kind: VoidKind,
    blocked: Option<Blocked>,
    failed: Vec<(pe_core::MemberKey, BuildFailure)>,
) -> Voided {
    Voided { asset: asset(), version: pv, kind, blocked, failed }
}

/// `t`'s commit failed to build here, for `why` (logic.md 6.2a item 2).
fn failed_of(t: &Transaction, why: BuildFailure) -> Transaction {
    let Some(Op::CommitScript { script, source, .. }) = t.ops.last() else { panic!("no commit") };
    let module = (why == BuildFailure::Mismatch).then_some(Hash([9; 32]));
    tx(vec![Op::BuildFailed {
        script: named(*script),
        version: Hash(source.hash),
        reason: why,
        toolchain: Hash([1; 32]),
        sdk: Hash([2; 32]),
        module,
    }])
}

/// Commits version 1 and attaches it to the lamp with a Blink row (period 2, phase 0.5).
fn with_v1(f: &mut Fx) {
    let (r, _) = land(f, false, &first(1, 1));
    ok(&r);
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, tag(1), vec![]), set(LAMP, blink(1).id(), f32s(&[2.0, 0.5]))])));
}

#[test]
fn ids_derive_from_the_version_and_the_ops_round_trip() {
    let a = script_component_id(&v_of(1), "Blink", blink_fields(1)).unwrap();
    assert_eq!(a, script_component_id(&v_of(1), "Blink", blink_fields(1)).unwrap(), "deterministic");
    assert_ne!(a, script_component_id(&v_of(2), "Blink", blink_fields(1)).unwrap(), "another version");
    assert_ne!(a, script_component_id(&v_of(1), "Blink", blink_fields(2)).unwrap(), "another schema");
    assert!(a.0 >= 1 << 32 && tag(1).0 >= 1 << 32);
    assert_eq!(tag_desc(&v_of(1)).size(), 0);
    assert_eq!(tag_desc(&v_of(1)).name(), TAG_NAME);
    let t = commit(asset(), Some(pe_seams::Version { entry: pe_core::EntryRef(Hash([9; 32])), op: 1 }), 3, 1);
    assert_eq!(Transaction::decode(&t.encode()), Some(t));
}

#[test]
fn a_commit_registers_its_version_and_writes_the_modules_row() {
    let mut f = fx();
    let before = f.w.root();
    ok(&land(&mut f, false, &first(1, 1)).0);
    let m = &f.w.modules()[&asset()];
    assert_eq!(m.v(), v_of(1));
    let mut want = vec![tag(1), blink(1).id()];
    want.sort();
    assert_eq!(m.components, want);
    assert_eq!(m.faulted, None);
    assert_eq!(f.w.script_asset(blink(1).id()), Some(asset()));
    assert_ne!(f.w.root(), before, "the registry and modules tables are in the root");
    assert_eq!(ModuleRow::from_bytes(&m.to_bytes()).as_ref(), Some(m));
    // A new script where one exists, a stamp that is not the frame, a Register without or after its commit.
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &commit(asset(), None, 2, 1))), Reason::Stale { .. }));
    let mut late = first(2, 1);
    if let Op::CommitScript { activate_at, .. } = &mut late.ops[1] {
        *activate_at = 0;
    }
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &late)), Reason::Invalid { .. }));
    let alone = tx(vec![Op::Register { components: vec![tag_desc(&v_of(2)), blink(2)], modes: vec![] }]);
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &alone)), Reason::Invalid { .. }));
    let mut swapped = first(2, 1);
    swapped.ops.swap(0, 1);
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &swapped)), Reason::Invalid { .. }));
    // An id that is not its derivation is refused.
    let mut forged = first(2, 1);
    let bad = ComponentDesc::new(ComponentId((1 << 40) + 5), "Blink", blink_fields(2)).unwrap();
    forged.ops[0] = Op::Register { components: vec![tag_desc(&v_of(2)), bad], modes: vec![] };
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &forged)), Reason::Invalid { .. }));
    // Another asset may not take a version any asset has had.
    assert!(matches!(refused(&run(&mut f.w, &mut f.b, &first(1, 1))), Reason::Invalid { .. }));
}

#[test]
fn tags_attach_by_edit_but_never_to_a_hand() {
    let mut f = fx();
    with_v1(&mut f);
    assert_eq!(row(&f.w, tag(1)), Some(vec![]));
    let r = run(&mut f.w, &mut f.a, &tx(vec![set(HAND, tag(1), vec![])]));
    assert!(matches!(refused(&r), Reason::Invalid { .. }));
}

#[test]
fn a_new_version_rekeys_rows_and_supersedes_the_old_ids() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let (r, end) = land(&mut f, false, &commit(asset(), Some(base), 2, 1));
    ok(&r);
    assert_eq!(r.1.rekey, None, "the commit's entry re-keys nothing (6.2a)");
    let rk = rekeyed(&end);
    assert_eq!((rk.objects, rk.rows, rk.losses.is_empty()), (vec![oid(LAMP)], 2, true));
    f.w.verify_tree_cache(DomainId(1)).expect("the tree cache stays true after an activation's re-key");
    assert_eq!(row(&f.w, blink(1).id()), None, "the old rows moved");
    assert_eq!(row(&f.w, tag(1)), None);
    assert_eq!(row(&f.w, tag(2)), Some(vec![]), "the tag moved too");
    assert_eq!(row(&f.w, blink(2).id()), Some(f32s(&[2.0, 0.5, 0.0])), "fields copied, the new one zero");
    let v = f.w.store().row_version(blink(2).id(), oid(LAMP)).unwrap();
    assert_eq!(v.op, 1, "the commit's op is the moved row's version");
    // An author who resolved names before the commit writes the old ids: Stale against the modules row.
    let stale = run(&mut f.w, &mut f.b, &tx(vec![set(LAMP, blink(1).id(), f32s(&[1.0, 1.0]))]));
    match refused(&stale) {
        Reason::Stale { current, .. } => assert_eq!(current, f.w.modules()[&asset()].version),
        r => panic!("{r:?}"),
    }
}

/// A place goes back to a version from before the script on a lamp was changed (world-model.md 7.8c). A lamp that is still there keeps the
/// script as it is now, and isn't touched at all if only that differs; one that is gone comes back without it, and that is counted. Red
/// with the old version's rows brought: the edit is refused, and with it everything else in its portion.
#[test]
fn a_lamp_comes_back_though_its_script_was_changed_since() {
    use pe_world::back::{Back, Place};
    let mut f = fx();
    // As everything that an edit makes has one.
    f.w.insert(oid(LAMP), SimSize { metres: 1.0 }).unwrap();
    with_v1(&mut f);
    let was = f.w.clone();
    let base = f.w.modules()[&asset()].version;
    ok(&land(&mut f, false, &commit(asset(), Some(base), 2, 1)).0);
    f.w.set_member(TestKeys::new(1, 3).key(0), perm::ADMIN);
    let cells = [was.places().cell(oid(LAMP)).expect("a place")];
    let of = Place { cells: &cells, parted: 1_000, removed: &[], piles: &[] };
    let same = Back::of(&f.w, &was, &of);
    assert!(same.is_empty(), "{same:?}");

    let now = f32s(&[2.0, 0.5, 0.0]);
    let away = Transform::at(Pos::ORIGIN.checked_add(pe_core::Offset([3.0, 0.0, 0.0])).unwrap());
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, ComponentId::TRANSFORM, bytemuck::bytes_of(&away).to_vec())])));
    let moved = Back::of(&f.w, &was, &of);
    assert_eq!((moved.back, moved.skipped), (1, 2), "its tag and its settings");
    ok(&run(&mut f.w, &mut f.a, &moved.portions[0].edit));
    assert_eq!(row(&f.w, blink(2).id()), Some(now));
    assert!(Back::of(&f.w, &was, &of).is_empty(), "it is back");

    ok(&run(&mut f.w, &mut f.a, &tx(vec![Op::Delete { id: Target::Existing(oid(LAMP)) }])));
    let gone = Back::of(&f.w, &was, &of);
    assert_eq!((gone.back, gone.skipped), (1, 2));
    ok(&run(&mut f.w, &mut f.a, &gone.portions[0].edit));
    assert!(f.w.store().exists(oid(LAMP)) && row(&f.w, blink(2).id()).is_none());
}

/// Where source version `src`'s links keep what they last saw (logic.md 3.7).
fn marks(src: u8, links: &[&str]) -> ComponentDesc {
    let fields: Vec<_> = links.iter().enumerate().map(|(k, n)| FieldDesc::new(n, FieldKind::U32, 16 * k, 4)).collect();
    let id = script_component_id(&v_of(src), MARKS_NAME, fields.clone()).unwrap();
    ComponentDesc::new(id, MARKS_NAME, fields).unwrap()
}

/// `t`, a commit, that registers `d` too.
fn with(mut t: Transaction, d: ComponentDesc) -> Transaction {
    let Op::Register { components, .. } = &mut t.ops[0] else { panic!("a commit registers first") };
    components.push(d);
    t
}

/// What a link last saw is the runner's alone, of one object in one world: nobody edits it, no copy of the object has
/// it, and a version without that link loses nothing. Red: marks as any other row of the script.
#[test]
fn a_links_marks_are_not_edited_copied_or_missed() {
    let mut f = fx();
    let m = marks(1, &["glow", "echo"]);
    ok(&land(&mut f, false, &with(first(1, 1), m.clone())).0);
    let seen: Vec<u8> = (1..=32).collect();
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, tag(1), vec![]), set(LAMP, blink(1).id(), f32s(&[2.0, 0.5]))])));
    f.w.logic_stage(|store, _, _, _, _| store.insert_raw(m.id(), oid(LAMP), &seen).unwrap());
    assert_eq!(row(&f.w, m.id()), Some(seen.clone()));
    assert_eq!(f.w.marks(), [m.id()]);

    for op in [
        set(LAMP, m.id(), vec![0; 32]),
        Op::SetField { id: Target::Existing(oid(LAMP)), component: m.id(), instance: 0, field: 0, value: vec![0; 16] },
        Op::RemoveRow { id: Target::Existing(oid(LAMP)), component: m.id(), instance: 0, tag: 0 },
    ] {
        assert!(matches!(refused(&run(&mut f.w, &mut f.a, &tx(vec![op]))), Reason::Invalid { .. }));
    }

    let copy = Op::Copy {
        source: Target::Existing(oid(LAMP)),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 1,
        of: pe_world::edit::copied_mark(&[oid(LAMP)]),
    };
    let r = run(&mut f.w, &mut f.a, &tx(vec![copy]));
    ok(&r);
    let made = r.1.created[0];
    assert_eq!(f.w.store().get_raw(blink(1).id(), made), Some(&f32s(&[2.0, 0.5])[..]));
    assert!(f.w.store().get_raw(tag(1), made).is_some());
    assert_eq!(f.w.store().get_raw(m.id(), made), None);

    // A new version keeps the marks of the links it still has, and drops the others without a word.
    let base = f.w.modules()[&asset()].version;
    let two = marks(2, &["echo"]);
    let (r, end) = land(&mut f, false, &with(commit(asset(), Some(base), 2, 1), two.clone()));
    ok(&r);
    // The tag's row and the lamp's own, the copy's too: the marks don't count towards what a commit may move.
    assert_eq!((rekeyed(&end).losses.len(), rekeyed(&end).rows), (0, 4));
    assert_eq!(row(&f.w, two.id()), Some(seen[16..].to_vec()));
    let base = f.w.modules()[&asset()].version;
    let (r, end) = land(&mut f, false, &commit(asset(), Some(base), 5, 1));
    ok(&r);
    assert_eq!(rekeyed(&end).losses, vec![]);
}

/// Where source version `src` is marked as stopped on an object (logic.md 3.6).
fn stops(src: u8) -> ComponentDesc {
    let field = |name, kind, at| FieldDesc::new(name, kind, at, 1);
    let fields =
        vec![field("step", FieldKind::U64, 0), field("fault", FieldKind::U32, 8), field("system", FieldKind::U32, 12)];
    let id = script_component_id(&v_of(src), STOPS_NAME, fields.clone()).unwrap();
    ComponentDesc::new(id, STOPS_NAME, fields).unwrap()
}

/// That a script is stopped on an object goes into no copy of it and into no save. Red: a mark is a row like any other.
#[test]
fn a_stop_is_neither_copied_nor_saved() {
    let mut f = fx();
    ok(&land(&mut f, false, &with(first(1, 1), stops(1))).0);
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, tag(1), vec![]), set(LAMP, blink(1).id(), f32s(&[2.0, 0.5]))])));
    f.w.insert(oid(LAMP), SimSize { metres: 1.0 }).unwrap();
    let save = |w: &World| Content::whole(w, &[oid(LAMP)], Pos::ORIGIN, None).unwrap();
    let before = save(&f.w);
    f.w.logic_stage(|store, _, _, _, _| store.insert_raw(stops(1).id(), oid(LAMP), &[7; 16]).unwrap());
    assert_eq!(save(&f.w), before);

    let copy = Op::Copy {
        source: Target::Existing(oid(LAMP)),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 1,
        of: pe_world::edit::copied_mark(&[oid(LAMP)]),
    };
    let r = run(&mut f.w, &mut f.a, &tx(vec![copy]));
    ok(&r);
    let made = r.1.created[0];
    assert!(f.w.store().get_raw(tag(1), made).is_some());
    assert_eq!(f.w.store().get_raw(stops(1).id(), made), None);
}

/// Where a script is stopped on an object is the runner's to say, like its marks, but a new version starts there again
/// (logic.md 3.6). Red: the mark is carried over.
#[test]
fn a_new_version_runs_where_the_old_one_was_stopped() {
    let mut f = fx();
    ok(&land(&mut f, false, &with(first(1, 1), stops(1))).0);
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, tag(1), vec![]), set(LAMP, blink(1).id(), f32s(&[2.0, 0.5]))])));
    f.w.logic_stage(|store, _, _, _, _| store.insert_raw(stops(1).id(), oid(LAMP), &[7; 16]).unwrap());
    let op = set(LAMP, stops(1).id(), vec![0; 16]);
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &tx(vec![op]))), Reason::Invalid { .. }), "nobody edits it");
    let base = f.w.modules()[&asset()].version;
    let (r, end) = land(&mut f, false, &with(commit(asset(), Some(base), 2, 1), stops(2)));
    ok(&r);
    assert_eq!((rekeyed(&end).losses.len(), rekeyed(&end).rows), (0, 2), "it isn't the author's data");
    assert_eq!((row(&f.w, stops(1).id()), row(&f.w, stops(2).id())), (None, None));
    assert!(row(&f.w, tag(2)).is_some());
}

/// Taking the script off an object takes its marks too, so what happens there until it is put on again counts as seen.
/// Red: they stay, and the script runs for it.
#[test]
fn a_scripts_marks_go_with_its_tag() {
    let mut f = fx();
    let (m, stops) = (marks(1, &["glow"]), stops(1));
    ok(&land(&mut f, false, &with(with(first(1, 1), m.clone()), stops.clone())).0);
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, tag(1), vec![]), set(LAMP, blink(1).id(), f32s(&[2.0, 0.5]))])));
    for c in [m.id(), stops.id()] {
        f.w.logic_stage(|store, _, _, _, _| store.insert_raw(c, oid(LAMP), &[7; 16]).unwrap());
    }
    let off = Op::RemoveRow {
        id: Target::Existing(oid(LAMP)),
        component: tag(1),
        instance: 0,
        tag: f.w.snapshot(Frame(1)).row_tag_of(oid(LAMP), tag(1)).unwrap(),
    };
    let (outcome, footprint) = run(&mut f.w, &mut f.a, &tx(vec![off]));
    assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
    assert!(footprint.rows.contains(&(oid(LAMP), m.id())), "a replica hears that they are gone");
    assert!(footprint.rows.contains(&(oid(LAMP), stops.id())));
    assert_eq!((row(&f.w, tag(1)), row(&f.w, m.id()), row(&f.w, stops.id())), (None, None, None));
    assert_eq!(row(&f.w, blink(1).id()), Some(f32s(&[2.0, 0.5])), "the script's own data stays");
}

/// A script starts afresh where it runs again (logic.md 3.5b, 3.6): what the runner kept for it on an object goes when the
/// object goes out of play or its mark is switched off, and again on the way back, since an object restored in between
/// brings old ones. Whatever else is switched leaves them. Red: they stay, and the script runs for what changed meanwhile.
#[test]
fn a_scripts_marks_go_where_it_stops_and_where_it_runs_again() {
    const BOX: u128 = 102;
    const ELSEWHERE: u128 = 103;
    let mut f = fx();
    f.w.register_folders();
    for (n, creator) in [(BOX, 0), (ELSEWHERE, 1)] {
        f.w.create(oid(n), None, TestKeys::new(1, 3).key(creator), pe_world::GENESIS).unwrap();
        f.w.insert(oid(n), Transform::at(Pos::ORIGIN)).unwrap();
    }
    f.w.insert(oid(ELSEWHERE), Active { on: 0, ..Active::default() }).unwrap();
    let kept = [marks(1, &["glow"]), stops(1)];
    ok(&land(&mut f, false, &with(with(first(1, 1), kept[0].clone()), kept[1].clone())).0);
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, tag(1), vec![]), set(LAMP, blink(1).id(), f32s(&[2.0, 0.5]))])));
    let hang = |under: Option<u128>| Op::Reparent {
        id: Target::Existing(oid(LAMP)),
        parent: under.map_or(Target::Root, |n| Target::Existing(oid(n))),
        index: None,
        keep_world: true,
    };
    let text = |s: &str| bytemuck::bytes_of(&BlobRef::of(s.as_bytes())).to_vec();
    let on = |on: u8| bytemuck::bytes_of(&Active { on, ..Active::default() }).to_vec();
    let off = |c: &[ComponentId]| bytemuck::bytes_of(&Active::default().listing(c.iter().copied()).unwrap()).to_vec();
    ok(&run(&mut f.w, &mut f.a, &tx(vec![hang(Some(BOX))])));
    let cases: Vec<(&str, bool, Op, Op)> = vec![
        ("the lamp", true, set(LAMP, ids::ACTIVE, on(0)), set(LAMP, ids::ACTIVE, on(1))),
        ("its box", true, set(BOX, ids::ACTIVE, on(0)), set(BOX, ids::ACTIVE, on(1))),
        ("its mark", true, set(LAMP, ids::ACTIVE, off(&[tag(1)])), set(LAMP, ids::ACTIVE, off(&[]))),
        ("a move", true, hang(Some(ELSEWHERE)), hang(Some(BOX))),
        (
            "the box's name",
            true,
            set(BOX, ids::NAME, text(pe_world::templates::FOLDER)),
            set(BOX, ids::NAME, text("Shelf")),
        ),
        ("its data", false, set(LAMP, ids::ACTIVE, off(&[blink(1).id()])), set(LAMP, ids::ACTIVE, off(&[]))),
        ("a move in play", false, hang(None), hang(Some(BOX))),
        ("another name", false, set(BOX, ids::NAME, text("Lamp")), set(BOX, ids::NAME, text("Shelf"))),
    ];
    let settle = |f: &mut Fx, what: &str, goes: bool, op: Op| {
        for c in &kept {
            f.w.logic_stage(|store, _, _, _, _| store.insert_raw(c.id(), oid(LAMP), &[7; 16]).unwrap());
        }
        // A name's text comes with the edit that sets it.
        let words = [pe_world::templates::FOLDER, "Shelf", "Lamp"];
        let named = words.into_iter().find(|w| matches!(&op, Op::SetRow { row, .. } if row.bytes == text(w)));
        let inline = named.map(|w| w.as_bytes().to_vec()).into_iter().collect();
        let r = run(&mut f.w, &mut f.a, &Transaction { inline, ..tx(vec![op]) });
        assert!(matches!(r.0, Outcome::Applied { .. }), "{what}: {:?}", r.0);
        for c in &kept {
            assert_eq!(row(&f.w, c.id()).is_none(), goes, "{what}: {}", c.name());
            assert_eq!(r.1.rows.contains(&(oid(LAMP), c.id())), goes, "{what}: a replica hears of it");
        }
        assert_eq!(row(&f.w, blink(1).id()), Some(f32s(&[2.0, 0.5])), "{what}: the script's own data stays");
    };
    for (what, goes, there, back) in cases {
        settle(&mut f, what, goes, there);
        settle(&mut f, what, goes, back);
    }
    settle(&mut f, "a folder", true, set(BOX, ids::FOLDER, bytemuck::bytes_of(&Folder::default()).to_vec()));
    let tag_of = f.w.snapshot(Frame(1)).row_tag_of(oid(BOX), ids::FOLDER).unwrap();
    let open = Op::RemoveRow { id: Target::Existing(oid(BOX)), component: ids::FOLDER, instance: 0, tag: tag_of };
    settle(&mut f, "no folder any more", true, open);
    // A script destroys the folder the lamp lies in, and leaves the lamp: with marks it was restored with, say. One that
    // comes later in the same step runs on the lamp already, and what it writes there stays.
    settle(&mut f, "a folder again", true, set(BOX, ids::FOLDER, bytemuck::bytes_of(&Folder::default()).to_vec()));
    f.w.logic_stage(|store, _, _, _, _| {
        kept.iter().for_each(|c| store.insert_raw(c.id(), oid(LAMP), &[7; 16]).unwrap())
    });
    f.w.logic_stage(|store, _, _, _, _| {
        store.set_parent_keep_world(oid(LAMP), None, None).unwrap();
        store.destroy(oid(BOX)).unwrap();
        store.insert_raw(kept[1].id(), oid(LAMP), &[9; 16]).unwrap();
    });
    let report = LogicReport { removed: vec![oid(BOX)], orphaned: vec![oid(LAMP)], ..LogicReport::default() };
    let fp = f.w.after_logic(Frame(1), &report);
    for (c, there) in kept.iter().zip([None, Some(vec![9; 16])]) {
        let gone = there.is_none();
        assert_eq!(row(&f.w, c.id()), there, "left behind: {}", c.name());
        assert_eq!(fp.rows.contains(&(oid(LAMP), c.id())), gone, "left behind: {}", c.name());
    }
    f.w.verify_tree_cache(DomainId(1)).expect("the tree cache stays true");
}

/// The list of what is off on an object follows the script: a new version's components take the places of the old ones of
/// their names, one it doesn't have any more drops out, and with the script all of them do. An object in the bin too.
/// Red: the list names ids that nothing has, and what was off comes back on.
#[test]
fn what_is_off_stays_off_in_a_new_version() {
    const BINNED: u128 = 102;
    let listed = |w: &World, n: u128| -> BTreeSet<ComponentId> {
        w.store().get::<Active>(oid(n)).map(|a| a.listed().collect()).unwrap_or_default()
    };
    let mut f = fx();
    f.w.create(oid(BINNED), None, TestKeys::new(1, 3).key(0), pe_world::GENESIS).unwrap();
    let m = marks(1, &["glow"]);
    ok(&land(&mut f, false, &with(first(1, 1), m.clone())).0);
    let off = Active::default().listing([ids::LIGHT, tag(1), blink(1).id()]).unwrap();
    for n in [LAMP, BINNED] {
        let rows = vec![
            set(n, tag(1), vec![]),
            set(n, blink(1).id(), f32s(&[2.0, 0.5])),
            set(n, ids::ACTIVE, bytemuck::bytes_of(&off).to_vec()),
        ];
        ok(&run(&mut f.w, &mut f.a, &tx(rows)));
    }
    let r = run(&mut f.w, &mut f.a, &tx(vec![Op::Delete { id: Target::Existing(oid(BINNED)) }]));
    ok(&r);
    let Outcome::Applied { inverse, .. } = r.0 else { panic!("applied") };
    let base = f.w.modules()[&asset()].version;
    ok(&land(&mut f, false, &commit(asset(), Some(base), 2, 1)).0);
    let now = BTreeSet::from([ids::LIGHT, tag(2), blink(2).id()]);
    assert_eq!(listed(&f.w, LAMP), now);
    ok(&run(&mut f.w, &mut f.a, &Transaction::decode(&inverse.expect("a delete has one")).unwrap()));
    assert_eq!(listed(&f.w, BINNED), now, "restored");
    f.w.verify_tree_cache(DomainId(1)).expect("the tree cache stays true");
    let base = f.w.modules()[&asset()].version;
    ok(&run(&mut f.w, &mut f.a, &tx(vec![Op::RemoveScript { script: asset(), base }])));
    assert_eq!([LAMP, BINNED].map(|n| listed(&f.w, n)), [BTreeSet::from([ids::LIGHT]), BTreeSet::from([ids::LIGHT])]);
    f.w.verify_tree_cache(DomainId(1)).expect("the tree cache stays true");
}

/// A component that calls itself the marks but isn't laid out as such is refused, as any other name with a dot is.
#[test]
fn only_marks_may_be_called_marks() {
    let mut f = fx();
    let fields = vec![FieldDesc::new("glow", FieldKind::F32, 0, 4)];
    let id = script_component_id(&v_of(1), MARKS_NAME, fields.clone()).unwrap();
    let posing = ComponentDesc::new(id, MARKS_NAME, fields).unwrap();
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &with(first(1, 1), posing))), Reason::Invalid { .. }));
}

/// An asset's `born` is its first activation, and a later version keeps it (logic.md 3.5: an edit keeps a script's
/// place in the order).
#[test]
fn a_new_version_keeps_the_assets_born() {
    let mut f = fx();
    with_v1(&mut f);
    let first = f.w.modules()[&asset()].clone();
    assert_eq!((first.born, first.changed), (first.activate_at.0, first.activate_at.0), "both at the first activation");
    let mut t = commit(asset(), Some(first.version), 2, 1);
    if let Some(Op::CommitScript { activate_at, .. }) = t.ops.last_mut() {
        *activate_at = 4;
    }
    ok(&run_at(&mut f.w, &mut f.a, &t, 4));
    ok(&run_at(&mut f.w, &mut f.b, &attest_of(&t), 4));
    f.w.end_frame(Frame(4));
    let m = &f.w.modules()[&asset()];
    assert_eq!((m.v(), m.activate_at), (v_of(2), Frame(5)));
    assert_eq!((m.born, m.changed), (first.born, 5), "the new version keeps born, and it changed now");
}

#[test]
fn the_same_source_rewrites_only_the_modules_row() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let rv = f.w.store().row_version(blink(1).id(), oid(LAMP));
    let (r, end) = land(&mut f, false, &commit(asset(), Some(base), 1, 9));
    ok(&r);
    assert_eq!(end.activated.iter().map(|a| (a.0, a.2.clone())).collect::<Vec<_>>(), vec![(asset(), None)]);
    assert_eq!(f.w.store().row_version(blink(1).id(), oid(LAMP)), rv, "no row version moved");
    assert_eq!(f.w.modules()[&asset()].toolchain, Hash([9; 32]));
}

#[test]
fn a_lossy_rekey_is_refused_on_others_held_objects_and_reported_elsewhere() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    // Held by member b: a retyped field (a loss) on it refuses a's commit.
    let mut held = f.w.clone();
    let kb = pe_seams::test_util::TestKeys::new(1, 3).key(1);
    held.set_claim(oid(LAMP), Claim { hand: oid(HAND), member: kb, since: Frame(0), until: Frame(1000) }).unwrap();
    let r = run(&mut held, &mut f.a, &commit(asset(), Some(base), 3, 1));
    assert_eq!(refused(&r), Reason::RekeyBlocked { objects: vec![oid(LAMP)], more: 0 });
    // Not held: it applies, and its activation reports the zeroed field.
    let (r, end) = land(&mut f, false, &commit(asset(), Some(base), 3, 1));
    ok(&r);
    let rk = rekeyed(&end);
    assert_eq!(rk.losses.len(), 1);
    assert_eq!((rk.losses[0].field.as_deref(), rk.losses[0].zeroed), (Some("phase"), true));
    assert_eq!(&row(&f.w, blink(3).id()).unwrap()[..4], &2.0f32.to_le_bytes(), "period copied");
}

/// In a merge a frame's end does to a commit in W what it did in O (divergence.md 9.3), whatever W would say of it: a version
/// that became active does, over data B holds, one that was voided is, and one that still waits waits. What only W has is
/// judged as ever, and what W hasn't is named.
#[test]
fn a_frame_s_end_does_in_a_merge_what_it_did_in_o() {
    let mut f = fx();
    with_v1(&mut f);
    let kb = TestKeys::new(1, 3).key(1);
    let before = f.w.clone();
    let t = commit(asset(), Some(f.w.modules()[&asset()].version), 3, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    let version = f.w.pending()[&asset()].version;
    let deadline = f.w.pending()[&asset()].deadline;
    let waits = f.w.clone();
    ok(&run(&mut f.w, &mut f.b, &attest_of(&t)));
    let attested = f.w;
    let hold = Claim { hand: oid(HAND), member: kb, since: Frame(0), until: Frame(1_000_000) };

    let (mut o, mut w) = (attested.clone(), attested.clone());
    w.set_claim(oid(LAMP), hold).unwrap();
    let end = o.end_frame(Frame(1));
    assert_eq!(w.clone().end_frame(Frame(1)).voided[0].kind, VoidKind::RekeyBlockedAtActivation, "on its own");
    let (did, missing) = w.end_frame_as(Frame(1), &end, &o);
    assert_eq!((rekeyed(&did).losses.len(), &missing[..]), (1, &[][..]), "what B's object lost is told");
    assert_eq!((w.modules(), w.pending()), (o.modules(), o.pending()));
    assert_eq!(row(&w, blink(3).id()), row(&o, blink(3).id()));

    // O ends the frame with it still waiting; at its deadline it's voided there. B has made a script of their own.
    let (mut o, mut w) = (waits.clone(), attested.clone());
    ok(&run(&mut w, &mut f.b, &first(5, 1)));
    let end = o.end_frame(Frame(1));
    assert_eq!(w.end_frame_as(Frame(1), &end, &o), (FrameEnd::default(), vec![]));
    assert_eq!(w.pending()[&asset()].void, None);
    let end = o.end_frame(deadline);
    let (did, missing) = w.end_frame_as(deadline, &end, &o);
    let kinds: Vec<_> = did.voided.iter().map(|v| (v.version == version, v.kind)).collect();
    assert_eq!(kinds, [(true, VoidKind::Unattested), (false, VoidKind::Unattested)]);
    assert_eq!((did.activated.len(), missing.len()), (0, 0));

    let (mut o, mut w) = (attested, before);
    let end = o.end_frame(Frame(1));
    assert_eq!(w.end_frame_as(Frame(1), &end, &o), (FrameEnd::default(), vec![(asset(), version)]));
}

#[test]
fn a_commit_rekeys_tombstones_so_undelete_brings_back_the_new_version() {
    // @chunks-reviewer's code M1: a tombstone left on the old ids would bring back rows no system binds.
    let mut f = fx();
    with_v1(&mut f);
    ok(&run(&mut f.w, &mut f.a, &tx(vec![Op::Delete { id: Target::Existing(oid(LAMP)) }])));
    let base = f.w.modules()[&asset()].version;
    let (r, end) = land(&mut f, false, &commit(asset(), Some(base), 2, 1));
    ok(&r);
    let rk = rekeyed(&end);
    assert_eq!((rk.objects, rk.rows), (vec![oid(LAMP)], 2), "the tombstone's two rows count");
    let stone = f.w.tombstone(oid(LAMP)).unwrap();
    let cs: Vec<ComponentId> = stone.rows.iter().map(|(c, _, _)| *c).collect();
    assert!(cs.windows(2).all(|w| w[0] < w[1]), "rows stay in component-id order");
    assert!(cs.contains(&tag(2)) && !cs.contains(&tag(1)) && !cs.contains(&blink(1).id()));
    ok(&run(&mut f.w, &mut f.a, &tx(vec![Op::Undelete { id: oid(LAMP) }])));
    assert_eq!(row(&f.w, blink(2).id()), Some(f32s(&[2.0, 0.5, 0.0])), "the new version's row comes back");
    assert_eq!(row(&f.w, blink(1).id()), None);
    assert_eq!(row(&f.w, tag(2)), Some(vec![]));
}

#[test]
fn a_lossy_rekey_is_refused_on_another_owners_protected_tombstone() {
    let mut f = fx();
    with_v1(&mut f);
    let kb = pe_seams::test_util::TestKeys::new(1, 3).key(1);
    f.w.insert(oid(LAMP), pe_world::components::Protection { owner: kb }).unwrap();
    ok(&run(&mut f.w, &mut f.b, &tx(vec![Op::Delete { id: Target::Existing(oid(LAMP)) }])));
    let base = f.w.modules()[&asset()].version;
    let r = run(&mut f.w, &mut f.a, &commit(asset(), Some(base), 3, 1));
    assert_eq!(refused(&r), Reason::RekeyBlocked { objects: vec![oid(LAMP)], more: 0 }, "the tombstone blocks");
    // The owner may lose their own data.
    let (r, end) = land(&mut f, true, &commit(asset(), Some(base), 3, 1));
    ok(&r);
    assert_eq!(rekeyed(&end).losses.len(), 1);
}

#[test]
fn a_script_component_name_may_not_pose_as_an_engine_one() {
    // @chunks-reviewer's code Low 1: no `.` outside the tag.
    let mut f = fx();
    let v = v_of(1);
    let fields = blink_fields(1);
    let id = script_component_id(&v, "pe.Light", fields.clone()).unwrap();
    let posing = ComponentDesc::new(id, "pe.Light", fields).unwrap();
    let mut t = first(1, 1);
    t.ops[0] = Op::Register { components: vec![tag_desc(&v), posing], modes: vec![] };
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &t)), Reason::Invalid { .. }));
}

#[test]
fn the_logic_hooks_guard_check_tombstone_size_and_fault() {
    let mut f = fx();
    with_v1(&mut f);
    let kb = pe_seams::test_util::TestKeys::new(1, 3).key(1);
    f.w.create(oid(200), None, kb, pe_world::GENESIS).unwrap();
    f.w.insert(oid(200), Transform::at(Pos::ORIGIN)).unwrap();
    f.w.set_claim(oid(200), Claim { hand: oid(HAND), member: kb, since: Frame(0), until: Frame(1000) }).unwrap();
    let spawned = oid(300);
    let before = f.w.root();
    f.w.logic_stage(|store, guard, faulted, check, acts| {
        assert!(guard(oid(200)) && !guard(oid(LAMP)), "held objects are guarded");
        assert!(acts.held.contains(&oid(200)) && !acts.held.contains(&oid(LAMP)), "and held for the physical commands");
        assert!(faulted.is_empty());
        let t = bytemuck::bytes_of(&Transform::at(Pos::ORIGIN)).to_vec();
        assert!(check(ComponentId::TRANSFORM, oid(LAMP), &t).is_ok());
        assert!(check(ComponentId::TRANSFORM, oid(200), &t).is_err(), "a held pose is the holder's");
        assert!(check(ComponentId::TRANSFORM, oid(HAND), &t).is_err(), "never a hand");
        assert!(check(ids::COLLIDER, oid(LAMP), &[0; 4]).is_err(), "not marked writable");
        let bad = Light { kind: pe_world::components::light_kind::POINT, inner_angle: 0.5, ..Light::default() };
        assert!(check(ids::LIGHT, oid(LAMP), bytemuck::bytes_of(&bad)).is_err(), "Light's angle rule");
        let sound = pe_world::components::Sound {
            generator: pe_world::components::sound_gen::DAWN_V8,
            radius: 1.0,
            ..Default::default()
        };
        assert!(check(ids::SOUND, oid(LAMP), bytemuck::bytes_of(&sound)).is_ok(), "scripts may write a sound");
        let bad = pe_world::components::Sound { radius: 0.0, ..sound };
        assert!(check(ids::SOUND, oid(LAMP), bytemuck::bytes_of(&bad)).is_err(), "Sound's field rules");
        // The runner's work: a spawn with the tag, and a destroy of the lamp.
        store.create(spawned).unwrap();
        store.insert_raw(tag(1), spawned, &[]).unwrap();
        store.destroy(oid(LAMP)).unwrap();
    });
    let report = LogicReport {
        created: vec![(spawned, oid(LAMP))],
        removed: vec![oid(LAMP)],
        orphaned: vec![],
        written: vec![],
        faults: vec![(asset(), 1)],
        ..LogicReport::default()
    };
    let fp = f.w.after_logic(Frame(1), &report);
    assert_eq!(fp.created, vec![spawned]);
    assert!(f.w.store().get::<pe_world::components::SimSize>(spawned).is_some());
    assert!(f.w.tombstone(oid(LAMP)).is_some(), "a script's destroy leaves a tombstone");
    assert_eq!(f.w.modules()[&asset()].faulted, Some((Frame(1), 1)));
    assert_ne!(f.w.root(), before);
    // Undelete brings the lamp back with its rows.
    ok(&run(&mut f.w, &mut f.a, &tx(vec![Op::Undelete { id: oid(LAMP) }])));
    assert_eq!(row(&f.w, blink(1).id()), Some(f32s(&[2.0, 0.5])));
    // A later fault keeps the first; the next commit clears it.
    f.w.logic_stage(|_, _, faulted, _, _| assert!(faulted.contains(&asset())));
    f.w.after_logic(Frame(2), &LogicReport { faults: vec![(asset(), 2)], ..LogicReport::default() });
    assert_eq!(f.w.modules()[&asset()].faulted, Some((Frame(1), 1)));
    let base = f.w.modules()[&asset()].version;
    ok(&land(&mut f, false, &commit(asset(), Some(base), 1, 4)).0);
    assert_eq!(f.w.modules()[&asset()].faulted, None);
}

#[test]
fn a_joiner_imports_the_scripts_registry_and_modules() {
    let mut f = fx();
    with_v1(&mut f);
    // Version 2 pending too: the modules table carries both (6.2a).
    let base = f.w.modules()[&asset()].version;
    ok(&run(&mut f.w, &mut f.a, &commit(asset(), Some(base), 2, 1)));
    assert!(f.w.pending().contains_key(&asset()));
    let d = DomainId(1);
    let target = &f.w;
    let t = target.tree(d);
    let keys = pe_seams::all_keys(&t).expect("whole");
    let imp = CutImport {
        blobs: vec![],
        cut: pe_seams::Cut {
            at: pe_seams::CutRef { line: target.line(), height: 0, frame: target.frame() },
            heads: Vec::new(),
        },
        target_root: t.root(),
        records: t.export(&keys),
        absent: Vec::new(),
        physics: Some(PhysicsImage { domain: d, frame: target.frame(), global: Hash::ZERO, bytes: Default::default() }),
    };
    let joiner = World::new(0, target.blobs().clone());
    let got = joiner.import(d, &imp).unwrap();
    assert_eq!(got.root_hash(d), target.root_hash(d));
    assert_eq!(got.modules(), target.modules());
    assert_eq!(got.pending(), target.pending());
    assert_eq!(got.script_asset(blink(1).id()), Some(asset()));
    assert_eq!(got.store().get_raw(blink(1).id(), oid(LAMP)), target.store().get_raw(blink(1).id(), oid(LAMP)));
}

// ---- a script with data and no running version (logic.md 6.2c) ---------------------------------------------------

/// `t` with its commit stamped for frame `at`.
fn stamped(mut t: Transaction, at: u64) -> Transaction {
    t.set_activation(Frame(at));
    t
}

/// A world whose domain made 1,000 steps before, with version 1 of the tests' asset as a saved domain brings it: it last
/// changed at step 9 and first ran at step 7, and the lamp carries it.
fn reopened() -> Fx {
    let mut f = fx();
    f.w.set_steps_before(1_000);
    let source = f.w.blobs().put(&archive(1));
    let ran = Some(Ran { born: 7, changed: 9 });
    f.w.add_idle_script(asset(), source, Kind::Shared, &[tag_desc(&v_of(1)), blink(1)], &[], ran, Author::LOGIC)
        .unwrap();
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, tag(1), vec![]), set(LAMP, blink(1).id(), f32s(&[2.0, 0.5]))])));
    f
}

/// A domain opened without its scripts takes none, saved or new, but one can still be removed; only an admin starts them,
/// and no edit holds them back again.
#[test]
fn a_domain_opened_without_its_scripts_takes_none_until_an_admin_starts_them() {
    use pe_world::components::{Access, ids};
    let mut f = reopened();
    f.w.set_access(oid(LAMP), Access::default()).unwrap();
    f.w.set_member(TestKeys::new(1, 3).key(0), perm::EDIT | perm::ADMIN);
    assert_eq!(f.w.scripts_held(), None);
    f.w.hold_scripts().unwrap();
    assert_eq!(f.w.scripts_held(), Some(oid(LAMP)));
    for t in [commit(asset(), None, 1, 1), commit(asset(), None, 2, 1), first(3, 1), local(first(3, 1))] {
        assert_eq!(refused(&run(&mut f.w, &mut f.a, &t)), Reason::ScriptsHeld);
    }
    ok(&run(&mut f.w.clone(), &mut f.b, &remove(asset(), pe_world::GENESIS)));
    let tag = f.w.snapshot(Frame(1)).row_tag_of(oid(LAMP), ids::SCRIPTS_HELD).unwrap();
    let off =
        tx(vec![Op::RemoveRow { id: Target::Existing(oid(LAMP)), component: ids::SCRIPTS_HELD, instance: 0, tag }]);
    assert_eq!(refused(&run(&mut f.w, &mut f.b, &off)), Reason::NoPermission);
    ok(&run(&mut f.w, &mut f.a, &off));
    let on = tx(vec![set(LAMP, ids::SCRIPTS_HELD, vec![0; 4])]);
    assert_eq!(refused(&run(&mut f.w, &mut f.b, &on)), Reason::NoPermission);
    assert_eq!(refused(&run(&mut f.w, &mut f.a, &on)), Reason::Invalid { field: None });
    ok(&run(&mut f.w, &mut f.a, &commit(asset(), None, 1, 1)));
}

/// A new script is put on an object in the same edit that adds it, and its data can be changed while the others build
/// it. It keeps all of that when it starts.
#[test]
fn a_first_version_goes_on_objects_in_the_edit_that_adds_it() {
    let mut f = fx();
    let mut t = first(1, 1);
    t.ops.extend([set(LAMP, tag(1), vec![]), set(LAMP, blink(1).id(), f32s(&[2.0, 0.5]))]);
    let commit_only = first(1, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    let idle = f.w.idle_scripts()[&asset()].clone();
    assert_eq!((idle.v(), idle.ran, idle.kind), (v_of(1), None, Kind::Shared));
    assert_eq!(IdleScript::from_bytes(&idle.to_bytes()), Some(idle));
    assert!(f.w.modules().is_empty(), "nothing runs yet");
    ok(&run(&mut f.w, &mut f.b, &tx(vec![set(LAMP, blink(1).id(), f32s(&[3.0, 0.5]))])));
    ok(&run(&mut f.w, &mut f.b, &attest_of(&commit_only)));
    let end = f.w.end_frame(Frame(1));
    assert_eq!(end.activated.iter().map(|a| a.2.clone()).collect::<Vec<_>>(), [None], "no row moves");
    assert!(f.w.idle_scripts().is_empty());
    assert_eq!((row(&f.w, tag(1)), row(&f.w, blink(1).id())), (Some(vec![]), Some(f32s(&[3.0, 0.5]))));
    f.w.verify_tree_cache(DomainId(1)).unwrap();
}

/// The components of a new version of a running script take no edit while it waits: only the running version's do.
#[test]
fn a_waiting_new_version_takes_no_edit() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    ok(&run(&mut f.w, &mut f.a, &commit(asset(), Some(base), 2, 1)));
    let r = run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, blink(2).id(), f32s(&[1.0, 1.0, 1.0]))]));
    match refused(&r) {
        Reason::Stale { current, .. } => assert_eq!(current, base),
        r => panic!("{r:?}"),
    }
}

/// A first version that fails leaves nothing behind if no object has its data. If one has, the entry stays, and the next
/// source committed to the asset moves that data over.
#[test]
fn a_failed_first_version_stays_only_with_data_on_an_object() {
    for used in [false, true] {
        let mut f = fx();
        let t = with_modes(first(2, 1), 2, &[(1, latest())]);
        ok(&run(&mut f.w, &mut f.a, &t));
        if used {
            ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, blink(2).id(), f32s(&[2.0, 0.5, 1.0]))])));
        }
        ok(&run(&mut f.w, &mut f.b, &failed_of(&t, BuildFailure::Compile)));
        assert_eq!(f.w.end_frame(Frame(1)).voided.len(), 1);
        assert_eq!(f.w.idle_scripts().contains_key(&asset()), used);
        assert_eq!(f.w.per_player().modes.len(), usize::from(used), "the modes it declared go with it");
        let again = stamped(commit(asset(), None, 1, 1), 2);
        ok(&run_at(&mut f.w, &mut f.a, &again, 2));
        ok(&run_at(&mut f.w, &mut f.b, &attest_of(&again), 2));
        let end = f.w.end_frame(Frame(2));
        assert_eq!(end.activated.len(), 1, "{end:?}");
        assert_eq!(end.activated[0].2.is_some(), used);
        assert_eq!(row(&f.w, blink(1).id()), used.then(|| f32s(&[2.0, 0.5])));
        assert_eq!(row(&f.w, blink(2).id()), None);
        assert!(f.w.idle_scripts().is_empty());
        f.w.verify_tree_cache(DomainId(1)).unwrap();
    }
}

/// A saved script that starts again from the same source goes on as it was: its data stays, however much there is, and
/// neither its age nor when it changed moves. The limit on moved rows is for a source that changed.
#[test]
fn a_saved_script_starts_again_as_it_was_whatever_its_size() {
    let mut f = reopened();
    let copies = MAX_REKEY_ROWS / 2;
    let copy = |new| Op::Copy {
        source: Target::Existing(oid(LAMP)),
        new,
        parent: Target::Root,
        index: None,
        size: 1,
        of: pe_world::edit::copied_mark(&[oid(LAMP)]),
    };
    for first in (0..copies).step_by(4_096) {
        ok(&run(&mut f.w, &mut f.a, &tx((first..copies.min(first + 4_096)).map(|k| copy(k - first)).collect())));
    }
    let rows = f.w.store().rows(tag(1)).count() + f.w.store().rows(blink(1).id()).count();
    assert!(rows > MAX_REKEY_ROWS as usize, "{rows}");
    let mut other = f.w.clone();
    let start = |w: &mut World, a: &mut EntryBuilder, src| run(w, a, &commit(asset(), None, src, 1));
    assert_eq!(refused(&start(&mut other, &mut f.b.clone(), 2)), Reason::TooLarge { limit: MAX_REKEY_ROWS });
    ok(&start(&mut f.w, &mut f.a, 1));
    ok(&run(&mut f.w, &mut f.b, &attest_of(&commit(asset(), None, 1, 1))));
    let end = f.w.end_frame(Frame(1));
    assert_eq!(end.activated.iter().map(|a| a.2.clone()).collect::<Vec<_>>(), [None]);
    let m = &f.w.modules()[&asset()];
    assert_eq!((m.born, m.changed, m.activate_at), (7, 9, Frame(2)));
    assert_eq!(row(&f.w, blink(1).id()), Some(f32s(&[2.0, 0.5])));
    assert!(f.w.idle_scripts().is_empty());
}

/// Another source committed under a saved script's id before it was built here takes its data over, under the rules for a
/// running script: it can't leave the data behind, nor lose what someone else protects.
#[test]
fn another_source_takes_a_saved_scripts_data_over() {
    let mut f = reopened();
    let mut held = f.w.clone();
    let kb = TestKeys::new(1, 3).key(1);
    held.set_claim(oid(LAMP), Claim { hand: oid(HAND), member: kb, since: Frame(0), until: Frame(1_000) }).unwrap();
    let r = run(&mut held, &mut f.a.clone(), &commit(asset(), None, 4, 1));
    assert!(matches!(refused(&r), Reason::RekeyBlocked { .. }), "{:?}", r.0);
    let (r, end) = land(&mut f, false, &commit(asset(), None, 2, 1));
    ok(&r);
    assert_eq!((rekeyed(&end).rows, rekeyed(&end).losses.len()), (2, 0));
    assert_eq!((row(&f.w, blink(1).id()), row(&f.w, blink(2).id())), (None, Some(f32s(&[2.0, 0.5, 0.0]))));
    let m = &f.w.modules()[&asset()];
    assert_eq!((m.born, m.changed), (7, 1_002), "its place stays, and it changed in this session's second step");
}

/// A saved script stays when its build fails here, with or without data, and the same source can be tried again.
#[test]
fn a_saved_script_outlives_a_failed_build() {
    let mut f = reopened();
    ok(&run(&mut f.w, &mut f.a, &tx(vec![Op::Delete { id: Target::Existing(oid(LAMP)) }])));
    let t = commit(asset(), None, 1, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    ok(&run(&mut f.w, &mut f.b, &failed_of(&t, BuildFailure::Compile)));
    assert_eq!(f.w.end_frame(Frame(1)).voided.len(), 1);
    assert_eq!(f.w.idle_scripts()[&asset()].ran, Some(Ran { born: 7, changed: 9 }));
    ok(&run_at(&mut f.w, &mut f.b, &stamped(t, 2), 2));
}

/// A saved script the world has already, one past the limit on scripts, and components that don't follow from the source
/// are refused, and nothing changes.
#[test]
fn a_bad_saved_script_is_refused() {
    let mut f = reopened();
    let source = f.w.blobs().put(&archive(2));
    let root = f.w.root();
    let (own, other) = ([tag_desc(&v_of(2)), blink(2)], [tag_desc(&v_of(2)), blink(1)]);
    assert!(f.w.add_idle_script(asset(), source, Kind::Shared, &own, &[], None, Author::LOGIC).is_err());
    assert!(f.w.add_idle_script([5; 32], source, Kind::Shared, &other, &[], None, Author::LOGIC).is_err());
    assert_eq!(f.w.root(), root);
    f.w.add_idle_script([5; 32], source, Kind::Local, &own, &[], None, Author::LOGIC).unwrap();
    assert_eq!(f.w.idle_scripts()[&[5; 32]].kind, Kind::Local);
    let mut full = with_scripts(MAX_SCRIPTS);
    let source = full.w.blobs().put(&archive(2));
    assert_eq!(full.w.add_idle_script([5; 32], source, Kind::Shared, &own, &[], None, Author::LOGIC), Err(FULL));
}

/// A joiner has the entry too, with the source, so it can build the script itself.
#[test]
fn a_joiner_gets_the_idle_scripts() {
    let f = reopened();
    let got = joined(&f.w);
    assert_eq!(got.idle_scripts(), f.w.idle_scripts());
    assert_eq!(got.root(), f.w.root());
    assert_eq!(got.idle_scripts().len(), 1);
}

/// A commit whose source archive is over the cap or not canonical is refused, and the old version keeps running
/// (logic.md 4.1a; @coordinator-opus): the size first, from the length, then the form.
#[test]
fn a_commit_with_a_bad_source_is_refused_and_the_old_version_stays() {
    let mut f = fx();
    with_v1(&mut f);
    let before = (f.w.root(), f.w.modules()[&asset()].clone());
    let base = Some(f.w.modules()[&asset()].version);
    let with = |archive: Vec<u8>| {
        let mut t = commit(asset(), base, 2, 1);
        let src = Bytes::from(archive);
        t.ops[1] = Op::commit_script(
            AssetTarget::Existing(asset()),
            base,
            src,
            Hash([1; 32]),
            Hash([2; 32]),
            Hash([3; 32]),
            1,
        );
        t
    };
    let raw = |files: &[(&[u8], &[u8])]| {
        let mut out = b"pe.src.v0".to_vec();
        for (p, b) in files {
            for part in [*p, *b] {
                out.extend_from_slice(&(part.len() as u32).to_le_bytes());
                out.extend_from_slice(part);
            }
        }
        out
    };
    let cap = pe_world::script::MAX_SOURCE_BYTES;
    let over = raw(&[(b"src/lib.rs", "/".repeat(cap as usize - 26).as_bytes())]);
    assert_eq!(refused(&run(&mut f.w, &mut f.a, &with(over))), Reason::TooLarge { limit: cap });
    // Over the cap and malformed besides: the size is checked first.
    let over_bad = raw(&[(b"src/A.rs", "/".repeat(cap as usize).as_bytes())]);
    assert_eq!(refused(&run(&mut f.w, &mut f.a, &with(over_bad))), Reason::TooLarge { limit: cap });
    // A case-collision pair, and an archive with no lib.rs.
    let pair = raw(&[(b"src/A.rs", b""), (b"src/a.rs", b""), (b"src/lib.rs", b"")]);
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &with(pair))), Reason::Invalid { .. }));
    let no_lib = raw(&[(b"src/a.rs", b"")]);
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &with(no_lib))), Reason::Invalid { .. }));
    assert_eq!((f.w.root(), f.w.modules()[&asset()].clone()), before, "nothing changed");
    assert_eq!(row(&f.w, blink(1).id()), Some(f32s(&[2.0, 0.5])), "version 1's rows stay");
    // The same commit with its canonical source applies, and the machine keeps the source.
    ok(&land(&mut f, false, &commit(asset(), base, 2, 1)).0);
    let m = &f.w.modules()[&asset()];
    assert_eq!(m.v(), v_of(2));
    assert_eq!(f.w.blobs().get(&m.source).as_deref(), Some(&archive(2)[..]));
}

/// Machine B, with its own blob store, applies machine A's signed commit: B's store then holds the source, so B can
/// build the version (5.3; @coordinator-opus). A refused commit stores nothing.
#[test]
fn another_machine_holds_the_source_after_applying_the_commit() {
    // Two machines: each fx() builds the same world on its own, empty store.
    let mut a_keys = fx().a;
    let mut b_world = fx().w;
    let t = first(1, 1);
    let e: SignedEntry = a_keys.next(Class::Edit, Frame(1), Bytes::from(t.encode()));
    let src = BlobRef::of(&archive(1));
    assert_eq!(b_world.blobs().get(&src), None);
    assert!(matches!(b_world.apply_edit(Frame(1), &e).0, Outcome::Applied { .. }));
    assert_eq!(b_world.blobs().get(&src).as_deref(), Some(&archive(1)[..]));
    // A refused commit (another while one is pending) leaves B's store without its source.
    let again = commit(asset(), None, 2, 1);
    let e2: SignedEntry = a_keys.next(Class::Edit, Frame(1), Bytes::from(again.encode()));
    assert!(matches!(b_world.apply_edit(Frame(1), &e2).0, Outcome::Refused { .. }));
    assert_eq!(b_world.blobs().get(&BlobRef::of(&archive(2))), None);
}

/// The deadline's length and the quorum (logic.md 6.2a; agreement.md), pinned.
#[test]
fn the_attestation_window_and_quorum_are_pinned() {
    assert_eq!(attest_window(1_213, 60), 2_786, "the lamp: 2 x 23.213 s at 60 Hz, rounded up");
    assert_eq!(attest_window(262_144, 60), 34_098, "the cap: 2 x 284.144 s");
    assert_eq!(attest_window(0, 90), 3_960, "2 x 22 s at 90 Hz");
    let q: Vec<usize> = (1..=7).map(quorum).collect();
    assert_eq!(q, vec![1, 2, 2, 3, 4, 4, 5]);
}

/// A commit is pending until a quorum of the voters at its frame attests it (logic.md 6.2a): the author's own
/// counts; a wrong module, a non-voter's, a second one and one for another version do not; the second voter's
/// activates it at the end of that frame, and it runs from the next.
#[test]
fn a_commit_is_pending_until_a_quorum_attests_it() {
    let mut f = fx();
    let before = f.w.root();
    let t = first(1, 1);
    let r = run(&mut f.w, &mut f.a, &t);
    ok(&r);
    assert!(f.w.modules().is_empty(), "nothing runs yet");
    let p = f.w.pending()[&asset()].clone();
    let (ka, kb) = (pe_seams::test_util::TestKeys::new(1, 3).key(0), pe_seams::test_util::TestKeys::new(1, 3).key(1));
    assert_eq!(p.voters, {
        let mut v = vec![ka, kb];
        v.sort();
        v
    });
    assert_eq!(p.attested, vec![(ka, Frame(1))], "the commit is its author's attestation");
    assert_eq!((p.commit_frame, p.deadline), (Frame(1), Frame(1 + attest_window(p.source.len, 60))));
    assert_ne!(f.w.root(), before, "the pending commit is in the root");
    // A second commit while one is pending: Stale, the pending one the winner.
    match refused(&run(&mut f.w, &mut f.b, &commit(asset(), None, 2, 1))) {
        Reason::Stale { winner, .. } => assert_eq!(winner, p.version.entry),
        r => panic!("{r:?}"),
    }
    // One attestation of two: no quorum at the frame's end.
    assert_eq!(f.w.end_frame(Frame(1)), FrameEnd::default());
    // Not counted: another module, another version, a non-voter's, an attestation alongside another op.
    let mut wrong = attest_of(&t);
    if let Op::AttestBuild { module, .. } = &mut wrong.ops[0] {
        *module = Hash([7; 32]);
    }
    assert!(matches!(refused(&run_at(&mut f.w, &mut f.b, &wrong, 2)), Reason::Invalid { .. }));
    let mut other_v = attest_of(&t);
    if let Op::AttestBuild { version, .. } = &mut other_v.ops[0] {
        *version = v_of(2);
    }
    assert!(matches!(refused(&run_at(&mut f.w, &mut f.b, &other_v, 2)), Reason::Stale { .. }));
    let keys = pe_seams::test_util::TestKeys::new(1, 3);
    let mut outsider = EntryBuilder::new(&keys, 2);
    assert!(matches!(refused(&run_at(&mut f.w, &mut outsider, &attest_of(&t), 2)), Reason::Invalid { .. }));
    let mut two = attest_of(&t);
    two.ops.push(Op::Delete { id: Target::Existing(oid(LAMP)) });
    assert!(matches!(refused(&run_at(&mut f.w, &mut f.b, &two, 2)), Reason::Invalid { .. }));
    assert!(matches!(refused(&run_at(&mut f.w, &mut f.a, &attest_of(&t), 2)), Reason::Invalid { .. }), "a's twice");
    // b's completes the quorum, stamped 2: the commit activates at the end of frame 2 and runs from 3.
    ok(&run_at(&mut f.w, &mut f.b, &attest_of(&t), 2));
    assert!(f.w.modules().is_empty(), "not before the frame's end");
    assert_eq!(f.w.end_frame(Frame(2)).activated, vec![(asset(), p.version, None)]);
    f.w.verify_tree_cache(DomainId(1)).unwrap();
    assert!(f.w.pending().is_empty());
    let m = &f.w.modules()[&asset()];
    assert_eq!((m.version, m.v(), m.activate_at), (p.version, v_of(1), Frame(3)));
    // After activation an attestation is Stale.
    assert!(matches!(refused(&run_at(&mut f.w, &mut f.b, &attest_of(&t), 3)), Reason::Stale { .. }));
}

/// `AttestBuild` needs no `EDIT`: only a place among the voters at the commit's frame (logic.md 6.2a).
#[test]
fn a_voter_without_edit_attests() {
    let mut f = fx();
    let keys = pe_seams::test_util::TestKeys::new(1, 3);
    f.w.set_member(keys.key(1), perm::AGENT);
    let t = first(1, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    ok(&run(&mut f.w, &mut f.b, &attest_of(&t)));
    assert_eq!(f.w.end_frame(Frame(1)).activated.len(), 1);
}

/// No quorum by the deadline: the commit is voided at `end_frame(D)`, the old version stays, the void is recorded,
/// and the asset may commit again. A quorum completed at `D` itself activates instead (activation is tested first).
#[test]
fn an_unattested_commit_is_voided_at_its_deadline_unless_the_quorum_completes_then() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 2, 1);
    let mut g = f.w.clone();
    ok(&run(&mut f.w, &mut f.a, &t));
    let d = f.w.pending()[&asset()].deadline;
    assert_eq!(f.w.end_frame(Frame(d.0 - 1)), FrameEnd::default());
    let root = f.w.root();
    let pv = f.w.pending()[&asset()].version;
    assert_eq!(f.w.end_frame(d).voided, vec![void(pv, VoidKind::Unattested, None, vec![])]);
    assert_ne!(f.w.root(), root, "the void is recorded in the root");
    assert_eq!(f.w.pending()[&asset()].void, Some((d, VoidKind::Unattested)));
    assert_eq!(f.w.modules()[&asset()].version, base, "the old version stays");
    assert_eq!(row(&f.w, blink(1).id()), Some(f32s(&[2.0, 0.5])), "nothing re-keyed");
    assert!(matches!(refused(&run_at(&mut f.w, &mut f.b, &attest_of(&t), d.0 + 1)), Reason::Stale { .. }));
    // The asset may commit again after a void.
    let mut again = commit(asset(), Some(base), 2, 1);
    if let Some(Op::CommitScript { activate_at, .. }) = again.ops.last_mut() {
        *activate_at = d.0 + 1;
    }
    ok(&run_at(&mut f.w, &mut f.a, &again, d.0 + 1));
    assert_eq!(f.w.pending()[&asset()].void, None);
    // In a copy, b's attestation stamped at D completes the quorum there: it activates.
    let mut a2 = EntryBuilder::new(&pe_seams::test_util::TestKeys::new(1, 3), 0);
    let mut b2 = EntryBuilder::new(&pe_seams::test_util::TestKeys::new(1, 3), 1);
    ok(&run(&mut g, &mut a2, &t));
    ok(&run_at(&mut g, &mut b2, &attest_of(&t), d.0));
    let end = g.end_frame(d);
    assert!(end.voided.is_empty() && end.activated.len() == 1, "{end:?}");
    g.verify_tree_cache(DomainId(1)).expect("the tree cache stays true after an activation's re-key");
}

/// The re-key is judged again at `F` (logic.md 6.2a): an object the committer may not edit, held by another member
/// since the commit, voids it there; nothing moves and the old version stays.
#[test]
fn a_rekey_blocked_by_the_time_of_activation_voids_the_commit() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 3, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    let kb = pe_seams::test_util::TestKeys::new(1, 3).key(1);
    f.w.set_claim(oid(LAMP), Claim { hand: oid(HAND), member: kb, since: Frame(1), until: Frame(1000) }).unwrap();
    ok(&run(&mut f.w, &mut f.b, &attest_of(&t)));
    let pv = f.w.pending()[&asset()].version;
    let blocked = Some(Blocked { objects: vec![oid(LAMP)], more: 0 });
    assert_eq!(f.w.end_frame(Frame(1)).voided, vec![void(pv, VoidKind::RekeyBlockedAtActivation, blocked, vec![])]);
    assert_eq!(f.w.modules()[&asset()].version, base);
    assert_eq!(row(&f.w, blink(1).id()), Some(f32s(&[2.0, 0.5])), "nothing re-keyed");
}

/// An author who loses a right between the commit and `F` that it took, any one of the three: the commit is voided at
/// `F`, the old version stays (@coordinator-opus). Other rights don't matter.
#[test]
fn an_author_revoked_before_activation_voids_the_commit() {
    for left in [perm::AGENT, perm::EDIT | perm::OTHERS, perm::EDIT | perm::SCRIPT, perm::SCRIPT | perm::OTHERS] {
        revoked_to(left);
    }
    // Neither a new script nor a new version of one's own takes a right to change what others made.
    for own in [false, true] {
        let mut f = fx();
        if own {
            with_v1(&mut f);
        }
        let base = f.w.modules().get(&asset()).map(|m| m.version);
        let t = base.map_or_else(|| first(2, 1), |v| commit(asset(), Some(v), 2, 1));
        ok(&run(&mut f.w, &mut f.a, &t));
        f.w.set_member(pe_seams::test_util::TestKeys::new(1, 3).key(0), perm::EDIT | perm::SCRIPT);
        ok(&run(&mut f.w, &mut f.b, &attest_of(&t)));
        let end = f.w.end_frame(Frame(1));
        assert!(end.voided.is_empty() && end.activated.len() == 1, "own {own}: {end:?}");
    }

    // One that never ran but left data on an object is there, and whose it is stays: B's version
    // takes it over from A.
    let mut f = fx();
    let t = first(2, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, blink(2).id(), f32s(&[2.0, 0.5, 1.0]))])));
    ok(&run(&mut f.w, &mut f.b, &failed_of(&t, BuildFailure::Compile)));
    assert_eq!(f.w.end_frame(Frame(1)).voided.len(), 1);
    let again = stamped(commit(asset(), None, 1, 1), 2);
    ok(&run_at(&mut f.w, &mut f.b, &again, 2));
    f.w.set_member(pe_seams::test_util::TestKeys::new(1, 3).key(1), perm::EDIT | perm::SCRIPT);
    ok(&run_at(&mut f.w, &mut f.a, &attest_of(&again), 2));
    let pv = f.w.pending()[&asset()].version;
    assert_eq!(f.w.end_frame(Frame(2)).voided, vec![void(pv, VoidKind::AuthorRevokedAtActivation, None, vec![])]);
    assert_eq!(row(&f.w, blink(2).id()), Some(f32s(&[2.0, 0.5, 1.0])), "its data stays as it was");
}

/// B's version of A's script, and B left with `left`.
fn revoked_to(left: u32) {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 2, 1);
    ok(&run(&mut f.w, &mut f.b, &t));
    let kb = pe_seams::test_util::TestKeys::new(1, 3).key(1);
    f.w.set_member(kb, left);
    ok(&run(&mut f.w, &mut f.a, &attest_of(&t)));
    let pv = f.w.pending()[&asset()].version;
    assert_eq!(f.w.end_frame(Frame(1)).voided, vec![void(pv, VoidKind::AuthorRevokedAtActivation, None, vec![])]);
    assert_eq!(f.w.modules()[&asset()].version, base);
    assert_eq!(row(&f.w, blink(1).id()), Some(f32s(&[2.0, 0.5])), "nothing re-keyed");
}

/// A blocked re-key names the first 16 blocking objects in id order, and how many more (7.9; S2 v1.6).
#[test]
fn a_blocked_rekey_names_the_first_16_objects_and_counts_the_rest() {
    let mut f = fx();
    with_v1(&mut f);
    let keys = pe_seams::test_util::TestKeys::new(1, 3);
    let kb = keys.key(1);
    let held: Vec<u128> = (400..418).rev().collect();
    for &id in &held {
        f.w.create(oid(id), None, keys.key(0), pe_world::GENESIS).unwrap();
        f.w.insert(oid(id), Transform::at(Pos::ORIGIN)).unwrap();
        ok(&run(&mut f.w, &mut f.a, &tx(vec![set(id, tag(1), vec![]), set(id, blink(1).id(), f32s(&[1.0, 0.5]))])));
        f.w.set_claim(oid(id), Claim { hand: oid(HAND), member: kb, since: Frame(0), until: Frame(1000) }).unwrap();
    }
    let base = f.w.modules()[&asset()].version;
    let mut want: Vec<ObjectId> = held.iter().map(|&id| oid(id)).collect();
    want.sort();
    match refused(&run(&mut f.w, &mut f.a, &commit(asset(), Some(base), 3, 1))) {
        Reason::RekeyBlocked { objects, more } => {
            assert_eq!(objects, want[..16].to_vec(), "the first 16, in id order");
            assert_eq!(more, 2);
        }
        r => panic!("{r:?}"),
    }
}

/// The modules table's value round-trips with a pending commit, attested and voided ones included.
#[test]
fn an_attestation_round_trips() {
    let t = attest_of(&first(1, 1));
    assert_eq!(Transaction::decode(&t.encode()), Some(t));
}

fn leave_entry() -> pe_core::EntryRef {
    pe_core::EntryRef(Hash([0x1e; 32]))
}

/// A commit pending across a 2 -> 1 leave (world-model.md 8; logic.md 6.2a): the leaver had not attested, so the
/// quorum of the voters at `c` (2 of 2) can't be reached; the shared void rule voids it at that frame's end, not at
/// `D`, and the old version stays.
#[test]
fn a_commit_pending_across_a_2_to_1_leave_is_voided_at_that_frames_end() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    ok(&run(&mut f.w, &mut f.a, &commit(asset(), Some(base), 2, 1)));
    let pv = f.w.pending()[&asset()].version;
    let kb = TestKeys::new(1, 3).key(1);
    f.w.leave(kb, leave_entry()).unwrap();
    assert_eq!(f.w.pending()[&asset()].void, None, "the shared rule voids it at the frame's end");
    assert_eq!(f.w.end_frame(Frame(1)).voided, vec![void(pv, VoidKind::QuorumUnreachable, None, vec![])]);
    assert_eq!(f.w.pending()[&asset()].void, Some((Frame(1), VoidKind::QuorumUnreachable)));
    assert_eq!(f.w.end_frame(Frame(2)), FrameEnd::default(), "nothing activates or voids again");
    assert_eq!(f.w.modules()[&asset()].version, base);
}

/// 3 -> 2 (quorum 2 of the 3 voters at `c`): an attestation the leaver gave before leaving still counts, and a
/// commit the remaining voters can still attest is left pending.
#[test]
fn across_a_3_to_2_leave_the_leavers_attestation_counts_and_a_reachable_quorum_stays_pending() {
    let keys = TestKeys::new(1, 3);
    let (kb, kc) = (keys.key(1), keys.key(2));
    assert_eq!(quorum(3), 2);
    // The leaver attested before leaving: the commit activates at the frame's end.
    let mut f = fx();
    f.w.set_member(kc, perm::EDITOR);
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 2, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    ok(&run(&mut f.w, &mut f.b, &attest_of(&t)));
    f.w.leave(kb, leave_entry()).unwrap();
    assert_eq!(f.w.end_frame(Frame(1)).activated.len(), 1);
    assert_ne!(f.w.modules()[&asset()].version, base);
    // The leaver had not attested, but C still can: pending until C attests, then it activates.
    let mut f = fx();
    f.w.set_member(kc, perm::EDITOR);
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 2, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    f.w.leave(kb, leave_entry()).unwrap();
    assert_eq!(f.w.pending()[&asset()].void, None);
    let mut c = EntryBuilder::new(&keys, 2);
    ok(&run(&mut f.w, &mut c, &attest_of(&t)));
    assert_eq!(f.w.end_frame(Frame(1)).activated.len(), 1);
}

/// A failure's evidence must agree with itself (7.9; @chunks-reviewer's L1): a module exactly for a `Mismatch`, and
/// never the registered `author_module` it failed to match.
#[test]
fn a_failures_module_is_present_exactly_for_a_mismatch_and_is_not_the_authors() {
    let mut f = fx();
    let t = first(1, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    let with = |why: BuildFailure, module: Option<Hash>| {
        let mut x = failed_of(&t, why);
        if let Op::BuildFailed { reason, module: m, .. } = &mut x.ops[0] {
            (*reason, *m) = (why, module);
        }
        x
    };
    for bad in [
        with(BuildFailure::Compile, Some(Hash([9; 32]))),
        with(BuildFailure::Mismatch, None),
        with(BuildFailure::Mismatch, Some(Hash([3; 32]))),
    ] {
        assert!(matches!(refused(&run_at(&mut f.w, &mut f.b, &bad, 2)), Reason::Invalid { .. }), "{bad:?}");
    }
    assert!(f.w.pending()[&asset()].failed.is_empty());
    ok(&run_at(&mut f.w, &mut f.b, &with(BuildFailure::Mismatch, Some(Hash([9; 32]))), 2));
}

/// `BuildFailed` round-trips, with and without the module a `Mismatch` built, and an unknown reason does not decode.
#[test]
fn a_build_failure_round_trips() {
    let t = first(1, 1);
    let all =
        [BuildFailure::Compile, BuildFailure::Refused, BuildFailure::Cap, BuildFailure::Mismatch, BuildFailure::Local];
    for why in all {
        let f = failed_of(&t, why);
        assert_eq!(Transaction::decode(&f.encode()), Some(f));
    }
    // The reason byte is where a Compile and a Refused encoding differ.
    let mut bytes = failed_of(&t, BuildFailure::Compile).encode();
    let other = failed_of(&t, BuildFailure::Refused).encode();
    let diff: Vec<usize> = (0..bytes.len()).filter(|&i| bytes[i] != other[i]).collect();
    assert_eq!(diff.len(), 1);
    bytes[diff[0]] = 6;
    assert_eq!(Transaction::decode(&bytes), None);
}

/// At n = 2 (quorum 2), the other member's `BuildFailed` makes the quorum unreachable: the shared void rule voids the
/// commit at that frame's end, naming who could not build it and why (Q1 (c)), the old version stays, and nothing
/// counts on the void afterwards (logic.md 6.2a).
#[test]
fn a_failed_build_at_n_2_voids_the_commit_at_that_frames_end_naming_who_and_why() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 2, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    let pv = f.w.pending()[&asset()].version;
    let kb = TestKeys::new(1, 3).key(1);
    let before = f.w.root();
    ok(&run(&mut f.w, &mut f.b, &failed_of(&t, BuildFailure::Compile)));
    assert_eq!(f.w.pending()[&asset()].failed, vec![(kb, Frame(1), BuildFailure::Compile)]);
    assert_ne!(f.w.root(), before, "a counted failure is in the root");
    assert_eq!(
        f.w.end_frame(Frame(1)).voided,
        vec![void(pv, VoidKind::QuorumUnreachable, None, vec![(kb, BuildFailure::Compile)])]
    );
    let p = &f.w.pending()[&asset()];
    assert_eq!(
        (p.void, p.failures()),
        (Some((Frame(1), VoidKind::QuorumUnreachable)), vec![(kb, BuildFailure::Compile)])
    );
    assert_eq!(f.w.modules()[&asset()].version, base);
    f.w.verify_tree_cache(DomainId(1)).unwrap();
    // Nothing changes a void: a later success or failure is Stale.
    assert!(matches!(refused(&run_at(&mut f.w, &mut f.b, &attest_of(&t), 2)), Reason::Stale { .. }));
    assert!(matches!(
        refused(&run_at(&mut f.w, &mut f.a, &failed_of(&t, BuildFailure::Local), 2)),
        Reason::Stale { .. }
    ));
    assert_eq!(f.w.end_frame(Frame(2)), FrameEnd::default());
}

/// n = 3 (quorum 2 of 3): a failure counts against the quorum but leaves it reachable; one per voter; a later success
/// by the same voter supersedes it while the commit is pending; a failure after a success is refused; a non-voter's,
/// another version's, and one beside another op are refused too.
#[test]
fn a_failure_is_one_per_voter_superseded_by_a_success_and_refused_after_one() {
    let keys = TestKeys::new(1, 3);
    let kc = keys.key(2);
    let mut f = fx();
    f.w.set_member(kc, perm::EDITOR);
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 2, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    let mut c = EntryBuilder::new(&keys, 2);
    ok(&run(&mut f.w, &mut f.b, &failed_of(&t, BuildFailure::Mismatch)));
    assert_eq!(f.w.end_frame(Frame(1)), FrameEnd::default(), "1 attested + C could = 2: still reachable");
    assert!(
        matches!(refused(&run_at(&mut f.w, &mut f.b, &failed_of(&t, BuildFailure::Local), 2)), Reason::Invalid { .. }),
        "a second"
    );
    let mut other_v = failed_of(&t, BuildFailure::Compile);
    if let Op::BuildFailed { version, .. } = &mut other_v.ops[0] {
        *version = v_of(3);
    }
    assert!(matches!(refused(&run_at(&mut f.w, &mut c, &other_v, 2)), Reason::Stale { .. }));
    let mut two = failed_of(&t, BuildFailure::Compile);
    two.ops.push(Op::Delete { id: Target::Existing(oid(LAMP)) });
    assert!(matches!(refused(&run_at(&mut f.w, &mut c, &two, 2)), Reason::Invalid { .. }));
    // A failure after the author's own attestation (the commit) is refused.
    assert!(matches!(
        refused(&run_at(&mut f.w, &mut f.a, &failed_of(&t, BuildFailure::Cap), 2)),
        Reason::Invalid { .. }
    ));
    // B's clean rebuild succeeds: its success supersedes its failure, and the quorum completes.
    ok(&run_at(&mut f.w, &mut f.b, &attest_of(&t), 2));
    assert!(f.w.pending()[&asset()].failed.is_empty());
    // C's failure after B's success counts, but can't stop the quorum B completed.
    ok(&run_at(&mut f.w, &mut c, &failed_of(&t, BuildFailure::Refused), 2));
    assert_eq!(f.w.pending()[&asset()].failed, vec![(kc, Frame(2), BuildFailure::Refused)]);
    let end = f.w.end_frame(Frame(2));
    assert!(end.voided.is_empty() && end.activated.len() == 1, "{end:?}");
    // A non-voter: a member admitted after `c` is not among its voters.
    let mut g = fx();
    with_v1(&mut g);
    let base = g.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 2, 1);
    ok(&run(&mut g.w, &mut g.a, &t));
    g.w.set_member(kc, perm::EDITOR);
    let mut c = EntryBuilder::new(&keys, 2);
    assert!(matches!(
        refused(&run_at(&mut g.w, &mut c, &failed_of(&t, BuildFailure::Compile), 2)),
        Reason::Invalid { .. }
    ));
}

/// A world of `n` members where only what is near somebody runs. Those of `there` are there since frame 1.
fn some_there(n: u32, there: &[usize]) -> World {
    let keys = TestKeys::new(1, n);
    let mut w = fx().w;
    for k in keys.sorted_keys() {
        w.set_member(k, perm::EDITOR);
    }
    let stand: Vec<_> = there.iter().map(|i| (keys.key(*i), Pos::ORIGIN)).collect();
    stand_at(&mut w, 2, &stand, Frame(1));
    w
}

/// Whether the first member's new version starts at the end of the frame in which it and each of `build` built it.
fn starts(w: &World, build: &[usize]) -> bool {
    let (mut w, keys, t) = (w.clone(), TestKeys::new(1, 6), stamped(first(1, 1), 5));
    ok(&run_at(&mut w, &mut EntryBuilder::new(&keys, 0), &t, 5));
    for i in build {
        ok(&run_at(&mut w, &mut EntryBuilder::new(&keys, *i), &attest_of(&t), 5));
    }
    w.end_frame(Frame(5)).activated.len() == 1
}

/// (@engine-architect) Four are on the list. The third's game has crashed, and the fourth was let in and never got in. The first
/// two start a new version all the same: the fourth doesn't count. Somebody who has been there counts on, though no time runs
/// because of them any more: they may be on the other side of a cut, and start a version there. In a world that runs whole for
/// everybody all count. Red with all members counted, and with only those counted because of whom time runs.
#[test]
fn whoever_never_got_in_doesnt_count_for_a_new_version() {
    let keys = TestKeys::new(1, 4);
    let mut w = some_there(4, &[0, 1, 2]);
    w.end_presence(keys.key(2));
    assert!(starts(&w, &[1]), "two of the three who have been here");
    let mut w = some_there(4, &[0, 1, 2, 3]);
    assert!(!starts(&w, &[1]), "the fourth is here");
    assert!(starts(&w, &[1, 3]), "and counts");
    for i in [2, 3] {
        w.end_presence(keys.key(i));
    }
    assert!(!starts(&w, &[1]), "both were here, and may only be cut off");
    let mut whole = fx().w;
    for k in keys.sorted_keys() {
        whole.set_member(k, perm::EDITOR);
    }
    assert!(!starts(&whole, &[1]), "in a world that runs whole");
}

/// Somebody who isn't counted for a version comes in while it waits, and says that they have built it. That is refused and
/// changes nothing: the version starts once one more of those counted has built it, and then it is theirs as well.
#[test]
fn whoever_comes_in_while_a_version_waits_doesnt_count_for_it() {
    let keys = TestKeys::new(1, 4);
    let by = |i| EntryBuilder::new(&keys, i);
    let (mut w, t) = (some_there(4, &[0, 1, 2]), stamped(first(1, 1), 5));
    ok(&run_at(&mut w, &mut by(0), &t, 5));
    stand_at(&mut w, 2, &[(keys.key(3), Pos::ORIGIN)], Frame(6));
    let before = w.pending()[&asset()].clone();
    assert!(matches!(refused(&run_at(&mut w, &mut by(3), &attest_of(&t), 7)), Reason::Invalid { .. }));
    assert_eq!(w.pending()[&asset()], before);
    assert!(w.end_frame(Frame(7)).activated.is_empty());
    ok(&run_at(&mut w, &mut by(1), &attest_of(&t), 8));
    assert_eq!(w.end_frame(Frame(8)).activated.len(), 1);
    assert_eq!(w.modules()[&asset()].activate_at, Frame(9));
}

/// The first one lets others in and is cut off at once, so for them the others aren't there yet. On the other side they are, and
/// are enough to start a version of their own. So the first one alone can't. With only one other they can: that one alone
/// couldn't. Red with everybody left out who hasn't been there.
#[test]
fn whoever_is_cut_off_from_newcomers_starts_no_version_alone() {
    for n in 3..=6 {
        assert!(!starts(&some_there(n, &[0]), &[]), "{n} on the list");
    }
    assert!(starts(&some_there(3, &[0, 1, 2]), &[1]), "two of three who are here do");
    assert!(starts(&some_there(2, &[0]), &[]));
}

/// A failure for the asset's current version is a record only (logic.md 6.2 step 3): the log's statement that this
/// member split off, which changes nothing in the world; a non-member's is refused.
#[test]
fn a_failure_for_the_active_version_is_a_record_only() {
    let mut f = fx();
    with_v1(&mut f);
    let active = first(1, 1);
    let root = f.w.root();
    ok(&run_at(&mut f.w, &mut f.b, &failed_of(&active, BuildFailure::Compile), 2));
    assert_eq!(f.w.root(), root, "nothing changes");
    assert!(f.w.pending().is_empty());
    let keys = TestKeys::new(1, 3);
    let mut outsider = EntryBuilder::new(&keys, 2);
    assert!(matches!(
        refused(&run_at(&mut f.w, &mut outsider, &failed_of(&active, BuildFailure::Compile), 2)),
        Reason::Invalid { .. }
    ));
    // A version the asset never had is Stale.
    assert!(matches!(
        refused(&run_at(&mut f.w, &mut f.b, &failed_of(&first(5, 1), BuildFailure::Compile), 2)),
        Reason::Stale { .. }
    ));
}

/// `set_activation` stamps every commit's `activate_at`, so a commit built with 0 applies at the frame it is set to
/// and is refused at any other (7.9; @engine-architect).
#[test]
fn set_activation_stamps_the_commits_frame() {
    let mut f = fx();
    let mut t = first(1, 1);
    let Some(Op::CommitScript { activate_at, .. }) = t.ops.last_mut() else { panic!("no commit") };
    *activate_at = 0;
    assert!(matches!(refused(&run_at(&mut f.w, &mut f.a, &t, 7)), Reason::Invalid { .. }), "0 is not frame 7");
    t.set_activation(Frame(7));
    assert!(matches!(t.ops.last(), Some(Op::CommitScript { activate_at: 7, .. })));
    assert!(matches!(t.ops.first(), Some(Op::Register { .. })), "other ops untouched");
    ok(&run_at(&mut f.w, &mut f.a, &t, 7));
}

/// The author's prediction (logic.md 6.2a (i)): `activate_for_prediction` right after `end_frame(c)` gives exactly
/// the world a quorum completed at `c` gives, re-key included; with nothing pending it is `None`.
#[test]
fn a_prediction_equals_the_activation_a_quorum_at_the_same_frame_gives() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 2, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    let mut real = f.w.clone();
    // The author's replica: no quorum at the frame's end, then the prediction.
    assert_eq!(f.w.end_frame(Frame(1)), FrameEnd::default());
    let predicted = f.w.activate_for_prediction(asset(), Frame(1)).expect("pending").expect("activates");
    // The real history: B attests at 1, and the frame's end activates.
    ok(&run(&mut real, &mut f.b, &attest_of(&t)));
    let end = real.end_frame(Frame(1));
    assert_eq!(end.activated.len(), 1);
    assert!(predicted.is_some(), "v1 -> v2 re-keys");
    assert_eq!(predicted, end.activated[0].2.clone());
    assert!(f.w.pending().is_empty());
    assert_eq!(f.w.modules(), real.modules());
    assert_eq!(row(&f.w, blink(2).id()), row(&real, blink(2).id()), "the same re-key");
    assert_eq!(f.w.store().get_raw(blink(1).id(), oid(LAMP)), None);
    f.w.verify_tree_cache(DomainId(1)).unwrap();
    assert_eq!(f.w.activate_for_prediction(asset(), Frame(2)), None, "nothing pending");
}

/// What lay there before a new version started and goes in only after it goes on under that version, just as its start would have moved it: rows, what is off, single players' values and what a deleted
/// thing brings back. An answer about a far place is like that, and so is an older copy that wakes. Red without `follow_versions`: it stays under the version that no longer runs, and is dead for good.
#[test]
fn what_is_from_before_a_version_started_goes_on_under_it() {
    use pe_world::Input;
    use pe_world::per_player::{Mode, ModeRow, Selector};
    const GONE: u128 = 102;
    const PLAIN: u128 = 103;
    let mut f = fx();
    for n in [GONE, PLAIN] {
        f.w.create(oid(n), None, TestKeys::new(1, 3).key(0), pe_world::GENESIS).unwrap();
        f.w.insert(oid(n), Transform::at(Pos::ORIGIN)).unwrap();
    }
    with_v1(&mut f);
    let off = Active::default().listing([ids::LIGHT, blink(1).id()]).unwrap();
    let mode = Some(ModeRow { mode: Mode::Decoupled, selector: Selector::Latest });
    let rows = vec![
        set(LAMP, ids::ACTIVE, bytemuck::bytes_of(&off).to_vec()),
        Op::SetFieldMode { id: Target::Existing(oid(LAMP)), component: blink(1).id(), field: 0, mode },
        set(GONE, tag(1), vec![]),
        set(GONE, blink(1).id(), f32s(&[4.0, 0.25])),
    ];
    ok(&run(&mut f.w, &mut f.a, &tx(rows)));
    let says =
        Input::Publish { object: oid(LAMP), component: blink(1).id(), field: 0, value: 3.0f32.to_le_bytes().to_vec() };
    let e: SignedEntry = f.a.next(Class::Input, Frame(1), Bytes::from(says.encode()));
    assert!(matches!(f.w.apply_input(Frame(1), &e).0, Outcome::Applied { .. }));
    ok(&run(&mut f.w, &mut f.a, &tx(vec![Op::Delete { id: Target::Existing(oid(GONE)) }])));
    let base = f.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 2, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    ok(&run(&mut f.w, &mut f.b, &attest_of(&t)));
    let before = f.w.clone();
    assert_eq!(f.w.end_frame(Frame(1)).activated.len(), 1);
    let all: BTreeSet<ObjectId> = [LAMP, GONE, PLAIN].map(oid).into();
    let records = |w: &World| w.records_of(all.iter().copied());
    assert_ne!(records(&before), records(&f.w), "the start moved something");

    let mut late = f.w.clone();
    late.put_in(&before, &all).unwrap();
    assert_eq!(records(&late), records(&f.w));
    assert_eq!((row(&late, blink(1).id()), row(&late, blink(2).id())), (None, Some(f32s(&[2.0, 0.5, 0.0]))));
    late.verify_tree_cache(DomainId(1)).expect("the tree cache stays true");
    let woken = f.w.woken(&before, &all, Here::default(), f.w.frame(), &[]).expect("the same registry");
    assert_eq!(row(&woken.world, blink(2).id()), Some(f32s(&[2.0, 0.5, 0.0])), "an older copy that wakes");
    assert_eq!(row(&woken.world, blink(1).id()), None);

    // An earlier source is put back, and still waits for its votes: what comes under that one is its start's to move.
    let base = f.w.modules()[&asset()].version;
    let back = commit(asset(), Some(base), 1, 1);
    ok(&run(&mut f.w, &mut f.a, &back));
    f.w.put_in(&before, &all).unwrap();
    assert_eq!(records(&f.w), records(&before));
    ok(&run(&mut f.w, &mut f.b, &attest_of(&back)));
    assert_eq!(f.w.end_frame(Frame(1)).activated.len(), 1);
    assert_eq!((row(&f.w, blink(1).id()), row(&f.w, blink(2).id())), (Some(f32s(&[2.0, 0.5])), None));
}

/// Where the script has the same version for both, what goes in is as it was given, to the byte, also where another version ran before.
#[test]
fn what_is_of_the_version_that_runs_goes_in_as_it_is() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    ok(&land(&mut f, false, &commit(asset(), Some(base), 2, 1)).0);
    let mut theirs = f.w.clone();
    ok(&run(&mut theirs, &mut f.b, &tx(vec![set(LAMP, blink(2).id(), f32s(&[7.0, 0.5, 1.0]))])));
    let all: BTreeSet<ObjectId> = [LAMP, HAND].map(oid).into();
    let records = |w: &World| w.records_of(all.iter().copied());
    assert_ne!(records(&f.w), records(&theirs), "it tests nothing");
    f.w.put_in(&theirs, &all).unwrap();
    assert_eq!(records(&f.w), records(&theirs));
    f.w.verify_tree_cache(DomainId(1)).expect("the tree cache stays true");
}

/// A thing that somebody else than the script's author protects keeps what the new version would lose, under the old one, and its script rests. Anybody else's goes on, and so does one whose
/// protection is the author's own.
#[test]
fn what_somebody_protects_keeps_the_data_it_would_lose() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 3, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    ok(&run(&mut f.w, &mut f.b, &attest_of(&t)));
    let before = f.w.clone();
    assert_eq!(f.w.end_frame(Frame(1)).activated.len(), 1);
    let keys = TestKeys::new(1, 3);
    let on: BTreeSet<ObjectId> = [oid(LAMP)].into();
    for (owner, stays) in [(None, false), (Some(0), false), (Some(1), true)] {
        let (mut theirs, mut w) = (before.clone(), f.w.clone());
        if let Some(k) = owner {
            theirs.insert(oid(LAMP), pe_world::components::Protection { owner: keys.key(k) }).unwrap();
        }
        w.put_in(&theirs, &on).unwrap();
        let has = [1, 3].map(|src| [tag(src), blink(src).id()].map(|c| row(&w, c).is_some()));
        assert_eq!(has, [[stays; 2], [!stays; 2]], "{owner:?}");
        if stays {
            assert_eq!(w.records_of(on.iter().copied()), theirs.records_of(on.iter().copied()));
        }
    }
}

/// What somebody gives from two versions ago goes on under the one that runs, also from a copy that was never put right: it doesn't stay wrong, nor go round.
#[test]
fn what_is_two_versions_old_goes_on_under_the_one_that_runs() {
    let mut f = fx();
    with_v1(&mut f);
    let on: BTreeSet<ObjectId> = [oid(LAMP)].into();
    let first = f.w.records_of(on.iter().copied()).0;
    // Back and forth, and then to one that nobody had yet.
    for src in [2, 1, 2, 6] {
        let base = f.w.modules()[&asset()].version;
        ok(&land(&mut f, false, &commit(asset(), Some(base), src, 1)).0);
        let bytes: Vec<&[u8]> = first.iter().map(|r| &r[..]).collect();
        let wrong = f.w.from_records(Frame(1), &bytes, &[]).expect("it can be read");
        assert_eq!(row(&wrong, blink(1).id()), Some(f32s(&[2.0, 0.5])));
        let mut w = f.w.clone();
        w.put_in(&wrong, &on).unwrap();
        let has = |w: &World| [1, 2, 6].map(|v| (row(w, tag(v)).is_some(), row(w, blink(v).id())));
        assert_eq!(has(&w), has(&f.w), "version {src} runs");
        // And from there on.
        let mut next = f.w.clone();
        next.put_in(&w, &on).unwrap();
        assert_eq!(has(&next), has(&f.w), "version {src} runs");
    }
}

/// (@chunks-reviewer) Data can be left under a version that neither runs nor waits: it came while that one waited, and then that one was called off. A part of that world has it to the byte, since
/// whoever is given the part checks it against what is stated of the world. Whoever takes it in has it under the version that runs. Red with `follow_versions` in `World::part_of`.
#[test]
fn a_part_has_what_was_left_as_it_is() {
    let mut f = fx();
    with_v1(&mut f);
    let old = f.w.clone();
    let base = f.w.modules()[&asset()].version;
    ok(&land(&mut f, false, &commit(asset(), Some(base), 2, 1)).0);
    let base = Some(f.w.modules()[&asset()].version);
    let on: BTreeSet<ObjectId> = [oid(LAMP)].into();
    let records = old.records_of(on.iter().copied()).0;
    let bytes: Vec<&[u8]> = records.iter().map(|r| &r[..]).collect();
    let from_before = f.w.from_records(Frame(1), &bytes, &[]).expect("it can be read");
    // The first one is put back, and what is from before comes while that waits. Then somebody can't build it, and it is called off.
    let back = commit(asset(), base, 1, 1);
    ok(&run(&mut f.w, &mut f.a, &back));
    f.w.put_in(&from_before, &on).unwrap();
    ok(&run(&mut f.w, &mut f.b, &failed_of(&back, BuildFailure::Compile)));
    assert_eq!(f.w.end_frame(Frame(1)).voided.len(), 1, "it is called off");
    assert!(row(&f.w, blink(1).id()).is_some() && row(&f.w, blink(2).id()).is_none(), "it is left");
    assert_eq!(f.w.modules()[&asset()].v(), v_of(2), "the second one runs");
    let part = f.w.part(on.iter().copied()).unwrap();
    assert_eq!(part.records_of(on.iter().copied()), f.w.records_of(on.iter().copied()));
    assert!(part.same_object(&f.w, oid(LAMP)));
    let mut w = f.w.clone();
    w.put_in(&part, &on).unwrap();
    assert_eq!((row(&w, blink(1).id()), row(&w, blink(2).id())), (None, Some(f32s(&[2.0, 0.5, 0.0]))));
}

/// A script's very first version comes, or a new one of it, while something from before is on its way: whoever reads that knows types that the world it goes into doesn't have yet, or the other way round.
/// It goes in all the same, just as it was given. Data of a type that isn't known there is refused, and changes nothing. Red without `World::with_types_of`: every version refused what came late.
#[test]
fn what_was_read_after_a_version_came_goes_in_from_before_it() {
    let mut f = fx();
    let on: BTreeSet<ObjectId> = [oid(LAMP)].into();
    for src in [1, 2] {
        let before = f.w.clone();
        if src == 1 {
            with_v1(&mut f);
        } else {
            let base = f.w.modules()[&asset()].version;
            ok(&land(&mut f, false, &commit(asset(), Some(base), src, 1)).0);
        }
        let records = before.records_of(on.iter().copied()).0;
        let bytes: Vec<&[u8]> = records.iter().map(|r| &r[..]).collect();
        let read = f.w.from_records(Frame(1), &bytes, &[]).expect("it can be read");
        assert_ne!(
            read.store().registry().iter().count(),
            before.store().registry().iter().count(),
            "it tests nothing"
        );
        // Into the world of before, where the thing wasn't there.
        let mut w = before.clone();
        w.unload(on.iter().copied()).unwrap();
        assert!(!w.store().exists(oid(LAMP)));
        w.put_in(&read, &on).unwrap();
        assert_eq!(w.records_of(on.iter().copied()), before.records_of(on.iter().copied()), "version {src}");
        w.verify_tree_cache(DomainId(1)).expect("the tree cache stays true");
        // And what was read before it goes in after it, moved to what runs.
        let mut late = f.w.clone();
        late.put_in(&before, &on).unwrap();
        assert!(row(&late, tag(1)).is_none(), "version {src}: it had no script then, or an older version");
        // What has data that isn't known yet.
        let mut w = before.clone();
        assert!(w.put_in(&f.w, &on).is_err(), "version {src}");
        assert_eq!(w.root(), before.root());
    }
}

/// The same with 200 scripts of which each has had three versions, all of them on something, and nothing to be moved: every call looks at all types there ever were.
#[test]
#[ignore = "a measurement: run it alone, with --release --nocapture"]
fn cost_of_going_in_with_many_scripts() {
    let mut f = fx();
    for n in 1_000..5_000 {
        f.w.create(oid(n), None, TestKeys::new(1, 3).key(0), pe_world::GENESIS).unwrap();
        f.w.insert(oid(n), Transform::at(Pos::ORIGIN)).unwrap();
    }
    for scripts in [0, 200] {
        for k in 0..scripts {
            let mut had: Option<[u8; 32]> = None;
            for v in 0..3 {
                let target = had.map_or(AssetTarget::New(0), AssetTarget::Existing);
                let base = had.map(|a| f.w.modules()[&a].version);
                ok(&run(&mut f.w, &mut f.a, &small(1_000 + 3 * k + v, target, base)));
                let (script, version) = f.w.pending().iter().map(|(a, p)| (*a, p.v())).next().expect("it waits");
                let vote = Op::AttestBuild { script, version, module: Hash([3; 32]) };
                ok(&run(&mut f.w, &mut f.b, &tx(vec![vote])));
                assert_eq!(f.w.end_frame(Frame(1)).activated.len(), 1);
                had = Some(script);
                if v == 2 {
                    let on = 1_000 + k as u128;
                    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(on, tag_desc(&version).id(), vec![])])));
                }
            }
        }
        let all: BTreeSet<ObjectId> = (1_000..1_040).map(oid).collect();
        let mut took: Vec<_> = (0..201)
            .map(|_| {
                let mut w = f.w.clone();
                let t = std::time::Instant::now();
                w.put_in(&f.w, &all).unwrap();
                t.elapsed()
            })
            .collect();
        took.sort();
        println!("COST {scripts} scripts with three versions each: median {:?}, most {:?}", took[100], took[200]);
    }
}

/// What it costs to put 40 things in where 4,000 have a script: as they are, and from before its new version. To be looked at, in release.
#[test]
#[ignore = "a measurement: run it alone, with --release --nocapture"]
fn cost_of_going_in_after_a_new_version() {
    for scripted in [false, true] {
        let mut f = fx();
        with_v1(&mut f);
        for n in 1_000..5_000 {
            f.w.create(oid(n), None, TestKeys::new(1, 3).key(0), pe_world::GENESIS).unwrap();
            f.w.insert(oid(n), Transform::at(Pos::ORIGIN)).unwrap();
        }
        if scripted {
            for some in (1_000..5_000).collect::<Vec<u128>>().chunks(100) {
                let put = |n: &u128| [set(*n, tag(1), vec![]), set(*n, blink(1).id(), f32s(&[2.0, 0.5]))];
                ok(&run(&mut f.w, &mut f.a, &tx(some.iter().flat_map(put).collect())));
            }
        }
        let base = f.w.modules()[&asset()].version;
        let t = commit(asset(), Some(base), 2, 1);
        ok(&run(&mut f.w, &mut f.a, &t));
        ok(&run(&mut f.w, &mut f.b, &attest_of(&t)));
        let before = f.w.clone();
        assert_eq!(f.w.end_frame(Frame(1)).activated.len(), 1);
        let after = f.w.clone();
        let all: BTreeSet<ObjectId> = (1_000..1_040).map(oid).collect();
        for (what, from) in [("of the version that runs", &after), ("from before it started", &before)] {
            let mut took: Vec<_> = (0..201)
                .map(|_| {
                    let mut w = after.clone();
                    let t = std::time::Instant::now();
                    w.put_in(from, &all).unwrap();
                    t.elapsed()
                })
                .collect();
            took.sort();
            println!("COST scripted {scripted}, {what}: median {:?}, most {:?}", took[100], took[200]);
        }
    }
}

/// A prediction that fails changes nothing and leaves the commit pending (not voided): a blocked re-key here.
#[test]
fn a_failed_prediction_changes_nothing_and_leaves_the_commit_pending() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let t = commit(asset(), Some(base), 3, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    let kb = pe_seams::test_util::TestKeys::new(1, 3).key(1);
    f.w.set_claim(oid(LAMP), Claim { hand: oid(HAND), member: kb, since: Frame(1), until: Frame(1000) }).unwrap();
    let root = f.w.root();
    let blocked = Some(Blocked { objects: vec![oid(LAMP)], more: 0 });
    assert_eq!(
        f.w.activate_for_prediction(asset(), Frame(1)),
        Some(Err((VoidKind::RekeyBlockedAtActivation, blocked)))
    );
    assert_eq!(f.w.root(), root, "nothing changed");
    assert_eq!(f.w.pending()[&asset()].void, None, "still pending, not voided");
    assert_eq!(f.w.modules()[&asset()].version, base);
}

/// A new asset's id is derived from its creating entry (7.9; @coordinator-opus): `New(k)` creates
/// `asset_created(line, author, chain, seq, k)`, and a first commit that names an id the world doesn't know is refused.
#[test]
fn a_new_assets_id_is_derived_from_its_entry_and_no_commit_names_a_new_one() {
    let mut f = fx();
    // Naming an id nobody has created: refused, whatever the id.
    for id in [[7; 32], asset_of(0, 1)] {
        let named = commit(id, None, 1, 1);
        assert!(matches!(refused(&run(&mut f.w, &mut f.b, &named)), Reason::Invalid { .. }), "{id:?}");
    }
    assert!(f.w.pending().is_empty());
    // B's third entry creates its own asset, at the id derived from that entry and k.
    let t = commit_to(AssetTarget::New(3), None, 1, 1);
    ok(&run(&mut f.w, &mut f.b, &t));
    let keys = TestKeys::new(1, 3);
    let mut b = EntryBuilder::new(&keys, 1);
    let e = (0..3).map(|_| b.next(Class::Edit, Frame(1), Bytes::new())).last().unwrap().entry;
    let id = pe_world::script::asset_created(e.line, e.author, e.chain, e.seq, 3);
    assert_eq!(f.w.pending().keys().copied().collect::<Vec<_>>(), vec![id]);
    assert_ne!(id, pe_world::script::asset_created(e.line, e.author, e.chain, e.seq, 0), "k is in the id");
    assert_ne!(id, asset_of(1, 2), "and so is the entry");
}

/// A first version that was voided leaves a pending record, so its asset exists: the author re-commits to it by
/// `Existing`, with no base, since nothing ever activated (Q1 (c): its source stays re-committable).
#[test]
fn a_voided_first_version_is_re_committed_to_the_same_asset() {
    let mut f = fx();
    let t = first(1, 1);
    ok(&run(&mut f.w, &mut f.a, &t));
    ok(&run(&mut f.w, &mut f.b, &failed_of(&t, BuildFailure::Compile)));
    assert_eq!(f.w.end_frame(Frame(1)).voided.len(), 1);
    assert!(f.w.modules().is_empty());
    let mut again = commit(asset(), None, 2, 1);
    if let Some(Op::CommitScript { activate_at, .. }) = again.ops.last_mut() {
        *activate_at = 2;
    }
    ok(&run_at(&mut f.w, &mut f.a, &again, 2));
    let p = &f.w.pending()[&asset()];
    assert_eq!((p.void, p.v()), (None, v_of(2)));
}

/// `CommitScript`'s target round-trips both ways, and an unknown target tag does not decode.
#[test]
fn a_commits_target_round_trips() {
    for t in [first(1, 1), commit_to(AssetTarget::New(7), None, 1, 1), commit([7; 32], None, 1, 1)] {
        assert_eq!(Transaction::decode(&t.encode()), Some(t.clone()));
    }
    let a = commit_to(AssetTarget::New(0), None, 1, 1).encode();
    let b = commit_to(AssetTarget::Existing([0; 32]), None, 1, 1).encode();
    let at = (0..a.len().min(b.len())).find(|&i| a[i] != b[i]).expect("the target tag");
    let mut bad = a.clone();
    bad[at] = 2;
    assert_eq!(Transaction::decode(&bad), None);
}

/// `w` as someone who joins gets it: imported from its tree's records.
fn joined(w: &World) -> World {
    let d = DomainId(1);
    let t = w.tree(d);
    let keys = pe_seams::all_keys(&t).expect("whole");
    let imp = CutImport {
        blobs: vec![],
        cut: pe_seams::Cut { at: pe_seams::CutRef { line: w.line(), height: 0, frame: w.frame() }, heads: Vec::new() },
        target_root: t.root(),
        records: t.export(&keys),
        absent: Vec::new(),
        physics: Some(PhysicsImage { domain: d, frame: w.frame(), global: Hash::ZERO, bytes: Default::default() }),
    };
    let got = World::new(0, w.blobs().clone()).import(d, &imp).unwrap();
    assert_eq!(got.root_hash(d), w.root_hash(d));
    got
}

/// A link's type (3.6a) goes with the script's registration, into the shared registry and to who joins. A new version
/// that gives the field another type starts it empty; an untyped link to an object keeps its value.
#[test]
fn a_link_s_type_is_shared_and_a_new_type_empties_it() {
    let t = first(8, 1);
    assert_eq!(Transaction::decode(&t.encode()), Some(t.clone()), "the op round-trips the type");
    let mut f = fx();
    ok(&land(&mut f, false, &t).0);
    let takes = |w: &World, src| w.store().registry().get(blink(src).id()).map(|d| d.fields()[0].link);
    assert_eq!(takes(&joined(&f.w), 8), Some(Some(LinkType::Texture2D)));
    let skin = BlobRef::of(&[7; 300]);
    let mut r = bytemuck::bytes_of(&skin).to_vec();
    r.extend_from_slice(bytemuck::bytes_of(&oid(HAND)));
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, tag(8), vec![]), set(LAMP, blink(8).id(), r.clone())])));
    let base = f.w.modules()[&asset()].version;
    let (done, end) = land(&mut f, false, &commit(asset(), Some(base), 9, 1));
    ok(&done);
    let lost = rekeyed(&end).losses;
    assert_eq!(lost.iter().map(|l| (l.field.as_deref(), l.zeroed)).collect::<Vec<_>>(), [(Some("skin"), true)]);
    r[..40].fill(0);
    assert_eq!(row(&f.w, blink(9).id()), Some(r));
    assert_eq!(takes(&joined(&f.w), 9), Some(Some(LinkType::Mesh)));
}

/// A script's colour field (3.6; @coordinator-opus): the colour space is part of its id, survives the
/// `Register` op's bytes and the registry's import, and a field without one keeps the id it had.
#[test]
fn a_colour_field_is_kept_by_the_op_the_registry_and_import() {
    let unmarked: Vec<FieldDesc> = blink_fields(6).into_iter().map(|f| FieldDesc { color: None, ..f }).collect();
    assert_ne!(blink(6).id(), script_component_id(&v_of(6), "Blink", unmarked).unwrap(), "the space is in the id");
    let t = first(6, 1);
    assert_eq!(Transaction::decode(&t.encode()), Some(t.clone()), "the op round-trips the space");
    let mut f = fx();
    ok(&land(&mut f, false, &t).0);
    let id = blink(6).id();
    let tint = |w: &World| w.store().registry().get(id).map(|d| d.fields()[1].color);
    assert_eq!(tint(&f.w), Some(Some(ColorSpace::LinearSrgb)));
    assert_eq!(tint(&joined(&f.w)), Some(Some(ColorSpace::LinearSrgb)));
}

/// A pin naming one field (logic.md 3.5) is op tag 16, while a field-less one stays tag 13, so edits recorded before
/// field rows decode as they did; a field name past the cap or empty is refused.
#[test]
fn a_field_pin_is_op_16_and_a_whole_one_stays_13() {
    use pe_world::cycle_pins::{MAX_FIELD_NAME, PinKey, PinRow};
    let mut f = fx();
    with_v1(&mut f);
    let pin = |field: Option<String>| Op::SetCycleBreak {
        script: asset(),
        system: "blink".into(),
        component: blink(1).id(),
        field,
        pin: Some(PinRow::Cut),
    };
    let tag_of = |t: &Transaction| {
        let b = t.encode();
        let whole = tx(vec![pin(None)]).encode();
        // The two encodings differ first at the op's tag byte.
        let at = b.iter().zip(&whole).position(|(x, y)| x != y);
        at.map(|i| b[i])
    };
    let field = tx(vec![pin(Some("period".into()))]);
    assert_eq!(Transaction::decode(&field.encode()), Some(field.clone()));
    assert_eq!(tag_of(&field), Some(16));
    ok(&run(&mut f.w, &mut f.a, &field));
    let key =
        PinKey { script: asset(), component: blink(1).id(), system: "blink".into(), field: Some("period".into()) };
    assert_eq!(f.w.cycle_pins().get(&key), Some(&PinRow::Cut));
    // Refused, whether at decode (the entry's text past the cap) or at apply.
    for bad in [String::new(), "x".repeat(MAX_FIELD_NAME + 1)] {
        let _ = refused(&run(&mut f.w, &mut f.a, &tx(vec![pin(Some(bad))])));
    }
}

/// A version's activation moves a cycle pin on one of its old components to the new component of the same name, so a
/// player's pin outlives the commit (logic.md 3.5; @coordinator-opus's ruling); a field row keeps its field's name,
/// and a pin on another component stays. A version without a component of that name drops the pin and lists it.
#[test]
fn an_activation_moves_cycle_pins_to_the_new_components_and_lists_the_dropped() {
    use pe_world::cycle_pins::{PinKey, PinRow};
    let mut f = fx();
    with_v1(&mut f);
    let pin = |component: ComponentId, field: Option<&str>| Op::SetCycleBreak {
        script: asset(),
        system: "blink".into(),
        component,
        field: field.map(Into::into),
        pin: Some(PinRow::Cut),
    };
    let rows = vec![pin(blink(1).id(), Some("period")), pin(blink(1).id(), None), pin(ids::LIGHT, None)];
    ok(&run(&mut f.w, &mut f.a, &tx(rows)));
    let base = f.w.modules()[&asset()].version;
    let (r, end) = land(&mut f, false, &commit(asset(), Some(base), 3, 1));
    ok(&r);
    assert_eq!(rekeyed(&end).pins, vec![]);
    let key = |component, field: Option<&str>| PinKey {
        script: asset(),
        component,
        system: "blink".into(),
        field: field.map(Into::into),
    };
    let mut want = vec![key(blink(3).id(), Some("period")), key(blink(3).id(), None), key(ids::LIGHT, None)];
    want.sort();
    assert_eq!(f.w.cycle_pins().keys().cloned().collect::<Vec<_>>(), want);
    // Version 5 calls its component `Blinker`: the two pins on Blink have nowhere to go.
    let fields = blink_fields(5);
    let id = script_component_id(&v_of(5), "Blinker", fields.clone()).unwrap();
    let blinker = ComponentDesc::new(id, "Blinker", fields).unwrap();
    let base = f.w.modules()[&asset()].version;
    let renamed = tx(vec![
        Op::Register { components: vec![tag_desc(&v_of(5)), blinker], modes: vec![] },
        Op::commit_script(
            AssetTarget::Existing(asset()),
            Some(base),
            archive(5),
            Hash([1; 32]),
            Hash([2; 32]),
            Hash([3; 32]),
            1,
        ),
    ]);
    let (r, end) = land(&mut f, false, &renamed);
    ok(&r);
    let drop = |field: Option<&str>| pe_world::PinDrop {
        script: asset(),
        system: "blink".into(),
        component: "Blink".into(),
        field: field.map(Into::into),
    };
    let mut dropped = rekeyed(&end).pins;
    dropped.sort();
    assert_eq!(dropped, vec![drop(None), drop(Some("period"))]);
    assert_eq!(f.w.cycle_pins().keys().cloned().collect::<Vec<_>>(), vec![key(ids::LIGHT, None)]);
}

#[test]
fn a_rekey_moves_per_player_rows_by_field_and_drops_and_lists_the_rest() {
    use pe_world::Input;
    use pe_world::per_player::{FeedKey, Mode, ModeKey, ModeRow, Selector};
    let mut f = fx();
    with_v1(&mut f);
    let ka = TestKeys::new(1, 3).key(0);
    let latest = Some(ModeRow { mode: Mode::Decoupled, selector: Selector::Latest });
    let set_mode =
        |field| Op::SetFieldMode { id: Target::Existing(oid(LAMP)), component: blink(1).id(), field, mode: latest };
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set_mode(0), set_mode(1)])));
    for field in [0, 1] {
        let i =
            Input::Publish { object: oid(LAMP), component: blink(1).id(), field, value: 3.0f32.to_le_bytes().to_vec() };
        let e: SignedEntry = f.a.next(Class::Input, Frame(1), Bytes::from(i.encode()));
        assert!(matches!(f.w.apply_input(Frame(1), &e).0, Outcome::Applied { .. }));
    }
    let base = f.w.modules()[&asset()].version;
    // v3 keeps `period` (field 0) and retypes `phase` (f32 -> f64, now field 2).
    let (r, end) = land(&mut f, false, &commit(asset(), Some(base), 3, 1));
    ok(&r);
    let rk = rekeyed(&end);
    let drop = |mode| pe_world::PerPlayerDrop {
        component: "Blink".into(),
        field: "phase".into(),
        object: Some(oid(LAMP)),
        mode,
    };
    assert_eq!(rk.per_player, vec![drop(false), drop(true)]);
    let pp = f.w.per_player();
    let mk = |c: ComponentId, field| ModeKey { component: c, field, object: Some(oid(LAMP)) };
    assert_eq!(pp.modes.keys().collect::<Vec<_>>(), vec![mk(blink(3).id(), 0)], "period moved, phase dropped");
    let fk = FeedKey { object: oid(LAMP), component: blink(3).id(), field: 0, member: ka };
    assert_eq!(pp.feed.keys().collect::<Vec<_>>(), vec![fk]);
    assert_eq!(pp.feed[&fk].value, 3.0f32.to_le_bytes().to_vec());
}

/// `commit`'s `Register` with `modes` (field index, row) declared on version `src`'s `Blink` (logic.md 7.4).
fn with_modes(mut t: Transaction, src: u8, modes: &[(u16, pe_world::per_player::ModeRow)]) -> Transaction {
    let Some(Op::Register { modes: m, .. }) = t.ops.first_mut() else { panic!("no Register") };
    *m = (modes.iter())
        .map(|&(field, row)| pe_world::per_player::Declared { component: blink(src).id(), field, row })
        .collect();
    t
}

fn latest() -> pe_world::per_player::ModeRow {
    use pe_world::per_player::{Mode, ModeRow, Selector};
    ModeRow { mode: Mode::Decoupled, selector: Selector::Latest }
}

/// A `Register`'s declared modes have one encoding: ascending by field, each once, each in range, and no selector
/// naming a member. A selector that doesn't read the field's kind is refused `Invalid` at apply.
#[test]
fn declared_modes_decode_strictly_and_must_fit_their_fields() {
    use pe_world::per_player::{ModeRow, Selector};
    let good = with_modes(first(2, 1), 2, &[(1, latest()), (2, latest())]);
    let b = good.encode();
    assert_eq!(Transaction::decode(&b).map(|t| t.encode()), Some(b));
    let member = ModeRow { selector: Selector::Member(pe_core::MemberKey([1; 32])), ..latest() };
    for bad in
        [vec![(2, latest()), (1, latest())], vec![(1, latest()), (1, latest())], vec![(3, latest())], vec![(1, member)]]
    {
        assert!(Transaction::decode(&with_modes(first(2, 1), 2, &bad).encode()).is_none(), "{bad:?}");
    }
    let mut f = fx();
    let any = ModeRow { selector: Selector::Any, ..latest() };
    let r = run(&mut f.w, &mut f.a, &with_modes(first(2, 1), 2, &[(1, any)]));
    assert!(matches!(refused(&r), Reason::Invalid { .. }), "any reads bools, phase is f32");
}

/// A decoupled field is at most what a publish carries (64 bytes), whether a script declares the mode or an edit sets
/// it; a desynchronized one is never sent, so it may be longer.
#[test]
fn a_decoupled_field_is_no_longer_than_a_publish_carries() {
    use pe_world::per_player::{Mode, ModeRow, too_long};
    let own = ModeRow { mode: Mode::Desynchronized, ..latest() };
    let declare = |modes: &[(u16, ModeRow)]| with_modes(first(7, 1), 7, modes);
    let why = |t: &Transaction| match &t.ops[0] {
        Op::Register { components, modes } => too_long(components, modes),
        _ => panic!("no Register"),
    };
    let over = declare(&[(1, latest()), (2, latest())]);
    let r = run(&mut fx().w, &mut fx().a, &over);
    assert!(matches!(refused(&r), Reason::Invalid { .. }));
    assert_eq!(
        why(&over).as_deref(),
        Some("Blink.over is decoupled and 68 bytes long; a published value is at most 64 bytes.")
    );
    let mut f = fx();
    let good = declare(&[(1, latest()), (2, own)]);
    assert_eq!(why(&good), None);
    ok(&land(&mut f, false, &good).0);
    let set = |field, mode| {
        tx(vec![Op::SetFieldMode {
            id: Target::Existing(oid(LAMP)),
            component: blink(7).id(),
            field,
            mode: Some(mode),
        }])
    };
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &set(2, latest()))), Reason::Invalid { .. }));
    ok(&run(&mut f.w, &mut f.a, &set(2, own)));
    ok(&run(&mut f.w, &mut f.a, &set(1, latest())));
}

/// Declared modes wait in the pending commit and become component-wide rows at activation. A later version that
/// no longer declares a field drops every player's value of it, and its re-key report lists the mode and the values
/// (logic.md 7.4).
#[test]
fn declared_modes_activate_and_a_field_turned_synchronized_drops_and_lists_its_values() {
    use pe_world::Input;
    use pe_world::per_player::ModeKey;
    let mut f = fx();
    let t = with_modes(first(2, 1), 2, &[(1, latest())]);
    ok(&run(&mut f.w, &mut f.a, &t));
    assert_eq!(f.w.pending()[&asset()].modes.len(), 1);
    let wide = |c: ComponentId, field| ModeKey { component: c, field, object: None };
    let live = f.w.per_player().modes.keys().collect::<Vec<_>>();
    assert_eq!(live, vec![wide(blink(2).id(), 1)], "a first version's rows can exist while it waits, so its modes do");
    ok(&run(&mut f.w, &mut f.b, &attest_of(&t)));
    f.w.end_frame(Frame(1));
    assert_eq!(f.w.per_player().modes.keys().collect::<Vec<_>>(), vec![wide(blink(2).id(), 1)]);
    ok(&run(
        &mut f.w,
        &mut f.a,
        &tx(vec![set(LAMP, tag(2), vec![]), set(LAMP, blink(2).id(), f32s(&[2.0, 0.5, 0.0]))]),
    ));
    let i =
        Input::Publish { object: oid(LAMP), component: blink(2).id(), field: 1, value: 3.0f32.to_le_bytes().to_vec() };
    let e: SignedEntry = f.a.next(Class::Input, Frame(1), Bytes::from(i.encode()));
    assert!(matches!(f.w.apply_input(Frame(1), &e).0, Outcome::Applied { .. }));
    assert_eq!(f.w.per_player().feed.len(), 1);
    // v5 has v2's fields and declares `red` instead of `phase`.
    let base = f.w.modules()[&asset()].version;
    let (r, end) = land(&mut f, false, &with_modes(commit(asset(), Some(base), 5, 1), 5, &[(2, latest())]));
    ok(&r);
    let drop =
        |object, mode| pe_world::PerPlayerDrop { component: "Blink".into(), field: "phase".into(), object, mode };
    assert_eq!(rekeyed(&end).per_player, vec![drop(None, true), drop(Some(oid(LAMP)), false)]);
    assert_eq!(f.w.per_player().modes.keys().collect::<Vec<_>>(), vec![wide(blink(5).id(), 2)]);
    assert!(f.w.per_player().feed.is_empty(), "phase is synchronized now");
}

/// `SetCycleBreak` (logic.md 3.5): a row of the pinned cycle breaks, in the root, for a script the world has, under the
/// edit right; removing it restores the root; a 257th row is refused the same everywhere; the op round-trips.
#[test]
fn a_cycle_pin_is_a_world_row_set_through_an_edit() {
    use pe_world::cycle_pins::{MAX_PINS, PinKey, PinRow};
    let mut f = fx();
    with_v1(&mut f);
    let pin = |component: u128, row: Option<PinRow>| Op::SetCycleBreak {
        script: asset(),
        system: "blink".into(),
        component: ComponentId(component),
        field: None,
        pin: row,
    };
    let before = f.w.root();
    let cut = tx(vec![pin(8, Some(PinRow::Cut))]);
    assert_eq!(Transaction::decode(&cut.encode()), Some(cut.clone()));
    ok(&run(&mut f.w, &mut f.a, &cut));
    let key = PinKey { script: asset(), component: ComponentId(8), system: "blink".into(), field: None };
    assert_eq!(f.w.cycle_pins().get(&key), Some(&PinRow::Cut));
    assert_ne!(f.w.root(), before, "the pins are in the root");
    // The same row again changes nothing; removing it gives the old root back.
    let pinned = f.w.root();
    ok(&run(&mut f.w, &mut f.a, &cut));
    assert_eq!(f.w.root(), pinned);
    ok(&run(&mut f.w, &mut f.a, &tx(vec![pin(8, None)])));
    assert!(f.w.cycle_pins().is_empty());
    assert_eq!(f.w.root(), before);
    // A script the world doesn't have.
    let stranger = Op::SetCycleBreak {
        script: [7; 32],
        system: "blink".into(),
        component: ids::LIGHT,
        field: None,
        pin: Some(PinRow::Cut),
    };
    assert!(matches!(refused(&run(&mut f.w, &mut f.a, &tx(vec![stranger]))), Reason::Invalid { .. }));
    // The cap: MAX_PINS rows, then a new one is refused; changing an existing row still works.
    for c in 0..MAX_PINS as u128 {
        ok(&run(&mut f.w, &mut f.a, &tx(vec![pin(1000 + c, Some(PinRow::Cut))])));
    }
    assert_eq!(
        refused(&run(&mut f.w, &mut f.a, &tx(vec![pin(1, Some(PinRow::Cut))]))),
        Reason::TooLarge { limit: MAX_PINS as u32 }
    );
    ok(&run(&mut f.w, &mut f.a, &tx(vec![pin(1000, Some(PinRow::Kept))])));
    assert_eq!(f.w.cycle_pins().len(), MAX_PINS);
}

/// A row set on the new component while the version was pending (its components are registered at commit) wins over
/// the row the activation would move onto the same key: the moved one is dropped and listed (@world-model's review).
#[test]
fn a_pin_set_while_pending_wins_over_the_moved_one() {
    use pe_world::cycle_pins::{PinKey, PinRow};
    let mut f = fx();
    with_v1(&mut f);
    let pin = |component: ComponentId, row: PinRow| Op::SetCycleBreak {
        script: asset(),
        system: "blink".into(),
        component,
        field: Some("period".into()),
        pin: Some(row),
    };
    ok(&run(&mut f.w, &mut f.a, &tx(vec![pin(blink(1).id(), PinRow::Cut)])));
    let base = f.w.modules()[&asset()].version;
    let c = commit(asset(), Some(base), 3, 1);
    ok(&run(&mut f.w, &mut f.a, &c));
    // Pending: a row on version 3's own component, kept where the old row says cut.
    ok(&run(&mut f.w, &mut f.a, &tx(vec![pin(blink(3).id(), PinRow::Kept)])));
    ok(&run(&mut f.w, &mut f.b, &attest_of(&c)));
    let end = f.w.end_frame(Frame(1));
    let key =
        PinKey { script: asset(), component: blink(3).id(), system: "blink".into(), field: Some("period".into()) };
    assert_eq!(f.w.cycle_pins().iter().collect::<Vec<_>>(), vec![(&key, &PinRow::Kept)]);
    let dropped = pe_world::PinDrop {
        script: asset(),
        system: "blink".into(),
        component: "Blink".into(),
        field: Some("period".into()),
    };
    assert_eq!(rekeyed(&end).pins, vec![dropped]);
}

// ---- a local script's commit (logic.md 7.5; 7.9) -----------------------------------------------------------------

/// `t`, committing a local script's version.
fn local(mut t: Transaction) -> Transaction {
    let commit = t.ops.pop().expect("a commit last");
    t.ops.push(commit.as_local());
    t
}

/// `t` landing at frame 2, after `with_v1`'s activation at frame 1's end.
fn run2(w: &mut World, b: &mut EntryBuilder, t: &Transaction) -> (Outcome, Footprint) {
    let mut t = t.clone();
    t.set_activation(Frame(2));
    run_at(w, b, &t, 2)
}

/// The mark travels in the op's own tag, and a shared commit's bytes are what they were.
#[test]
fn a_local_commit_has_its_own_op_tag_and_a_shared_one_keeps_its_bytes() {
    let shared = first(1, 1);
    let l = local(first(1, 1));
    let (s, b) = (shared.encode(), l.encode());
    assert_eq!(s.len(), b.len());
    let diff: Vec<(u8, u8)> = s.iter().zip(&b).filter(|(x, y)| x != y).map(|(x, y)| (*x, *y)).collect();
    assert_eq!(diff, [(9, 17)], "only the tag differs");
    assert_eq!(Transaction::decode(&b), Some(l));
    assert_eq!(Transaction::decode(&s), Some(shared));
}

/// A local version is current from its commit's frame, with nobody's attestation: rows, tag and tombstones move in the
/// entry itself, which names every row it moved.
#[test]
fn a_local_commit_takes_effect_in_its_own_entry() {
    let mut f = fx();
    with_v1(&mut f);
    let before = f.w.modules()[&asset()].clone();
    let was = f.w.snapshot(Frame(1)).info(oid(LAMP)).unwrap().version;
    let r = run2(&mut f.w, &mut f.a, &local(commit(asset(), Some(before.version), 2, 1)));
    ok(&r);
    let Outcome::Applied { notes, .. } = &r.0 else { unreachable!() };
    let moved = pe_seams::Note::Rekeyed(std::sync::Arc::new(vec![(oid(LAMP), was)]));
    assert_eq!(*notes, [moved], "its author learns what it moved, and from which version");
    let m = f.w.modules()[&asset()].clone();
    assert_eq!((m.v(), m.local, m.activate_at, m.born), (v_of(2), true, Frame(2), before.born));
    assert!(f.w.pending().is_empty(), "nothing waits for a quorum");
    assert_eq!(f.w.shared_modules().count(), 0, "no machine must hold it");
    assert_eq!(row(&f.w, blink(2).id()), Some(f32s(&[2.0, 0.5, 0.0])));
    assert_eq!((row(&f.w, blink(1).id()), row(&f.w, tag(1)), row(&f.w, tag(2))), (None, None, Some(vec![])));
    let mut named = r.1.rows.clone();
    named.sort();
    let mut want: Vec<_> = [blink(1).id(), blink(2).id(), tag(1), tag(2)].map(|c| (oid(LAMP), c)).into();
    want.sort();
    assert_eq!(named, want, "the footprint names each moved row under both components");
    let rk = r.1.rekey.clone().expect("the entry reports its re-key");
    assert_eq!((&rk.objects[..], rk.rows), (&[oid(LAMP)][..], 2));
    f.w.verify_tree_cache(DomainId(1)).expect("the tree cache stays true");
    let end = f.w.end_frame(Frame(2));
    assert_eq!(end.activated, vec![(asset(), m.version, Some(rk))], "its author hears of it as of any other");
    assert!(end.voided.is_empty());
    assert_eq!(f.w.end_frame(Frame(3)), FrameEnd::default(), "once");
    // Nobody's build of it is anyone's business.
    for t in
        [attest_of(&local(commit(asset(), None, 2, 1))), failed_of(&commit(asset(), None, 2, 1), BuildFailure::Compile)]
    {
        refused(&run2(&mut f.w, &mut f.b, &t));
    }
}

/// An edit that also wrote a row of the old version can't be undone (7.9): its inverse names a component that is gone,
/// so its precondition on that row is `Stale` and it changes nothing.
#[test]
fn undoing_an_edit_that_wrote_an_old_row_and_committed_locally_is_stale() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let mut t = local(commit(asset(), Some(base), 2, 1));
    t.ops.insert(0, set(LAMP, blink(1).id(), f32s(&[3.0, 0.5])));
    let r = run2(&mut f.w, &mut f.a, &t);
    ok(&r);
    assert_eq!(row(&f.w, blink(2).id()), Some(f32s(&[3.0, 0.5, 0.0])));
    let Outcome::Applied { inverse: Some(inverse), .. } = &r.0 else { panic!("no inverse: {:?}", r.0) };
    let inverse = Transaction::decode(inverse).expect("the inverse decodes");
    let root = f.w.root();
    let why = refused(&run_at(&mut f.w, &mut f.a, &inverse, 2));
    assert!(matches!(why, Reason::Stale { .. }), "{why:?}");
    assert_eq!(f.w.root(), root);
}

/// The likeliest change of kind: the same source, marked local. No `Register` and no re-key, only the row; and back
/// again by the ordinary way, the local version staying current until the shared one activates.
#[test]
fn the_same_source_changes_kind_either_way_without_moving_a_row() {
    let mut f = fx();
    with_v1(&mut f);
    let rows = |w: &World| (row(w, tag(1)), row(w, blink(1).id()));
    let before = rows(&f.w);
    let again = |f: &Fx, toolchain| {
        let mut t = commit(asset(), Some(f.w.modules()[&asset()].version), 1, toolchain);
        t.ops.remove(0);
        t
    };
    let t = local(again(&f, 1));
    let r = run2(&mut f.w, &mut f.a, &t);
    ok(&r);
    assert_eq!((r.1.rekey, r.1.rows), (None, vec![]));
    assert!(f.w.modules()[&asset()].local);
    assert_eq!(rows(&f.w), before);
    let t = again(&f, 1);
    ok(&run2(&mut f.w, &mut f.a, &t));
    assert!(f.w.modules()[&asset()].local, "still local while the shared version waits");
    ok(&run2(&mut f.w, &mut f.b, &attest_of(&t)));
    f.w.end_frame(Frame(2));
    assert!(!f.w.modules()[&asset()].local);
    assert_eq!(rows(&f.w), before);
}

/// A pending commit still goes first, and a voided one's record goes when a local version replaces it.
#[test]
fn a_local_commit_waits_for_a_pending_one_and_clears_a_voided_one() {
    let mut f = fx();
    let t = first(1, 1);
    ok(&run2(&mut f.w, &mut f.a, &t));
    let l = local(commit(asset(), None, 2, 1));
    assert!(matches!(refused(&run2(&mut f.w, &mut f.a, &l)), Reason::Stale { .. }));
    ok(&run2(&mut f.w, &mut f.b, &failed_of(&t, BuildFailure::Compile)));
    f.w.end_frame(Frame(2));
    assert!(f.w.pending()[&asset()].void.is_some());
    ok(&run2(&mut f.w, &mut f.a, &l));
    assert!(f.w.pending().is_empty() && f.w.modules()[&asset()].local);
}

/// A re-key others' protections block refuses the commit whole, as a shared commit's does.
#[test]
fn a_blocked_local_commit_changes_nothing() {
    let mut f = fx();
    with_v1(&mut f);
    let kb = pe_seams::test_util::TestKeys::new(1, 3).key(1);
    f.w.set_claim(oid(LAMP), Claim { hand: oid(HAND), member: kb, since: Frame(0), until: Frame(1000) }).unwrap();
    let base = f.w.modules()[&asset()].version;
    let root = f.w.root();
    let r = run2(&mut f.w, &mut f.a, &local(commit(asset(), Some(base), 4, 1)));
    assert!(matches!(refused(&r), Reason::RekeyBlocked { .. }), "{:?}", r.0);
    assert_eq!(f.w.root(), root);
}

/// The record ceiling (6.6) judges what a local commit's re-key made of each object, since the entry's footprint names
/// the rows it moved. Red: the moved rows left out of the footprint.
#[test]
fn a_local_commit_that_grows_an_object_past_the_ceiling_is_refused() {
    let mut f = fx();
    with_v1(&mut f);
    let base = f.w.modules()[&asset()].version;
    let now = pe_world::tree::record_len(f.w.store(), oid(LAMP)).unwrap();
    let root = f.w.root();
    // Version 2 adds `red`, four bytes on the lamp.
    let grown = local(commit(asset(), Some(base), 2, 1));
    pe_world::test_util::set_record_limit(now + 3);
    let r = run2(&mut f.w, &mut f.a, &grown);
    assert!(matches!(refused(&r), Reason::TooLarge { .. }), "{:?}", r.0);
    assert_eq!(f.w.root(), root, "a refused commit changes nothing");
    pe_world::test_util::set_record_limit(now + 4);
    ok(&run2(&mut f.w, &mut f.a, &grown));
    assert_eq!(pe_world::tree::record_len(f.w.store(), oid(LAMP)), Some(now + 4));
}

// ---- the most scripts a world has (logic.md 4.4) -----------------------------------------------------------------

/// The `n`-th small script's commit: no component but its tag.
fn small(n: usize, target: AssetTarget, base: Option<pe_seams::Version>) -> Transaction {
    let lib = format!("// small script {n}\n");
    let source: Bytes = pack_source(&[("src/lib.rs", lib.as_bytes())]).unwrap().into();
    let v = Hash(BlobRef::of(&source).hash);
    tx(vec![
        Op::Register { components: vec![tag_desc(&v)], modes: vec![] },
        Op::commit_script(target, base, source, Hash([1; 32]), Hash([2; 32]), Hash([3; 32]), 1),
    ])
}

/// Script 1, active, and as many others waiting for their attestation as make `n` scripts.
fn with_scripts(n: usize) -> Fx {
    let mut f = fx();
    with_v1(&mut f);
    for k in 1..n {
        ok(&run(&mut f.w, &mut f.a, &small(k, AssetTarget::New(0), None)));
    }
    f
}

const FULL: Reason = Reason::TooManyScripts { limit: MAX_SCRIPTS as u32 };

/// The edge: the last place is taken, the next new script is refused and changes nothing, local or not, and a new version
/// of a script the world has goes through.
#[test]
fn a_full_world_refuses_a_new_script_and_takes_a_new_version() {
    let mut f = with_scripts(MAX_SCRIPTS - 1);
    ok(&run(&mut f.w, &mut f.b, &small(1_000, AssetTarget::New(0), None)));
    let root = f.w.root();
    assert_eq!(refused(&run(&mut f.w, &mut f.b, &small(1_001, AssetTarget::New(0), None))), FULL);
    assert_eq!(refused(&run(&mut f.w, &mut f.a, &local(small(1_002, AssetTarget::New(0), None)))), FULL);
    assert_eq!(f.w.root(), root, "a refused one changes nothing");
    let base = f.w.modules()[&asset()].version;
    ok(&run(&mut f.w, &mut f.b, &commit(asset(), Some(base), 2, 1)));
    assert_ne!(f.w.root(), root);
}

/// Every active script counts, once: also one with a new version waiting. A local one counts too.
#[test]
fn active_local_and_waiting_scripts_each_take_one_place() {
    let mut f = with_scripts(MAX_SCRIPTS - 2);
    let base = f.w.modules()[&asset()].version;
    ok(&run(&mut f.w, &mut f.a, &commit(asset(), Some(base), 2, 1)));
    ok(&run(&mut f.w, &mut f.a, &local(small(1_000, AssetTarget::New(0), None))));
    ok(&run(&mut f.w, &mut f.a, &small(1_001, AssetTarget::New(0), None)));
    assert_eq!(f.w.modules().len() + f.w.pending().len(), MAX_SCRIPTS + 1, "script 1 is in both tables");
    assert_eq!(refused(&run(&mut f.w, &mut f.a, &small(1_002, AssetTarget::New(0), None))), FULL);
}

/// A first version that was voided gives its place back, and its script needs a place again to come back.
#[test]
fn a_voided_first_version_gives_its_place_back() {
    let mut f = with_scripts(MAX_SCRIPTS - 1);
    let last = small(1_000, AssetTarget::New(0), None);
    let e: SignedEntry = f.a.next(Class::Edit, Frame(1), Bytes::from(last.encode()));
    ok(&f.w.apply_edit(Frame(1), &e));
    let e = &e.entry;
    let voided = pe_world::script::asset_created(e.line, e.author, e.chain, e.seq, 0);
    let Some(Op::CommitScript { source, .. }) = last.ops.last() else { panic!("no commit") };
    ok(&run(
        &mut f.w,
        &mut f.b,
        &tx(vec![Op::BuildFailed {
            script: voided,
            version: Hash(source.hash),
            reason: BuildFailure::Compile,
            toolchain: Hash([1; 32]),
            sdk: Hash([2; 32]),
            module: None,
        }]),
    ));
    let end = f.w.end_frame(Frame(1));
    assert_eq!(end.voided.iter().map(|v| v.asset).collect::<Vec<_>>(), [voided]);
    let at_2 = |mut t: Transaction| {
        t.set_activation(Frame(2));
        t
    };
    ok(&run_at(&mut f.w, &mut f.b, &at_2(small(1_001, AssetTarget::New(0), None)), 2));
    let again = at_2(small(1_002, AssetTarget::Existing(voided), None));
    assert_eq!(refused(&run_at(&mut f.w, &mut f.a, &again, 2)), FULL);
}

/// Two players take the last place at once. The machine that saw them the other way round first (its own commit, applied
/// before the other's arrived) steps again in the agreed order, and both then have the same script and refuse the same one.
#[test]
fn two_commits_for_the_last_place_end_alike_on_both_machines() {
    let mut f = with_scripts(MAX_SCRIPTS - 1);
    let start = f.w.clone();
    let next = |b: &mut EntryBuilder, n| {
        b.next(Class::Edit, Frame(1), Bytes::from(small(n, AssetTarget::New(0), None).encode()))
    };
    let (a, b) = (next(&mut f.a, 1_000), next(&mut f.b, 1_001));
    let apply = |order: [&SignedEntry; 2]| {
        let mut w = start.clone();
        let out = order.map(|e| w.apply_edit(Frame(1), e).0);
        (w, out)
    };
    let (predicted, out) = apply([&b, &a]);
    assert!(matches!(&out[0], Outcome::Applied { .. }), "B's machine lets its own in at first: {out:?}");
    let (on_a, seen_a) = apply([&a, &b]);
    let (on_b, seen_b) = apply([&a, &b]);
    assert_eq!(seen_a, seen_b);
    assert!(matches!(&seen_a[0], Outcome::Applied { .. }), "{seen_a:?}");
    assert_eq!(seen_a[1], Outcome::Refused { op: Some(1), reason: FULL }, "B's commit, by its op, and why");
    assert_eq!(on_a.root(), on_b.root());
    assert_ne!(on_a.root(), predicted.root());
}

// ---- a saved domain keeps its scripts (2.5) ------------------------------------------------------------------------

const DOOR: u128 = 102;

/// A domain with a script of source version 8 on its lamp, whose `owner` is the door and whose `skin` is a picture: one of
/// its fields per-player, one of its reads pinned, at frame 500.
fn scripted() -> Fx {
    let mut f = fx();
    let me = TestKeys::new(1, 3).key(0);
    f.w.create(oid(DOOR), None, me, pe_world::GENESIS).unwrap();
    f.w.insert(oid(DOOR), Transform::local([3.0, 0.0, 0.0])).unwrap();
    // As every object of a real domain has it.
    for o in [LAMP, DOOR] {
        f.w.insert(oid(o), SimSize { metres: 1.0 }).unwrap();
    }
    ok(&land(&mut f, false, &first(8, 1)).0);
    let skin = f.w.blobs().put(b"a picture");
    let mut look = skin.hash.to_vec();
    look.extend(skin.len.to_le_bytes());
    look.extend([0; 16]);
    let c = blink(8).id();
    let lamp = Target::Existing(oid(LAMP));
    let mut t = tx(vec![
        set(LAMP, tag(8), vec![]),
        set(LAMP, c, look),
        Op::SetLink { id: lamp, component: c, instance: 0, field: 1, element: 0, to: Target::Existing(oid(DOOR)) },
        Op::SetFieldMode {
            id: lamp,
            component: ids::LIGHT,
            field: brightness(),
            mode: Some(pe_world::per_player::ModeRow {
                mode: pe_world::per_player::Mode::Decoupled,
                selector: pe_world::per_player::Selector::Latest,
            }),
        },
        Op::SetCycleBreak {
            script: asset(),
            system: "blink".into(),
            component: c,
            field: None,
            pin: Some(pe_world::cycle_pins::PinRow::Cut),
        },
    ]);
    t.inline = vec![b"a picture".to_vec()];
    ok(&run(&mut f.w, &mut f.a, &t));
    f.w.set_frame(Frame(500));
    f
}

/// A field of the engine's light that may be per-player.
fn brightness() -> u16 {
    use pe_sim::Component;
    Light::desc().fields().iter().position(|f| f.name == "intensity").expect("a light's") as u16
}

/// The one object with a row of `c`, and the row.
fn holder(w: &World, c: ComponentId) -> (ObjectId, Vec<u8>) {
    let mut all = w.store().objects().filter_map(|o| Some((o, w.store().get_raw(c, o)?.to_vec())));
    let one = all.next().expect("an object with it");
    assert!(all.next().is_none(), "one");
    one
}

/// The domain of [`scripted`] saved whole, as its file holds it.
fn saved() -> Content {
    let f = scripted();
    let c = Content::whole(&f.w, &[oid(LAMP), oid(DOOR)], Pos::ORIGIN, None).unwrap();
    assert_eq!((c.skipped_rows, c.missing, c.steps), (0, 0, 500));
    let read = Content::decode(&c.encode()).unwrap();
    let mut nobodys = c;
    nobodys.scripts.scripts.iter_mut().for_each(|s| s.by = Author::LOGIC);
    assert_eq!(read, nobodys, "all but whose they are, which only a home's own file says");
    read
}

fn opened(c: &Content) -> Home {
    let line = pe_world::preset::genesis_line(b"a home's record");
    let h = home_on(line, 5, BlobStore::default(), Pos::ORIGIN, c).unwrap();
    assert!(h.left.whole(), "{:?}", h.left);
    h
}

/// A home opens with its scripts' data on its objects before any script runs: each row as it was, its link on the object
/// that has the old one's id, the setting, the pin, the source to build it from, and its steps counted on.
#[test]
fn a_saved_domain_opens_with_its_scripts_data() {
    let c = saved();
    let w = opened(&c).world;
    let c8 = blink(8).id();
    let (lamp, row) = holder(&w, c8);
    let door = pe_world::links::links(&blink(8), &row).next().expect("its link");
    assert_eq!(w.store().get::<Transform>(door).unwrap().pos, [3.0, 0.0, 0.0], "the door is there");
    assert_eq!((door, lamp), (oid(DOOR), oid(LAMP)), "each under the id it was saved with");
    assert!(w.store().get_raw(tag(8), lamp).is_some(), "the script is on the lamp");
    let skin = BlobRef { hash: row[..32].try_into().unwrap(), len: 9 };
    assert_eq!(w.blobs().get(&skin).as_deref(), Some(&b"a picture"[..]));
    assert_eq!(w.blobs().get(&c.scripts.scripts[0].source).as_deref(), Some(&archive(8)[..]), "what to build it from");
    assert!(w.modules().is_empty(), "no version runs yet");
    let idle = &w.idle_scripts()[&asset()];
    let ran = Some(Ran { born: 2, changed: 2 });
    assert_eq!(
        (idle.v(), idle.ran, idle.kind),
        (v_of(8), ran, Kind::Shared),
        "and it keeps its place among the scripts"
    );
    let key = pe_world::per_player::ModeKey { component: ids::LIGHT, field: brightness(), object: Some(lamp) };
    assert!(w.per_player().modes.contains_key(&key));
    assert_eq!(w.cycle_pins().len(), 1);
    assert_eq!((w.frame(), w.steps()), (Frame(0), 500), "a script's count goes on");
}

/// A home that runs, and the file it saves into.
struct Running {
    w: World,
    t: savelog::Tracker,
    file: Vec<u8>,
    at: savelog::At,
    /// Its objects, one for each of the content's items.
    ids: Vec<ObjectId>,
}

fn running(c: &Content) -> Running {
    let line = pe_world::preset::genesis_line(b"a home's record");
    let w = opened(c).world;
    let savelog::Changed { change, next, numbers } = savelog::State::default().change_to(c);
    let mut at = savelog::At::first([7; 8]);
    let mut file = savelog::header();
    file.extend(savelog::encode(&mut at, &change, next, 0, true));
    let state = savelog::read(&file).unwrap().state;
    assert_eq!(state.content().0, *c, "the file holds all of it");
    let ids = pe_world::preset::home::content_ids(line, 5, c);
    let exclude = pe_world::preset::home::scenery_ids().to_vec();
    Running { t: savelog::Tracker::open(&state, &ids, &numbers, exclude), w, file, at, ids }
}

impl Running {
    /// Whether the save wrote anything.
    fn save(&mut self, last: bool) -> bool {
        let mut n = self.t.next(&self.w.snapshot(self.w.frame()), false).unwrap();
        if last {
            n.closing();
        }
        assert_eq!((n.missed.len(), n.skipped), (0, 0));
        let b = savelog::encode(&mut self.at, &n.change, n.next, 0, false);
        self.file.extend_from_slice(&b);
        self.t.saved(n);
        !b.is_empty()
    }

    /// What the file holds, which is the whole home, but for the steps.
    fn content(&self, what: &str) -> Content {
        let r = savelog::read(&self.file).unwrap();
        assert!(!r.damaged && r.good == self.file.len(), "{what}");
        let c = r.state.content().0;
        let live: Vec<ObjectId> = self.ids.iter().copied().filter(|&x| self.w.store().exists(x)).collect();
        let whole = Content::whole(&self.w, &live, Pos::ORIGIN, None).unwrap();
        assert_eq!(Content { steps: whole.steps, makers: Default::default(), ..c.clone() }, whole, "{what}");
        c
    }
}

/// A running home's file takes in what changes of its scripts, and nothing where nothing did: their data, the settings on an
/// object, a link whose object went, though nothing changed on the one that links, and at the end the steps alone.
#[test]
fn a_home_s_file_follows_its_scripts() {
    let whole = saved();
    let mut r = running(&whole);
    let state = savelog::read(&r.file).unwrap().state;
    let (part, _) = state.part(&[0].into(), |_| true);
    assert_eq!((part.scripts.scripts.len(), part.scripts.rows.len(), part.scripts.modes.len()), (1, 2, 1));
    let one = part.subtree(0, None).unwrap();
    assert_eq!(one, whole.subtree(0, None).unwrap(), "one object by itself, by either way");
    assert_eq!(one.skipped_rows, 2, "it leaves its scripts behind so far, and says so");
    assert!(!r.save(false) && !r.save(true), "as it was opened");
    let (lamp, row) = holder(&r.w, blink(8).id());
    let door = pe_world::links::links(&blink(8), &row).next().expect("its link");
    let mut keys = EntryBuilder::new(&TestKeys::new(1, 3), 0);
    r.w.set_member(TestKeys::new(1, 3).key(0), perm::ADMIN | perm::EDITOR);
    let on = Target::Existing(lamp);

    let mode = Op::SetFieldMode { id: on, component: ids::LIGHT, field: brightness(), mode: None };
    ok(&run_at(&mut r.w, &mut keys, &tx(vec![mode]), 1));
    assert!(r.save(false));
    assert!(r.content("a setting taken off").scripts.modes.is_empty());

    let bytes = [&row[..40], &[0; 16]].concat();
    let empty = Op::SetRow { id: on, row: Row { component: blink(8).id(), instance: 0, bytes } };
    let mut other = r.w.clone();
    let empty = Transaction { inline: vec![b"a picture".to_vec()], ..tx(vec![empty]) };
    ok(&run_at(&mut other, &mut keys, &empty, 1));
    let was = std::mem::replace(&mut r.w, other);
    assert!(r.save(false));
    let c = r.content("a script's data");
    assert_eq!(pe_world::links::links(&blink(8), &c.scripts.rows[0].2).count(), 0);
    r.w = was;
    assert!(r.save(false), "and back");
    assert_eq!(r.content("back").scripts.rows.len(), 2);

    ok(&run_at(&mut r.w, &mut keys, &tx(vec![Op::Delete { id: Target::Existing(door) }]), 1));
    assert!(r.save(false));
    let c = r.content("the door gone");
    assert_eq!((c.items.len(), c.steps), (1, 500));
    assert!(!r.save(false));

    r.w.set_frame(Frame(100));
    assert!(!r.save(false), "a script's count alone waits for the end");
    assert!(r.save(true) && !r.save(true));
    assert_eq!(r.content("closed").steps, 600);
}

/// A script that can't be built here loses nothing, however often its home is opened and saved: its source, its rows, its
/// settings, the modes it declares and when it ran are saved as they were read.
#[test]
fn a_script_that_cant_be_built_is_saved_as_it_was() {
    let again = |c: &Content| {
        let h = opened(c);
        let c = Content::whole(&h.world, &h.world.content_roots(&h.scenery), Pos::ORIGIN, None).unwrap();
        Content::decode(&c.encode()).unwrap()
    };
    let first = saved();
    let mut c = first.clone();
    for _ in 0..3 {
        c = again(&c);
    }
    assert_eq!((&c.scripts, c.steps), (&first.scripts, 500));
    // Nor one that no object holds anything of.
    c.scripts.rows.clear();
    assert_eq!(again(&c).scripts.scripts, first.scripts.scripts);
}

/// A script whose first version still waits for its builds is saved with what is on objects already, as one that never
/// ran, and the fields it declares as each player's own are so from the first step of the domain opened from it.
#[test]
fn a_script_still_being_built_is_saved_with_the_modes_it_declares() {
    let mut f = fx();
    ok(&run(&mut f.w, &mut f.a, &with_modes(first(2, 1), 2, &[(1, latest())])));
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, blink(2).id(), f32s(&[2.0, 0.5, 1.0]))])));
    let c = Content::whole(&f.w, &[oid(LAMP)], Pos::ORIGIN, None).unwrap();
    let c = Content::decode(&c.encode()).unwrap();
    let w = opened(&c).world;
    let idle = &w.idle_scripts()[&asset()];
    assert_eq!((idle.v(), idle.ran), (v_of(2), None));
    assert_eq!(holder(&w, blink(2).id()).1, f32s(&[2.0, 0.5, 1.0]));
    let wide = pe_world::per_player::ModeKey { component: blink(2).id(), field: 1, object: None };
    assert_eq!(w.per_player().modes.get(&wide), Some(&latest()));
}

/// Scripts another version of the game wrote in a way this one can't read, or whose ids don't follow from their source, are
/// passed over and named; the rest of the home opens. Content without scripts and ids is written as before there were any.
#[test]
fn scripts_that_cant_be_read_leave_the_rest_of_the_home() {
    let c = saved();
    let bytes = c.encode();
    let at = bytes.windows(7).rposition(|w| w == b"scripts").unwrap();
    let mut other = bytes.clone();
    other[at..at + 7].copy_from_slice(b"sandals");
    pe_world::test_util::rehash(&mut other);
    let mut wrong = c.clone();
    wrong.scripts.scripts[0].source = BlobRef::of(b"a picture");
    for (bytes, name) in [(other, "sandals"), (wrong.encode(), "scripts, number 1")] {
        let read = Content::decode(&bytes).unwrap();
        assert_eq!((&read.items, &read.blobs), (&c.items, &c.blobs));
        assert!(read.scripts.scripts.is_empty() && read.scripts.rows.is_empty(), "{name}");
        assert_eq!(read.unread, [name]);
        opened(&read);
    }
    // A script that can't be read costs only itself.
    let mut two = c.clone();
    let bad = pe_world::saved_scripts::SavedScript { asset: [0xff; 32], ..wrong.scripts.scripts[0].clone() };
    two.scripts.scripts.push(bad);
    let read = Content::decode(&two.encode()).unwrap();
    assert_eq!((&read.scripts, &read.unread[..]), (&c.scripts, &["scripts, number 2".to_string()][..]));
    let plain = Content { scripts: Default::default(), steps: 0, ids: Vec::new(), ..c.clone() }.encode();
    assert_eq!((bytes[16], plain[16]), (3, 2));
}

/// Content put after other content keeps its scripts on its own objects.
#[test]
fn appended_content_brings_its_scripts() {
    let c = saved();
    let mut both = Content::default();
    let mut lamp = pe_world::content::Builder::default();
    lamp.top(&[Row::of(&Transform::local([0.0; 3]))], "Table");
    both.append(&lamp.finish());
    both.append(&c);
    let here = pe_world::saved_scripts::SavedScript { ran: None, ..c.scripts.scripts[0].clone() };
    assert_eq!(both.scripts.scripts, [here], "it has never run among these");
    let w = opened(&both).world;
    let (lamp, row) = holder(&w, blink(8).id());
    let door = pe_world::links::links(&blink(8), &row).next().unwrap();
    assert_eq!(w.store().get::<Transform>(door).unwrap().pos, [3.0, 0.0, 0.0]);
    assert!(w.store().get_raw(tag(8), lamp).is_some());
}

/// Content whose script has the source of one that is here, under another id, joins that one with its rows and pins: two
/// scripts of one source have the same components, so a file would keep only the first and lose the other's rows.
#[test]
fn appended_content_joins_the_script_of_the_same_source() {
    use pe_world::cycle_pins::{PinKey, PinRow};
    let mut c = saved();
    let mut other = c.clone();
    other.scripts.scripts[0].asset = [0xee; 32];
    let key = |script| PinKey { script, component: blink(8).id(), system: "blink".into(), field: None };
    other.scripts.pins = [(key([0xee; 32]), PinRow::Cut)].into();
    c.scripts.pins.clear();
    let was = c.clone();
    c.append(&other);
    assert_eq!(c.scripts.scripts, was.scripts.scripts);
    assert_eq!(c.scripts.rows.len(), 2 * was.scripts.rows.len());
    assert_eq!(c.scripts.pins.keys().collect::<Vec<_>>(), [&key(was.scripts.scripts[0].asset)]);
    let read = Content::decode(&c.encode()).unwrap();
    assert_eq!((&read.scripts, read.unread.len()), (&c.scripts, 0));
}

// ---- a script removed (7.9a) ---------------------------------------------------------------------------------------

fn remove(script: [u8; 32], base: pe_seams::Version) -> Transaction {
    tx(vec![Op::RemoveScript { script, base }])
}

/// An admin beside the two players of [`fx`].
fn admin(f: &mut Fx) -> EntryBuilder {
    let keys = TestKeys::new(1, 3);
    f.w.set_member(keys.key(2), perm::EDIT | perm::ADMIN);
    EntryBuilder::new(&keys, 2)
}

/// Object `n` with no place and no name: only the size every object has.
fn bare(w: &mut World, n: u128, parent: Option<u128>) {
    let me = TestKeys::new(1, 3).key(0);
    w.create(oid(n), parent.map(oid), me, pe_world::GENESIS).unwrap();
    w.insert(oid(n), pe_world::components::SimSize { metres: 1.0 }).unwrap();
}

/// Nothing in the world names a component of source versions 1 and 2 any more, nor their script.
fn without_script(w: &World) {
    let types = [1, 2].map(|v| [tag(v), blink(v).id()]).concat();
    for &c in &types {
        assert_eq!(w.store().count(c), 0);
    }
    if let Some(t) = w.tombstone(oid(300)) {
        assert!(t.rows.iter().all(|(c, _, _)| !types.contains(c)) && t.modes.is_empty(), "{t:?}");
    }
    let pp = w.per_player();
    assert!(pp.modes.keys().all(|k| !types.contains(&k.component)), "{:?}", pp.modes);
    assert!(pp.feed.keys().all(|k| !types.contains(&k.component)), "{:?}", pp.feed);
    assert!(w.cycle_pins().keys().all(|k| k.script != asset() && !types.contains(&k.component)));
    assert!(!w.modules().contains_key(&asset()) && !w.pending().contains_key(&asset()));
    assert!(!w.idle_scripts().contains_key(&asset()));
    w.verify_tree_cache(DomainId(1)).expect("the tree cache stays true");
}

#[test]
fn a_removal_is_op_19_and_stands_alone() {
    let t = remove([7; 32], pe_seams::Version { entry: pe_core::EntryRef(Hash([9; 32])), op: 3 });
    assert_eq!(Transaction::decode(&t.encode()), Some(t));
    let mut f = fx();
    with_v1(&mut f);
    let mut two = remove(asset(), f.w.modules()[&asset()].version);
    two.ops.push(Op::Delete { id: Target::Existing(oid(LAMP)) });
    assert_eq!(refused(&run(&mut f.w, &mut f.a, &two)), Reason::Invalid { field: None });
}

/// Everything of the script goes in the one entry: its rows and marks on live and deleted objects, a player's own value,
/// the modes, the pins on its components and on its systems, and a version that waits, whose author hears why. Another
/// script's pin stays, and so do the objects, with all else they have. Who joins afterwards gets the same world.
#[test]
fn removing_a_script_takes_all_of_it_and_nothing_else() {
    use pe_world::Input;
    use pe_world::cycle_pins::PinRow;
    let mut f = fx();
    with_v1(&mut f);
    // B's second entry: its first attested version 1.
    let other = asset_of(1, 2);
    ok(&run(&mut f.w, &mut f.b, &local(small(1, AssetTarget::New(0), None))));
    // A second object with its data, deleted.
    bare(&mut f.w, 300, None);
    f.w.insert(oid(300), Transform::at(Pos::ORIGIN)).unwrap();
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(300, tag(1), vec![]), set(300, blink(1).id(), f32s(&[1.0, 1.0]))])));
    let mode = |id| Op::SetFieldMode {
        id: Target::Existing(oid(id)),
        component: blink(1).id(),
        field: 0,
        mode: Some(latest()),
    };
    let pin = |script, component| Op::SetCycleBreak {
        script,
        system: "blink".into(),
        component,
        field: None,
        pin: Some(PinRow::Cut),
    };
    let base = f.w.modules()[&asset()].version;
    let next = commit(asset(), Some(base), 2, 1);
    let waiting = run(&mut f.w, &mut f.a, &next);
    ok(&waiting);
    ok(&run(
        &mut f.w,
        &mut f.a,
        &tx(vec![
            mode(LAMP),
            mode(300),
            pin(asset(), blink(1).id()),
            pin(asset(), ids::LIGHT),
            pin(other, blink(2).id()),
            pin(other, ids::LIGHT),
        ]),
    ));
    let i =
        Input::Publish { object: oid(LAMP), component: blink(1).id(), field: 0, value: 3.0f32.to_le_bytes().to_vec() };
    let e: SignedEntry = f.a.next(Class::Input, Frame(1), Bytes::from(i.encode()));
    assert!(matches!(f.w.apply_input(Frame(1), &e).0, Outcome::Applied { .. }));
    ok(&run(&mut f.w, &mut f.a, &tx(vec![Op::Delete { id: Target::Existing(oid(300)) }])));
    let pv = f.w.pending()[&asset()].version;

    let me = TestKeys::new(1, 3).key(1);
    let plan = f.w.removal(&asset(), me).unwrap();
    assert_eq!((&plan.data[..], plan.gone.len(), plan.protected.len()), (&[oid(LAMP)][..], 0, 0));
    assert_eq!((plan.per_player.len(), plan.pins.len()), (3, 3), "{plan:?}");
    let r = run(&mut f.w, &mut f.b, &remove(asset(), base));
    ok(&r);
    without_script(&f.w);
    assert_eq!(f.w.cycle_pins().len(), 1, "the other script's own");
    assert!(f.w.modules().contains_key(&other));
    assert!(f.w.store().has::<Transform>(oid(LAMP)) && f.w.tombstone(oid(300)).is_some());
    let mut rows = r.1.rows.clone();
    rows.sort();
    let mut want = [(oid(LAMP), blink(1).id()), (oid(LAMP), tag(1))];
    want.sort();
    assert_eq!((rows, r.1.touched), (want.to_vec(), vec![oid(LAMP)]));
    assert_eq!(f.w.end_frame(Frame(1)).voided, [void(pv, VoidKind::Removed, None, vec![])]);
    assert_eq!(f.w.end_frame(Frame(2)).voided, [], "once");
    without_script(&joined(&f.w));
    // A build of it that only now is done changes nothing.
    assert!(matches!(refused(&run(&mut f.w, &mut f.b, &attest_of(&next))), Reason::Stale { .. }));
    // Its components take nothing any more, and an undelete brings none of it back.
    let r = run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, tag(1), vec![])]));
    assert!(matches!(refused(&r), Reason::Stale { .. }));
    ok(&run(&mut f.w, &mut f.a, &tx(vec![Op::Undelete { id: oid(300) }])));
    without_script(&f.w);
}

/// An object that had the script's data and has nothing else goes, from the innermost out. One that somebody only
/// marked by hand stays, and so does one with anything else, or with a child that stays. Red: judged without children.
#[test]
fn an_object_left_with_nothing_goes_with_its_script() {
    let mut f = fx();
    with_v1(&mut f);
    let data = |n| set(n, blink(1).id(), f32s(&[0.0, 0.0]));
    // 300 alone, 301 only marked, 302 > 303 > 304 all empty, 305 > 306 only marked, 307 > 308 > 309 with a name,
    // 310 under the lamp.
    for (n, parent) in [
        (300, None),
        (301, None),
        (302, None),
        (303, Some(302)),
        (304, Some(303)),
        (305, None),
        (306, Some(305)),
        (307, None),
        (308, Some(307)),
        (309, Some(308)),
        (310, Some(LAMP)),
    ] {
        bare(&mut f.w, n, parent);
    }
    let name = Row::of(&pe_world::components::Name { text: BlobRef::of(b"door") });
    let mut t = tx([300, 302, 303, 304, 305, 307, 308, 309, 310].map(data).to_vec());
    t.ops.extend([300, 301, 306].map(|n| set(n, tag(1), vec![])));
    t.ops.push(Op::SetRow { id: Target::Existing(oid(309)), row: name });
    t.inline = vec![b"door".to_vec()];
    ok(&run(&mut f.w, &mut f.a, &t));
    // A child of an object the script has nothing on.
    bare(&mut f.w, 311, None);
    f.w.insert(oid(311), Transform::at(Pos::ORIGIN)).unwrap();
    bare(&mut f.w, 312, Some(311));
    ok(&run(&mut f.w, &mut f.a, &tx(vec![data(312)])));
    let gone = [300, 302, 303, 304, 310, 312].map(oid);
    let versions = {
        let w = f.w.clone();
        move |of: [ObjectId; 7]| {
            let mut v = of.map(|o| {
                let n = w.store().node(o);
                (o, pe_seams::Version { entry: pe_core::EntryRef(Hash(n.version_entry)), op: n.version_op })
            });
            v.sort_by_key(|x| x.0);
            v.to_vec()
        }
    };
    let plan = f.w.removal(&asset(), TestKeys::new(1, 3).key(0)).unwrap();
    assert_eq!(plan.gone, gone);
    assert_eq!(plan.data, [LAMP, 305, 307, 308, 309].map(oid));
    assert_eq!(plan.marked, [301, 306].map(oid));
    let at = f.w.modules()[&asset()].version;
    let r = run(&mut f.w, &mut f.a, &remove(asset(), at));
    ok(&r);
    assert_eq!(r.1.removed, gone);
    // Who reads the changes hears it all: what went, what the others lost, and the version of each it touched.
    let Outcome::Applied { notes, .. } = &r.0 else { panic!() };
    let [pe_seams::Note::ScriptRemoved(took)] = &notes[..] else { panic!("{notes:?}") };
    let mut lost: Vec<_> = [LAMP, 305, 307, 308, 309].map(|n| (oid(n), blink(1).id().0)).to_vec();
    lost.extend([LAMP, 301, 306].map(|n| (oid(n), tag(1).0)));
    lost.sort();
    assert_eq!((&took.gone[..], &took.lost), (&gone[..], &lost));
    assert_eq!(took.was, versions([LAMP, 301, 305, 306, 307, 308, 309].map(oid)), "not 311, which only lost a child");
    for n in 300..=312 {
        assert_eq!(f.w.store().exists(oid(n)), !gone.contains(&oid(n)), "{n}");
        assert!(f.w.tombstone(oid(n)).is_none());
    }
    assert_eq!(f.w.store().children(oid(LAMP)).count(), 0);
    without_script(&f.w);
    without_script(&joined(&f.w));
}

/// Someone else's protected object keeps a player from removing the script if it would lose data, or go, whatever the
/// data was; a deleted one counts too. Data that is all zeros on an object that stays is no loss. Its owner may, unless
/// another's is in the way, and an admin always may.
#[test]
fn a_removal_is_refused_on_another_owners_protected_objects() {
    use pe_world::components::Protection;
    let mut f = fx();
    with_v1(&mut f);
    let mut c = admin(&mut f);
    let b = TestKeys::new(1, 3).key(1);
    let base = f.w.modules()[&asset()].version;
    let blocked = |n: u128| Reason::RekeyBlocked { objects: vec![oid(n)], more: 0 };
    let try_all = |f: &Fx, c: &mut EntryBuilder, by: u128, what: &str| {
        let t = remove(asset(), base);
        assert_eq!(refused(&run(&mut f.w.clone(), &mut f.a.clone(), &t)), blocked(by), "{what}");
        ok(&run(&mut f.w.clone(), &mut f.b.clone(), &t));
        ok(&run(&mut f.w.clone(), c, &t));
    };
    let start = f.w.clone();
    f.w.insert(oid(LAMP), Protection { owner: b }).unwrap();
    try_all(&f, &mut c, LAMP, "it loses data");
    ok(&run(&mut f.w, &mut f.b, &tx(vec![Op::Delete { id: Target::Existing(oid(LAMP)) }])));
    try_all(&f, &mut c, LAMP, "deleted");

    f.w = start;
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, blink(1).id(), f32s(&[0.0, 0.0]))])));
    f.w.insert(oid(LAMP), Protection { owner: b }).unwrap();
    ok(&run(&mut f.w.clone(), &mut f.a.clone(), &remove(asset(), base)));
    // One under it, with nothing but zeros, would go.
    bare(&mut f.w, 300, Some(LAMP));
    ok(&run(&mut f.w, &mut f.b, &tx(vec![set(300, blink(1).id(), f32s(&[0.0, 0.0]))])));
    try_all(&f, &mut c, 300, "it would go");
}

/// What a script's links last saw on an object is no data: an object that only carries the script loses its mark and stays,
/// also an empty one, and nobody's protection stands in the way. Red: marks count as data.
#[test]
fn what_links_last_saw_is_no_data_to_a_removal() {
    let mut f = fx();
    let m = marks(1, &["glow"]);
    ok(&land(&mut f, false, &with(first(1, 1), m.clone())).0);
    bare(&mut f.w, 300, None);
    let owner = pe_world::components::Protection { owner: TestKeys::new(1, 3).key(0) };
    f.w.insert(oid(LAMP), owner).unwrap();
    ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, tag(1), vec![]), set(300, tag(1), vec![])])));
    f.w.logic_stage(|store, _, _, _, _| {
        for n in [LAMP, 300] {
            store.insert_raw(m.id(), oid(n), &[7; 16]).unwrap();
        }
    });
    let plan = f.w.removal(&asset(), TestKeys::new(1, 3).key(1)).unwrap();
    assert_eq!(
        (plan.marked, plan.data, plan.gone, plan.protected),
        (vec![oid(LAMP), oid(300)], vec![], vec![], vec![])
    );
    let at = f.w.modules()[&asset()].version;
    ok(&run(&mut f.w, &mut f.b, &remove(asset(), at)));
    assert!(f.w.store().exists(oid(300)));
    assert_eq!((f.w.store().count(m.id()), f.w.store().count(tag(1))), (0, 0));
}

/// `base` names a version the author saw: the running one or the one that waits. Any other is out of date, and so is a
/// second removal. An edit that names the script from before is refused, and changes nothing.
#[test]
fn a_removal_names_a_version_the_script_has() {
    let mut f = fx();
    with_v1(&mut f);
    let v1 = f.w.modules()[&asset()].version;
    let old = pe_seams::Version { op: 7, ..v1 };
    let stale = |r: &(Outcome, Footprint)| match refused(r) {
        Reason::Stale { current, .. } => current,
        r => panic!("{r:?}"),
    };
    assert_eq!(stale(&run(&mut f.w, &mut f.a, &remove(asset(), old))), v1);
    ok(&run(&mut f.w, &mut f.a, &commit(asset(), Some(v1), 2, 1)));
    let v2 = f.w.pending()[&asset()].version;
    ok(&run(&mut f.w.clone(), &mut f.b.clone(), &remove(asset(), v2)));
    ok(&run(&mut f.w, &mut f.b, &remove(asset(), v1)));
    let root = f.w.root();
    assert_eq!(stale(&run(&mut f.w, &mut f.a, &remove(asset(), v1))), pe_world::GENESIS);
    stale(&run(&mut f.w, &mut f.a, &commit(asset(), Some(v1), 3, 1)));
    let unknown = refused(&run(&mut f.w, &mut f.a, &remove([9; 32], v1)));
    assert!(matches!(unknown, Reason::Stale { .. }), "{unknown:?}");
    assert_eq!(f.w.root(), root);
}

/// A script that never started, its first version still waiting or voided, can be removed too.
#[test]
fn a_script_that_never_started_can_be_removed() {
    for voids in [false, true] {
        let mut f = fx();
        let t = first(1, 1);
        ok(&run(&mut f.w, &mut f.a, &t));
        ok(&run(&mut f.w, &mut f.a, &tx(vec![set(LAMP, tag(1), vec![])])));
        if voids {
            ok(&run(&mut f.w, &mut f.b, &failed_of(&t, BuildFailure::Compile)));
            assert_eq!(f.w.end_frame(Frame(1)).voided.len(), 1);
        }
        let base = f.w.pending()[&asset()].version;
        ok(&run(&mut f.w, &mut f.b, &remove(asset(), base)));
        without_script(&f.w);
        assert_eq!(f.w.end_frame(Frame(1)).voided.len(), usize::from(!voids), "one voided before isn't told again");
    }
}

/// A removed script comes back under its own id, from no version, the same source or another, and starts afresh. While
/// it is there nobody else can bring its source; once it is gone, whoever does first has its components. Red: a type
/// kept for the script that is gone.
#[test]
fn a_removed_script_comes_back_under_its_own_id() {
    let mut f = fx();
    with_v1(&mut f);
    let born = f.w.modules()[&asset()].born;
    let taken = refused(&run(&mut f.w, &mut f.b, &first(1, 1)));
    assert_eq!(taken, Reason::Invalid { field: None }, "another script has this source");
    let at = f.w.modules()[&asset()].version;
    ok(&run(&mut f.w, &mut f.b, &remove(asset(), at)));
    let gone = f.w.clone();
    for src in [1, 2] {
        f.w = gone.clone();
        let mut t = commit(asset(), None, src, 1);
        t.set_activation(Frame(4));
        ok(&run_at(&mut f.w, &mut f.a, &t, 4));
        ok(&run_at(&mut f.w, &mut f.b, &attest_of(&t), 4));
        assert_eq!(f.w.end_frame(Frame(4)).activated.len(), 1);
        let m = &f.w.modules()[&asset()];
        assert_eq!((m.v(), m.born, born), (v_of(src), 5, 2), "a new script by its age");
        assert_eq!((row(&f.w, tag(src)), row(&f.w, blink(src).id())), (None, None), "and without the old data");
    }
    // Another script with that source instead.
    f.w = gone;
    let e: SignedEntry = f.b.next(Class::Edit, Frame(1), Bytes::from(first(1, 1).encode()));
    ok(&f.w.apply_edit(Frame(1), &e));
    let other = pe_world::script::asset_created(e.entry.line, e.entry.author, e.entry.chain, e.entry.seq, 0);
    assert_eq!(f.w.script_asset(blink(1).id()), Some(other));
    refused(&run(&mut f.w, &mut f.a, &commit(asset(), None, 1, 1)));
    f.w.verify_tree_cache(DomainId(1)).unwrap();
    joined(&f.w);
}

/// A removal gives its place among the scripts back.
#[test]
fn a_removed_script_gives_its_place_back() {
    let mut f = with_scripts(MAX_SCRIPTS);
    assert_eq!(refused(&run(&mut f.w, &mut f.b, &small(1_000, AssetTarget::New(0), None))), FULL);
    let at = f.w.modules()[&asset()].version;
    ok(&run(&mut f.w, &mut f.b, &remove(asset(), at)));
    ok(&run(&mut f.w, &mut f.b, &small(1_000, AssetTarget::New(0), None)));
}

/// No amount of data keeps a script in the world: a new version of it may move 32,768 rows at most, a removal any number.
/// The world counts as one with scripts until that frame ends, though it has none left: any object may have changed.
#[test]
fn a_script_with_more_rows_than_a_version_may_move_can_be_removed() {
    let mut f = fx();
    with_v1(&mut f);
    let copies = MAX_REKEY_ROWS / 2;
    let copy = |new| Op::Copy {
        source: Target::Existing(oid(LAMP)),
        new,
        parent: Target::Root,
        index: None,
        size: 1,
        of: pe_world::edit::copied_mark(&[oid(LAMP)]),
    };
    for first in (0..copies).step_by(4_096) {
        ok(&run(&mut f.w, &mut f.a, &tx((first..copies.min(first + 4_096)).map(|k| copy(k - first)).collect())));
    }
    let base = f.w.modules()[&asset()].version;
    let r = run(&mut f.w, &mut f.a, &commit(asset(), Some(base), 2, 1));
    assert_eq!(refused(&r), Reason::TooLarge { limit: MAX_REKEY_ROWS });
    let r = run(&mut f.w, &mut f.a, &remove(asset(), base));
    ok(&r);
    assert_eq!(r.1.rows.len(), MAX_REKEY_ROWS as usize + 2);
    without_script(&f.w);
    assert!(f.w.modules().is_empty() && f.w.scripted());
    f.w.end_frame(Frame(1));
    assert!(!f.w.scripted());
}

/// A removal that arrives late, among edits that came after it, gives the world the one in time gave: a machine steps
/// again from before it, and every machine applies the same order.
#[test]
fn a_removal_then_the_script_again_steps_back_and_forth_alike() {
    let mut f = fx();
    with_v1(&mut f);
    let start = f.w.clone();
    let base = f.w.modules()[&asset()].version;
    let next = |b: &mut EntryBuilder, t: Transaction| b.next(Class::Edit, Frame(1), Bytes::from(t.encode()));
    let entries = [
        next(&mut f.a, remove(asset(), base)),
        next(&mut f.a, commit(asset(), None, 1, 1)),
        next(&mut f.b, attest_of(&first(1, 1))),
    ];
    let to = |n: usize| {
        let mut w = start.clone();
        entries[..n].iter().for_each(|e| ok(&w.apply_edit(Frame(1), e)));
        w.end_frame(Frame(1));
        w
    };
    let (gone, back) = (to(1), to(3));
    assert!(gone.modules().is_empty() && back.modules()[&asset()].version != base);
    assert_eq!(row(&back, blink(1).id()), None, "nothing of the first one's data");
    assert_eq!((to(1).root(), to(3).root()), (gone.root(), back.root()));
    assert_ne!(to(0).root(), gone.root());
}

/// What a removal costs, and doing it again from the state before it, with the hashes of what it changed: with as many
/// rows as a new version may move, and ten times as many, on objects that stay and on objects that go. Prints only.
#[test]
#[ignore = "a measurement: run it alone, in release"]
fn cost_of_a_removal() {
    use std::time::Instant;
    let me = TestKeys::new(1, 3).key(0);
    for (objects, stay) in [(16_384u128, true), (16_384, false), (163_840, true), (163_840, false)] {
        let mut f = fx();
        with_v1(&mut f);
        for n in 1_000..1_000 + objects {
            f.w.create(oid(n), None, me, pe_world::GENESIS).unwrap();
            f.w.insert(oid(n), SimSize { metres: 1.0 }).unwrap();
            if stay {
                f.w.insert(oid(n), Transform::at(Pos::ORIGIN)).unwrap();
            }
        }
        let all: Vec<u128> = (1_000..1_000 + objects).collect();
        for part in all.chunks(2_048) {
            let on = |&n: &u128| [set(n, tag(1), vec![]), set(n, blink(1).id(), f32s(&[1.0, 2.0]))];
            ok(&run(&mut f.w, &mut f.a, &tx(part.iter().flat_map(on).collect())));
        }
        f.w.root();
        let base = f.w.modules()[&asset()].version;
        let e: SignedEntry = f.a.next(Class::Edit, Frame(1), Bytes::from(remove(asset(), base).encode()));
        for again in 0..3 {
            let mut w = f.w.clone();
            let t = Instant::now();
            let r = w.apply_edit(Frame(1), &e);
            let applied = t.elapsed();
            ok(&r);
            let t = Instant::now();
            w.root();
            let rows = 2 * objects;
            println!("{rows} rows, stay {stay}, {again}: apply {applied:?}, hashes {:?}", t.elapsed());
        }
        let t = Instant::now();
        let plan = f.w.removal(&asset(), me).unwrap();
        println!("  the plan alone {:?}, {} go", t.elapsed(), plan.gone.len());
    }
}

/// Where nobody has all of the world, a script and what is done to an object come one after the other (7.9): together, whoever lacks
/// the object could judge neither, and wouldn't have the script. Everybody refuses it alike, by its bytes. Red if it is taken: then
/// only one of the two has the script.
#[test]
fn with_a_range_a_script_and_an_object_come_apart() {
    let light = || set(LAMP, ids::LIGHT, bytemuck::bytes_of(&Light::default()).to_vec());
    let together = || {
        let mut t = first(1, 1);
        t.ops.push(light());
        t
    };
    let mut whole = fx();
    ok(&run(&mut whole.w, &mut whole.a, &together()));

    let mut all = fx();
    pe_world::test_util::give_range(&mut all.w);
    let mut lacks = fx();
    lacks.w = all.w.part([oid(HAND)]).unwrap();
    lacks.w.set_here(Here::only_from(pe_core::coords::MAX_LEVEL + 1));
    let asks =
        |t: Transaction| Transaction { preconditions: vec![pe_world::edit::Precondition::Exists(oid(LAMP))], ..t };
    for f in [&mut all, &mut lacks] {
        for t in [together(), asks(first(1, 1))] {
            assert_eq!(refused(&run(&mut f.w, &mut f.b, &t)), Reason::Invalid { field: None });
            assert!(f.w.pending().is_empty());
        }
        ok(&run(&mut f.w, &mut f.a, &first(1, 1)));
        assert_eq!(f.w.pending().len(), 1);
    }
    let r = run(&mut all.w, &mut all.a, &tx(vec![light()]));
    assert!(matches!(r.0, Outcome::Applied { .. }), "{:?}", r.0);
    let r = run(&mut lacks.w, &mut lacks.a, &tx(vec![light()]));
    assert!(matches!(r.0, Outcome::NotHere { .. }), "{:?}", r.0);
    assert_eq!(lacks.w.pending(), all.w.pending());
}
