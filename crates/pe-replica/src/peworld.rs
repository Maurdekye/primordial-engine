//! pe-world's [`World`] as the replica's [`WorldModel`] (replica.md 8.1; world-model.md 9.2), agreed with
//! @world-model. pe-world's side is its `replica` calls (its slice A).
//!
//! - **The domain:** pe-world has none, so [`PeWorld`] carries it.
//! - **`apply`:** edits go through `World::apply_edit`, the one edit path, and inputs through `World::apply_input`
//!   (pe-world's slice B). The `Footprint` becomes the physics [`Effects`] here by comparing each affected body's row
//!   before and after the entry: a body that appears is `Created`, one that goes is `Removed`, changed shapes or
//!   fields are `Rebuilt`, and a moved world pose is `Teleported`. A body whose shapes and pose both changed gets
//!   `Rebuilt` and then `Teleported`, since a rebuild keeps a moving body's physics pose. A physical object that
//!   cannot be built ([`Unbuildable`]) has no body: it is `Created` when it becomes physical and `Rebuilt` when the
//!   body it had can no longer be built, and the replica counts a fault for each (replica.md 2.1). Affected bodies:
//!   those of every object the entry created, removed, wrote a row of or reparented, with each object's body being
//!   itself or its nearest ancestor with a `Body` (a compound child's), before and after; for a `Transform` write or a
//!   reparent, those of the whole subtree. A hand input writes its hand's `Transform` for its own frame, so it counts
//!   as one: a body under the hand moves with it on that frame. The pack's later poses are written by `end_frame`,
//!   which gives no effects, so such a body does not follow them yet (@design-reviewer's Medium on e6d3ee9c). Grabs
//!   hold by claims, not parenting, and the M1 ball pit puts no body under a hand. An input's pushes become [`PushFx`],
//!   one for one.
//! - **Entry classes:** edits and inputs as above. A `Leave` (a Protocol entry, `pe_seams::LEAVE`) goes through
//!   `World::leave` at its stamp ([`PeWorld`]'s `leave`), and an `Admit` (a Protocol entry, `pe_seams::Admit`)
//!   through `World::admit` at its stamp ([`PeWorld`]'s `admit`). Other Governance and Protocol entries are
//!   `Applied` with no effects, as pe-world applies none yet.
//! - **The order within a frame:** [`WorldModel::phase`] is pe-world's `input_phase`, so a frame's hand inputs apply
//!   before its other entries, and a grab's reach is measured after the frame's hand movement (world-model.md 8.1).
//! - **`end_frame(f)`:** `World::end_frame(f)`, which expires claims and push windows and writes each pending hand
//!   pack's pose for `f + 1`, then the frame becomes `f + 1`.
//!   `World::frame()` is the next frame to step, so a cut's root is taken when it equals the cut's frame.
//! - **The tree** (pe-world's slice C, world-model.md 6.2-6.6): `root` is the world root of pe-world's hash tree for
//!   this domain, `tree` is pe-world's `WorldTree` of a saved world, and `import` is `World::import`, which checks
//!   every record against the target root before anything applies and takes every setting from the config record.
//!   The replica compares the patched root with the target, which covers absent leaves and a missing config record.
//!   `empty` is a bare `World::new` with the engine registry and default settings but this machine's rate, which a
//!   joiner imports into.
//! - **Hands:** every `Hand` row, in id order. The target is the hand object's world transform, which its inputs
//!   write (and `end_frame` writes a pending pack's next pose). The rest is the row's: `span` counts frames, and
//!   `previous` is the input before, when there was one (@world-model). A hand whose
//!   object has no world transform is left out.
//! - **Claims:** every claim, with its hand. An agent's grab has no hand (`ObjectId::NONE`), so it gets no joint.
//! - **The view** (S5): every object with a `Collider`, a `Light` or a `Hand`, at its world transform, with its
//!   shape in its own units (the view's scale scales it), appearance, light, hand owner and holder. An object with no
//!   world transform (no `Transform`, or out of range) is not drawn; a hand without a `Shape` is drawn as a
//!   [`HAND_RADIUS`] sphere. A compound child without a body of its own is published with no velocity (nothing in
//!   M1's ball pit is compound). A spot light carries its cone angles from pe-world's `Light` into S5's `Spot`.
//!
//! **Shapes** (replica.md 2.1): a body's shapes are its own `Collider`, then those of its compound children (the
//! descendants reached without passing another `Body`) in id order, each placed in the body's frame and scaled by
//! its object's world scale. A child's place composes the local transforms from the body down to it, starting from
//! the body's world scale, so it does not depend on the body's pose; an object without a `Transform` sits at its
//! frame (world-model.md 3.3). Boxes scale per axis. A sphere or capsule under non-uniform scale, or an unknown kind,
//! cannot be built ([`Unbuildable::Shape`]), and neither can an unknown body kind or a body with no world pose: the
//! object is physical, [`WorldModel::body`] says why it cannot be built, and it has no body. Meshes and hulls are
//! built from their blobs, in a world whose blob-shapes setting is on (`blob_part`; CCD part 2 D): a mesh at its
//! body's origin, unturned, with the signed world scale, and a hull's points placed into the body's frame.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use pe_seams::{Act, GovOp, GovTable, RemoveReason, Verdict, Why};
use pe_seams::{
    Activation, ActivationKey, ActivationOutcome, Class, DomainId, Drawn, EntryRef, Frame, Hash, Holder, ImportError,
    LightKind, MemberKey, ObjectClass, ObjectId, Outcome, Pos, Reason, SignedEntry, Stage, Tree, Version, ViewFlags,
    ViewObject, VoidedWhy,
};
use pe_sim::transform::rotate;
use pe_sim::{Component, ComponentId, FieldKind, Node, SimStore, Transform, WorldTransform};
use pe_world::components::{
    BodyState, BuiltinMesh, Collider, File, Hand, Light, Material, Name, Playback, Player, Playlist, Renderer,
    RigidBody, Sound, Standard, blend, body_kind, file_kind, light_kind, shape_kind, sound_flags, sound_gen,
    sound_kind, standard_flags,
};
use pe_world::edit::{AssetTarget, Op};
use pe_world::script::AssetId;
use pe_world::switch::{get_on, get_own};
use pe_world::{Footprint, FrameEnd, RekeyReport, RowsOf, VoidKind, World, input_phase};

use crate::blobs::{BlobShapes, Built, Read};
use crate::logic::{Modules, ScriptRow, ScriptRunner, StageWorld};
use crate::world::{
    BodyKind, BodyRow, BodyStateRow, Change, ClaimRow, CutLeaves, Effects, HAND_RADIUS, HandRow, LogicFx, OwnedTree,
    Phase, PhysicalMark, PhysicsPart, PhysicsSettings, Place, PlayerRow, PushFx, SavedBodies, ShapePart, ShapeReason,
    ShapeRow, ThrowFx, Unbuildable, ViewChanged, ViewMark, WorldModel,
};

const IDENTITY_ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// How many objects and tombstones [`WorldModel::check_kept`] looks at in a frame: once round 10,000 objects in 42 s at 60
/// frames a second.
const KEPT_A_FRAME: usize = 4;

/// pe-world's world, for one domain.
#[derive(Clone, Debug)]
pub struct PeWorld {
    world: World,
    domain: DomainId,
    /// The author's prediction of its own code commit: this machine's state, never the world's, so it stays across
    /// rollbacks and restores.
    predict: Predict,
    /// The meshes and hulls built from their blobs, by blob (crate::blobs): this machine's cache, never the world's,
    /// so it stays across rollbacks and restores too.
    shapes: BlobShapes,
    /// S7 row 4b: while `Some`, the current apply's read set (9.3) is being recorded, and this holds what it read so
    /// far. Set by [`Self::begin_recorded`] and taken by [`Self::end_recorded`]; recording stops before the apply's
    /// effects are derived, so only the entry's own reads are in it. Not state.
    recorded: Option<Vec<pe_world::Read>>,
    /// L4 (b): the objects the last applied entry wrote itself ([`crate::world::EntryReads::wrote`]).
    wrote: Option<Vec<ObjectId>>,
    /// The last applied entry may have read every object ([`pe_world::reads_all`]).
    read_all: bool,
    /// The leaves the last `write_physics` refreshed, until taken (re-solve step 4, L4's live leaf log). Not state. Shared
    /// by clones: after a whole write it names every object, and only L4's log ever takes it.
    cut_leaves: Option<Arc<CutLeaves>>,
    /// [`WorldModel::report_touches`]. Not state.
    touches: bool,
    /// [`WorldModel::set_elsewhere`]. Not state.
    elsewhere: Option<Arc<crate::logic::Elsewhere>>,
    /// [`WorldModel::scripts_miss_nothing`]. Not state.
    misses_nothing: bool,
    /// [`WorldModel::physics_said`], for the next entry. Not state.
    said: Option<Option<usize>>,
    /// Where [`WorldModel::check_kept`] is. Not state.
    kept: pe_world::KeptRound,
    /// [`WorldModel::pushed_out`]. Not state, and one count for all copies.
    pushed_out: Arc<AtomicU64>,
}

/// The author's prediction of its own code commit (logic.md 6.2a's option (i); @coordinator-opus).
/// - **Start:** an edit of the local member's that commits a version and leaves it pending without a quorum, at its
///   frame c. It runs from c + 1, by `World::activate_for_prediction` right after `World::end_frame(c)`, in every step
///   and replay of frame c while the prediction stands. No root this machine votes or finalizes with ever runs it: a
///   re-step starts from a state that never ran it (`WorldModel::predicted_from`, C4), so it votes on time, with no
///   hold, and a slow attester never holds cuts.
/// - **End:** another member's `AttestBuild` or `BuildFailed` of the version, whatever its outcome, a `Leave`
///   (any of them can decide the commit under the rule: the shared void rule runs before D), or reaching D. The
///   replica then steps again from c under the rule, at once ([`WorldModel::take_replay_from`]): the old code up to
///   F and the new code after, or the old code throughout on a void. A commit whose prediction ended is not predicted
///   again in that replay or later ones. At n = 2 the other member's attestation completes the quorum, so nothing is
///   left to predict after it. One prediction at a time.
/// - A prediction that can't activate (`None`: nothing live is pending; `Some(Err)`: its re-key would fail) ends at
///   once with no replay: this history already runs the old code.
#[derive(Clone, Debug, Default)]
struct Predict {
    local: Option<MemberKey>,
    now: Option<Prediction>,
    /// The commits whose prediction ended.
    ended: BTreeSet<(AssetId, Version)>,
    /// Where the replica steps again from, once taken.
    replay_from: Option<Frame>,
    /// The first frame the ended prediction's preview ran from, until its replay is taken (`predicted_from`).
    ended_from: Option<Frame>,
    /// The replica is stepping off its live history: nothing here changes, and nothing is predicted.
    scratch: bool,
    /// The live frame being stepped is canonical, a rung-1 replay's below its cut: no prediction activates in it,
    /// though its entries are watched as anywhere live (C4).
    canonical: bool,
}

#[derive(Clone, Copy, Debug)]
struct Prediction {
    asset: AssetId,
    /// The commit: its entry and op.
    version: Version,
    /// The version hash V the attestations name.
    v: Hash,
    c: Frame,
    deadline: Frame,
    /// The first live frame whose start ran the preview: c + 1, or r + 1 after it was activated again at r (C4).
    from: Frame,
}

/// [`PeWorld`]'s [`ViewMark`]. It finds what changed by comparing the rows, so no write has to say that it wrote: a step,
/// an edit, a script, a rollback, a swapped-in copy and an import are all found alike.
struct Marked {
    rows: pe_sim::KeptRows,
    /// Every held object.
    held: Vec<ObjectId>,
    /// The files whose name's bytes weren't here: they come without any row changing, and stay once they are.
    unread: Vec<ObjectId>,
    /// The players' shaders: a new version changes what each material that names it draws, without a row of it changing.
    shaders: Shaders,
}

impl PeWorld {
    /// The players' shaders of this state (world-model.md 7.9c).
    fn shaders(&self) -> Shaders {
        let all = self.world.idle_scripts().iter().filter(|(_, i)| i.kind == pe_world::script::Kind::Shader);
        all.filter_map(|(a, i)| Some((*a, (i.v(), *i.components.first()?)))).collect()
    }

    /// The columns the view never reads: a `BodyState` is the physics', written anew at every cut, and a script's marks
    /// (logic.md 3.7) are the runner's.
    fn not_drawn(&self) -> Vec<ComponentId> {
        [BodyState::ID].into_iter().chain(self.world.marks()).collect()
    }

    /// [`sound_clips`] for `id`'s sound `s` at this state's frame. A stored one (in a folder or a template) doesn't play.
    fn view_clips(&self, id: ObjectId, s: &Sound) -> Option<pe_seams::SoundClips> {
        let store = self.world.store();
        let list = get_on::<Playlist>(store, id);
        let p = get_on::<Playback>(store, id).filter(|_| !self.world.inert(id))?;
        let position = p.over(list).at(self.world.frame().0, self.world.rate().hz());
        sound_clips(s, &Playback { position, ..*p }, list, store.node(id).creator)
    }

    /// The file `id` is, if it is one.
    fn view_file(&self, id: ObjectId) -> Option<Arc<pe_seams::CarriedFile>> {
        let s = self.world.store();
        let f = get_on::<File>(s, id).filter(|f| f.invalid_field().is_none())?;
        let text = get_on::<Name>(s, id).and_then(|n| self.world.blobs().get(&n.text));
        let name = Arc::<str>::from(text.map_or_else(String::new, |b| String::from_utf8_lossy(&b).into_owned()));
        let content = pe_seams::BlobRef(Hash(f.content.hash));
        Some(Arc::new(pe_seams::CarriedFile { content, name, by: s.node(id).creator }))
    }

    /// The card of `file`, which `id` is, on the box it is drawn as, if it is switched on.
    fn view_card(&self, id: ObjectId, file: &pe_seams::CarriedFile) -> Option<Arc<pe_seams::Face>> {
        let s = self.world.store();
        let f = get_on::<File>(s, id).filter(|f| f.card != 0)?;
        // Invisible by default: a file with nothing drawn has no card either.
        let looks_box = |r: &&Renderer| BuiltinMesh::named(&r.mesh) == Some(BuiltinMesh::Box);
        let size = get_on::<Renderer>(s, id).filter(looks_box)?.size.map(view_length);
        let kind = match f.kind {
            file_kind::PICTURE => pe_seams::FileKind::Picture,
            file_kind::SOUND => pe_seams::FileKind::Sound,
            file_kind::VIDEO => pe_seams::FileKind::Video,
            _ => pe_seams::FileKind::Other,
        };
        // Its controls, on a sound of its own that has not run out.
        let own = get_on::<Sound>(s, id).is_some_and(|v| v.kind == sound_kind::CLIP && v.asset == f.content);
        let alone = own && !self.world.there(id, Playlist::ID);
        let playing = get_on::<Playback>(s, id).filter(|_| alone).map(|p| {
            let at = p.at(self.world.frame().0, self.world.rate().hz());
            p.playing != 0 && !self.world.inert(id) && (p.period > 0 || at < p.duration)
        });
        let shows = pe_seams::Shows::Card { file: file.content, kind, len: f.len, name: file.name.clone(), playing };
        Some(Arc::new(pe_seams::Face { shows, size: [2.0 * size[0], 2.0 * size[1]], lift: size[2], by: file.by }))
    }

    /// What the view shows of each of `ids` that has a world pose, in their order.
    fn view_each(&self, ids: impl IntoIterator<Item = ObjectId>) -> Vec<ViewObject> {
        let s = self.world.store();
        let mut materials = Materials { shaders: self.shaders(), ..Materials::default() };
        let held: BTreeMap<ObjectId, Holder> =
            self.world.claims().map(|(object, c)| (object, Holder { member: c.member, hand: c.hand })).collect();
        ids.into_iter()
            .filter_map(|id| {
                let t = s.world_transform(id)?;
                // pe-world writes a hand's side as 0 or 1; any other value is a bad row, drawn as no hand.
                let hand = s.get::<Hand>(id).filter(|h| h.side <= 1);
                // A player's body (world-model.md 8.2), or a drawn part of it: a child of the body that isn't a hand.
                let body_of = s.get::<Player>(id).map(|p| p.owner).or_else(|| {
                    s.parent(id).filter(|_| !s.has::<Hand>(id)).and_then(|b| s.get::<Player>(b)).map(|p| p.owner)
                });
                let own = self.world.solid(id).filter(|c| view_shape(c).is_some());
                // A hand without a shape of its own carries the sphere it will push with: a collider, which pe-render
                // doesn't draw (it draws the avatar's hand marker instead: render.md 6).
                let shape =
                    own.and_then(view_shape).or_else(|| hand.map(|_| pe_seams::Shape::Sphere { radius: HAND_RADIUS }));
                let radius = match (own, hand) {
                    (Some(sh), _) => shape_radius(sh, t.scale),
                    (None, Some(_)) => HAND_RADIUS * largest(t.scale),
                    (None, None) => 0.0,
                };
                let node = s.node(id);
                let file = self.view_file(id);
                Some(ViewObject {
                    id,
                    class: ObjectClass::World,
                    pos: t.pos,
                    rotation: t.rot,
                    scale: t.scale,
                    linear_velocity: [0.0; 3],
                    angular_velocity: [0.0; 3],
                    radius,
                    shape,
                    light: get_on::<Light>(s, id).and_then(view_light),
                    sound: get_on::<Sound>(s, id).and_then(|v| view_sound(v, || self.view_clips(id, v))),
                    drawn: get_on::<Renderer>(s, id).and_then(|r| view_drawn(r, t.scale, || materials.of(s, r, id))),
                    face: file.as_ref().and_then(|f| self.view_card(id, f)),
                    file,
                    hand_of: hand
                        .map(|h| (h.owner, if h.side == 0 { pe_seams::Hand::Left } else { pe_seams::Hand::Right })),
                    body_of,
                    held_by: held.get(&id).cloned(),
                    grip: hand.map(|h| h.grip),
                    fingers: hand
                        .and_then(|_| self.world.hand_fingers(id))
                        .map(|s| s.map(|v| pe_world::fingers::bend_of(v).unwrap_or(0.0))),
                    flags: ViewFlags::default(),
                    // The last edit that changed anything about the object (world-model.md 7.3), or none if no edit
                    // has written it: pe-world's GENESIS, for genesis and trusted engine code.
                    version: Some(Version { entry: EntryRef(Hash(node.version_entry)), op: node.version_op })
                        .filter(|v| *v != pe_world::GENESIS),
                })
            })
            .collect()
    }

    pub fn new(world: World, domain: DomainId) -> PeWorld {
        let shapes = BlobShapes::default();
        PeWorld {
            world,
            domain,
            predict: Predict::default(),
            shapes,
            recorded: None,
            wrote: None,
            read_all: false,
            cut_leaves: None,
            touches: false,
            elsewhere: None,
            misses_nothing: false,
            said: None,
            kept: pe_world::KeptRound::default(),
            pushed_out: Arc::default(),
        }
    }

    pub fn world(&self) -> &World {
        &self.world
    }

    /// S7 row 4b: records what the next apply reads (pe-world's read set), until [`Self::end_recorded`].
    pub(crate) fn begin_recorded(&mut self) {
        debug_assert!(self.recorded.is_none(), "one recorded apply at a time");
        self.recorded = Some(Vec::new());
        self.world.record_reads(true);
    }

    /// The reads recorded since [`Self::begin_recorded`]; recording ends.
    pub(crate) fn end_recorded(&mut self) -> Vec<pe_world::Read> {
        self.pause_recording();
        self.recorded.take().unwrap_or_default()
    }

    /// Stops recording, keeping what was read: before an apply derives its effects, whose reads of the world after
    /// the entry are not the entry's.
    fn pause_recording(&mut self) {
        if let Some(r) = self.recorded.as_mut() {
            r.extend(self.world.take_reads());
            self.world.record_reads(false);
        }
    }

    /// The world, for trusted construction (genesis and tests) before the replica takes it.
    pub fn world_mut(&mut self) -> &mut World {
        &mut self.world
    }

    /// `member` leaves at `entry` (its own `Leave`, or a `Remove` of it): pe-world removes its hands, moving their children up
    /// with their world poses kept, ends its claims and drops its permission bits (world-model.md 2.4). The physics follows
    /// as it would an edit that did so: the children's bodies through the effects, and the hands' bodies and grab joints at
    /// the frame's hand sync, which builds both from the world's hands and claims.
    ///
    /// Whether it goes is [`GovTable::judge`]'s to say. A removal `for_cause` (an admin's kick, the
    /// game's split, or a forged admin claim's author) also takes its key off the domain's invited list (the Private
    /// item, @engine-architect's 4; @coordinator-opus, 2026-12-17: any removal of a member does, a voluntary leave or
    /// departure doesn't), so it can't join a Private domain again until an admin invites it again.
    fn leave_of(&mut self, member: MemberKey, entry: &SignedEntry, for_cause: bool) -> (Outcome, Effects) {
        let before = self.world.clone();
        let left = self.world.leave(member, entry.id());
        self.pause_recording();
        match left {
            Ok(report) => {
                let uninvited = for_cause && self.world.remove_invited(member);
                // The leaver's player body goes after its hands (world-model.md 8.2): the replica's player for it goes
                // at the next frame's player sync, as a hand's body does at the hand sync.
                let footprint = Footprint {
                    removed: report.hands.into_iter().chain(report.bodies).collect(),
                    reparented: report.moved.into_iter().map(|id| (id, true)).collect(),
                    touched: report.touched,
                    rows: uninvited.then(|| self.world.invited_at()).flatten().into_iter().collect(),
                    ..Footprint::default()
                };
                let tables = table_writes(&before, &self.world);
                (applied(), effects(&before, &self.world, &footprint, &tables, &self.shapes))
            }
            // A key with no permission bits: S3 admits no such author, and pe-world changed nothing.
            Err(_) => (Outcome::Refused { op: None, reason: Reason::NoPermission }, Effects::default()),
        }
    }

    /// Stage 1 for one entry, by its class (module doc).
    fn apply_entry(&mut self, frame: Frame, entry: &SignedEntry) -> (Outcome, Effects) {
        self.wrote = None;
        self.read_all = pe_world::reads_all(entry);
        match entry.entry.class {
            class @ (Class::Edit | Class::Input) => {
                let before = self.world.clone();
                let (outcome, footprint) = if class == Class::Edit {
                    self.world.apply_edit(frame, entry)
                } else if let Some(found) = self.said.take() {
                    self.world.apply_arrival(frame, entry, found)
                } else {
                    self.world.apply_input(frame, entry)
                };
                self.pause_recording();
                if matches!(outcome, Outcome::Applied { .. }) && !footprint.pushed_out.is_empty() {
                    self.pushed_out.fetch_add(footprint.pushed_out.len() as u64, Relaxed);
                }
                let tables = match outcome {
                    Outcome::Applied { .. } => table_writes(&before, &self.world),
                    _ => Vec::new(),
                };
                let effects = match outcome {
                    Outcome::Applied { .. } => effects(&before, &self.world, &footprint, &tables, &self.shapes),
                    _ => Effects::default(),
                };
                self.wrote = Some(match outcome {
                    Outcome::Applied { .. } => wrote(&footprint, &tables),
                    _ => Vec::new(),
                });
                (outcome, effects)
            }
            Class::Protocol => self.apply_gov(frame, entry),
            Class::Governance => (applied(), Effects::default()),
        }
    }

    /// A membership entry: `Admit`, `Leave`, `Remove`, `Return` (agreement.md 8). pe-seams' [`GovTable::step`] says what it
    /// does at its place in the replay, on this world's table, and the membership fold steps by the same; so a late one
    /// re-runs from its stamp like any late entry. Here it is carried out:
    /// - **A join** records the key with its role and gives it two hands at the entry's frame, so every replica holds the
    ///   joiner from the same frame, and the world a joiner imports holds it too. An `Admit` of a member keeps its hands
    ///   and rights (F3's n = 2 branch), and makes a hand it lacks. The hands need no effects: the frame's hand sync builds
    ///   their bodies from the world's hands.
    /// - **A member going**, by its leave, its departure, a kick or a split, is [`Self::leave_of`]. For cause, its key also
    ///   goes off the domain's invited list.
    /// - **A return** is what a leave does, then what an `Admit` with the role it holds does (M3 A8, 1i): its old hands and
    ///   claims go, what they held stays where it is, and it has two new hands at the spawn. Its place on a Private
    ///   domain's list stays, as at a leave.
    /// - **A forged admin claim** (option A; the user's rulings of 2026-12-08) is its author's leave for cause, with
    ///   `Note::ForgedAdmin`.
    /// - **An admin's decision about a player**, a change of the matrix or the roles, and a report of what a player is to
    ///   another change the table alone, unless they keep somebody out who is here: that is a leave for cause.
    /// - **Nothing in the world:** a silence vote (`Remove{k, Silent}`, S3's alone), any other well-formed Protocol entry,
    ///   and an admin's departure of a key that is out already, which is no refusal, so duplicates can't move the root
    ///   (@world-model).
    fn apply_gov(&mut self, frame: Frame, entry: &SignedEntry) -> (Outcome, Effects) {
        let refused = |reason| (Outcome::Refused { op: None, reason }, Effects::default());
        let author = entry.entry.author;
        let Some(act) = Act::of(entry) else {
            // Not one that changes who is a member: malformed, or none of its concern.
            let malformed = GovOp::is_malformed(entry);
            return if malformed { refused(Reason::Malformed) } else { (applied(), Effects::default()) };
        };
        let mut gov = self.world.gov_for(author, act.op.about(author)).clone();
        match gov.step(&act) {
            Verdict::Nothing(why) => match why {
                Why::NotAllowed | Why::NoRight | Why::NoMember | Why::KeptOut | Why::Stale => {
                    refused(Reason::NoPermission)
                }
                Why::Full => refused(Reason::Full { limit: pe_seams::MAX_MEMBERS as u32 }),
                Why::ListFull => refused(Reason::Full { limit: pe_seams::MAX_STANDINGS as u32 }),
                Why::NoRole | Why::LastAdmin | Why::InUse => refused(Reason::Invalid { field: None }),
                Why::GoneAlready | Why::Chosen | Why::NoChange => (applied(), Effects::default()),
            },
            Verdict::Proven => {
                self.world.set_gov(gov);
                refused(Reason::NoPermission)
            }
            Verdict::Present { key } => self.admit_with(frame, entry, key, None),
            Verdict::Opens { key, .. } => self.admit_with(frame, entry, key, Some(gov)),
            Verdict::Closes { key, for_cause } => self.gone_with(key, entry, for_cause, gov),
            Verdict::ClosesNotKept { key } => {
                let (mut outcome, effects) = self.gone_with(key, entry, true, gov);
                if let Outcome::Applied { notes, .. } = &mut outcome {
                    notes.push(pe_seams::Note::NotKeptOut { key });
                }
                (outcome, effects)
            }
            Verdict::Reopens { key, .. } => {
                let left = self.leave_of(key, entry, false);
                if !matches!(left.0, Outcome::Applied { .. }) {
                    return left;
                }
                let (outcome, _) = self.admit_with(frame, entry, key, Some(gov));
                (outcome, left.1)
            }
            Verdict::Forged => {
                let (mut outcome, effects) = self.gone_with(author, entry, true, gov);
                if let Outcome::Applied { notes, .. } = &mut outcome {
                    notes.push(pe_seams::Note::ForgedAdmin { author });
                }
                (outcome, effects)
            }
            // Rights alone: nothing in the world moves for them.
            Verdict::Role { .. } | Verdict::Row { .. } | Verdict::Rules => {
                self.world.set_gov(gov);
                (applied(), Effects::default())
            }
        }
    }

    /// [`Self::leave_of`], and the table as the entry left it.
    fn gone_with(&mut self, key: MemberKey, entry: &SignedEntry, for_cause: bool, gov: GovTable) -> (Outcome, Effects) {
        let done = self.leave_of(key, entry, for_cause);
        if matches!(done.0, Outcome::Applied { .. }) {
            self.world.set_gov(gov);
        }
        done
    }

    /// Records `key` with the table its `Admit` or `Return` left (`None`: it stays) and gives it the hands it lacks.
    fn admit_with(
        &mut self,
        frame: Frame,
        entry: &SignedEntry,
        key: MemberKey,
        gov: Option<GovTable>,
    ) -> (Outcome, Effects) {
        // Where it stands: the lowest slot of the genesis row no hand takes, read from the world as it stands when this
        // `Admit` applies (pe-world's `World::join_spawn`, world-model.md 2.4). From the agreed log, the member is
        // recorded whatever its spawn does (`World::admission`, M2 F4b), as pe-seams' membership fold counts it. A machine
        // without that place records it too, and its body comes with the place (`World::arrive`).
        match self.world.arrive(entry.entry.line, key, gov, frame) {
            Ok(a) if a.spawn_failed.is_some() => (
                Outcome::Applied {
                    created: Vec::new(),
                    overwrote: Vec::new(),
                    notes: vec![pe_seams::Note::SpawnFailed { key }],
                    inverse: None,
                },
                Effects::default(),
            ),
            Ok(_) => (applied(), Effects::default()),
            Err(_) => (Outcome::Refused { op: None, reason: Reason::Invalid { field: None } }, Effects::default()),
        }
    }

    /// The author's prediction ([`Predict`]) around one applied entry. A commit of the local member's starts one. Once
    /// one stands, another member's attestation or build failure of its version, or a `Leave`, ends it, whatever the
    /// entry's outcome: in the predicted history an attestation is refused `Stale`, since the pending record is gone.
    fn watch(&mut self, frame: Frame, entry: &SignedEntry, outcome: &Outcome) {
        if self.predict.scratch {
            return;
        }
        if let Some(p) = self.predict.now {
            // Only from c on: a rollback past an earlier entry, a third member's `Leave` say, applies it again.
            let departs = pe_seams::is_leave(entry)
                || pe_seams::Return::of(entry).flatten().is_some()
                || pe_seams::Remove::of(entry).flatten().is_some_and(|r| {
                    matches!(r.reason, RemoveReason::Admin | RemoveReason::Split | RemoveReason::Departed)
                });
            if frame >= p.c && (departs || decides(entry, &p, self.predict.local)) {
                self.end_prediction();
            }
            return;
        }
        let applied = matches!(outcome, Outcome::Applied { .. });
        if !applied || entry.entry.class != Class::Edit || self.predict.local != Some(entry.entry.author) {
            return;
        }
        // A re-issued edit's new ids derive from its original's coordinates (world-model.md 2.3, F3 L3).
        let Some((tx, o)) = pe_world::branch::decode_edit(entry) else { return };
        for (i, op) in tx.ops.iter().enumerate() {
            let Op::CommitScript { script, .. } = op else { continue };
            // The asset it commits to: an existing one, or a new one's id derived from the entry's origin, its
            // original's coordinates when re-issued (world-model.md 7.9, 2.4).
            let asset = match *script {
                AssetTarget::Existing(a) => a,
                AssetTarget::New(k) => pe_world::script::asset_created(o.line, entry.entry.author, o.chain, o.seq, k),
            };
            // Its version names its origin's entry, the original when re-issued, as pe-world writes it (2.4).
            let version = Version { entry: o.entry, op: i as u32 };
            let pending = self.world.pending().get(&asset);
            let live = pending.filter(|p| p.version == version && p.void.is_none() && !p.attested_by_quorum());
            if let Some(p) = live.filter(|_| !self.predict.ended.contains(&(asset, version))) {
                let (v, deadline, from) = (p.v(), p.deadline, frame.next());
                self.predict.now = Some(Prediction { asset, version, v, c: frame, deadline, from });
                return;
            }
        }
    }

    /// Ends the prediction that stands: its commit is not predicted again, and the replica steps again from c.
    fn end_prediction(&mut self) {
        if let Some(p) = self.predict.now.take() {
            self.predict.ended.insert((p.asset, p.version));
            self.predict.replay_from = Some(self.predict.replay_from.map_or(p.c, |f| f.min(p.c)));
            self.predict.ended_from = Some(self.predict.ended_from.map_or(p.from, |f| f.min(p.from)));
        }
    }

    /// Whether this state lacks the standing prediction's preview: its exact version is still pending here, live and
    /// short of a quorum, so nothing activated it in this history (C4's fallback).
    fn unpreviewed(&self, p: &Prediction) -> bool {
        let pending = self.world.pending().get(&p.asset);
        pending.is_some_and(|q| q.version == p.version && q.void.is_none() && !q.attested_by_quorum())
    }
}

/// Whether `entry` is another member's `AttestBuild` or `BuildFailed` of `p`'s version, which can decide the commit under
/// the rule (logic.md 6.2a), or anyone's removal of its script: the prediction ends.
fn decides(entry: &SignedEntry, p: &Prediction, local: Option<MemberKey>) -> bool {
    if entry.entry.class != Class::Edit {
        return false;
    }
    let mine = local == Some(entry.entry.author);
    let Some((tx, _)) = pe_world::branch::decode_edit(entry) else { return false };
    tx.ops.iter().any(|op| match op {
        Op::AttestBuild { script, version, .. } | Op::BuildFailed { script, version, .. } => {
            !mine && *script == p.asset && *version == p.v
        }
        Op::RemoveScript { script, .. } => *script == p.asset,
        _ => false,
    })
}

/// S5's records of what pe-world's `end_frame(frame)` did with pending code commits (S5 v1.8; logic.md 6.2a).
fn activations(frame: Frame, end: &FrameEnd) -> Vec<Activation> {
    let activated_ =
        end.activated.iter().map(|(asset, version, report)| activated(*asset, *version, frame, report.as_ref()));
    let voided = end.voided.iter().map(|v| Activation {
        key: ActivationKey { asset: v.asset, version: v.version },
        frame,
        outcome: ActivationOutcome::Voided {
            why: voided_why(v.kind),
            objects: v.blocked.as_ref().map(|b| b.objects.clone()).unwrap_or_default(),
            more: v.blocked.as_ref().map_or(0, |b| b.more),
            failed: v.failed.clone(),
        },
    });
    activated_.chain(voided).collect()
}

/// An activation's record: the objects its re-key moved (pe-world's report, in id order), none without a re-key.
fn activated(asset: AssetId, version: Version, frame: Frame, report: Option<&RekeyReport>) -> Activation {
    let rekeyed = report.map(|r| r.objects.clone()).unwrap_or_default();
    Activation { key: ActivationKey { asset, version }, frame, outcome: ActivationOutcome::Activated { rekeyed } }
}

/// pe-world's void kinds as S5 names them: the same six, with the same codes.
fn voided_why(kind: VoidKind) -> VoidedWhy {
    match kind {
        VoidKind::Unattested => VoidedWhy::Unattested,
        VoidKind::RekeyBlockedAtActivation => VoidedWhy::RekeyBlockedAtActivation,
        VoidKind::RekeyTooLarge => VoidedWhy::RekeyTooLarge,
        VoidKind::AuthorRevokedAtActivation => VoidedWhy::AuthorRevokedAtActivation,
        VoidKind::QuorumUnreachable => VoidedWhy::QuorumUnreachable,
        VoidKind::Removed => VoidedWhy::Removed,
    }
}

/// An entry applied with nothing to report: a protocol or governance entry's outcome.
fn applied() -> Outcome {
    Outcome::Applied { created: Vec::new(), overwrote: Vec::new(), notes: Vec::new(), inverse: None }
}

/// The replica's body row as the world model's component.
fn body_state(r: &BodyStateRow) -> BodyState {
    BodyState {
        linear: r.linear,
        angular: r.angular,
        sleep_time: r.sleep_time,
        awake: u8::from(r.awake),
        _pad: [0; 3],
        digest: r.digest,
    }
}

fn body_states(rows: &[(ObjectId, BodyStateRow)]) -> Vec<(ObjectId, BodyState)> {
    rows.iter().map(|(id, r)| (*id, body_state(r))).collect()
}

/// pe-world's object-keyed table rows as the replica's records, each with the object its key names. `None` if a row
/// names none (pe-world lists only rows of tables keyed by an object, so that would be a model error).
fn row_recs(rows: Vec<pe_world::tree::TableRow>) -> Option<Vec<crate::world::TableRowRec>> {
    (rows.into_iter())
        .map(|r| {
            let object = pe_world::tree::row_object(r.table, &r.key)?;
            Some(crate::world::TableRowRec { object, table: r.table, key: r.key, value: r.value })
        })
        .collect()
}

impl WorldModel for PeWorld {
    type Saved = World;

    fn domain(&self) -> DomainId {
        self.domain
    }

    /// pe-world's `input_phase`: 0, a hand input, is `First`; anything else is `Second`.
    fn phase(entry: &SignedEntry) -> Phase {
        if input_phase(entry) == 0 { Phase::First } else { Phase::Second }
    }

    fn is_pose(entry: &SignedEntry) -> bool {
        entry.entry.class == pe_seams::Class::Input
            && matches!(
                pe_world::Input::decode(&entry.entry.payload),
                Some(pe_world::Input::Hand { .. } | pe_world::Input::BodyHand { .. })
            )
    }

    fn apply(&mut self, frame: Frame, entry: &SignedEntry) -> (Outcome, Effects) {
        let done = self.apply_entry(frame, entry);
        self.pause_recording();
        self.watch(frame, entry, &done.0);
        done
    }

    fn asks_physics(&self, frame: Frame, entry: &SignedEntry) -> Option<pe_world::arrive::ArrivalAsk> {
        self.world.arrival_asks(frame, entry)
    }

    fn physics_said(&mut self, found: Option<usize>) {
        self.said = Some(found);
    }

    fn reports_writes(&self) -> bool {
        true
    }

    fn begin_reads(&mut self) -> bool {
        self.begin_recorded();
        true
    }

    fn reports_reads(&self) -> bool {
        true
    }

    fn ancestry(&self, id: ObjectId) -> Vec<ObjectId> {
        ancestry(&self.world, id)
    }

    fn reports_owners(&self) -> bool {
        true
    }

    fn end_reads(&mut self) -> Option<crate::world::EntryReads> {
        use pe_world::Read;
        use pe_world::components::ids;
        // Records only entries write (@world-model's review of L4 (b)): Body, Collider, Name, Folder, OneThing, Separate, Active and
        // Protection (entry ops only; scripts may not write them), Node (entry ops through `touch` and the script re-key), Renderer,
        // Material, Standard and Light (script-writable, a Renderer's `active` alone: on this list only because a scripted
        // copy goes whole, so they leave it with any change that lets one run masked). Not Hand: its grip and engaged are rewritten at every frame's
        // end from its pack, and a pack is dropped when its pose can't be placed against the (possibly stale) parent.
        // Packs: a hand's (0), a body hand's (1) and a move (2); not a ground (3, `write_grounds`). Everything else,
        // `Transform`, `BodyState`, `Player` and any component added later, is stale-capable (fail-closed).
        const ENTRY_ONLY: [pe_sim::ComponentId; 13] = [
            pe_sim::ComponentId::NODE,
            ids::NAME,
            ids::COLLIDER,
            ids::RIGID_BODY,
            ids::RENDERER,
            ids::MATERIAL,
            ids::STANDARD,
            ids::LIGHT,
            ids::PROTECTION,
            ids::FOLDER,
            ids::ONE_THING,
            ids::SEPARATE,
            ids::ACTIVE,
        ];
        self.recorded.as_ref()?;
        let reads = self.end_recorded();
        // No list says what it read, so a masked chase goes whole.
        if self.read_all {
            return None;
        }
        let mut out = crate::world::EntryReads::default();
        for r in &reads {
            match *r {
                Read::Row(o, c) if !ENTRY_ONLY.contains(&c) => out.stale.push(o),
                Read::Pack(o, key) if key > 2 => out.stale.push(o),
                _ => {}
            }
            match (r, r.object()) {
                (_, Some(o)) => out.keyed.push(o),
                (Read::Member(m), None) => out.tables.push(crate::world::TableRead::Member(*m)),
                // Only their own inputs change either: one that comes out differently makes both stale.
                (Read::Push(m) | Read::Presence(m), None) => out.tables.push(crate::world::TableRead::Push(*m)),
                (Read::Roles, None) => out.tables.push(crate::world::TableRead::Other),
                (_, None) => out.tables.push(crate::world::TableRead::Other),
            }
        }
        for v in [&mut out.stale, &mut out.keyed] {
            v.sort_unstable();
            v.dedup();
        }
        out.tables.sort_unstable();
        out.tables.dedup();
        out.wrote = self.wrote.take();
        Some(out)
    }

    fn nesting_of(&self, bodies: &[ObjectId]) -> Option<Vec<ObjectId>> {
        let store = self.world.store();
        let mut kin = BTreeSet::new();
        for &b in bodies {
            let mut at = b;
            for _ in 0..=pe_world::DEPTH_LIMIT_MAX {
                let Some(p) = store.parent(at) else { break };
                kin.insert(p);
                at = p;
            }
            kin.extend(subtree(&self.world, b).into_iter().skip(1));
        }
        for b in bodies {
            kin.remove(b);
        }
        Some(kin.into_iter().collect())
    }

    fn declared_touches(&self, entry: &SignedEntry) -> Vec<ObjectId> {
        let e = &entry.entry;
        if e.class != pe_seams::Class::Input {
            return Vec::new();
        }
        let mut touches = pe_world::Input::decode(&e.payload).map(|i| i.named_objects()).unwrap_or_default();
        touches.extend(self.hands().into_iter().filter(|h| h.owner == e.author).map(|h| h.hand));
        touches.extend(self.players().into_iter().filter(|p| p.owner == e.author).map(|p| p.body));
        // What the author's hands hold: a hand input drives them by its grip, not by contact (@world-model). Every
        // claim of theirs, whatever its expiry: a superset, as the entry's frame isn't this state's.
        touches.extend(self.claims().into_iter().filter(|c| c.member == e.author).map(|c| c.object));
        touches.sort();
        touches.dedup();
        touches
    }

    fn end_frame(&mut self, frame: Frame) -> Vec<Activation> {
        let end = self.world.end_frame(frame);
        let mut acts = activations(frame, &end);
        if let Some(p) = self.predict.now.filter(|_| !self.predict.scratch) {
            // At c the preview starts. Past it, the fallback (C4, @coordinator-opus): a rebase onto a
            // state without it (a voided late entry, an import, a rung-1 replay) activates the same version again,
            // once per such history, with no second report, since the first at c stands.
            let again = frame > p.c && frame < p.deadline && self.unpreviewed(&p);
            if self.predict.canonical {
                // A canonical frame never runs the preview; past D the prediction ends as anywhere.
                if frame > p.c && frame >= p.deadline {
                    self.end_prediction();
                }
            } else if frame == p.c || again {
                match self.world.activate_for_prediction(p.asset, frame) {
                    Some(Ok(report)) => {
                        if frame == p.c {
                            acts.push(activated(p.asset, p.version, frame, report.as_ref()));
                        }
                        if let Some(now) = self.predict.now.as_mut() {
                            now.from = frame.next();
                        }
                    }
                    _ => {
                        self.predict.now = None;
                        self.predict.ended.insert((p.asset, p.version));
                    }
                }
            } else if frame >= p.deadline {
                self.end_prediction();
            }
        }
        // Asset order within the frame (S5 v1.8), activated and voided together; the sort is stable.
        acts.sort_by_key(|a| a.key.asset);
        self.world.set_frame(frame.next());
        acts
    }

    fn set_local(&mut self, local: Option<MemberKey>) {
        self.predict.local = local;
    }

    fn take_replay_from(&mut self) -> Option<Frame> {
        self.predict.ended_from = None;
        self.predict.replay_from.take()
    }

    fn preview_pose(&mut self, stamp: Frame, next: Frame, entry: &SignedEntry) -> Option<ObjectId> {
        self.world.preview_pose(stamp, next, entry)
    }

    fn preview_move(&mut self, stamp: Frame, next: Frame, entry: &SignedEntry) -> Option<ObjectId> {
        self.world.preview_move(stamp, next, entry)
    }

    fn predicted_from(&self) -> Option<Frame> {
        let now = self.predict.now.map(|p| p.from);
        match (now, self.predict.ended_from) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn set_canonical(&mut self, canonical: bool) {
        self.predict.canonical = canonical;
    }

    fn set_scratch(&mut self, scratch: bool) {
        self.predict.scratch = scratch;
    }

    /// A local script counts too: the shared step never runs it, but its commit can re-key rows within an entry, which
    /// a masked re-run must not do. The job notes it at that frame and starts again whole from its base, as at a shared
    /// version's activation. The job looks after the frame's entries, so a script that one of them removed counts for
    /// that frame still (pe-world's `scripted`).
    fn scripted(&self) -> bool {
        self.world.scripted()
    }

    fn script_activations(&self) -> Vec<(AssetId, Hash, Frame)> {
        // Not a local script's: a machine that can't build one holds back no signature (logic.md 7.5).
        self.world.shared_modules().map(|(&asset, m)| (asset, m.author_module, m.activate_at)).collect()
    }

    fn module_sources(&self) -> Vec<(Hash, u64)> {
        let rows = self.world.shared_modules().map(|(_, m)| (m.author_module, m.source.len));
        let pending =
            (self.world.pending().values()).filter(|p| p.void.is_none()).map(|p| (p.author_module, p.source.len));
        let all: std::collections::BTreeMap<Hash, u64> = rows.chain(pending).collect();
        all.into_iter().collect()
    }

    fn report_touches(&mut self, on: bool) {
        self.touches = on;
    }

    fn set_elsewhere(&mut self, said: Option<Arc<crate::logic::Elsewhere>>) {
        self.elsewhere = said;
    }

    fn scripts_miss_nothing(&mut self) {
        self.misses_nothing = true;
    }

    /// pe-world's hooks around the runner: `World::logic_stage` hands it the store, the guard, the faulted assets and
    /// the row check; `World::after_logic` records what it reported and gives the footprint, whose physics effects are
    /// found as an entry's are (module doc), with every `Transform` write and removal the runner reported. Each event
    /// is placed at its object's world position after the stage, or where it was at the stage's start if the stage
    /// removed it.
    fn logic_stage(&mut self, frame: Frame, stage: Stage, runner: &mut dyn ScriptRunner) -> LogicFx {
        let touches = self.touches;
        let elsewhere = self.elsewhere.take();
        let misses_nothing = std::mem::take(&mut self.misses_nothing);
        let scripts: Vec<ScriptRow> = self
            .world
            .shared_modules()
            .filter(|(_, m)| m.activate_at <= frame)
            .map(|(&asset, m)| ScriptRow {
                asset,
                module: m.author_module,
                version: m.v(),
                components: m.components.clone(),
                born: Frame(m.born),
                activated: Frame(m.changed),
                guest: m.by.guest,
            })
            .collect();
        if scripts.is_empty() {
            return LogicFx::default();
        }
        let (line, rate_hz) = (self.world.line(), self.world.rate().hz());
        let before = self.world.clone();
        let view = self.world.per_player_view();
        let pins = self.world.cycle_pins_shared();
        let members = self.world.member_list();
        // The map says so for as long as the scripts run.
        let here = misses_nothing.then(|| self.world.here().clone());
        if misses_nothing {
            self.world.set_here(Default::default());
        }
        let mut out = self.world.logic_stage(|store, guard, faulted, check, acts| {
            let world = StageWorld {
                frame,
                line,
                rate_hz,
                steps_before: before.steps_before(),
                guard,
                faulted,
                check,
                acts: Some(acts),
                per_player: view.as_ref(),
                pins: &pins,
                modules: Some(Modules::new(before.modules(), before.idle_scripts())),
                members: &members,
                touches,
                elsewhere: elsewhere.as_deref(),
            };
            runner.run_stage(stage, &scripts, store, &world)
        });
        let mut footprint = self.world.after_logic(frame, &out.report);
        if let Some(here) = here {
            self.world.set_here(here);
        }
        pe_world::script::stage_reads(before.store(), self.world.store(), &mut out.report);
        // `after_logic` names a moved or removed object only if it has a body. The physics needs the rest too: a moved
        // parent without one carries the bodies beneath it, and a removed shape changes its owner's body
        // (@engine-architect's Medium on 4ac9019f).
        // Sets for the membership tests, so a stage moving thousands of objects stays linear; the lists keep their order.
        let mut rows: BTreeSet<(ObjectId, ComponentId)> = footprint.rows.iter().copied().collect();
        for &(c, o) in &out.report.written {
            if c == Transform::ID && rows.insert((o, c)) {
                footprint.rows.push((o, c));
            }
        }
        let mut removed: BTreeSet<ObjectId> = footprint.removed.iter().copied().collect();
        for &o in &out.report.removed {
            if removed.insert(o) {
                footprint.removed.push(o);
            }
        }
        // A stage's table-row writes too (@neon-reviewer's High 1), as an entry's.
        let tables = table_writes(&before, &self.world);
        let effects = effects(&before, &self.world, &footprint, &tables, &self.shapes);
        let (now, then) = (self.world.store(), before.store());
        let events = (out.events.into_iter())
            .map(|e| {
                // An emitter the stage removed plays where it was at the stage's start.
                let t = now.world_transform(e.object).or_else(|| then.world_transform(e.object));
                let at = t.map_or(Pos::ORIGIN, |t| t.pos);
                (e, at)
            })
            .collect();
        let scripts = out.report.scripts;
        LogicFx {
            effects,
            events,
            host_faults: out.host_faults,
            fp_resets: out.fp_resets,
            looks: out.looks,
            missing: out.missing,
            scripts,
            ran: out.ran,
        }
    }

    fn body(&self, id: ObjectId) -> Result<Option<BodyRow>, Unbuildable> {
        body_row(&self.world, &self.shapes, id)
    }

    fn physical(&self) -> Vec<ObjectId> {
        self.world.physical()
    }

    fn physical_key(&self) -> Option<[u64; 6]> {
        Some(self.world.physical_key())
    }

    fn is_physical(&self, id: ObjectId) -> bool {
        self.world.is_physical(id)
    }

    fn physical_mark(&self) -> Option<PhysicalMark> {
        Some(Arc::new(self.world.physical_rows()))
    }

    fn physical_changed(&self, mark: &PhysicalMark) -> Option<Vec<ObjectId>> {
        Some(self.world.physical_changed(mark.downcast_ref::<pe_sim::KeptRows>()?))
    }

    fn hands(&self) -> Vec<HandRow> {
        let store = self.world.store();
        let mut hands: Vec<HandRow> = store
            .iter::<Hand>()
            .filter_map(|(hand, h)| {
                let at = store.world_transform(hand)?;
                Some(HandRow {
                    body_target: None,
                    hand,
                    owner: h.owner,
                    target: at.pos,
                    rotation: at.rot,
                    grip: h.grip,
                    engaged: h.engaged != 0,
                    stamp: Frame(h.stamp),
                    span: h.span,
                    previous: (h.has_prev != 0).then_some((Frame(h.prev_stamp), h.prev_span)),
                    mode: h.mode,
                    strength: h.strength,
                })
            })
            .collect();
        hands.sort_unstable_by_key(|h| h.hand);
        hands
    }

    /// The lowest free spawn slot, where a member admitted now would stand (pe-world's `World::join_spawn`), if that place is
    /// here.
    fn respawn_point(&self) -> Option<Pos> {
        self.world.arrival_spot()
    }

    fn players(&self) -> Vec<PlayerRow> {
        let store = self.world.store();
        self.world
            .players()
            .into_iter()
            .filter_map(|r| {
                let feet = store.world_transform(r.body)?.pos;
                let p = r.player;
                Some(PlayerRow {
                    body: r.body,
                    owner: r.owner,
                    feet,
                    stick: p.stick,
                    stick_yaw: p.stick_yaw,
                    heading: p.heading,
                    jump: p.jump != 0,
                    head_pos: p.head_pos,
                    head_rot: p.head_rot,
                    prev_head: p.prev_head,
                    tracked: p.tracked != 0,
                    away: p.away != 0,
                })
            })
            .collect()
    }

    fn claims(&self) -> Vec<ClaimRow> {
        self.world
            .claims()
            .map(|(object, c)| ClaimRow { object, hand: c.hand, member: c.member, since: c.since })
            .collect()
    }

    fn settings(&self) -> PhysicsSettings {
        let s = self.world.settings();
        PhysicsSettings { rate: s.rate, gravity: s.gravity, origin: s.origin }
    }

    fn physical_players(&self) -> bool {
        self.world.settings().player_kind == pe_world::PlayerKind::Physical
    }

    fn snapshot(&self, final_frame: Frame) -> Option<Arc<dyn Any + Send + Sync>> {
        Self::snapshot_of(&self.world, final_frame)
    }

    fn snapshot_of(saved: &World, final_frame: Frame) -> Option<Arc<dyn Any + Send + Sync>> {
        let snap: Arc<dyn Any + Send + Sync> = saved.snapshot(final_frame);
        Some(snap)
    }

    fn saved_any(saved: &World) -> Option<Arc<dyn Any + Send + Sync>> {
        Some(Arc::new(saved.clone()))
    }

    fn view_objects(&self) -> Vec<ViewObject> {
        let s = self.world.store();
        let mut ids: BTreeSet<ObjectId> = s.iter::<Collider>().map(|(id, _)| id).collect();
        ids.extend(s.iter::<Light>().map(|(id, _)| id));
        ids.extend(s.iter::<Hand>().map(|(id, _)| id));
        // Every other placed object (a group, a spawn point, a script's holder): a marker-only entry, with no shape,
        // light or hand, so pe-render's debug markers and the inspector can reach it (render.md 6, "Debug markers").
        // A player's body root stays out: its avatar stands for it (render.md 8.5). Read only: nothing is written.
        ids.extend(s.iter::<Transform>().map(|(id, _)| id).filter(|&id| !s.has::<Player>(id)));
        self.view_each(ids)
    }

    fn view_mark(&self, again: Option<&[ObjectId]>) -> Option<ViewMark> {
        let held = self.world.claims().map(|(object, _)| object).collect();
        let s = self.world.store();
        let unread = |id: &ObjectId| s.get::<Name>(*id).is_some_and(|n| self.world.blobs().get(&n.text).is_none());
        // Stored bytes stay, so a file that isn't in `again` is still read. It holds every file unread at the last mark.
        let unread = match again {
            Some(again) => again.iter().copied().filter(|id| s.has::<File>(*id)).filter(unread).collect(),
            None => s.iter::<File>().map(|(id, _)| id).filter(unread).collect(),
        };
        Some(Box::new(Marked { rows: s.keep_rows(&self.not_drawn()), held, unread, shaders: self.shaders() }))
    }

    fn view_changed(&self, mark: &ViewMark) -> Option<ViewChanged> {
        let mark = mark.downcast_ref::<Marked>()?;
        let s = self.world.store();
        let with_below = |mut out: Vec<ObjectId>| {
            let mut below: Vec<ObjectId> = out.clone();
            let mut walked = BTreeSet::new();
            while let Some(id) = below.pop() {
                let before = below.len();
                below.extend(s.children(id));
                if below.len() > before && !walked.insert(id) {
                    below.truncate(before);
                }
                out.extend_from_slice(&below[before..]);
            }
            out
        };
        // Whose body an object is part of and whether it is stored in a folder come from what is above it, and so does
        // its place: that alone, if only `Transform`s differ there.
        let mut skip = self.not_drawn();
        // A `Node` reaches below only by what the object is under. It changes with every edit of the object too, by its
        // version: what is below stays as it was then.
        skip.push(Node::ID);
        let under = |n: Option<&Node>| n.map(|n| n.parent);
        let (beside, relinked): (Vec<_>, Vec<_>) = s
            .changed_rows(&mark.rows, Node::ID)
            .into_iter()
            .partition(|id| under(mark.rows.get(*id)) == under(s.get(*id)));
        let mut moved = with_below(s.changed_rows(&mark.rows, Transform::ID));
        skip.push(Transform::ID);
        let mut out = with_below([s.changed_since(&mark.rows, &skip), relinked].concat());
        // The materials that name a shader which came, went or has another version. That goes over all materials, but only
        // in a picture before which somebody committed one.
        let now = self.shaders();
        if now != mark.shaders {
            let other = |m: &Material| m.shader != [0; 32] && now.get(&m.shader) != mark.shaders.get(&m.shader);
            out.extend(s.iter::<Material>().filter(|(_, m)| other(m)).map(|(id, _)| id));
        }
        // Where a material changed, came, went or was switched, by itself or with what is above it: whatever draws with it.
        out.extend(self.world.drawn_with(&out));
        out.extend(beside);
        // What the view shows of an object that is in no row of it, nor of anything above it.
        out.extend(s.iter::<Hand>().map(|(id, _)| id));
        for (body, _) in s.iter::<Player>() {
            out.push(body);
            out.extend(s.children(body));
        }
        // Where a sound has got to goes by the frame.
        out.extend(s.iter::<Playback>().map(|(id, _)| id));
        out.extend_from_slice(&mark.unread);
        out.extend(self.world.claims().map(|(object, _)| object));
        out.extend_from_slice(&mark.held);
        for ids in [&mut out, &mut moved] {
            ids.sort_unstable();
            ids.dedup();
        }
        moved.retain(|id| out.binary_search(id).is_err());
        Some(ViewChanged { any: out, moved })
    }

    fn place_in_view(&self, id: ObjectId) -> Option<Place> {
        self.world.store().world_transform(id).map(|t| (t.pos, t.rot, t.scale))
    }

    fn view_some(&self, ids: &[ObjectId]) -> Vec<ViewObject> {
        let s = self.world.store();
        // As `view_objects` chooses them; one without a `Transform` has no world pose.
        let drawn = |id: &ObjectId| {
            !s.has::<Player>(*id) || s.has::<Collider>(*id) || s.has::<Light>(*id) || s.has::<Hand>(*id)
        };
        self.view_each(ids.iter().copied().filter(drawn))
    }

    fn view_placed(&self, n: usize) -> Option<ObjectId> {
        let s = self.world.store();
        // Whatever is in the view has a place.
        s.nth_id(Transform::ID, n.checked_rem(s.count(Transform::ID))?)
    }

    fn write_poses(&mut self, poses: &[(ObjectId, Pos, [f32; 4])]) -> Vec<ObjectId> {
        self.world.write_poses(poses)
    }

    fn write_grounds(&mut self, grounds: &[(ObjectId, Option<ObjectId>)]) {
        self.world.write_grounds(grounds);
    }

    fn check_kept(&mut self) -> (u64, u64) {
        self.world.check_kept(&mut self.kept, KEPT_A_FRAME)
    }

    fn maintain_transforms(&mut self) -> u32 {
        u32::try_from(self.world.maintain_transforms()).unwrap_or(u32::MAX)
    }

    fn write_physics(&mut self, rows: &[(ObjectId, BodyStateRow)], physics: &PhysicsPart) {
        self.world.write_physics(&body_states(rows), physics.global);
        self.world.set_bodies(physics.statics.clone(), physics.groups.clone());
        // The last write before a cut's root (the replica's take_root): store the leaf hash of every object written
        // since the last cut, so this root and later ones rehash only what changed (world-model.md 6.4;
        // @chunks-reviewer's Low on 5e7effd2). Roots are the same either way.
        self.cut_leaves = Some(Arc::new(self.world.refresh_tree_cache()));
    }

    fn write_physics_since(
        &mut self,
        last: &World,
        rows: &[(ObjectId, Option<BodyStateRow>)],
        physics: &PhysicsPart,
        bodies: &dyn SavedBodies,
    ) -> bool {
        let rows: Vec<_> = rows.iter().map(|(id, r)| (*id, r.as_ref().map(body_state))).collect();
        self.cut_leaves = None;
        let held = |id| bodies.row(id).as_ref().map(body_state);
        self.world.set_bodies(physics.statics.clone(), physics.groups.clone());
        self.world.write_physics_since(last, &rows, physics.global, &|after, most| bodies.after(after, most), &held)
    }

    fn take_kept_check(&self) -> (u64, u64) {
        let found = self.world.take_kept_check();
        (found.compared as u64, found.wrong as u64)
    }

    fn write_motion(&mut self, rows: &[(ObjectId, BodyStateRow)], at: Frame) {
        self.world.write_motion(&body_states(rows), at);
    }

    fn write_motion_of(&mut self, rows: &[(ObjectId, Option<BodyStateRow>)], at: Frame) {
        let rows: Vec<_> = rows.iter().map(|(id, r)| (*id, r.as_ref().map(body_state))).collect();
        self.world.write_motion_of(&rows, at);
    }

    fn motion_is(&self, rows: &[(ObjectId, BodyStateRow)]) -> bool {
        self.world.motion_is(&body_states(rows))
    }

    fn motion_row_is(&self, id: ObjectId, row: Option<BodyStateRow>) -> bool {
        self.world.motion_row_is(id, row.as_ref().map(body_state))
    }

    fn motion_rows_after(&self, after: Option<ObjectId>, most: usize) -> Vec<ObjectId> {
        self.world.store().rows_after(BodyState::ID, after).map(|(id, _)| id).take(most).collect()
    }

    fn motion_at(&self) -> Option<Frame> {
        self.world.motion_at()
    }

    fn rows_of(&self) -> Option<&RowsOf> {
        self.world.rows_of()
    }

    fn note_rows(&mut self, of: Option<RowsOf>) {
        self.world.note_rows(of);
    }

    fn pushed_out(&self) -> u64 {
        self.pushed_out.load(Relaxed)
    }

    fn brought_back(&self) -> Arc<BTreeSet<ObjectId>> {
        self.world.brought_back().clone()
    }

    fn note_brought_back(&mut self, ids: Arc<BTreeSet<ObjectId>>) {
        self.world.note_brought_back(ids);
    }

    fn forget_rows_of(saved: &mut World, keep: &dyn Fn(&RowsOf) -> bool) {
        if !saved.rows_of().is_some_and(keep) {
            saved.note_rows(None);
        }
    }

    fn take_cut_leaves(&mut self) -> Option<Arc<CutLeaves>> {
        self.cut_leaves.take()
    }

    fn goes_by_cell(&self) -> bool {
        self.world.goes_by_cell()
    }

    fn root_with(&self, leaves: &[(ObjectId, Option<Hash>)], rows: &[crate::world::TableRowRec]) -> Option<Hash> {
        if self.goes_by_cell() {
            return None;
        }
        let rows: Vec<pe_world::tree::TableRow> = (rows.iter())
            .map(|r| pe_world::tree::TableRow { table: r.table, key: r.key.clone(), value: r.value.clone() })
            .collect();
        Some(self.world.root_hash_with_rows(self.domain, leaves, &rows))
    }

    fn leaves_of(saved: &World) -> Option<Vec<(ObjectId, Hash)>> {
        Some(saved.store().objects().map(|id| (id, saved.object_hash(id).expect("a live object"))).collect())
    }

    fn copy_objects_from(&mut self, from: &World, ids: &[ObjectId]) -> bool {
        self.world.copy_objects_from(from, ids).is_ok()
    }

    fn copy_table_rows_from(&mut self, from: &World, ids: &[ObjectId]) -> bool {
        self.world.copy_table_rows_from(from, ids).is_ok()
    }

    fn take_cut_rows(&mut self, at: Frame) -> Option<crate::world::CutRowsRec> {
        let t = self.world.take_cut_rows(at);
        let base = match t.base {
            pe_world::tree::RowsBase::Full => crate::world::RowsBaseRec::Full,
            pe_world::tree::RowsBase::Since { frame, take } => crate::world::RowsBaseRec::Since { frame, take },
        };
        Some(crate::world::CutRowsRec { take: Some(t.take), base, rows: row_recs(t.rows)? })
    }

    fn cut_base_rows_of(saved: &World) -> Option<crate::world::BaseRowsRec> {
        let b = saved.cut_base_rows()?;
        Some(crate::world::BaseRowsRec { frame: b.frame, take: b.take, rows: row_recs(b.rows)? })
    }

    fn object_rows_of(saved: &World) -> Option<Vec<crate::world::TableRowRec>> {
        row_recs(saved.object_rows())
    }

    fn reports_non_entry_writes(&self) -> bool {
        true
    }

    fn written_since(&self, before: &World, check: &dyn Fn(ObjectId) -> bool) -> Option<Vec<ObjectId>> {
        let (was, now) = (before.store(), self.world.store());
        let mut out = BTreeSet::new();
        match (was.stale_hashes(), now.stale_hashes()) {
            (Some(then), Some(since)) => {
                then.diff(since, |id, before, _| out.extend(before.is_none().then_some(id)));
                out.extend(then.keys().copied().filter(|&id| check(id) && record_differs(was, now, id)));
            }
            _ => {
                let all = was.objects().chain(now.objects());
                out.extend(all.filter(|&id| check(id) && record_differs(was, now, id)));
            }
        }
        out.extend(table_writes(before, &self.world));
        Some(out.into_iter().collect())
    }

    fn record_diff(&self, before: &World, other: &World, id: ObjectId) -> Vec<String> {
        let (now, was, b) = (self.world.store(), before.store(), other.store());
        match (now.exists(id), b.exists(id)) {
            (false, false) => return Vec::new(),
            (true, true) => {}
            (x, y) if x != was.exists(id) => return vec![format!("exists {x} / {y}")],
            _ => return Vec::new(),
        }
        let mut out = Vec::new();
        if now.node(id) != b.node(id) && now.node(id) != was.node(id) {
            out.push("Node".to_string());
        }
        let comps: BTreeSet<ComponentId> =
            now.object_rows(id).into_iter().chain(b.object_rows(id)).map(|r| r.0).collect();
        let mut moved = false;
        for c in comps {
            let (x, y, w) = (now.get_raw(c, id), b.get_raw(c, id), was.get_raw(c, id));
            if x == y || x == w {
                continue;
            }
            let name = now.registry().get(c).map_or_else(|| format!("{c:?}"), |d| d.name().to_string());
            moved |= c == Transform::ID;
            match (x, y, w, now.registry().get(c)) {
                (Some(x), Some(y), Some(w), Some(desc)) => {
                    let mut covered = vec![false; x.len().max(y.len()).max(w.len())];
                    for f in desc.fields() {
                        let at = f.offset as usize;
                        let len = (f.kind.size() as usize).saturating_mul(f.count as usize);
                        if let Some(c) = covered.get_mut(at..at + len) {
                            c.fill(true);
                        }
                        let part = |r: &[u8]| r.get(at..at + len).map(<[u8]>::to_vec);
                        if part(x) != part(y) && part(x) != part(w) {
                            out.push(format!("{name}.{}", f.name));
                        }
                    }
                    // A byte no described field covers (padding, a field the description lacks) that changed and
                    // differs still shows, as the whole row: the guard fails closed (@neon-reviewer's Low 1 on piece
                    // 3). So does a row whose length differs.
                    let byte = |r: &[u8], i: usize| r.get(i).copied();
                    let loose =
                        (0..covered.len()).any(|i| !covered[i] && byte(x, i) != byte(y, i) && byte(x, i) != byte(w, i));
                    if loose || x.len() != y.len() {
                        out.push(format!("{name}.row"));
                    }
                }
                _ => out.push(format!("{name}.row")),
            }
        }
        if moved && now.world_transform(id) != b.world_transform(id) {
            out.push("world pose".to_string());
        }
        let keyed = |w: &World| -> BTreeMap<(u8, Vec<u8>), Option<Vec<u8>>> {
            (w.object_rows().into_iter())
                .filter(|r| pe_world::tree::row_object(r.table, &r.key) == Some(id))
                .map(|r| ((r.table, r.key), r.value))
                .collect()
        };
        let (x, y, w) = (keyed(&self.world), keyed(other), keyed(before));
        let keys: BTreeSet<&(u8, Vec<u8>)> = x.keys().chain(y.keys()).collect();
        for k in keys {
            let (vx, vy, vw) = (x.get(k), y.get(k), w.get(k));
            if vx != vy && vx != vw {
                let tag = k.1.get(16).map_or_else(|| "-".to_string(), u8::to_string);
                out.push(format!("table {} tag {tag}", k.0));
            }
        }
        out.dedup();
        out
    }

    fn object_ids(&self) -> Vec<ObjectId> {
        self.world.store().objects().collect::<Vec<_>>()
    }

    fn objects_in(saved: &World) -> Vec<ObjectId> {
        saved.store().objects().collect::<Vec<_>>()
    }

    fn ancestry_in(saved: &World, id: ObjectId) -> Vec<ObjectId> {
        ancestry(saved, id)
    }

    fn root(&self) -> Hash {
        self.world.root_hash(self.domain)
    }

    fn root_anew(&self) -> Hash {
        self.world.root_hash_anew(self.domain)
    }

    fn pe_world(&self) -> Option<&World> {
        Some(&self.world)
    }

    fn pe_world_mut(&mut self) -> Option<&mut World> {
        Some(&mut self.world)
    }

    fn saved_world(saved: &World) -> Option<&World> {
        Some(saved)
    }

    fn saved_world_mut(saved: &mut World) -> Option<&mut World> {
        Some(saved)
    }

    fn set_here(&mut self, here: pe_world::here::Here) {
        self.world.set_here(here);
    }

    fn part_world(&self) -> Option<&World> {
        (!self.world.here().is_all()).then_some(&self.world)
    }

    fn part_world_mut(&mut self) -> Option<&mut World> {
        (!self.world.here().is_all()).then_some(&mut self.world)
    }

    fn in_parts(&self) -> bool {
        self.world.in_parts()
    }

    fn put_answer(&mut self, a: &pe_world::sought::Answer) {
        self.world.put_answer(a);
    }

    fn end_presence(&mut self, who: MemberKey) {
        self.world.end_presence(who);
    }

    fn count_in(&mut self, all: &[pe_world::guests::Change]) {
        self.world.count_in(all);
    }

    fn ends(&self) -> pe_seams::statement::Ends {
        self.world.ends()
    }

    fn part(&self) -> Option<Arc<dyn pe_seams::Part>> {
        Some(Arc::new(self.world.parts()?))
    }

    fn save(&self) -> World {
        self.world.clone()
    }

    fn restore(&mut self, saved: &World) {
        self.world = saved.clone();
    }

    fn tree<'a>(&'a self, saved: &'a World) -> Box<dyn Tree + 'a> {
        Box::new(saved.tree(self.domain))
    }

    fn own_tree(&self, saved: World) -> OwnedTree {
        Arc::new(saved.into_tree(self.domain))
    }

    /// A bare world (engine registry, default settings) at this machine's rate, the welcome's: pe-world's import
    /// refuses a config record at another rate than its base's (world-model.md 6.6), so a base at the default rate
    /// would refuse every world not at 60 Hz, whatever rate this replica runs at.
    fn empty(&self) -> World {
        let mut w = World::new(0, self.world.blobs().clone());
        w.set_rate(self.world.rate());
        // Everybody's root goes the same way.
        w.go_by_cell(self.world.goes_by_cell());
        w
    }

    fn import(&self, saved: &World, import: &pe_seams::CutImport) -> Result<World, ImportError> {
        saved.import(self.domain, import)
    }

    fn import_part(&self, import: &pe_seams::CutImport) -> Result<Result<World, Vec<ObjectId>>, ImportError> {
        self.empty().import_part(self.domain, import)
    }

    fn start(&self, common: &[u8]) -> Result<World, ImportError> {
        self.empty().from_common(common)
    }

    fn bodies_to_come(&self, physics: &PhysicsPart) -> Result<Vec<ObjectId>, ImportError> {
        self.world.bodies_to_come(physics.statics.as_ref(), physics.groups.as_ref())
    }

    fn exists(&self, id: ObjectId) -> bool {
        self.world.store().exists(id)
    }
}

/// A length to draw with: a renderer's size is anyone's to write, and nothing refuses a bad one.
fn view_length(v: f32) -> f32 {
    if v.is_finite() { v.abs() } else { 0.0 }
}

/// How a renderer draws its object (world-model.md 3.2b); `None` when it is switched off or its mesh is empty.
fn view_drawn(r: &Renderer, scale: [f32; 3], material: impl FnOnce() -> Arc<pe_seams::Material>) -> Option<Drawn> {
    if r.active == 0 || r.mesh.is_none() {
        return None;
    }
    let [x, y, z] = r.size.map(view_length);
    let box_radius = |h: [f32; 3]| h.iter().zip(scale).map(|(h, s)| (h * s) * (h * s)).sum::<f32>().sqrt();
    let (mesh, radius) = match BuiltinMesh::named(&r.mesh) {
        Some(BuiltinMesh::Box) => (pe_seams::Shape::Box { half_extents: [x, y, z] }, box_radius([x, y, z])),
        Some(BuiltinMesh::Sphere) => (pe_seams::Shape::Sphere { radius: x }, x * largest(scale)),
        Some(BuiltinMesh::Capsule) => {
            (pe_seams::Shape::Capsule { radius: x, half_height: y }, (x + y) * largest(scale))
        }
        Some(BuiltinMesh::Flat) => (pe_seams::Shape::Flat { half_extents: [x, y] }, box_radius([x, y, 0.0])),
        None => (pe_seams::Shape::Mesh(pe_seams::BlobRef(Hash(r.mesh.hash))), box_radius([x, y, z])),
    };
    Some(Drawn { mesh, radius, shadows: r.shadows != 0, material: material() })
}

/// The players' shaders of a state: each one's version, and the component its inputs are in.
type Shaders = BTreeMap<AssetId, (Hash, ComponentId)>;

/// The materials of one view, each made once however many renderers use it.
#[derive(Default)]
struct Materials {
    made: BTreeMap<ObjectId, Arc<pe_seams::Material>>,
    plain: Option<Arc<pe_seams::Material>>,
    shaders: Shaders,
}

impl Materials {
    /// The material `id`'s renderer draws with: the one its link names, else its own object's, else plain grey. A link to
    /// an object that is gone or has no `Material` counts as empty. It leads to one that is switched off as to any other, and
    /// to a stored one; only what isn't named, the own material and the inputs beside a material, is left out if it is off.
    fn of(&mut self, s: &SimStore, r: &Renderer, id: ObjectId) -> Arc<pe_seams::Material> {
        let named = Some(r.material).filter(|m| !m.is_none()).and_then(|m| Some((m, s.get::<Material>(m)?)));
        let found = named.or_else(|| Some((id, get_on::<Material>(s, id)?)));
        let Some((source, m)) = found else {
            return self.plain.get_or_insert_with(|| Arc::new(pe_seams::Material::PLAIN)).clone();
        };
        let made = self.made.entry(source);
        made.or_insert_with(|| {
            let (own, by) = (get_own::<Standard>(s, source), s.node(source).creator);
            let mut made = view_material(source, by, m, &own.copied().unwrap_or_default());
            if let Some(&(v, c)) = self.shaders.get(&m.shader) {
                if own.is_none() {
                    // What shows until the shader is there says nothing about it.
                    let (blend, both_sides) = (made.blend, made.both_sides);
                    made = pe_seams::Material { source: Some(source), by: Some(by), blend, both_sides, ..PLAIN };
                }
                made.custom = view_custom(s, source, v, c, own.is_some());
            }
            Arc::new(made)
        })
        .clone()
    }
}

const PLAIN: pe_seams::Material = pe_seams::Material::PLAIN;

/// The player's shader of version `v` on `source`, with its inputs there, in component `c`: a 32-bit word for each number,
/// in the shader's order. Where the object has no such row, or it is off, the inputs are at their defaults.
fn view_custom(s: &SimStore, source: ObjectId, v: Hash, c: ComponentId, has_values: bool) -> Option<pe_seams::Custom> {
    let desc = s.registry().get(c)?;
    let row = pe_world::switch::raw_own(s, source, c).map_or_else(|| desc.new_row(), <[u8]>::to_vec);
    let (mut words, mut images) = (Vec::with_capacity(row.len() / 4), Vec::new());
    for f in desc.fields().iter().filter(|f| !f.name.starts_with('_')) {
        let bytes = row.get(f.offset as usize..)?.get(..f.kind.size() as usize * f.count as usize)?;
        match f.kind {
            FieldKind::BlobRef => images.extend(bytes.as_chunks::<40>().0.iter().map(|b| {
                let hash: [u8; 32] = b[..32].try_into().expect("32 of 40");
                (hash != [0; 32]).then_some(pe_seams::BlobRef(Hash(hash)))
            })),
            kind => words.extend(pe_world::shader::words(kind, bytes)),
        }
    }
    Some(pe_seams::Custom { shader: v, words: words.into(), images: images.into(), has_values })
}

fn view_material(source: ObjectId, by: MemberKey, m: &Material, s: &Standard) -> pe_seams::Material {
    let map = |r: &pe_world::BlobRef| (!r.is_none()).then_some(pe_seams::BlobRef(Hash(r.hash)));
    let flag = |f: u32| s.flags & f != 0;
    pe_seams::Material {
        source: Some(source),
        by: Some(by),
        blend: match m.blend {
            blend::CUTOUT => pe_seams::Blend::Cutout,
            blend::BLENDED => pe_seams::Blend::Blended,
            _ => pe_seams::Blend::Solid,
        },
        both_sides: m.both_sides != 0,
        color: s.color,
        emissive: s.emissive,
        roughness: s.roughness,
        metalness: s.metalness,
        maps: pe_seams::Maps {
            color: map(&s.color_map),
            normal: map(&s.normal_map),
            roughness: map(&s.roughness_map),
            metalness: map(&s.metalness_map),
            occlusion: map(&s.occlusion_map),
            emissive: map(&s.emissive_map),
        },
        normal_strength: s.normal_strength,
        occlusion_strength: s.occlusion_strength,
        cutoff: s.cutoff,
        tile: s.tile,
        offset: s.offset,
        green_down: flag(standard_flags::GREEN_DOWN),
        sharp: flag(standard_flags::SHARP),
        clamp: flag(standard_flags::CLAMP),
        unlit: s.unlit != 0,
        custom: None,
    }
}

/// A collider as the view's shape (S5), in the object's own units; `None` for an unknown kind or a missing mesh.
fn view_shape(sh: &Collider) -> Option<pe_seams::Shape> {
    match sh.kind {
        shape_kind::BOX => Some(pe_seams::Shape::Box { half_extents: sh.size }),
        shape_kind::SPHERE => Some(pe_seams::Shape::Sphere { radius: sh.size[0] }),
        shape_kind::CAPSULE => Some(pe_seams::Shape::Capsule { radius: sh.size[0], half_height: sh.size[1] }),
        shape_kind::MESH | shape_kind::HULL if !sh.mesh.is_none() => {
            Some(pe_seams::Shape::Mesh(pe_seams::BlobRef(Hash(sh.mesh.hash))))
        }
        _ => None,
    }
}

/// The bounding radius the view culls by (render.md 12): the shape's, world scale applied. A mesh's or a hull's
/// `size` is the half extents of its bounding box (world-model.md 8.1), so it is bounded like a box.
fn shape_radius(sh: &Collider, scale: [f32; 3]) -> f32 {
    match sh.kind {
        shape_kind::SPHERE => sh.size[0] * largest(scale),
        shape_kind::CAPSULE => (sh.size[0] + sh.size[1]) * largest(scale),
        _ => {
            let (x, y, z) = (sh.size[0] * scale[0], sh.size[1] * scale[1], sh.size[2] * scale[2]);
            (x * x + y * y + z * z).sqrt()
        }
    }
}

fn largest(scale: [f32; 3]) -> f32 {
    scale.iter().fold(0.0_f32, |m, s| m.max(s.abs()))
}

/// What a clip plays: the object's list, or without one the sound's own file, with `p` its playback, settled at the
/// view's frame, and `by` the object's creator. `None` with nothing to play.
fn sound_clips(s: &Sound, p: &Playback, list: Option<&Playlist>, by: MemberKey) -> Option<pe_seams::SoundClips> {
    let blob = |r: &pe_world::BlobRef| pe_seams::BlobRef(Hash(r.hash));
    let mut c = pe_seams::SoundClips {
        files: [pe_seams::BlobRef(Hash([0; 32])); pe_seams::SoundClips::MAX],
        lengths_us: [0; pe_seams::SoundClips::MAX],
        count: 1,
        gap_us: p.period.saturating_sub(p.duration),
        repeats: p.period > 0,
        playing: p.playing != 0,
        at_us: p.position,
        by,
    };
    if let Some(l) = list {
        (c.count, c.gap_us, c.repeats) = (l.len() as u8, l.gap, true);
        for k in 0..l.len() {
            (c.files[k], c.lengths_us[k]) = (blob(&l.clips[k]), l.lengths[k]);
        }
    } else if s.asset.is_none() {
        return None;
    } else {
        (c.files[0], c.lengths_us[0]) = (blob(&s.asset), p.duration);
    }
    (c.count > 0).then_some(c)
}

/// pe-world's light as the view's: a spot light with its cone angles (radians from the object's local -z, which
/// pe-world keeps within 0 <= inner <= outer <= pi/2). `None` for a kind the view has no name for.
fn view_light(l: &Light) -> Option<pe_seams::Light> {
    let kind = match l.kind {
        light_kind::POINT => LightKind::Point,
        light_kind::SPOT => LightKind::Spot { inner_angle: l.inner_angle, outer_angle: l.outer_angle },
        light_kind::DIRECTIONAL => LightKind::Directional,
        _ => return None,
    };
    Some(pe_seams::Light { kind, color: l.color, intensity: l.intensity, range: l.range })
}

/// A sound as the display layer hears it: `None` for a muted row, or one that breaks 3.2's rules (an edit can't write
/// one, but a row is read as it is).
///
/// `clips` gives what a clip plays; it isn't asked for a generator.
fn view_sound(s: &Sound, clips: impl FnOnce() -> Option<pe_seams::SoundClips>) -> Option<pe_seams::Sound> {
    if s.invalid_field().is_some() || s.flags & sound_flags::ENABLED == 0 {
        return None;
    }
    let generator = match (s.kind, s.generator) {
        (sound_kind::CLIP, _) => pe_seams::SoundGenerator::Clips(Arc::new(clips()?)),
        (_, sound_gen::DAWN_V8) => pe_seams::SoundGenerator::DawnV8 { layers: [s.params[0], s.params[1], s.params[2]] },
        _ => return None,
    };
    Some(pe_seams::Sound {
        generator,
        spatial: s.flags & sound_flags::SPATIAL != 0,
        seed: s.seed,
        gain: s.gain,
        radius: s.radius,
    })
}

// ---- bodies ---------------------------------------------------------------------------------------------------------

/// The body row of `id`: `Ok(None)` if it is not physical (no `Body`, or no shape of its own or a compound child's:
/// exactly what pe-world's `World::physical` leaves out), and why it cannot be built if it is physical but has an
/// unknown body kind, no world pose, a shape that cannot be built, or no mass for a dynamic body with a mesh. A reason
/// every machine finds comes before a blob only this one lacks ([`Unbuildable::BlobAbsent`]).
fn body_row(world: &World, shapes: &BlobShapes, id: ObjectId) -> Result<Option<BodyRow>, Unbuildable> {
    let store = world.store();
    let Some(body) = RigidBody::on(store, id) else {
        return Ok(None);
    };
    // A template is never physical (pe-world `templates`).
    if world.inert(id) {
        return Ok(None);
    }
    let own = world.solid(id);
    let children: Vec<(ObjectId, &Collider)> =
        compound_children(world, id).into_iter().filter_map(|c| Some((c, world.solid(c)?))).collect();
    if own.is_none() && children.is_empty() {
        return Ok(None);
    }
    let kind = match body.kind {
        body_kind::STATIC => BodyKind::Static,
        body_kind::KINEMATIC => BodyKind::Kinematic,
        body_kind::DYNAMIC => BodyKind::Dynamic,
        _ => return Err(Unbuildable::Kind),
    };
    let at = store.world_transform(id).ok_or(Unbuildable::Pose)?;
    let origin = WorldTransform { pos: Pos::ORIGIN, rot: IDENTITY_ROTATION, scale: at.scale };
    let mut parts = Vec::new();
    let mut absent = None;
    let mut add = |object: ObjectId, shape: &Collider, placed: &WorldTransform| {
        match part(world, shapes, object, shape, body.density, placed) {
            Ok(p) => parts.push(p),
            Err(a @ Unbuildable::BlobAbsent { .. }) => {
                absent.get_or_insert(a);
            }
            Err(e) => return Err(e),
        }
        Ok(())
    };
    if let Some(shape) = own {
        add(id, shape, &origin)?;
    }
    for (child, shape) in children {
        let placed = in_body(store, &origin, id, child).ok_or(Unbuildable::Pose)?;
        add(child, shape, &placed)?;
    }
    if let Some(absent) = absent {
        return Err(absent);
    }
    let row = BodyRow {
        kind,
        pos: at.pos,
        rotation: at.rot,
        shapes: parts,
        friction: body.friction,
        restitution: body.restitution,
        rolling_resistance: body.rolling_resistance,
        linear_damping: body.linear_damping,
        angular_damping: body.angular_damping,
        gravity_scale: body.gravity_scale,
        bullet: body.bullet != 0,
        may_sleep: body.may_sleep != 0,
        grabbable: body.grabbable != 0,
    };
    // A dynamic body with a mesh needs mass from its shapes together (world-model.md 3.2): pe-physics's own check,
    // which `add_body` makes again. Any other refusal of the body is `add_body`'s: a fault, without a reason here.
    let has_mesh = row.shapes.iter().any(|p| matches!(p.shape, ShapeRow::Mesh { .. }));
    if kind == BodyKind::Dynamic
        && has_mesh
        && let Err(pe_physics::PhysicsError::Massless { dropped }) = crate::bodies::desc(&row, row.pos).check_mass()
    {
        return Err(Unbuildable::Mass { dropped });
    }
    Ok(Some(row))
}

/// The descendants of `body` reached without passing another `Body` that is switched on, in id order.
fn compound_children(world: &World, body: ObjectId) -> Vec<ObjectId> {
    let store = world.store();
    let mut found = Vec::new();
    let mut stack: Vec<ObjectId> = store.children(body).collect();
    while let Some(x) = stack.pop() {
        if RigidBody::on(store, x).is_some() {
            continue;
        }
        found.push(x);
        stack.extend(store.children(x));
    }
    found.sort_unstable();
    found
}

/// Where a compound child sits in its body's frame: `origin` (the body's frame at `Pos::ORIGIN`, with the body's
/// world scale), composed with the local transforms of the objects from the body down to `child`. An object without
/// a `Transform` sits at its frame, so it adds nothing (chunks-reviewer's Medium and L1 on 48e4e521).
fn in_body(store: &SimStore, origin: &WorldTransform, body: ObjectId, child: ObjectId) -> Option<WorldTransform> {
    let mut chain = Vec::new();
    let mut at = child;
    while at != body {
        if let Some(t) = store.get::<Transform>(at) {
            chain.push(*t);
        }
        at = store.parent(at)?;
    }
    let mut placed = *origin;
    while let Some(t) = chain.pop() {
        placed = placed.compose(&t)?;
    }
    Some(placed)
}

/// One shape, `object`'s, of a body of `density`, at `placed`, its place in its body's frame and its world scale. The body's own shape sits at
/// the body's origin, unturned. A primitive is scaled by the scale's magnitude; a mesh or a hull keeps its signs, so a
/// negative axis mirrors it (@coordinator-opus, point 1).
fn part(
    world: &World,
    shapes: &BlobShapes,
    object: ObjectId,
    shape: &Collider,
    density: f32,
    placed: &WorldTransform,
) -> Result<ShapePart, Unbuildable> {
    let center = (placed.pos - Pos::ORIGIN).0.map(|c| c as f32);
    let rotation = placed.rot;
    let scale = placed.scale.map(f32::abs);
    let uniform = scale[0] == scale[1] && scale[1] == scale[2];
    let size = shape.size;
    let row = match shape.kind {
        shape_kind::BOX => ShapeRow::Box {
            center,
            rotation,
            half_extents: [size[0] * scale[0], size[1] * scale[1], size[2] * scale[2]],
        },
        shape_kind::SPHERE if uniform => ShapeRow::Sphere { center, radius: size[0] * scale[0] },
        shape_kind::CAPSULE if uniform => {
            let axis = rotate(rotation, [0.0, f64::from(size[1] * scale[0]), 0.0]).map(|c| c as f32);
            ShapeRow::Capsule {
                center1: [center[0] - axis[0], center[1] - axis[1], center[2] - axis[2]],
                center2: [center[0] + axis[0], center[1] + axis[1], center[2] + axis[2]],
                radius: size[0] * scale[0],
            }
        }
        shape_kind::SPHERE | shape_kind::CAPSULE => return Err(Unbuildable::Shape(ShapeReason::NonUniformScale)),
        shape_kind::MESH | shape_kind::HULL => blob_part(world, shapes, shape, placed, center)?,
        _ => return Err(Unbuildable::Shape(ShapeReason::UnknownKind)),
    };
    Ok(ShapePart { shape: row, density: shape.density_on(density), object })
}

/// A mesh or a hull, from its blob (world-model.md 3.2), at `placed`; `center` is its position as the build uses it.
/// In order: the world must build them (its blob-shapes setting, 6.6 config item 8), the shape must name a blob, a mesh
/// must sit at its body's origin, unturned (v1: Box3D's mesh has no local transform), every axis of the world scale
/// must be 1e-6 or more in magnitude (`pe_physics::limits::MIN_MESH_SCALE`), this machine must hold the blob (a local
/// condition, [`Unbuildable::BlobAbsent`]), and the blob must read and build.
fn blob_part(
    world: &World,
    shapes: &BlobShapes,
    shape: &Collider,
    placed: &WorldTransform,
    center: [f32; 3],
) -> Result<ShapeRow, Unbuildable> {
    let refused = |why| Err(Unbuildable::Shape(why));
    if !world.settings().blob_shapes {
        return refused(ShapeReason::SwitchOff);
    }
    if shape.mesh.is_none() {
        return refused(ShapeReason::NoBlob);
    }
    let mesh = shape.kind == shape_kind::MESH;
    // The composed place exactly the body's: the f32 position all ±0, and the rotation's x, y and z all ±0 with w ±1
    // (the composed rotation's sign is not canonical).
    let r = placed.rot;
    let at_origin = center.iter().all(|&c| c == 0.0) && r[..3].iter().all(|&c| c == 0.0) && r[3].abs() == 1.0;
    if mesh && !at_origin {
        return refused(ShapeReason::MisplacedMesh);
    }
    let scale = placed.scale;
    // Under the floor, or not a number.
    if let Some(axis) = scale.iter().position(|s| s.is_nan() || s.abs() < pe_physics::limits::MIN_MESH_SCALE) {
        return refused(ShapeReason::ScaleFloor { axis: axis as u8 });
    }
    let Some(bytes) = world.blobs().get(&shape.mesh) else {
        return Err(Unbuildable::BlobAbsent { blob: Hash(shape.mesh.hash) });
    };
    match shapes.get(if mesh { Read::Mesh } else { Read::Hull }, shape.mesh.hash, &bytes) {
        Built::Mesh(mesh) => Ok(ShapeRow::Mesh { mesh, scale }),
        // Each point scaled on the shape's own axes, then turned, then offset into the body's frame.
        Built::Hull(points) => {
            let at = (placed.pos - Pos::ORIGIN).0;
            let place = |p: &[f32; 3]| {
                let turned = rotate(placed.rot, [0, 1, 2].map(|k| f64::from(p[k] * scale[k])));
                [0, 1, 2].map(|k| (at[k] + turned[k]) as f32)
            };
            let points: Vec<[f32; 3]> = points.iter().map(place).collect();
            // A scale other than 1 or -1 on an axis can flatten a hull past what the builder takes, or take it past
            // the size limit: checked here as add_body checks it, so the reason is named (R3). One more build, for a
            // scaled hull only. A turn or an offset can't flatten a hull; a child offset past the size limit (10 km
            // out) is still refused by add_body alone, without a reason.
            if scale.iter().any(|s| s.abs() != 1.0) && pe_physics::check_hull(&points).is_err() {
                return refused(ShapeReason::ScaledHull);
            }
            Ok(ShapeRow::Hull { points })
        }
        Built::Bad => refused(ShapeReason::BadBlob),
    }
}

/// The objects whose object-keyed table rows (claims, cooldowns, field modes, feeds, ...) an applied entry changed,
/// in id order (@neon-reviewer's High 1 on L4 (b)): such a row is a write of its object as much as a component row
/// is, since ruling E's masked roots take a leaf-side object's rows from the replaced history. A removed row counts;
/// a same-value rewrite changes no root and drops out. Per entry: `before` is the world before this entry applied.
fn table_writes(before: &World, after: &World) -> Vec<ObjectId> {
    let rows = after.object_rows_changed_since(before);
    let mut w: Vec<ObjectId> = rows.iter().filter_map(|r| pe_world::tree::row_object(r.table, &r.key)).collect();
    w.sort_unstable();
    w.dedup();
    w
}

/// Whether `id`'s record differs between two stores by its bytes (L4's default-on piece 3): existence, its `Node` row
/// (links included), and every row's bytes. Row versions aren't compared: a rewrite with the same bytes can't change a
/// root, and any other rewrite changes the bytes (@engine-architect).
fn record_differs(a: &SimStore, b: &SimStore, id: ObjectId) -> bool {
    match (a.exists(id), b.exists(id)) {
        (false, false) => false,
        (true, true) => {
            let rows = |s: &SimStore| -> Vec<(ComponentId, Vec<u8>)> {
                s.object_rows(id).into_iter().map(|(c, r, _)| (c, r.to_vec())).collect()
            };
            a.node(id) != b.node(id) || rows(a) != rows(b)
        }
        _ => true,
    }
}

/// The objects an applied entry wrote itself (L4 (b)'s exemption test): created, removed, the rows its ops wrote,
/// reparented, its hands and player bodies, a stage's velocities and placements, the bodies its pushes, throws and
/// grabs act on, and the objects whose table rows it changed (`tables`, [`table_writes`]); not the subtrees that move
/// with them, whose records stay as they were. In id order.
fn wrote(footprint: &Footprint, tables: &[ObjectId]) -> Vec<ObjectId> {
    let mut w: Vec<ObjectId> = (footprint.created.iter().chain(&footprint.removed).copied())
        .chain(footprint.rows.iter().map(|r| r.0))
        .chain(footprint.reparented.iter().map(|r| r.0))
        .chain(footprint.hands.iter().chain(&footprint.players).chain(&footprint.placed).copied())
        .chain(footprint.velocities.iter().map(|v| v.object))
        .chain(footprint.pushes.iter().map(|p| p.object))
        .chain(footprint.throws.iter().map(|t| t.object))
        .chain(footprint.grabs.iter().copied())
        .chain(footprint.regrouped.iter().copied())
        .chain(footprint.touched.iter().copied())
        .chain(tables.iter().copied())
        .collect();
    w.sort_unstable();
    w.dedup();
    w
}

// ---- effects --------------------------------------------------------------------------------------------------------

/// An applied entry's physics effects, from the bodies it affected (module doc), in id order.
fn effects(before: &World, after: &World, footprint: &Footprint, tables: &[ObjectId], shapes: &BlobShapes) -> Effects {
    let mut touched: BTreeSet<ObjectId> = BTreeSet::new();
    let mut moved: Vec<ObjectId> = Vec::new();
    touched.extend(&footprint.created);
    touched.extend(&footprint.removed);
    for &(id, component) in &footprint.rows {
        touched.insert(id);
        if component == Transform::ID {
            moved.push(id);
        }
    }
    for &(id, _) in &footprint.reparented {
        touched.insert(id);
        moved.push(id);
    }
    // A root renamed to or from a template folder: every body under it became inert or live.
    for &top in &footprint.regrouped {
        for world in [before, after] {
            touched.extend(subtree(world, top));
        }
    }
    // A hand input writes its hand's `Transform`.
    for &id in &footprint.hands {
        touched.insert(id);
        moved.push(id);
    }
    for top in moved {
        for world in [before, after] {
            touched.extend(subtree(world, top));
        }
    }
    let bodies: BTreeSet<ObjectId> =
        touched.iter().flat_map(|&id| [owner(before, id), owner(after, id)]).flatten().collect();
    let mut changed = Vec::new();
    for id in bodies {
        // A physical object that cannot be built has no body (replica.md 2.1). The replica tries to build one that
        // becomes physical so, and rebuilds one whose body can no longer be built, counting a fault each time; one
        // that stays unbuildable, or stops being physical, had no body and changes nothing.
        match (body_row(before, shapes, id), body_row(after, shapes, id)) {
            (Ok(None) | Err(_), Ok(Some(_))) | (Ok(None), Err(_)) => changed.push((id, Change::Created)),
            (Ok(Some(_)), Err(_)) => changed.push((id, Change::Rebuilt)),
            (Ok(Some(_)), Ok(None)) => changed.push((id, Change::Removed)),
            (Ok(Some(a)), Ok(Some(b))) => {
                let reshaped = BodyRow { pos: a.pos, rotation: a.rotation, ..b.clone() } != a;
                if reshaped {
                    changed.push((id, Change::Rebuilt));
                }
                if a.pos != b.pos || a.rotation != b.rotation {
                    changed.push((id, Change::Teleported));
                }
            }
            (Ok(None), Ok(None)) | (Err(_), Ok(None) | Err(_)) => {}
        }
    }
    // A logic stage's velocities (world-model.md 7.9), each after its body's own change, so a body created or rebuilt
    // in the same stage takes it (a rebuild makes a body at rest); and its placed players (8.2), which have no `Body`.
    // `changed` stays in id order: the sort is stable, so one body's changes keep their order (@vdw-physics).
    if !footprint.velocities.is_empty() || !footprint.placed.is_empty() {
        for v in &footprint.velocities {
            changed.push((v.object, Change::Velocity { linear: v.linear, angular: v.angular }));
        }
        changed.extend(footprint.placed.iter().map(|&b| (b, Change::Placed)));
        changed.sort_by_key(|&(id, _)| id);
    }
    let pushes = footprint.pushes.iter().map(|p| PushFx { object: p.object, impulse: p.impulse, at: p.at }).collect();
    let throws =
        footprint.throws.iter().map(|t| ThrowFx { object: t.object, linear: t.linear, angular: t.angular }).collect();
    // Every record the entry wrote (L4): `touched` holds the objects its ops wrote, created and removed and the
    // subtrees that moved with them; a `Move` writes its player's row; a stage's velocities and placements their
    // bodies (each a `BodyState` or `Player` write the physics then makes).
    let mut written = touched;
    written.extend(&footprint.players);
    // L4 (b): records a hierarchy op rewrote beyond its rows (parents' versions, siblings' and parents' links).
    written.extend(&footprint.touched);
    // L4 (b), @neon-reviewer's High 1: the objects whose table rows it changed.
    written.extend(tables);
    written.extend(footprint.velocities.iter().map(|v| v.object));
    written.extend(&footprint.placed);
    let written = written.into_iter().collect();
    Effects { changed, pushes, throws, grabs: footprint.grabs.clone(), written }
}

/// `id`'s body: itself if it has a `Body` that is switched on, else its nearest ancestor with one.
fn owner(world: &World, id: ObjectId) -> Option<ObjectId> {
    let store = world.store();
    let mut at = id;
    for _ in 0..=pe_world::DEPTH_LIMIT_MAX {
        if !store.exists(at) {
            return None;
        }
        if RigidBody::on(store, at).is_some() {
            return Some(at);
        }
        at = store.parent(at)?;
    }
    None
}

/// `id` and its ancestors, nearest first (L4 (b)'s owner walk); empty for an object `world` lacks.
fn ancestry(world: &World, id: ObjectId) -> Vec<ObjectId> {
    let store = world.store();
    let mut out = Vec::new();
    let mut at = Some(id).filter(|&id| store.exists(id));
    while let Some(x) = at.filter(|_| out.len() <= pe_world::DEPTH_LIMIT_MAX as usize) {
        out.push(x);
        at = store.parent(x);
    }
    out
}

/// `top` and every descendant of it.
fn subtree(world: &World, top: ObjectId) -> Vec<ObjectId> {
    let store = world.store();
    if !store.exists(top) {
        return Vec::new();
    }
    let mut found = vec![top];
    let mut i = 0;
    while let Some(&x) = found.get(i) {
        found.extend(store.children(x));
        i += 1;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How a renderer draws (world-model.md 3.2b): a built-in mesh by its size, a stored one by its blob, and nothing when
    /// it is off or empty. Anyone may write a size, so a bad one never reaches the renderer.
    #[test]
    fn the_view_takes_a_renderer_s_mesh_and_size() {
        let plain = || Arc::new(pe_seams::Material::PLAIN);
        let see = |r: &Renderer| view_drawn(r, [2.0, 1.0, -1.0], plain).map(|d| (d.mesh, d.radius, d.shadows));
        let named = |m: BuiltinMesh, size| Renderer { mesh: m.blob(), size, ..Renderer::default() };
        let boxed = named(BuiltinMesh::Box, [1.0, 2.0, 1.0]);
        let half_extents = [1.0, 2.0, 1.0];
        assert_eq!(see(&boxed), Some((pe_seams::Shape::Box { half_extents }, 3.0, true)));
        assert_eq!(see(&Renderer { active: 0, ..boxed }), None);
        assert_eq!(see(&Renderer { mesh: pe_world::BlobRef::NONE, ..boxed }), None);
        assert_eq!(see(&Renderer { shadows: 0, ..boxed }).map(|d| d.2), Some(false));
        let ball = see(&named(BuiltinMesh::Sphere, [0.5, 9.0, 9.0]));
        assert_eq!(ball, Some((pe_seams::Shape::Sphere { radius: 0.5 }, 1.0, true)));
        let pill = see(&named(BuiltinMesh::Capsule, [0.5, 1.0, 9.0]));
        assert_eq!(pill, Some((pe_seams::Shape::Capsule { radius: 0.5, half_height: 1.0 }, 3.0, true)));
        let flat = see(&named(BuiltinMesh::Flat, [2.0, 3.0, 9.0]));
        assert_eq!(flat, Some((pe_seams::Shape::Flat { half_extents: [2.0, 3.0] }, 5.0, true)));
        let blob = pe_world::BlobRef::of(b"a mesh");
        let stored = see(&Renderer { mesh: blob, size: [1.0, 2.0, 1.0], ..Renderer::default() });
        assert_eq!(stored, Some((pe_seams::Shape::Mesh(pe_seams::BlobRef(Hash(blob.hash))), 3.0, true)));
        let bad = see(&named(BuiltinMesh::Box, [f32::NAN, -2.0, f32::INFINITY]));
        assert_eq!(bad, Some((pe_seams::Shape::Box { half_extents: [0.0, 2.0, 0.0] }, 2.0, true)));
    }

    /// A box whose scale alone changes, as a script does it: its entries before and after, and that it counts as moved.
    fn scaled(mesh: BuiltinMesh) -> (ObjectId, ViewObject, ViewObject) {
        let id = ObjectId::from_u128(7);
        let mut w = World::new(1, pe_world::BlobStore::default());
        w.create(id, None, MemberKey([1; 32]), pe_world::GENESIS).expect("an object");
        let (at, size) = (Transform::at(Pos::ORIGIN), [4.0, 3.0, 0.3]);
        w.insert(id, at).expect("its place");
        w.insert(id, Collider { kind: shape_kind::BOX, size, ..Collider::default() }).expect("its shape");
        w.insert(id, Renderer { mesh: mesh.blob(), size, ..Renderer::default() }).expect("its look");
        let mut w = PeWorld::new(w, DomainId(0));
        let seen = |w: &PeWorld| w.view_some(&[id]).pop().expect("in the view");
        let (was, mark) = (seen(&w), w.view_mark(None).expect("a mark"));
        w.world.insert(id, Transform { scale: [2.0, 0.01, 1.0], ..at }).expect("another scale");
        let changed = w.view_changed(&mark).expect("known");
        assert_eq!((changed.moved, changed.any), (vec![id], vec![]));
        (id, was, seen(&w))
    }

    /// What only changed its scale is no fault of the kept view, whatever it is drawn with.
    #[test]
    fn a_thing_that_only_changed_its_scale_is_no_fault_of_the_kept_view() {
        for mesh in [BuiltinMesh::Box, BuiltinMesh::Sphere, BuiltinMesh::Capsule, BuiltinMesh::Flat] {
            let (id, was, now) = scaled(mesh);
            assert_ne!(was.drawn, now.drawn, "{mesh:?}: its radius goes by the scale");
            assert_eq!(crate::kept_view::wrong(id, Some(&was), Some(&now), true), None);
        }
    }

    /// Something wrong about a thing is still found in the view in which its scale changes, and named with both scales. Its
    /// place is taken anew for all that moves, so one is wrong only if nothing said that it moved.
    #[test]
    fn a_fault_is_found_though_the_scale_changes_too() {
        let (id, was, now) = scaled(BuiltinMesh::Box);
        let found =
            |was: &ViewObject, moved| crate::kept_view::wrong(id, Some(was), Some(&now), moved).expect("a fault");
        let look = Drawn { shadows: false, ..was.drawn.clone().expect("drawn") };
        for (what, bad) in [
            ("shape was None", ViewObject { shape: None, ..was.clone() }),
            ("drawn.shadows was false, is true", ViewObject { drawn: Some(look), ..was.clone() }),
            ("drawn was None", ViewObject { drawn: None, ..was.clone() }),
        ] {
            let said = found(&bad, true);
            assert!(
                said.contains(what) && said.starts_with(&format!("{:032x}: scale [1.0, 1.0, 1.0] before", 7)),
                "{said}"
            );
            assert!(said.contains("[2.0, 0.01, 1.0] now") && !said.contains("radius was"), "{said}");
        }
        let elsewhere = Pos::ORIGIN.checked_add(pe_seams::Offset([1.0, 0.0, 0.0])).expect("a place");
        let said = found(&ViewObject { pos: elsewhere, ..now.clone() }, false);
        assert!(said.contains("pos was") && said.matches(" was ").count() == 1, "{said}");
        assert!(found(&was, false).contains("drawn.radius was"));
    }

    /// Which material a renderer draws with: the linked object's, else its own object's, else plain grey; and one copy for
    /// all that share it.
    #[test]
    fn the_view_takes_the_linked_material_then_the_own_one_then_grey() {
        let oid = ObjectId::from_u128;
        let mut s = SimStore::new(Arc::new(pe_world::components::engine_registry()), 1);
        (1..=4).for_each(|id| s.create(oid(id)).expect("new"));
        s.insert(oid(1), Material { blend: blend::CUTOUT, both_sides: 1, ..Material::default() }).expect("a row");
        let map = pe_world::BlobRef::of(b"a picture");
        let red = Standard {
            color: [1.0, 0.0, 0.0, 1.0],
            normal_map: map,
            flags: standard_flags::SHARP,
            ..Standard::default()
        };
        s.insert(oid(1), red).expect("a row");
        s.insert(oid(2), Material::default()).expect("a row");
        let mut all = Materials::default();
        let mut of = |link: ObjectId, id| all.of(&s, &Renderer { material: link, ..Renderer::default() }, oid(id));
        let linked = of(oid(1), 2);
        assert_eq!((linked.source, linked.color, linked.blend), (Some(oid(1)), red.color, pe_seams::Blend::Cutout));
        assert_eq!(linked.by, Some(s.node(oid(1)).creator), "who made the material's object");
        assert!(linked.both_sides && linked.sharp && !linked.clamp && !linked.green_down);
        assert_eq!((linked.maps.normal, linked.maps.color), (Some(pe_seams::BlobRef(Hash(map.hash))), None));
        assert!(Arc::ptr_eq(&linked, &of(oid(1), 3)) && Arc::ptr_eq(&linked, &of(ObjectId::NONE, 1)), "one copy");
        // A link to nothing, to an object that is gone, and to one without a material all count as empty.
        for link in [ObjectId::NONE, oid(99), oid(4)] {
            let own = of(link, 2);
            assert_eq!((own.source, own.color), (Some(oid(2)), Standard::default().color), "its own, with no inputs");
            assert_eq!(*of(link, 3), pe_seams::Material::PLAIN);
        }
    }

    /// A material that names a player's shader brings its version, its numbers in the author's order and its images: those on
    /// the object, or the defaults. One the world doesn't have draws as the built-in shader.
    #[test]
    fn a_material_brings_its_shaders_inputs() {
        use pe_world::shader::{ImageShape, ImageUse, Input, Inputs, What};
        let oid = ObjectId::from_u128;
        let input = |name: &str, what| Input { name: name.into(), what, about: String::new() };
        let list = vec![
            input("on", What::Bool { default: vec![true, false] }),
            input("wave", What::F32 { default: vec![0.5, 2.0], color: false, range: None }),
            input("skin", What::Image { read: ImageUse::Color, shape: ImageShape::Flat }),
            input("steps", What::I32 { default: vec![-1], range: None }),
        ];
        let v = Hash([5; 32]);
        let shader =
            pe_world::shader::Shader { helpers: 1, inputs: Inputs::new("W", "", list).unwrap(), text: "x".into() };
        let desc = shader.component(&[7; 32], &v);
        let mut s = SimStore::new(Arc::new(pe_world::components::engine_registry()), 1);
        s.register(desc.clone()).expect("its component");
        (1..=2).for_each(|id| s.create(oid(id)).expect("new"));
        let named = Material { shader: [7; 32], blend: blend::CUTOUT, ..Material::default() };
        s.insert(oid(1), named).expect("a row");
        let shaders: Shaders = [([7; 32], (v, desc.id()))].into();
        let of = |s: &SimStore, shaders: &Shaders| {
            let mut all = Materials { shaders: shaders.clone(), ..Materials::default() };
            (*all.of(s, &Renderer { material: oid(1), ..Renderer::default() }, oid(2))).clone()
        };
        let words = |on: [u32; 2], wave: [f32; 2], steps: i32| {
            [on[0], on[1], wave[0].to_bits(), wave[1].to_bits(), steps as u32]
        };
        let m = of(&s, &shaders);
        let c = m.custom.clone().expect("its shader");
        assert_eq!((c.shader, &c.words[..]), (v, &words([1, 0], [0.5, 2.0], -1)[..]));
        assert_eq!((&c.images[..], c.has_values), (&[None][..], false));
        assert_eq!(
            (m.color, m.blend, m.source),
            (PLAIN.color, pe_seams::Blend::Cutout, Some(oid(1))),
            "grey until then"
        );

        let mut row = desc.new_row();
        let at = |name: &str| desc.fields().iter().find(|f| f.name == name).unwrap().offset as usize;
        row[at("on") + 1] = 1;
        row[at("wave")..at("wave") + 4].copy_from_slice(&9f32.to_le_bytes());
        row[at("skin")..at("skin") + 32].copy_from_slice(&[3; 32]);
        s.insert_raw(desc.id(), oid(1), &row).expect("its inputs");
        s.insert(oid(1), Standard { color: [1.0, 0.0, 0.0, 1.0], ..Standard::default() }).expect("a row");
        let m = of(&s, &shaders);
        let c = m.custom.clone().expect("its shader");
        assert_eq!(&c.words[..], &words([1, 1], [9.0, 2.0], -1)[..]);
        assert_eq!((&c.images[..], c.has_values), (&[Some(pe_seams::BlobRef(Hash([3; 32])))][..], true));
        assert_eq!(m.color, [1.0, 0.0, 0.0, 1.0]);

        let off = pe_world::components::Active::default().listing([desc.id()]).expect("a list");
        s.insert(oid(1), off).expect("switched");
        assert_eq!(
            &of(&s, &shaders).custom.unwrap().words[..],
            &words([1, 0], [0.5, 2.0], -1)[..],
            "off: the defaults"
        );
        let gone = of(&s, &Shaders::new());
        assert_eq!((gone.custom, gone.color), (None, [1.0, 0.0, 0.0, 1.0]));
    }

    /// Another version of a shader is drawn on all that names it, though no row of theirs changed; nothing else is drawn anew.
    #[test]
    fn a_new_version_of_a_shader_is_drawn_anew_where_it_is_used() {
        use pe_world::script::{Author, Kind};
        use pe_world::shader::{Inputs, Shader};
        let oid = ObjectId::from_u128;
        let mut w = World::new(1, pe_world::BlobStore::default());
        for id in 1..=4 {
            w.create(oid(id), None, MemberKey::LOGIC, pe_world::GENESIS).expect("new");
            w.insert(oid(id), Transform::default()).expect("a row");
        }
        w.insert(oid(1), Material { shader: [7; 32], ..Material::default() }).expect("a row");
        w.insert(oid(3), Material::default()).expect("a row");
        for (id, material) in [(2, oid(1)), (4, oid(3))] {
            let mesh = BuiltinMesh::Box.blob();
            w.insert(oid(id), Renderer { mesh, material, ..Renderer::default() }).expect("a row");
        }
        let with = |text: &str| {
            let mut w = w.clone();
            let s = Shader { helpers: 1, inputs: Inputs::new("W", "", vec![]).unwrap(), text: text.into() };
            let source = w.blobs().put(&s.pack());
            let desc = s.component(&[7; 32], &Hash(source.hash));
            w.add_idle_script([7; 32], source, Kind::Shader, &[desc], &[], None, Author::LOGIC).expect("a shader");
            PeWorld::new(w, DomainId(1))
        };
        let (none, one, two) = (PeWorld::new(w.clone(), DomainId(1)), with("1"), with("2"));
        let anew = |from: &PeWorld, to: &PeWorld| to.view_changed(&from.view_mark(None).unwrap()).unwrap().any;
        for (from, to) in [(&none, &one), (&one, &two), (&two, &none)] {
            assert_eq!(anew(from, to), [oid(1), oid(2)]);
        }
        assert!(anew(&one, &one).is_empty());
        let version =
            |w: &PeWorld| w.view_each([oid(2)])[0].drawn.as_ref().unwrap().material.custom.as_ref().map(|c| c.shader);
        assert!(version(&none).is_none() && version(&one).is_some() && version(&one) != version(&two));
    }

    /// (The user, 2026-12-24) A link leads to a material though its object, a group above that, or the material itself is
    /// switched off. What is only found on an object isn't there while it is off: a renderer's own material, and the inputs.
    #[test]
    fn a_link_leads_to_a_material_that_is_switched_off() {
        use pe_world::components::Active;
        let oid = ObjectId::from_u128;
        let red = Standard { color: [1.0, 0.0, 0.0, 1.0], ..Standard::default() };
        let mut s = SimStore::new(Arc::new(pe_world::components::engine_registry()), 1);
        (1..=3).for_each(|id| s.create(oid(id)).expect("new"));
        s.set_parent(oid(1), Some(oid(3)), None).expect("in the group");
        for id in [1, 2] {
            s.insert(oid(id), Material::default()).expect("a row");
            s.insert(oid(id), red).expect("a row");
        }
        let of = |s: &SimStore, link, id| {
            let m = Materials::default().of(s, &Renderer { material: link, ..Renderer::default() }, oid(id));
            (m.source, m.color)
        };
        let without = |c| Active::default().listing([c]).expect("a list");
        let off = Active { on: 0, ..Active::default() };
        for (id, a) in [(1, off), (3, off), (1, without(Material::ID))] {
            let mut s = s.clone();
            s.insert(oid(id), a).expect("switched");
            assert_eq!(of(&s, oid(1), 2), (Some(oid(1)), red.color), "{id}");
        }
        s.insert(oid(1), without(Standard::ID)).expect("switched");
        assert_eq!(of(&s, oid(1), 2), (Some(oid(1)), Standard::default().color), "with no inputs");
        s.insert(oid(2), without(Material::ID)).expect("switched");
        assert_eq!(of(&s, ObjectId::NONE, 2), (None, pe_seams::Material::PLAIN.color));
    }

    /// Every kind of pe-world's `Light` the view names, a spot light with its cone; an unknown kind is not drawn.
    #[test]
    fn the_view_takes_each_light_kind_and_a_spot_lights_cone() {
        let light = |kind, inner_angle, outer_angle| Light {
            kind,
            intensity: 2.0,
            range: 5.0,
            color: [1.0, 0.9, 0.8],
            inner_angle,
            outer_angle,
        };
        let kind = |l: Light| view_light(&l).map(|v| v.kind);
        assert_eq!(kind(light(light_kind::POINT, 0.0, 0.0)), Some(LightKind::Point));
        assert_eq!(kind(light(light_kind::DIRECTIONAL, 0.0, 0.0)), Some(LightKind::Directional));
        let spot = view_light(&light(light_kind::SPOT, 0.3, 0.6)).expect("a spot light is drawn");
        assert_eq!(spot.kind, LightKind::Spot { inner_angle: 0.3, outer_angle: 0.6 });
        assert_eq!((spot.color, spot.intensity, spot.range), ([1.0, 0.9, 0.8], 2.0, 5.0));
        assert_eq!(kind(light(7, 0.0, 0.0)), None);
    }

    /// The view carries a valid, enabled dawn row field for field; a muted row, an invalid one or an unknown generator
    /// sounds nothing.
    #[test]
    fn the_view_takes_an_enabled_valid_sound_and_nothing_else() {
        let row = Sound {
            generator: sound_gen::DAWN_V8,
            flags: sound_flags::ENABLED | sound_flags::SPATIAL,
            seed: 7,
            gain: 0.5,
            radius: 24.0,
            params: [1.0, 2.0, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0],
            ..Sound::default()
        };
        let v = view_sound(&row, || None).expect("a valid enabled row sounds");
        assert_eq!(v.generator, pe_seams::SoundGenerator::DawnV8 { layers: [1.0, 2.0, 0.25] });
        assert_eq!((v.spatial, v.seed, v.gain, v.radius), (true, 7, 0.5, 24.0));
        let ambient = view_sound(&Sound { flags: sound_flags::ENABLED, ..row }, || None).expect("an ambient bed");
        assert!(!ambient.spatial);
        assert!(
            view_sound(&Sound { flags: sound_flags::SPATIAL, ..row }, || None).is_none(),
            "muted: the world's mute"
        );
        assert!(view_sound(&Sound { radius: 0.0, ..row }, || None).is_none(), "an invalid row");
        assert!(view_sound(&Sound { gain: f32::NAN, ..row }, || None).is_none(), "an invalid gain");
        assert!(view_sound(&Sound { generator: 9, ..row }, || None).is_none(), "an unknown generator");
    }

    /// A clip is seen with its file and its place at the view's frame: a lone one from its playback's lengths, a list from
    /// its own, and nothing without either.
    #[test]
    fn the_view_takes_a_clip_s_files_and_its_place() {
        const S: u64 = 1_000_000;
        const BY: MemberKey = MemberKey([5; 32]);
        let song = pe_world::BlobRef::of(b"a song");
        let clip =
            Sound { kind: sound_kind::CLIP, flags: sound_flags::ENABLED, gain: 1.0, radius: 24.0, ..Sound::default() };
        let one = Sound { asset: song, ..clip };
        let p = Playback { position: 30 * S, duration: 200 * S, period: 500 * S, playing: 1, ..Playback::default() };
        let v = view_sound(&one, || sound_clips(&one, &p, None, BY)).expect("it plays");
        let pe_seams::SoundGenerator::Clips(c) = v.generator else { panic!("{v:?}") };
        assert_eq!((c.count, c.files[0].0.0, c.gap_us, c.repeats), (1, song.hash, 300 * S, true));
        assert_eq!((c.at(0), c.at(S)), (Some((0, 30 * S)), Some((0, 31 * S))));
        assert_eq!((c.at(180 * S), c.at(470 * S)), (None, Some((0, 0))), "its pause, and round again");
        let once = sound_clips(&one, &Playback { period: 0, ..p }, None, BY).unwrap();
        assert_eq!((once.at(169 * S), once.at(170 * S), once.at(9_999 * S)), (Some((0, 199 * S)), None, None));
        assert_eq!(sound_clips(&one, &Playback { playing: 0, ..p }, None, BY).unwrap().at(0), None, "paused");

        assert!(view_sound(&clip, || sound_clips(&clip, &p, None, BY)).is_none(), "no file and no list");
        let mut l = Playlist { gap: 60 * S, ..Playlist::default() };
        assert!(sound_clips(&clip, &p, Some(&l), BY).is_none(), "an empty list");
        for k in 0..2 {
            (l.clips[k], l.lengths[k]) = (pe_world::BlobRef::of(&[k as u8]), 100 * S);
        }
        let c = sound_clips(&clip, &p, Some(&l), BY).unwrap();
        assert_eq!((c.count, c.at(0), c.at(71 * S)), (2, Some((0, 30 * S)), None));
        assert_eq!((c.at(131 * S), c.at(290 * S)), (Some((1, S)), Some((0, 0))));
    }
}
