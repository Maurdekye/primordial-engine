//! Players' shaders in the world (world-model.md 7.9c): their commit, what moves from version to version, who may commit
//! one, and how they are saved and handed to someone who joins.

use bytes::Bytes;
use pe_core::{Frame, Hash, MemberKey, ObjectId, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, CutImport, DomainId, GuestLimit, Note, Outcome, PhysicsImage, Reason, Tree, Version};
use pe_sim::{ComponentDesc, ComponentId, Transform};
use pe_world::components::{Active, Protection, SimSize};
use pe_world::content::Content;
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::preset::home::home_on;
use pe_world::script::{AssetId, Author, Kind, MAX_GUEST_SCRIPTS, RekeyReport, pack_source, tag_desc};
use pe_world::shader::{ImageShape, ImageUse, Input, Inputs, Shader, What};
use pe_world::{BlobRef, BlobStore, FrameEnd, GENESIS, World, perm, savelog};

const POND: u128 = 100;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn f32s(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn numbers(name: &str, default: &[f32]) -> Input {
    let what = What::F32 { default: default.into(), color: default.len() == 3, range: None };
    Input { name: name.into(), what, about: String::new() }
}

/// Water, version `v` (the third is called Lake): 1 has a colour and a speed; 2 has other defaults for the colour, `foam`, which is on, and no speed;
/// 3 has a picture too.
fn water(v: u8) -> Shader {
    let foam = Input { name: "foam".into(), what: What::Bool { default: vec![true] }, about: String::new() };
    let waves = What::Image { read: ImageUse::Normal, shape: ImageShape::Flat };
    let waves = Input { name: "waves".into(), what: waves, about: "The small ones.".into() };
    let list = match v {
        1 => vec![numbers("deep", &[0.0, 0.5, 1.0]), numbers("speed", &[0.4])],
        2 => vec![numbers("deep", &[1.0, 0.0, 0.0]), foam],
        _ => vec![numbers("deep", &[1.0, 0.0, 0.0]), foam, waves],
    };
    Shader {
        helpers: 1,
        inputs: Inputs::new(if v == 3 { "Lake" } else { "Water" }, "", list).unwrap(),
        text: format!("// water {v}"),
    }
}

fn v_of(s: &Shader) -> Hash {
    Hash(BlobRef::of(&s.pack()).hash)
}

/// The id of the shader that member `i`'s `seq`-th entry makes.
fn asset_of(i: usize, seq: u64) -> AssetId {
    let mut b = EntryBuilder::new(&TestKeys::new(1, 3), i);
    let e = (0..seq).map(|_| b.next(Class::Edit, Frame(1), Bytes::new())).last().expect("seq >= 1");
    pe_world::script::asset_created(e.entry.line, e.entry.author, e.entry.chain, e.entry.seq, 0)
}

/// `s`'s component in shader `a`.
fn of(a: &AssetId, s: &Shader) -> ComponentDesc {
    s.component(a, &v_of(s))
}

/// The same in the tests' shader, which the editor's first entry makes.
fn desc(s: &Shader) -> ComponentDesc {
    of(&asset_of(1, 1), s)
}

fn commit(to: AssetTarget, base: Option<Version>, s: &Shader) -> Op {
    Op::commit_shader(to, base, s.pack().into())
}

fn put(c: ComponentId, bytes: Vec<u8>) -> Op {
    Op::SetRow { id: Target::Existing(oid(POND)), row: Row { component: c, instance: 0, bytes } }
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

struct Fx {
    w: World,
    /// An admin, an editor, and a guest.
    who: Vec<EntryBuilder>,
    keys: Vec<MemberKey>,
}

fn fx() -> Fx {
    let keys = TestKeys::new(1, 3);
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys.key(0), perm::ADMIN | perm::EDITOR);
    w.set_member(keys.key(1), perm::EDITOR);
    w.set_member(keys.key(2), perm::EDIT | perm::SCRIPT);
    w.create(oid(POND), None, keys.key(0), GENESIS).unwrap();
    w.insert(oid(POND), Transform::at(Pos::ORIGIN)).unwrap();
    Fx { w, who: (0..3).map(|k| EntryBuilder::new(&keys, k)).collect(), keys: (0..3).map(|k| keys.key(k)).collect() }
}

impl Fx {
    fn run(&mut self, who: usize, ops: Vec<Op>) -> Result<(), Reason> {
        let t = tx(ops);
        assert_eq!(Transaction::decode(&t.encode()).as_ref(), Some(&t), "the ops round-trip");
        let before = self.w.root();
        let e = self.who[who].next(Class::Edit, Frame(1), Bytes::from(t.encode()));
        match self.w.apply_edit(Frame(1), &e).0 {
            Outcome::Applied { .. } => Ok(()),
            Outcome::Refused { reason, .. } => {
                assert_eq!(self.w.root(), before, "a refused edit changes nothing");
                Err(reason)
            }
            other => panic!("{other:?}"),
        }
    }

    /// The world's one shader, and its version.
    fn shader(&self) -> (AssetId, Version) {
        let all = self.w.idle_scripts();
        assert_eq!(all.len(), 1);
        let (a, i) = all.iter().next().unwrap();
        assert_eq!(i.kind, Kind::Shader);
        (*a, i.version)
    }

    /// Commits `s` over the world's one shader.
    fn over(&mut self, who: usize, s: &Shader) -> Result<(), Reason> {
        let (a, v) = self.shader();
        self.run(who, vec![commit(AssetTarget::Existing(a), Some(v), s)])
    }

    fn row(&self, s: &Shader) -> Option<Vec<u8>> {
        self.w.store().get_raw(desc(s).id(), oid(POND)).map(<[u8]>::to_vec)
    }

    fn end(&mut self) -> FrameEnd {
        self.w.end_frame(Frame(1))
    }
}

fn invalid() -> Reason {
    Reason::Invalid { field: None }
}

/// One commit is all it takes: the version is there at once, for every machine, with its component and its defaults, and
/// nothing of it runs or waits for anybody. It stays though no object uses it.
#[test]
fn a_shader_is_there_with_its_commit_and_nobody_waits_for_it() {
    let mut f = fx();
    f.run(1, vec![commit(AssetTarget::New(0), None, &water(1))]).unwrap();
    let (a, version) = f.shader();
    let i = &f.w.idle_scripts()[&a];
    assert_eq!((i.v(), i.ran, i.by), (v_of(&water(1)), None, Author { key: f.keys[1], guest: false }));
    assert_eq!(i.components, [desc(&water(1)).id()]);
    assert!(f.w.modules().is_empty() && f.w.pending().is_empty() && !f.w.scripted(), "no script");
    let known = f.w.store().registry().get(desc(&water(1)).id()).unwrap();
    assert_eq!(known.default_row(), Some(&f32s(&[0.0, 0.5, 1.0, 0.4])[..]));
    assert_eq!(f.w.script_asset(known.id()), Some(a));
    assert_eq!(f.w.blobs().get(&i.source).as_deref(), Some(&water(1).pack()[..]), "every machine has its text");
    let end = f.end();
    assert_eq!((end.activated, end.voided), (vec![(a, version, None)], vec![]));
    for k in 2..50 {
        f.w.end_frame(Frame(k));
    }
    assert_eq!(f.shader(), (a, version));
}

/// A place goes back to a version from before the shader on a pond was changed (world-model.md 7.8c). The pond keeps its inputs as they are now,
/// and a small picture among them travels along. Red with what travels looked up in the version alone: the edit is refused.
#[test]
fn a_pond_comes_back_with_its_picture_though_its_shader_was_changed_since() {
    use pe_world::back::{Back, Place};
    let mut f = fx();
    // One with an id like any that an edit makes.
    let pond = oid((1 << 100) + POND);
    f.w.create(pond, None, f.keys[0], GENESIS).unwrap();
    f.w.insert(pond, Transform::at(Pos::ORIGIN)).unwrap();
    f.w.insert(pond, SimSize { metres: 1.0 }).unwrap();
    let put = |component, bytes| {
        let row = Row { component, instance: 0, bytes };
        Op::SetRow { id: Target::Existing(pond), row }
    };
    f.run(1, vec![commit(AssetTarget::New(0), None, &water(2))]).unwrap();
    f.run(1, vec![put(desc(&water(2)).id(), [&f32s(&[0.1, 0.2, 0.3])[..], &[0; 4]].concat())]).unwrap();
    f.end();
    let was = f.w.clone();
    f.over(1, &water(3)).unwrap();
    f.end();
    let picture = b"a small one".to_vec();
    let inputs = [&f32s(&[0.1, 0.2, 0.3])[..], &[0; 4], bytemuck::bytes_of(&BlobRef::of(&picture))].concat();
    let away = Transform::at(Pos::ORIGIN.checked_add(pe_core::Offset([3.0, 0.0, 0.0])).unwrap());
    let moves = put(ComponentId::TRANSFORM, bytemuck::bytes_of(&away).to_vec());
    let mut signs = |w: &mut World, who: usize, t: &Transaction| {
        let e = f.who[who].next(Class::Edit, Frame(1), Bytes::from(t.encode()));
        let out = w.apply_edit(Frame(1), &e).0;
        assert!(matches!(out, Outcome::Applied { .. }), "{out:?}");
    };
    let t = Transaction { inline: vec![picture.clone()], ..tx(vec![put(desc(&water(3)).id(), inputs.clone()), moves]) };
    signs(&mut f.w, 1, &t);
    let cells = [was.places().cell(pond).expect("a place")];
    let of = Place { cells: &cells, parted: 1_000, removed: &[], piles: &[] };
    let back = Back::of(&f.w, &was, &of);
    assert_eq!((back.back, back.skipped, &back.portions[0].edit.inline), (1, 1, &vec![picture]));
    signs(&mut f.w, 0, &back.portions[0].edit);
    assert_eq!(f.w.store().get_raw(desc(&water(3)).id(), pond), Some(&inputs[..]));
    assert!(Back::of(&f.w, &was, &of).is_empty(), "it is back");
}

/// The next version takes the old one's rows along: what the author set stays, what is new starts at its default, and a
/// value that goes is a loss only if it wasn't the default.
#[test]
fn a_new_version_moves_the_rows_and_starts_new_fields_at_their_defaults() {
    let report = |deep: [f32; 3], speed: f32| -> (Vec<u8>, RekeyReport) {
        let mut f = fx();
        f.run(1, vec![commit(AssetTarget::New(0), None, &water(1))]).unwrap();
        let [r, g, b] = deep;
        f.run(1, vec![put(desc(&water(1)).id(), f32s(&[r, g, b, speed]))]).unwrap();
        f.end();
        f.over(1, &water(2)).unwrap();
        assert_eq!(f.row(&water(1)), None);
        let r = f.end().activated.remove(0).2.unwrap();
        assert_eq!((&r.objects[..], r.rows), (&[oid(POND)][..], 1));
        (f.row(&water(2)).unwrap(), r)
    };
    let (row, r) = report([0.1, 0.2, 0.3], 0.4);
    assert_eq!(row, [&f32s(&[0.1, 0.2, 0.3])[..], &[1, 0, 0, 0]].concat(), "foam is on");
    assert!(r.losses.is_empty(), "the speed was the default");
    // Its old default is a value like any other: the look of a thing doesn't change behind its maker's back.
    assert_eq!(report([0.0, 0.5, 1.0], 0.4).0[..12], f32s(&[0.0, 0.5, 1.0]));
    // Another name is another version of the same: nothing is lost.
    let mut f = fx();
    f.run(1, vec![commit(AssetTarget::New(0), None, &water(2))]).unwrap();
    f.run(1, vec![put(desc(&water(2)).id(), [&f32s(&[0.1, 0.2, 0.3])[..], &[0; 4]].concat())]).unwrap();
    f.end();
    f.over(1, &water(3)).unwrap();
    assert_eq!(f.row(&water(3)).unwrap(), [&f32s(&[0.1, 0.2, 0.3])[..], &[0; 44]].concat());
    assert!(f.end().activated[0].2.as_ref().unwrap().losses.is_empty());
    let lost = report([0.0; 3], 2.0).1.losses;
    assert_eq!((lost.len(), lost[0].field.as_deref(), lost[0].zeroed), (1, Some("speed"), false));
}

/// An object can have the shader's inputs switched off without having any. Its list follows to the new version, and the
/// commit's author learns which version of the object that was before. The third version has another name.
#[test]
fn a_list_of_what_is_off_follows_to_a_new_version() {
    let mut f = fx();
    f.run(1, vec![commit(AssetTarget::New(0), None, &water(1))]).unwrap();
    let off = |s: &Shader| Active::default().listing([desc(s).id()]).expect("a list");
    f.w.create(oid(101), None, f.keys[0], GENESIS).unwrap();
    f.w.insert(oid(101), off(&water(1))).unwrap();
    let was = f.w.snapshot(Frame(1)).info(oid(101)).unwrap().version;
    let (a, v) = f.shader();
    let t = tx(vec![commit(AssetTarget::Existing(a), Some(v), &water(2))]);
    let e = f.who[1].next(Class::Edit, Frame(1), Bytes::from(t.encode()));
    let Outcome::Applied { notes, .. } = f.w.apply_edit(Frame(1), &e).0 else { panic!("refused") };
    assert_eq!(notes, [Note::Rekeyed(std::sync::Arc::new(vec![(oid(101), was)]))]);
    assert_eq!(f.w.store().get::<Active>(oid(101)), Some(&off(&water(2))));
    f.over(1, &water(3)).unwrap();
    assert_eq!(f.w.store().get::<Active>(oid(101)), Some(&off(&water(3))), "it is off under its new name too");
}

/// Nobody loses a value on an object somebody else protects, and nobody commits over a version they haven't seen.
#[test]
fn a_commit_that_would_take_a_protected_value_is_refused() {
    let mut f = fx();
    f.run(0, vec![commit(AssetTarget::New(0), None, &water(1))]).unwrap();
    f.run(0, vec![put(of(&asset_of(0, 1), &water(1)).id(), f32s(&[0.0, 0.5, 1.0, 2.0]))]).unwrap();
    let owner = f.keys[0];
    f.w.insert(oid(POND), Protection { owner }).unwrap();
    assert_eq!(f.over(1, &water(2)), Err(Reason::RekeyBlocked { objects: vec![oid(POND)], more: 0 }));
    f.over(0, &water(2)).unwrap();
    let (a, now) = f.shader();
    let old = Version { op: 9, ..now };
    for base in [None, Some(old)] {
        let r = f.run(0, vec![commit(AssetTarget::Existing(a), base, &water(3))]);
        assert!(matches!(r, Err(Reason::Stale { current, .. }) if current == now), "{r:?}");
    }
    let r = f.run(0, vec![commit(AssetTarget::New(0), Some(now), &water(3))]);
    assert!(matches!(r, Err(Reason::Stale { .. })), "a new one has no version: {r:?}");
}

#[test]
fn what_isnt_a_shader_is_refused() {
    let new = AssetTarget::New(0);
    let mut f = fx();
    let block = water(1).pack();
    for bad in [&block[1..], &block[..block.len() - 1], b""] {
        assert_eq!(f.run(1, vec![Op::commit_shader(new, None, Bytes::copy_from_slice(bad))]), Err(invalid()));
    }
    let limit = pe_world::script::MAX_SOURCE_BYTES;
    let large = Op::commit_shader(new, None, vec![b'a'; limit as usize + 1].into());
    assert_eq!(f.run(1, vec![large]), Err(Reason::TooLarge { limit }));
    // With a list of components beside it, or twice in one edit.
    let d = desc(&water(1));
    let d = ComponentDesc::new(d.id(), d.name(), d.fields().to_vec()).unwrap();
    let list = Op::Register { components: vec![d], modes: vec![] };
    let one = commit(new, None, &water(1));
    assert_eq!(f.run(1, vec![list, one.clone()]), Err(invalid()));
    assert_eq!(f.run(1, vec![one.clone(), commit(AssetTarget::New(1), None, &water(2))]), Err(invalid()));
    assert_eq!(f.run(1, vec![commit(AssetTarget::Existing([9; 32]), None, &water(1))]), Err(invalid()), "nobody's");

    // A script never becomes a shader, or a shader a script.
    let archive = pack_source(&[("src/lib.rs", b"//")]).unwrap();
    let v = Hash(BlobRef::of(&archive).hash);
    let h = Hash([1; 32]);
    let script = |to, base| {
        let tag = Op::Register { components: vec![tag_desc(&v)], modes: vec![] };
        vec![tag, Op::commit_script(to, base, archive.clone().into(), h, h, h, 1).as_local()]
    };
    f.run(1, script(new, None)).unwrap();
    let (a, m) = f.w.modules().iter().next().map(|(a, m)| (*a, m.version)).unwrap();
    assert_eq!(f.run(1, vec![commit(AssetTarget::Existing(a), Some(m), &water(1))]), Err(invalid()));
    f.run(1, vec![one]).unwrap();
    let (a, base) = f.shader();
    for base in [None, Some(base)] {
        assert_eq!(f.run(1, script(AssetTarget::Existing(a), base)), Err(invalid()));
    }
    // Nor when it was taken out.
    f.run(1, vec![Op::RemoveScript { script: a, base }]).unwrap();
    assert_eq!(f.run(1, script(AssetTarget::Existing(a), None)), Err(invalid()));
    let (b, base) = f.w.modules().iter().next().map(|(a, m)| (*a, m.version)).unwrap();
    f.run(1, vec![Op::RemoveScript { script: b, base }]).unwrap();
    assert_eq!(f.run(1, vec![commit(AssetTarget::Existing(b), None, &water(1))]), Err(invalid()));
}

/// Two players start from the same sample: each has a shader of their own, whose inputs are no one else's.
#[test]
fn the_same_text_can_be_two_shaders() {
    let mut f = fx();
    for who in [0, 1] {
        f.run(who, vec![commit(AssetTarget::New(0), None, &water(1))]).unwrap();
    }
    assert_eq!(f.w.idle_scripts().len(), 2);
    let [a, b] = [asset_of(0, 1), asset_of(1, 1)];
    f.run(1, vec![put(of(&a, &water(1)).id(), f32s(&[0.1, 0.2, 0.3, 1.0]))]).unwrap();
    f.run(1, vec![put(of(&b, &water(1)).id(), f32s(&[0.4, 0.5, 0.6, 2.0]))]).unwrap();
    // One goes on; the other stays as it is.
    let base = f.w.idle_scripts()[&b].version;
    f.run(1, vec![commit(AssetTarget::Existing(b), Some(base), &water(3))]).unwrap();
    let row = |c: ComponentDesc| f.w.store().get_raw(c.id(), oid(POND)).map(|r| r[..12].to_vec());
    assert_eq!(row(of(&a, &water(1))), Some(f32s(&[0.1, 0.2, 0.3])));
    assert_eq!(row(of(&b, &water(3))), Some(f32s(&[0.4, 0.5, 0.6])));
    // Both are in a home, and in what one home brings into another.
    let c = Content::whole(&f.w, &[oid(POND)], Pos::ORIGIN, None).unwrap();
    assert_eq!(Content::decode(&c.encode()).unwrap().scripts.scripts.len(), 2);
    let mut both = Content::default();
    both.append(&c);
    assert_eq!(both.scripts.rows.len(), 2);
    both.append(&c);
    assert_eq!((both.scripts.scripts.len(), both.scripts.rows.len()), (2, 4));
}

/// A guest commits shaders of their own, as many as scripts, and none over somebody else's. The same block again stays
/// whose it was.
#[test]
fn a_guest_has_shaders_of_their_own() {
    let mut f = fx();
    f.run(1, vec![commit(AssetTarget::New(0), None, &water(1))]).unwrap();
    assert_eq!(f.over(2, &water(2)), Err(Reason::NoPermission));
    let named = |k: usize| Shader { text: format!("// {k}"), ..water(1) };
    for k in 0..MAX_GUEST_SCRIPTS {
        f.run(2, vec![commit(AssetTarget::New(0), None, &named(k))]).unwrap();
    }
    let full = Reason::GuestLimit { which: GuestLimit::Scripts, limit: MAX_GUEST_SCRIPTS as u32 };
    assert_eq!(f.run(2, vec![commit(AssetTarget::New(0), None, &named(99))]), Err(full));
    let guests = Author { key: f.keys[2], guest: true };
    let theirs = |f: &Fx| {
        let of = |v: Hash| f.w.idle_scripts().iter().find(|(_, i)| i.v() == v).map(|(a, i)| (*a, i.version, i.by));
        of(v_of(&named(0))).unwrap()
    };
    let (a, base, by) = theirs(&f);
    assert_eq!(by, guests);
    // An admin commits the same again, and then another version.
    f.run(0, vec![commit(AssetTarget::Existing(a), Some(base), &named(0))]).unwrap();
    let (_, base, by) = theirs(&f);
    assert_eq!(by, guests);
    f.run(0, vec![commit(AssetTarget::Existing(a), Some(base), &water(3))]).unwrap();
    assert_eq!(f.w.idle_scripts()[&a].by, Author { key: f.keys[0], guest: false });
}

/// The entry that commits a shader can put it on a material, whose field takes nothing else that has no id yet.
#[test]
fn a_material_takes_the_shader_its_own_entry_commits() {
    use pe_sim::Component;
    use pe_world::components::{Light, Material};
    let mut f = fx();
    f.w.insert(oid(POND), Material::default()).unwrap();
    f.w.insert(oid(POND), Light::default()).unwrap();
    let on = |component, field, to| Op::SetAsset { id: Target::Existing(oid(POND)), component, instance: 0, field, to };
    let new = AssetTarget::New(0);
    let water = commit(new, None, &water(1));
    for bad in [on(Material::ID, 0, AssetTarget::New(1)), on(Material::ID, 1, new), on(Light::ID, 0, new)] {
        assert!(matches!(f.run(1, vec![water.clone(), bad]), Err(Reason::Invalid { .. })));
    }
    assert!(matches!(f.run(1, vec![on(Material::ID, 0, new)]), Err(Reason::Invalid { .. })), "it commits none");
    f.run(1, vec![on(Material::ID, 0, new), water]).unwrap();
    let named = |f: &Fx| f.w.store().get::<Material>(oid(POND)).unwrap().shader;
    assert_eq!(named(&f), f.shader().0);
    f.run(1, vec![on(Material::ID, 0, AssetTarget::Existing([3; 32]))]).unwrap();
    assert_eq!(named(&f), [3; 32]);
}

/// Taken out, a shader takes its inputs along on every object, and comes back under its own id.
#[test]
fn a_shader_is_taken_out_with_its_inputs() {
    let mut f = fx();
    f.run(1, vec![commit(AssetTarget::New(0), None, &water(1))]).unwrap();
    f.run(1, vec![put(desc(&water(1)).id(), f32s(&[0.0, 0.5, 1.0, 2.0]))]).unwrap();
    let (a, base) = f.shader();
    f.run(1, vec![Op::RemoveScript { script: a, base }]).unwrap();
    assert!(f.w.idle_scripts().is_empty() && f.row(&water(1)).is_none());
    assert!(f.w.store().exists(oid(POND)), "the pond has more than its water");
    f.run(1, vec![commit(AssetTarget::Existing(a), None, &water(1))]).unwrap();
    assert_eq!((f.shader().0, a), (a, asset_of(1, 1)));
}

/// Taking a shader out loses what somebody set, and that is what differs from the defaults: black is lost where the default
/// is blue. On an object someone else protects it isn't done then; where everything is as it began, it is.
#[test]
fn what_differs_from_the_defaults_is_what_a_removal_loses() {
    let mut f = fx();
    f.run(0, vec![commit(AssetTarget::New(0), None, &water(1))]).unwrap();
    let c = of(&asset_of(0, 1), &water(1)).id();
    f.run(0, vec![put(c, f32s(&[0.0; 4]))]).unwrap();
    let owner = f.keys[0];
    f.w.insert(oid(POND), Protection { owner }).unwrap();
    let (script, base) = f.shader();
    let out = || vec![Op::RemoveScript { script, base }];
    assert_eq!(f.run(1, out()), Err(Reason::RekeyBlocked { objects: vec![oid(POND)], more: 0 }));
    f.run(0, vec![put(c, f32s(&[0.0, 0.5, 1.0, 0.4]))]).unwrap();
    f.run(1, out()).unwrap();

    // The same of an object that was deleted, which may come back.
    for (row, kept) in [([0.0; 4], true), ([0.0, 0.5, 1.0, 0.4], false)] {
        let mut f = fx();
        f.run(0, vec![commit(AssetTarget::New(0), None, &water(1))]).unwrap();
        f.run(0, vec![put(c, f32s(&row))]).unwrap();
        f.w.insert(oid(POND), Protection { owner }).unwrap();
        f.run(0, vec![Op::Delete { id: Target::Existing(oid(POND)) }]).unwrap();
        let (script, base) = f.shader();
        let refused = kept.then(|| Reason::RekeyBlocked { objects: vec![oid(POND)], more: 0 });
        assert_eq!(f.run(1, vec![Op::RemoveScript { script, base }]).err(), refused);
    }
}

/// Someone who joins has the same shader, its defaults included, without compiling anything.
#[test]
fn a_joiner_has_the_shader_and_its_defaults() {
    let mut f = fx();
    f.run(1, vec![commit(AssetTarget::New(0), None, &water(2))]).unwrap();
    f.run(1, vec![put(desc(&water(2)).id(), [&f32s(&[0.1, 0.2, 0.3])[..], &[0; 4]].concat())]).unwrap();
    let (w, d) = (&f.w, DomainId(1));
    let t = w.tree(d);
    let keys = pe_seams::all_keys(&t).expect("whole");
    let imp = CutImport {
        blobs: vec![Bytes::from(water(2).pack())],
        cut: pe_seams::Cut { at: pe_seams::CutRef { line: w.line(), height: 0, frame: w.frame() }, heads: Vec::new() },
        target_root: t.root(),
        records: t.export(&keys),
        absent: Vec::new(),
        physics: Some(PhysicsImage { domain: d, frame: w.frame(), global: Hash::ZERO, bytes: Default::default() }),
    };
    let got = World::new(0, BlobStore::default()).import(d, &imp).unwrap();
    assert_eq!((got.root_hash(d), got.idle_scripts()), (w.root_hash(d), w.idle_scripts()));
    let known = |w: &World| w.store().registry().get(desc(&water(2)).id()).cloned();
    assert_eq!(known(&got), Some(desc(&water(2))));
    // The block has to come along: without it nobody here could draw it.
    let none = CutImport { blobs: vec![], ..imp };
    assert!(World::new(0, BlobStore::default()).import(d, &none).is_err());
}

fn opened(c: &Content) -> World {
    let line = pe_world::preset::genesis_line(b"a home's record");
    home_on(line, 5, BlobStore::default(), Pos::ORIGIN, c).unwrap().world
}

/// A home keeps its shaders, one that no object uses yet too, in the file it is written to and in the one that grows. A
/// block that says otherwise than the file beside it isn't let in.
#[test]
fn a_home_keeps_a_shader_that_nothing_uses_yet() {
    let mut f = fx();
    f.run(1, vec![commit(AssetTarget::New(0), None, &water(2))]).unwrap();
    let (a, _) = f.shader();
    let whole = Content::whole(&f.w, &[oid(POND)], Pos::ORIGIN, None).unwrap();
    let c = Content::decode(&whole.encode()).unwrap();
    assert_eq!((c.scripts.scripts.len(), &c.unread[..]), (1, &[][..]));

    let savelog::Changed { change, next, .. } = savelog::State::default().change_to(&whole);
    let mut file = savelog::header();
    file.extend(savelog::encode(&mut savelog::At::first([7; 8]), &change, next, 0, true));
    let grown = savelog::read(&file).unwrap().state.content().0;
    assert_eq!(grown.scripts, whole.scripts, "whose it is too");

    for c in [&c, &grown] {
        let mut w = opened(c);
        let i = &w.idle_scripts()[&a];
        assert_eq!((i.kind, i.v(), i.version), (Kind::Shader, v_of(&water(2)), GENESIS));
        assert_eq!(w.store().registry().get(desc(&water(2)).id()), Some(&desc(&water(2))));
        // It can go on an object, and the next version moves it.
        let mut b = EntryBuilder::new(&TestKeys::new(1, 3), 1);
        w.set_member(f.keys[1], perm::EDITOR);
        let pond = w.content_roots(&[]).into_iter().find(|&o| w.store().get::<Transform>(o).is_some()).unwrap();
        let bytes = [&f32s(&[0.1, 0.2, 0.3])[..], &[0; 4]].concat();
        let row = Row { component: desc(&water(2)).id(), instance: 0, bytes: bytes.clone() };
        let ops = [
            Op::SetRow { id: Target::Existing(pond), row },
            commit(AssetTarget::Existing(a), Some(GENESIS), &water(3)),
        ];
        for op in ops {
            let e = b.next(Class::Edit, Frame(1), Bytes::from(tx(vec![op]).encode()));
            let r = w.apply_edit(Frame(1), &e).0;
            assert!(matches!(r, Outcome::Applied { .. }), "{r:?}");
        }
        let row = w.store().get_raw(desc(&water(3)).id(), pond).unwrap();
        assert_eq!((row[..16] == bytes, row[16..].iter().all(|b| *b == 0)), (true, true), "no picture yet");
    }

    // Other defaults than its own block's.
    let mut wrong = c.clone();
    let d = &mut wrong.scripts.scripts[0].components[0];
    *d = d.clone().with_default(&[0; 16]).unwrap();
    assert!(opened(&wrong).idle_scripts().is_empty());

    // Only a shader's component has defaults: a script that brings one with them stays out.
    let d = desc(&water(2));
    let id = pe_world::script::script_component_id(&v_of(&water(2)), d.name(), d.fields().to_vec()).unwrap();
    let plain = ComponentDesc::new(id, d.name(), d.fields().to_vec()).unwrap();
    let kept = |component: ComponentDesc| {
        let mut c = c.clone();
        let s = &mut c.scripts.scripts[0];
        (s.kind, s.components) = (Kind::Shared, vec![component]);
        Content::decode(&c.encode()).unwrap().scripts.scripts.len()
    };
    assert_eq!(kept(plain.clone()), 1);
    assert_eq!(kept(plain.with_default(d.default_row().unwrap()).unwrap()), 0);
}
