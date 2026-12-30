//! Divergence injection for M1's "What the hash covers" test (feature `test-util`, never in a shipped build; the gate
//! checks pe-app's normal edges). [`divergence`] damages one record of one of the five hashed kinds in a world,
//! bypassing every check (plus a body's physics state, the leaf most likely to diverge for real; @coordinator-opus), and into each of the other hashed tables (registry, cooldowns, tombstones, hand packs, push
//! windows; item 2), and returns the leaf it changed, so a test can assert that the hash tree finds
//! exactly that leaf: pe-world's own detection test, and @diverge-eng's repair by rungs 1 and 2 on the real pe-world.

use std::sync::Arc;

use pe_core::{EntryRef, Frame, Hash, MemberKey, ObjectId, Pos};
use pe_seams::{LeafKey, Version};
use pe_sim::{ComponentDesc, ComponentId, FieldDesc, FieldKind, Transform};

use crate::components::{BodyState, Hand};
use crate::input::{HandPose, Pack};
use crate::per_player::FeedValue;
use crate::script::{ModuleRow, PendingCommit, script_component_id, tag_desc};
use crate::tree::table;
use crate::{BlobStore, Claim, GENESIS, World, perm};

/// Edits past every rule, for tests that only need two states that differ.
impl World {
    /// `id` below `to`, or a root; refused, with nothing changed, where the store refuses it.
    pub fn reparent_for_test(&mut self, id: ObjectId, to: Option<ObjectId>) -> bool {
        self.store.set_parent(id, to, None).is_ok()
    }

    /// `id` and everything below it are gone, without a tombstone.
    pub fn destroy_for_test(&mut self, id: ObjectId) {
        self.store.destroy(id).expect("there is one");
    }

    /// `id` and everything below it are gone, each with its tombstone.
    pub fn delete_for_test(&mut self, id: ObjectId, frame: Frame) {
        let doomed = self.store.subtree(id);
        let stones = self.stones_of(&doomed, EntryRef(Hash([12; 32])), frame);
        self.store.destroy(id).expect("there is one");
        self.bury(stones, true);
    }

    /// `member` may not grab `id`, which there may not be, until `until`.
    pub fn cooldown_for_test(&mut self, member: MemberKey, id: ObjectId, until: Frame) {
        Arc::make_mut(&mut self.inputs).cooldowns.insert((member, id), until);
    }
}

/// The five kinds of hashed state M1's test injects into (docs/refound-plan.md M1, "What the hash covers").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An engine component row (here the first object's `Transform`).
    Field,
    /// The governance table (a member's permission bits).
    Governance,
    /// The table of roles (the frame a member came in at).
    Roles,
    /// The claims table (a hold's expiry).
    Claim,
    /// A script component row (logic state).
    LogicState,
    /// The modules table (a script's current version).
    ModuleVersion,
    /// A body's physics state (a `BodyState` row: velocities, sleep and digest).
    BodyState,
    /// A pending commit's attestations (6.2a), hashed in the modules table beside the current row.
    PendingAttestation,
    /// The registry table (6.6): the asset that registered a script component.
    Registry,
    /// The cooldowns table (8.1): a member's grab cooldown on an object.
    Cooldown,
    /// The tombstones table (7.5): a deleted object's tombstone.
    Tombstone,
    /// The hand packs table (8.1): a hand's pending pose pack.
    HandPack,
    /// The push windows table (8.1): a member's pushes in the last second.
    PushWindow,
    /// The field modes table (logic.md 7.4): a per-player field's selector.
    FieldMode,
    /// The feed table (logic.md 7.4): a member's published value's place in its frame.
    Feed,
    /// The pinned cycle breaks (logic.md 3.5): a pin's row.
    CyclePin,
    /// The guests' counts (7.8a): how many things one has made.
    Guests,
    /// Whose things went (7.8b): the step.
    Cleared,
    /// Who is in range of what (3.5b): since when.
    Presence,
    /// What began without its real state (3.5b): from which frame.
    Started,
    /// What happened to each object (agreement.md 3b): one's running hash.
    Happened,
    /// What an object looked for and nobody had (3.5c): since when.
    Sought,
    /// The newest arrival of each member (8.2a): its frame.
    Arrived,
    /// Since when a group has stood still (3.5a): the step.
    Stops,
    /// What admins said of joining histories (3.5d): when.
    Agreed,
    /// What was called back from wherever it was (7.8c): the step.
    Called,
    Freed,
    /// A row's edit version alone (7.3), its bytes unchanged: hashed in the object's leaf, read by preconditions and
    /// merges, and the damage a repair comparing only row bytes would miss (@chunks-reviewer).
    RowVersion,
}

impl Kind {
    pub const ALL: [Kind; 28] = [
        Kind::Field,
        Kind::Governance,
        Kind::Roles,
        Kind::Claim,
        Kind::LogicState,
        Kind::ModuleVersion,
        Kind::BodyState,
        Kind::PendingAttestation,
        Kind::Registry,
        Kind::Cooldown,
        Kind::Tombstone,
        Kind::HandPack,
        Kind::PushWindow,
        Kind::FieldMode,
        Kind::Feed,
        Kind::CyclePin,
        Kind::Guests,
        Kind::Cleared,
        Kind::Presence,
        Kind::Started,
        Kind::Happened,
        Kind::Sought,
        Kind::Arrived,
        Kind::Stops,
        Kind::Agreed,
        Kind::Called,
        Kind::Freed,
        Kind::RowVersion,
    ];
}

/// The asset of [`five_kinds`]' script.
pub const ASSET: [u8; 32] = [0xA5; 32];

/// A small world with something of every [`Kind`], built by trusted construction: two members, an object with a
/// `Transform` and a `BodyState`, a hand holding it (a claim), and a script version (its modules row, tag and one
/// component with a row on the object, both registered by the asset) with a next version pending, attested by its
/// author; a tombstone of a deleted third object; an input record of each kind: a cooldown, the hand's pending
/// pack and a push window; and a per-player field (logic.md 7.4): the script component's `phase` decoupled on the
/// object, with member B's published value. For hashing tests only:
/// the pending commit reuses the current version's component ids under another V, which no real commit can (ids
/// derive from V), so don't activate it (@chunks-reviewer's note).
pub fn five_kinds() -> World {
    let (a, b) = (MemberKey([1; 32]), MemberKey([2; 32]));
    let (lamp, hand, gone) = (ObjectId::from_u128(100), ObjectId::from_u128(101), ObjectId::from_u128(102));
    let mut w = World::new(1, BlobStore::default());
    w.set_member(a, perm::EDITOR);
    w.set_member(b, perm::EDITOR);
    for id in [lamp, hand, gone] {
        w.create(id, None, a, GENESIS).expect("fresh id");
        w.insert(id, Transform::at(Pos::ORIGIN)).expect("live object");
    }
    // A hand is an object with a `Hand` row; without one the input stage drops its pack on the next frame
    // (@diverge-eng).
    w.insert(hand, Hand { owner: a, ..Hand::default() }).expect("live object");
    // The lamp counts as a guest's.
    let before = w.clone();
    w.mark_made(&[lamp]);
    w.settle_guests(&before, [lamp]);
    let stone = crate::apply::tombstone_of(&w.store, gone, EntryRef(Hash([11; 32])), Frame(3), Frame(3603));
    w.store.destroy(gone).expect("live object");
    Arc::make_mut(&mut w.tombstones).insert(gone, stone);
    let inputs = Arc::make_mut(&mut w.inputs);
    inputs.cooldowns.insert((b, lamp), Frame(30));
    let pose = HandPose { pos: Pos::ORIGIN, rot: [0.0, 0.0, 0.0, 1.0], grip: 0.5, engaged: true, fingers: None };
    // The longest hold a pack can carry, so with the `Hand` row above it lives to frame 258, past a replica's first
    // cuts, and a repair test on the real replica can see it (@diverge-eng: with hold 1 it was gone at
    // frame 4).
    inputs.packs.insert(hand, Pack { stamp: Frame(2), poses: vec![pose], hold: u8::MAX });
    inputs.pushes.insert(b, [(Frame(3), 0.25)].into());
    let body = BodyState {
        linear: [0.5, 0.0, 0.0],
        angular: [0.0; 3],
        sleep_time: 0.0,
        awake: 1,
        _pad: [0; 3],
        digest: [4; 32],
    };
    w.insert(lamp, body).expect("live object");
    w.set_claim(lamp, Claim { hand, member: a, since: Frame(0), until: Frame(600) }).expect("live object");
    // The archives are real blobs in the world's store, so an import that carries the modules table carries them
    // (logic.md 4.1a): V is the current row's archive hash.
    let source = w.blobs().put(&[7; 64]);
    let pending_source = w.blobs().put(&[8; 64]);
    let v = Hash(source.hash);
    let fields = vec![FieldDesc::new("period", FieldKind::F32, 0, 1), FieldDesc::new("phase", FieldKind::F32, 4, 1)];
    let id = script_component_id(&v, "Blink", fields.clone()).expect("a valid description");
    let blink = ComponentDesc::new(id, "Blink", fields).expect("a valid description");
    let tag = tag_desc(&v);
    let mut components = vec![tag.id(), blink.id()];
    components.sort();
    for d in [tag.clone(), blink] {
        Arc::make_mut(&mut w.script_ids).insert(d.id(), ASSET);
        w.store.register(d).expect("new ids");
    }
    w.store.insert_raw(tag.id(), lamp, &[]).expect("registered");
    let row: Vec<u8> = [2.0f32, 0.5].iter().flat_map(|f| f.to_le_bytes()).collect();
    w.store.insert_raw(id, lamp, &row).expect("registered");
    let module = ModuleRow {
        version: Version { entry: EntryRef(Hash([9; 32])), op: 1 },
        source,
        toolchain: Hash([1; 32]),
        sdk: Hash([2; 32]),
        author_module: Hash([3; 32]),
        components,
        activate_at: Frame(1),
        faulted: None,
        born: 1,
        changed: 1,
        local: false,
        by: crate::script::Author { key: a, guest: false },
    };
    let pending = PendingCommit {
        version: Version { entry: EntryRef(Hash([10; 32])), op: 1 },
        author: a,
        source: pending_source,
        toolchain: module.toolchain,
        sdk: module.sdk,
        author_module: module.author_module,
        components: module.components.clone(),
        modes: Vec::new(),
        commit_frame: Frame(5),
        deadline: Frame(1205),
        voters: vec![a, b],
        attested: vec![(a, Frame(5))],
        failed: Vec::new(),
        void: None,
        by: crate::script::Author { key: a, guest: false },
    };
    Arc::make_mut(&mut w.modules).insert(ASSET, module);
    Arc::make_mut(&mut w.pending).insert(ASSET, pending);
    use crate::per_player::{FeedKey, FeedValue, Mode, ModeKey, ModeRow, Selector};
    let t = Arc::make_mut(&mut w.per_player);
    t.modes.insert(
        ModeKey { component: id, field: 1, object: Some(lamp) },
        ModeRow { mode: Mode::Decoupled, selector: Selector::Latest },
    );
    t.feed.insert(
        FeedKey { object: lamp, component: id, field: 1, member: b },
        FeedValue { value: 0.75f32.to_le_bytes().to_vec(), frame: Frame(4), index: 0 },
    );
    let pin = crate::cycle_pins::PinKey { script: ASSET, component: id, system: "blink".into(), field: None };
    Arc::make_mut(&mut w.cycle_pins).insert(pin, crate::cycle_pins::PinRow::Cut);
    Arc::make_mut(&mut w.cleared).insert(MemberKey([9; 32]), 3);
    crate::components::register_sim_range(&mut w.store);
    w.insert(lamp, crate::components::SimRange { cells: 2, largest: 0 }).expect("live object");
    w.present = crate::presence::Present::sample(a, b);
    w.happened.insert(lamp, crate::happened::Trace(pe_seams::Short([7; 16])));
    w.sought.insert(lamp, Arc::new([(gone, Frame(4))].into()));
    let came = crate::arrive::Arrived { at: Frame(3), body: lamp, at_spot: true };
    Arc::make_mut(&mut w.arrivals).insert(b, came);
    w.stops.insert(lamp, crate::still::Since(7));
    let entry = pe_core::EntryRef(pe_core::Hash([5; 32]));
    let said = crate::agreed::Said { answer: crate::agreed::Answer::Join, by: a, at: Frame(3), entry };
    let whose = crate::agreed::Whose::Return { who: b, began: Frame(2) };
    Arc::make_mut(&mut w.agreed).insert(whose, crate::agreed::Agreed { join: Some(said), keep: None });
    w.called.insert(ObjectId::from_u128(77), (3, ()));
    w.freed.insert(ObjectId::from_u128(78), (4, crate::freed::Whose::Of(b)));
    w
}

/// Players can have a body in `w`.
pub fn give_bodies(w: &mut World) {
    crate::components::register_player(&mut w.store);
}

/// Makes `w` a domain of which everybody has only what is near them, without a frame's end for it.
pub fn give_range(w: &mut World) {
    let members: Vec<MemberKey> = w.members.keys().copied().filter(|m| *m != MemberKey::LOGIC).collect();
    let frame = w.store.frame();
    w.present.at.set_reach(pe_seams::presence::Reach::NEAR, members, frame);
}

/// Moves the first object that has a transform, and keeps the hash it had: a row that changed with nobody noting it. The
/// world's tree reads as before, and only a new hash of the row shows it ([`World::verify_tree_cache`]). `None` if no
/// object has a kept hash.
pub fn move_unnoticed(w: &mut World) -> Option<ObjectId> {
    let leaf = |s: &pe_sim::SimStore, id| crate::tree::leaf_in(s, id).expect("a live object has a record").0;
    w.store.refresh_hashes(leaf);
    let id = w.store.objects().find(|&id| w.store.get::<Transform>(id).is_some())?;
    let kept = w.store.cached_hash(id)?;
    let mut t = *w.store.get::<Transform>(id)?;
    t.pos[0] += 0.001;
    w.store.insert(id, t).ok()?;
    w.store.refresh_hashes(|s, i| if i == id { kept } else { leaf(s, i) });
    Some(id)
}

/// The leaf that `id`'s record is in.
fn object_leaf(w: &World, id: ObjectId) -> LeafKey {
    if w.goes_by_cell() { LeafKey::Placed(id) } else { LeafKey::Object(id) }
}

/// The leaf that table `t`'s rows of object `id` are in.
fn rows_leaf(w: &World, t: u8, id: ObjectId) -> LeafKey {
    match w.table_with_objects(t) {
        true if w.store.exists(id) => LeafKey::Placed(id),
        true => LeafKey::Rows { table: t, id },
        false => LeafKey::Table(t),
    }
}

/// Damages one record of `kind` in `w` and returns the leaf that now differs from an undamaged twin; `None` if `w`
/// has nothing of that kind. Each damage is small and keeps the record well-formed:
/// - `Field`: the first object with a `Transform` moves 1 mm along x;
/// - `Governance`: the first member's `perm::AGENT` bit flips (a member never leaves the table this way);
/// - `Claim`: the first claim's `until` grows by one frame;
/// - `LogicState`: the first row of the first sized script component, in modules order, has its first byte's lowest
///   bit flipped (a finite `f32` stays finite);
/// - `ModuleVersion`: the first modules row's version names the next op of its entry;
/// - `BodyState`: the first body's linear velocity gains 1 mm/s along x;
/// - `PendingAttestation`: the first pending commit's last attestation is dropped;
/// - `Registry`: the first script component's registering asset has its last byte's lowest bit flipped;
/// - `Cooldown`: the first cooldown ends one frame later;
/// - `Tombstone`: the first tombstone expires one frame later;
/// - `Roles`: the first member came in one frame later;
/// - `HandPack`: the first pending hand pack's stamp is one frame later;
/// - `PushWindow`: the first member's newest push grows by 0.001 N·s;
/// - `FieldMode`: the first field modes row's selector becomes the owner;
/// - `Feed`: the first feed row's index grows by one;
/// - `CyclePin`: the first pin row becomes `Kept`;
/// - `RowVersion`: the first object with a `Transform` has that row's version name the next op of its entry.
pub fn divergence(w: &mut World, kind: Kind) -> Option<LeafKey> {
    match kind {
        Kind::Field => {
            let id = w.store.objects().find(|&id| w.store.get::<Transform>(id).is_some())?;
            let mut t = *w.store.get::<Transform>(id)?;
            t.pos[0] += 0.001;
            w.store.insert(id, t).ok()?;
            Some(object_leaf(w, id))
        }
        Kind::Governance => {
            let (&key, &perms) = w.members.iter().next()?;
            Arc::make_mut(&mut w.members).insert(key, perms ^ perm::AGENT);
            Some(LeafKey::Table(table::GOVERNANCE))
        }
        Kind::Roles => {
            let (&key, &perms) = w.members.iter().next()?;
            let since = w.gov.members().get(&key)?.since;
            let gov = Arc::make_mut(&mut w.gov);
            gov.set_rights(key, 0, since);
            gov.set_rights(key, perms, pe_core::Frame(since.0 + 1));
            Some(LeafKey::Table(table::ROLES))
        }
        Kind::Claim => {
            let object = *w.claims.keys().next()?;
            Arc::make_mut(&mut w.claims).get_mut(&object)?.until.0 += 1;
            Some(rows_leaf(w, table::CLAIMS, object))
        }
        Kind::LogicState => {
            let (c, id) = w
                .modules
                .values()
                .flat_map(|m| m.components.iter())
                .find_map(|&c| w.store.rows(c).next().filter(|(_, row)| !row.is_empty()).map(|(id, _)| (c, id)))?;
            let mut row = w.store.get_raw(c, id)?.to_vec();
            row[0] ^= 1;
            w.store.insert_raw(c, id, &row).ok()?;
            Some(object_leaf(w, id))
        }
        Kind::ModuleVersion => {
            let asset = *w.modules.keys().next()?;
            let m = Arc::make_mut(&mut w.modules).get_mut(&asset)?;
            m.version.op = m.version.op.wrapping_add(1);
            Some(LeafKey::Table(table::MODULES))
        }
        Kind::BodyState => {
            let id = w.store.objects().find(|&id| w.store.get::<BodyState>(id).is_some())?;
            let mut b = *w.store.get::<BodyState>(id)?;
            b.linear[0] += 0.001;
            w.store.insert(id, b).ok()?;
            Some(object_leaf(w, id))
        }
        Kind::PendingAttestation => {
            let asset = *w.pending.iter().find(|(_, p)| !p.attested.is_empty())?.0;
            Arc::make_mut(&mut w.pending).get_mut(&asset)?.attested.pop();
            Some(LeafKey::Table(table::MODULES))
        }
        Kind::Registry => {
            let c = *w.script_ids.keys().next()?;
            Arc::make_mut(&mut w.script_ids).get_mut(&c)?[31] ^= 1;
            Some(LeafKey::Table(table::REGISTRY))
        }
        Kind::Cooldown => {
            let k = *w.inputs.cooldowns.keys().next()?;
            Arc::make_mut(&mut w.inputs).cooldowns.get_mut(&k)?.0 += 1;
            Some(rows_leaf(w, table::COOLDOWNS, k.1))
        }
        Kind::Tombstone => {
            let id = *w.tombstones.keys().next()?;
            Arc::make_mut(&mut w.tombstones).change(&id, |t| t.expires.0 += 1)?;
            Some(rows_leaf(w, table::TOMBSTONES, id))
        }
        Kind::HandPack => {
            let hand = *w.inputs.packs.keys().next()?;
            Arc::make_mut(&mut w.inputs).packs.get_mut(&hand)?.stamp.0 += 1;
            Some(rows_leaf(w, table::HAND_PACKS, hand))
        }
        Kind::PushWindow => {
            let m = *w.inputs.pushes.iter().find(|(_, q)| !q.is_empty())?.0;
            Arc::make_mut(&mut w.inputs).pushes.get_mut(&m)?.back_mut()?.1 += 0.001;
            Some(LeafKey::Table(table::PUSH_WINDOWS))
        }
        Kind::FieldMode => {
            let (k, r) = w.per_player.modes.iter().next()?;
            let owner = crate::per_player::ModeRow { selector: crate::per_player::Selector::Owner, ..*r };
            Arc::make_mut(&mut w.per_player).modes.insert(k, owner);
            Some(rows_leaf(w, table::FIELD_MODES, k.object.unwrap_or(ObjectId::NONE)))
        }
        Kind::Feed => {
            let (k, v) = w.per_player.feed.iter().next().map(|(k, v)| (k, v.clone()))?;
            Arc::make_mut(&mut w.per_player).feed.insert(k, FeedValue { index: v.index + 1, ..v });
            Some(rows_leaf(w, table::FEED, k.object))
        }
        Kind::CyclePin => {
            let k = w.cycle_pins.keys().next()?.clone();
            *Arc::make_mut(&mut w.cycle_pins).get_mut(&k)? = crate::cycle_pins::PinRow::Kept;
            Some(LeafKey::Table(table::CYCLE_PINS))
        }
        Kind::Guests => {
            Arc::make_mut(&mut w.guests).members.values_mut().next()?.parts += 1;
            Some(LeafKey::Table(table::GUESTS))
        }
        Kind::Cleared => {
            *Arc::make_mut(&mut w.cleared).values_mut().next()? += 1;
            Some(LeafKey::Table(table::CLEARED))
        }
        Kind::Arrived => {
            Arc::make_mut(&mut w.arrivals).values_mut().next()?.at.0 += 1;
            Some(LeafKey::Table(table::ARRIVED))
        }
        Kind::Agreed => {
            Arc::make_mut(&mut w.agreed).values_mut().next()?.join.as_mut()?.at.0 += 1;
            Some(LeafKey::Table(table::AGREED))
        }
        Kind::Called => {
            let (x, (step, ())) = w.called.iter().next()?;
            w.called.insert(x, (step + 1, ()));
            Some(LeafKey::Table(table::CALLED))
        }
        Kind::Freed => {
            let (x, (step, whose)) = w.freed.iter().next()?;
            w.freed.insert(x, (step + 1, whose));
            Some(LeafKey::Table(table::FREED))
        }
        Kind::Presence => w.present.spoil().then_some(LeafKey::Table(table::PRESENCE)),
        Kind::Happened => {
            let (&id, t) = w.happened.iter().next()?;
            let mut t = *t;
            t.0.0[3] ^= 1;
            w.happened.insert(id, t);
            Some(rows_leaf(w, table::HAPPENED, id))
        }
        Kind::Stops => {
            let (&id, s) = w.stops.iter().next()?;
            let s = crate::still::Since(s.0 + 1);
            w.stops.insert(id, s);
            Some(rows_leaf(w, table::STOPS, id))
        }
        Kind::Sought => {
            let (&id, r) = w.sought.iter().next()?;
            let mut r = Arc::clone(r);
            Arc::make_mut(&mut r).values_mut().next()?.0 += 1;
            w.sought.insert(id, r);
            Some(rows_leaf(w, table::SOUGHT, id))
        }
        Kind::Started => w.present.spoil_started().then_some(LeafKey::Table(table::STARTED)),
        Kind::RowVersion => {
            let c = ComponentId::TRANSFORM;
            let id = w.store.objects().find(|&id| w.store.row_version(c, id).is_some())?;
            let mut v = w.store.row_version(c, id)?;
            v.op = v.op.wrapping_add(1);
            w.store.set_row_version(c, id, v).then(|| object_leaf(w, id))
        }
    }
}

/// Writes the hash of encoded content (format 2) again, after a test changed what it covers.
pub fn rehash(content: &mut [u8]) {
    let hash = crate::components::BlobRef::of(&content[50..]).hash;
    content[18..50].copy_from_slice(&hash);
}

/// `c` as versions up to v0.2.1 saved it: content format 1, with no component table, whatever rows it has.
pub fn format_1(c: &crate::content::Content) -> Vec<u8> {
    let mut w = crate::content::MAGIC.to_vec();
    w.extend(1u16.to_le_bytes());
    w.extend((c.items.len() as u64).to_le_bytes());
    for it in &c.items {
        w.extend(it.parent.unwrap_or(u32::MAX).to_le_bytes());
        w.extend((it.rows.len() as u32).to_le_bytes());
        for (id, bytes) in &it.rows {
            w.extend(id.0.to_le_bytes());
            w.extend((bytes.len() as u64).to_le_bytes());
            w.extend(bytes);
        }
    }
    w.extend((c.blobs.len() as u64).to_le_bytes());
    for b in c.blobs.values() {
        w.extend((b.len() as u64).to_le_bytes());
        w.extend(b);
    }
    w
}

/// `file`, content format 1, with `rows` added to its first object, in the order of their ids.
pub fn format_1_with(file: &[u8], rows: &[(pe_sim::ComponentId, Vec<u8>)]) -> Vec<u8> {
    let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().expect("four bytes"));
    // The magic, the format, how many objects there are, and the first one's parent.
    let count = crate::content::MAGIC.len() + 2 + 8 + 4;
    let (n, mut end) = (u32_at(count), count + 4);
    let mut all = rows.to_vec();
    for _ in 0..n {
        let id = u128::from_le_bytes(file[end..end + 16].try_into().expect("an id"));
        let len = u32_at(end + 16) as usize;
        all.push((pe_sim::ComponentId(id), file[end + 24..end + 24 + len].to_vec()));
        end += 24 + len;
    }
    all.sort_by_key(|r| r.0);
    let mut out = file[..count].to_vec();
    out.extend((all.len() as u32).to_le_bytes());
    for (id, bytes) in &all {
        out.extend(id.0.to_le_bytes());
        out.extend((bytes.len() as u64).to_le_bytes());
        out.extend(bytes);
    }
    out.extend(&file[end..]);
    out
}

/// Lowers the record ceiling (6.6, `tree::MAX_RECORD_BYTES`) for edits applied on this thread, so a test reaches it
/// without 256 MiB of state. Each test runs on its own thread, so it leaks into no other.
pub fn set_record_limit(bytes: usize) {
    crate::tree::RECORD_LIMIT.with(|c| c.set(bytes));
}

/// A component of links to objects, for tests: `to`, then `two`, an array of two.
pub fn link_desc() -> pe_sim::ComponentDesc {
    use pe_sim::{ComponentDesc, ComponentId, FieldDesc, FieldKind::ObjectRef};
    let fields = vec![FieldDesc::new("to", ObjectRef, 0, 1), FieldDesc::new("two", ObjectRef, 16, 2)];
    ComponentDesc::new(ComponentId(ComponentId::FIRST_USER + 7), "Links", fields).expect("a description")
}

/// `w` with [`link_desc`] registered.
pub fn register_links(w: &mut World) {
    w.store.register(link_desc()).expect("registered");
}

/// Registers what a player's body has, as a preset with players does.
pub fn register_player(w: &mut World) {
    crate::components::register_player(&mut w.store);
}

/// Gives `x` a link to `to` in the data of a script's version that isn't the current one: its component is registered, and no
/// script here lists it.
pub fn outdated_link(w: &mut World, x: ObjectId, to: ObjectId) {
    let id = pe_sim::ComponentId(crate::script::SCRIPT_ID_FLOOR + 7);
    let d = pe_sim::ComponentDesc::new(id, "Links", link_desc().fields().to_vec()).expect("a description");
    let mut row = vec![0; d.size()];
    row[..16].copy_from_slice(bytemuck::bytes_of(&to));
    w.store.register(d).expect("registered");
    w.store.insert_raw(id, x, &row).expect("its row");
}

/// Marks `asset`'s current version local (logic.md 7.5), as if it had been committed so.
pub fn make_local(w: &mut World, asset: crate::script::AssetId) {
    Arc::make_mut(&mut w.modules).get_mut(&asset).expect("a script").local = true;
}

/// A saved home to browse (pe-app's `mydomain::index`): a box at the root ("Garden lantern", item 0), a folder "Tools"
/// (1) holding a sphere ("Brass compass", 2) and a folder "Seed bag" (3) with a capsule in it ("Blue iris", 4), and a
/// group of two parts ("Reading chair", 5: "Seat", "Back").
pub fn shelves() -> crate::content::Content {
    use crate::components::shape_kind::{BOX, CAPSULE, SPHERE};
    let mut b = crate::content::Builder::default();
    b.top(&[place(1.0, 0.0, 2.0), shape(BOX, [0.5; 3])], "Garden lantern");
    let tools = b.top(&[place(5.0, 0.0, 0.0), folder()], "Tools");
    b.child(tools, &[place(1.0, 0.5, 0.0), shape(SPHERE, [0.1, 0.0, 0.0])], "Brass compass");
    let bag = b.child(tools, &[place(0.0, 0.0, 1.0), folder()], "Seed bag");
    b.child(bag, &[place(0.0, 0.0, 1.0), shape(CAPSULE, [0.05, 0.2, 0.0])], "Blue iris");
    let chair = b.top(&[place(-3.0, 0.0, 0.0)], "Reading chair");
    b.child(chair, &[place(0.0, 0.5, 0.0), shape(BOX, [0.3, 0.05, 0.3])], "Seat");
    b.child(chair, &[place(0.0, 1.0, -0.3), shape(BOX, [0.3, 0.5, 0.05])], "Back");
    b.finish()
}

/// A big saved home, for measuring: `loose` boxes at the root and `folders` folders of `each` spheres.
pub fn big_home(loose: u32, folders: u32, each: u32) -> crate::content::Content {
    use crate::components::shape_kind::{BOX, SPHERE};
    let mut b = crate::content::Builder::default();
    for i in 0..loose {
        b.top(&[place(f64::from(i % 100), 0.0, f64::from(i / 100)), shape(BOX, [0.2; 3])], "Garden lantern");
    }
    for f in 0..folders {
        let id = b.top(&[place(f64::from(f), 0.0, -5.0), folder()], "Tools");
        for k in 0..each {
            b.child(id, &[place(0.0, f64::from(k) * 0.1, 0.0), shape(SPHERE, [0.1, 0.0, 0.0])], "Brass compass");
        }
    }
    b.finish()
}

/// A saved home of one object that only groups `each` spheres: no folder and no body, so each of them is a thing of its own, which goes
/// along when the group is moved.
pub fn group(each: u32) -> crate::content::Content {
    let mut b = crate::content::Builder::default();
    let id = b.top(&[place(0.0, 0.0, 5.0)], "Lamps");
    for k in 0..each {
        let ball = shape(crate::components::shape_kind::SPHERE, [0.1, 0.0, 0.0]);
        b.child(id, &[place(0.0, f64::from(k) * 0.1, 0.0), ball], "Lamp");
    }
    b.finish()
}

fn row<T: pe_sim::Component>(v: T) -> crate::edit::Row {
    crate::edit::Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn place(x: f64, y: f64, z: f64) -> crate::edit::Row {
    row(Transform::local([x, y, z]))
}

fn shape(kind: u32, size: [f32; 3]) -> crate::edit::Row {
    row(crate::components::Collider { kind, size, ..Default::default() })
}

fn folder() -> crate::edit::Row {
    row(crate::components::Folder::default())
}

/// As if `who` had come in at `at` with this body, which isn't made.
pub fn came_in(w: &mut World, who: MemberKey, body: ObjectId, at: Frame) {
    let came = crate::arrive::Arrived { at, body, at_spot: true };
    Arc::make_mut(&mut w.arrivals).insert(who, came);
}

/// Makes `w` a domain of cells, `n` on every side of the one a player is in, with each of `stand` where they signed to be.
pub fn stand_at(w: &mut World, n: u8, stand: &[(pe_core::MemberKey, pe_core::Pos)], frame: pe_seams::Frame) {
    use pe_seams::presence::{Centres, ORDINARY, Reach};
    w.present.at.set_reach(Reach::Cells(n), [], frame);
    for (who, at) in stand {
        let centres = Centres::of(*at, ORDINARY).expect("a place");
        w.present.at.sign(*who, centres, false, frame, 60).expect("it counts");
    }
}

/// Makes `w` a world that all `members` have whole.
pub fn everywhere(w: &mut World, members: &[pe_core::MemberKey]) {
    let from = w.frame();
    w.present.at.set_reach(pe_seams::presence::Reach::Everything, members.iter().copied(), from);
}

/// `who` signs at `frame` how cells began without their real state, or that they have one after all.
pub fn start_cells(w: &mut World, who: pe_core::MemberKey, frame: pe_seams::Frame, s: crate::presence::Started) {
    w.started_input(frame, who, s).expect("a member says so");
}
