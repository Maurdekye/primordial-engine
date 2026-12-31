//! The published, read-only view of one frame (world-model.md 9.4; pe-api's snapshot port, api.md 9.1).
//!
//! A [`WorldSnapshot`] shares the world's copy-on-write buffers, so taking one costs a reference per column and
//! table, and it gives the same answers for as long as it is held, with one exception: blob bytes come from the
//! machine's shared [`BlobStore`], so `name` and `blob` can go from `None` to `Some` when a blob arrives (never back,
//! and never to different bytes). Positions never come out as plain numbers: a root's place is a [`Pos`], and
//! anything relative is an [`Offset`] from an explicit frame (4.2).

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_core::{EntryRef, Frame, Hash, MemberKey, ObjectId, Offset, Pos};
use pe_sim::{ComponentDesc, ComponentId, FieldKind, SimStore, Transform, WorldTransform};

use crate::apply::Draft;
use crate::components::{BlobRef, Name};
use crate::edit::Transaction;
use crate::world::{BlobStore, Claim, World};
use pe_seams::Version;

/// One object as WorldApi's `query` reports it, without its component values.
#[derive(Clone, Debug, PartialEq)]
pub struct ObjectInfo {
    pub id: ObjectId,
    /// The `Name` text, if the object has one and this machine has its blob; invalid UTF-8 is replaced.
    pub name: Option<String>,
    pub parent: Option<ObjectId>,
    /// The object version (7.3): the last edit that changed anything about it.
    pub version: Version,
    pub creator: MemberKey,
    /// The member whose hand holds it (7.2).
    pub held_by: Option<MemberKey>,
    /// The owner of the nearest `Protection` at or above it (7.8).
    pub protected_by: Option<MemberKey>,
    /// Its component types, in component-id order, without the internal `Node`. Instances after the first will be
    /// `Type#n` (3.1); M1's engine components have only instance 0.
    pub types: Vec<String>,
}

/// One field value, decoded through the registry.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    U(u64),
    I(i64),
    F(f64),
    Bool(bool),
    Object(Option<ObjectId>),
    Blob(Option<BlobRef>),
    SimBlob(Option<BlobRef>),
    Pos(Pos),
    /// A relative position: a child's `Transform.pos`, in its frame's space.
    Offset(Offset),
    Member(MemberKey),
    Entry(EntryRef),
    Hash(Hash),
    /// A field of more than one element.
    List(Vec<Value>),
}

/// A published frame of one world.
#[derive(Clone, Debug)]
pub struct WorldSnapshot {
    pub(crate) store: SimStore,
    pub(crate) claims: Arc<BTreeMap<ObjectId, Claim>>,
    pub(crate) blobs: BlobStore,
    pub(crate) final_frame: Frame,
    /// The whole world at this frame, for dry runs: tables the read calls do not publish (members, tombstones, the
    /// rate, the depth limit) decide outcomes too. Copy-on-write, so holding it costs references.
    pub(crate) world: World,
}

impl WorldSnapshot {
    /// How many steps there are in a second.
    pub fn rate(&self) -> pe_seams::SimRate {
        self.world.rate()
    }

    /// The domain's steps so far, those of earlier sessions too ([`World::steps`]).
    pub fn steps(&self) -> u64 {
        self.world.steps()
    }

    /// The cells that are here, each with everything smaller in it if so said: none in a world that is here whole, nor of the
    /// largest ones, which are here everywhere. Of what is empty far around only what lies near somebody ([`World::known_cells`]).
    pub fn cells_here(&self) -> impl Iterator<Item = (pe_core::coords::CellKey, bool)> + '_ {
        self.world.known_cells(true).into_iter().map(|(c, k)| (c, k.within))
    }

    /// The things that lie in these cells, and with `true` in all smaller ones in them ([`World::things_in`]).
    pub fn things_in(&self, cells: &[(pe_core::coords::CellKey, bool)]) -> std::collections::BTreeSet<ObjectId> {
        self.world.things_in(cells)
    }

    /// Whether all of the world is here ([`crate::here`]), and not a part of it.
    pub fn is_whole(&self) -> bool {
        self.world.here().is_all()
    }

    /// Since when the whole domain is here though somebody else may know better of most of it ([`World::holds_all`]).
    pub fn holds_all(&self) -> Option<Frame> {
        self.world.holds_all()
    }

    /// Whether everybody has all of the domain, this machine now too. In a domain with a range nobody can say how much there is of
    /// anything, not even whoever has every place: what is far from them may be old. Whatever counts, lists or deletes "all" of
    /// something asks this, and not [`Self::is_part`], which is only about a whole world that is still arriving.
    pub fn has_everything(&self) -> bool {
        self.is_whole() && !self.world.has_ranges()
    }

    /// [`World::made_by`] at this frame: of what is here.
    pub fn made_by(&self, maker: pe_core::MemberKey) -> crate::cleared::MadeBy {
        self.world.made_by(maker)
    }

    /// Up to which step everything `maker` made is gone, if an admin has cleared it ([`crate::Input::Clear`]).
    pub fn cleared(&self, maker: &pe_core::MemberKey) -> Option<u64> {
        self.world.cleared().get(maker).copied()
    }

    /// [`World::trace_of`].
    pub fn trace_of(&self, x: ObjectId) -> Option<crate::happened::Trace> {
        self.world.trace_of(x)
    }

    /// Whether a cell is here, and nothing in it only a guess (3.5a).
    pub fn has_cell(&self, cell: &pe_core::coords::CellKey) -> bool {
        self.world.here().has(cell) && !self.world.open().cells.contains_key(cell)
    }

    /// Whether a cell is here, right or not, and also where something in it is a guess. The largest ones always are, though nothing says since
    /// when ([`Self::cell_since`]).
    pub fn holds_cell(&self, cell: &pe_core::coords::CellKey) -> bool {
        self.world.here().has(cell)
    }

    /// What a statement says of `cell` by itself, as it is here ([`pe_seams::Part::asked`]).
    pub fn hash_alone(&self, cell: &pe_core::coords::CellKey) -> pe_core::Hash {
        self.world.cells_now().hash_alone(cell)
    }

    /// The cells and cubes there are, for as many questions as there are ([`World::cells_now`]).
    pub fn cells_now(&self) -> crate::walk::CellsNow<'_> {
        self.world.cells_now()
    }

    /// Whether nothing here lies in `cube` on any smaller level.
    pub fn nothing_smaller(&self, cube: &pe_core::coords::CellKey) -> bool {
        self.world.cells_now().nothing_smaller(cube)
    }

    /// [`World::edits_in`].
    pub fn edits_in(&self, cell: &pe_core::coords::CellKey, from: Frame) -> usize {
        self.world.edits_in(cell, from)
    }

    /// Since when a cell that is here was right, whether it still is or not.
    pub fn cell_since(&self, cell: &pe_core::coords::CellKey) -> Option<Frame> {
        match self.world.here().known(cell)?.state {
            crate::here::CellState::Whole { since } | crate::here::CellState::Started { since } => Some(since),
            crate::here::CellState::Coming => None,
        }
    }

    /// Whether what is here of a cell may differ from how it really is ([`World::is_old`]).
    pub fn is_old(&self, cell: &pe_core::coords::CellKey) -> bool {
        self.world.is_old(cell)
    }

    /// The same for a thing ([`World::is_old_thing`]).
    pub fn is_old_thing(&self, x: ObjectId) -> bool {
        self.world.is_old_thing(x)
    }

    /// As of which frame all of the domain is right here ([`World::is_all_right_as_of`]).
    pub fn is_all_right_as_of(&self) -> Frame {
        self.world.is_all_right_as_of()
    }

    /// Up to which frame a cell is right here ([`World::right_up_to`]).
    pub fn right_up_to(&self, cell: &pe_core::coords::CellKey) -> Frame {
        self.world.right_up_to(cell)
    }

    /// Whether a thing isn't where it is here any more, and nobody has said where it is ([`World::is_astray`]).
    pub fn is_astray(&self, x: ObjectId) -> bool {
        self.world.is_astray(x)
    }

    /// The old places that a guess here rests on, each with the frame up to which it has to be right ([`World::wants_newest`]).
    pub fn wants_newest(&self) -> &std::collections::BTreeMap<pe_core::coords::CellKey, pe_core::Frame> {
        self.world.wants_newest()
    }

    /// The places that aren't as somebody's "the same" had them, each with the frame as of which that was said ([`World::not_as_said`]).
    pub fn not_as_said(&self) -> impl Iterator<Item = (pe_core::coords::CellKey, pe_core::Frame)> + '_ {
        self.world.not_as_said().iter().map(|(c, n)| (*c, n.at))
    }

    /// Up to where all that each of the others had is in ([`World::words`]).
    pub fn words(&self) -> &std::collections::BTreeMap<pe_core::MemberKey, pe_core::Frame> {
        self.world.words()
    }

    /// The cells of a range that hold anything here. It costs those, whatever else there is.
    pub fn held_in(&self, range: &pe_seams::presence::Range) -> Vec<pe_core::coords::CellKey> {
        self.world.cells_that_hold(&|c| range.meets(c), &|c| range.holds(c)).into_iter().map(|(c, _)| c).collect()
    }

    /// The places that `me` is in, of which only somebody whom nobody hears could say how they are, and who of `heard` is there as well: each with the frame since when both are.
    /// It costs what the places hold that `me` is in.
    pub fn shared_unheard(
        &self,
        me: &pe_core::MemberKey,
        heard: &[pe_core::MemberKey],
    ) -> Vec<(pe_core::coords::CellKey, pe_core::MemberKey, pe_core::Frame)> {
        let there = self.world.presences();
        let Some(range) = there.range(me).filter(|_| self.world.holds_all().is_some()) else { return Vec::new() };
        let mut out = Vec::new();
        for c in self.held_in(range).into_iter().filter(|c| self.world.is_unheard(c)) {
            let both = |m: &pe_core::MemberKey| Some((c, *m, there.present(me, &c)?.max(there.present(m, &c)?)));
            out.extend(heard.iter().filter(|m| *m != me).filter_map(both));
        }
        out
    }

    /// What lies in each of these cells, hashed ([`World::hash_of_each`]).
    pub fn hash_of_each(
        &self,
        cells: &std::collections::BTreeSet<pe_core::coords::CellKey>,
    ) -> std::collections::BTreeMap<pe_core::coords::CellKey, pe_core::Hash> {
        self.world.hash_of_each(cells)
    }

    /// How a cell began that had no real state, if nobody has that yet ([`World::began`]).
    pub fn began(&self, cell: &pe_core::coords::CellKey) -> Option<crate::presence::Began> {
        self.world.began(cell)
    }

    /// Since when a cell was used without its real state, whether somebody has that by now or not ([`World::used_since`]).
    pub fn used_since(&self, cell: &pe_core::coords::CellKey) -> Option<pe_core::Frame> {
        self.world.used_since(cell)
    }

    /// Whether this copy, which this machine has, counts as the real state of a cell ([`World::counts_as_real`]). One that the cell began
    /// from doesn't: nobody has to be told.
    pub fn counts_as_real(
        &self,
        cell: &pe_core::coords::CellKey,
        copy: &crate::presence::Copied,
    ) -> crate::presence::Counts {
        self.world.counts_as_real(cell, copy, false)
    }

    /// The cells that were used without their real state and of which somebody has it by now ([`World::real_states`]).
    pub fn real_states(&self) -> impl Iterator<Item = (&pe_core::coords::CellKey, &crate::presence::Real)> {
        self.world.real_states()
    }

    /// Those of the entries after a frame, up to another, each with since when it is used ([`World::started_in`]).
    pub fn started_in(&self, time: (Frame, Frame)) -> Vec<(pe_core::coords::CellKey, Frame)> {
        self.world.started_in(time)
    }

    /// The cells that began so after a frame, up to another ([`World::begun_in`]).
    pub fn begun_in(&self, time: (Frame, Frame)) -> Vec<pe_core::coords::CellKey> {
        self.world.begun_in(time)
    }

    /// Who is present where at this frame (3.5b); `None` in a domain that is there whole for everybody. It costs references.
    pub fn ranges(&self) -> Option<pe_seams::presence::Presences> {
        let all = &self.world.present.at;
        (all.reach() != pe_seams::presence::Reach::Everything).then(|| all.clone())
    }

    /// What of the world is here at this frame (3.5a).
    pub fn here(&self) -> &crate::here::Here {
        self.world.here()
    }

    /// What everybody said of settling ([`World::stands`]).
    pub fn stands(&self) -> &std::collections::BTreeMap<pe_core::MemberKey, crate::stands::Said> {
        self.world.stands()
    }

    /// [`World::anew`].
    pub fn anew(&self) -> Option<&crate::stands::Anew> {
        self.world.anew()
    }

    /// [`World::puts_as_here`].
    pub fn puts_as_here(&self, all: &[(ObjectId, bool)]) -> (Vec<ObjectId>, Option<crate::edit::Transaction>) {
        self.world.puts_as_here(all)
    }

    /// [`World::hangs_from`].
    pub fn hangs_from(&self, by: &pe_core::MemberKey, who: &pe_core::MemberKey) -> Option<Frame> {
        self.world.hangs_from(by, who)
    }

    /// [`World::lacks_of`].
    pub fn lacks_of(&self, me: &pe_core::MemberKey) -> Vec<pe_seams::statement::Lack> {
        self.world.lacks_of(me)
    }

    /// Whether `who`, a member, has said nowhere yet that they are there, and since when they have been a member then.
    pub fn joins_since(&self, who: &pe_core::MemberKey) -> Option<Frame> {
        self.world.is_long_in_joining(who, Frame(u64::MAX)).then(|| self.world.came(who))
    }

    /// Whether `id` is here, gone, or neither for all this machine knows.
    pub fn find(&self, id: ObjectId) -> crate::here::Found {
        self.world.find(id)
    }

    /// Whether all there is below `x` comes along with it, so that whoever has `x` has it all ([`crate::together`]). It may lie in
    /// other cells: a crate on a car does. Unlike [`World::children_whole`], the same where the whole world is here.
    pub fn goes_along(&self, x: ObjectId) -> bool {
        self.world.brings_all_below(x)
    }

    /// Whether `x` comes by itself, and not along with something it hangs on ([`crate::together`]): it stays where it is when that
    /// is deleted (7.5a).
    pub fn comes_by_itself(&self, x: ObjectId) -> bool {
        self.world.unit_of(x) == x
    }

    /// What of it is a guess.
    pub fn open(&self) -> &crate::open::Open {
        self.world.open()
    }

    /// Since when `reader` is told that `id` isn't found ([`World::not_found`]).
    pub fn not_found(&self, reader: ObjectId, id: ObjectId) -> Option<Frame> {
        self.world.not_found(reader, id)
    }

    /// What was signed lately as not found ([`World::signed_answers`]).
    pub fn signed_answers(&self) -> &std::collections::BTreeSet<crate::sought::Answer> {
        self.world.signed_answers()
    }

    /// The cells that began so ([`World::starts`]).
    pub fn starts(&self) -> impl Iterator<Item = (pe_core::coords::CellKey, [u32; 3])> + '_ {
        self.world.starts()
    }

    /// Where every object belongs, for any thread ([`World::places_aside`]). It costs what differs from the newest state, or the
    /// whole world as long as nobody has worked it out for that.
    pub fn places(&self) -> crate::places::Places {
        self.world.places_aside()
    }

    /// The newest arrival of each member (8.2a).
    pub fn arrivals(&self) -> &crate::arrive::Arrivals {
        self.world.arrivals()
    }

    /// [`World::comes_in_at`] at this frame.
    pub fn comes_in_at(&self, member: pe_core::MemberKey) -> Option<pe_core::Pos> {
        self.world.comes_in_at(member)
    }

    /// Whether players have bodies here.
    pub fn has_bodies(&self) -> bool {
        self.store.registry().get(crate::components::ids::PLAYER).is_some()
    }

    /// Where a member who arrives now stands ([`World::join_spawn`]); in a part of a world by what is here.
    pub fn join_spawn(&self) -> pe_seams::Pos {
        self.world.join_spawn()
    }

    /// [`World::says_of_arriving`] at this frame.
    pub fn says_of_arriving(&self, who: pe_core::MemberKey) -> String {
        self.world.says_of_arriving(who)
    }

    /// [`World::may_come_in_at`] at this frame.
    pub fn may_come_in_at(&self, who: &pe_core::MemberKey, place: pe_seams::Pos) -> bool {
        self.world.may_come_in_at(who, place)
    }

    /// The modules table's current rows at this frame (6.6): each script's active version.
    pub fn modules(&self) -> &BTreeMap<crate::script::AssetId, crate::script::ModuleRow> {
        self.world.modules()
    }

    /// [`World::shared_modules`] at this frame.
    pub fn shared_modules(&self) -> impl Iterator<Item = (&crate::script::AssetId, &crate::script::ModuleRow)> {
        self.world.shared_modules()
    }

    /// The pending script commits at this frame (logic.md 6.2a), voided ones kept as their record: what a machine's
    /// build thread builds and attests (@vdw-physics).
    pub fn pending(&self) -> &BTreeMap<crate::script::AssetId, crate::script::PendingCommit> {
        self.world.pending()
    }

    /// The scripts with data and no running version at this frame ([`World::idle_scripts`]).
    pub fn idle_scripts(&self) -> &BTreeMap<crate::script::AssetId, crate::script::IdleScript> {
        self.world.idle_scripts()
    }

    /// The commits that took effect in their own entry since the last step, with what each one's re-key did: after a dry run,
    /// its own.
    pub fn just_committed(&self) -> &[(crate::script::AssetId, Version, Option<crate::script::RekeyReport>)] {
        &self.world.local_commits
    }

    /// Whether the world has script `a` in any state: running, waiting, idle, or the record of a voided commit.
    pub fn has_script(&self, a: &crate::script::AssetId) -> bool {
        self.world.listed(a)
    }

    /// Whether a commit may name script `a`: one the world has, or a removed one, which comes back under its own id (7.9a).
    pub fn knows_script(&self, a: &crate::script::AssetId) -> bool {
        self.world.knows(a)
    }

    /// [`World::steps_before`].
    pub fn steps_before(&self) -> u64 {
        self.world.steps_before()
    }

    /// What a copy of `x` takes, in the order in which `Op::Copy` numbers the copies, `most` of them at the most; its `size` is how
    /// many they are, and its `of` their mark ([`World::copied_with`], [`crate::edit::copied_mark`]).
    pub fn copied_with(&self, x: ObjectId, most: usize) -> Vec<ObjectId> {
        self.world.copied_with(x, most)
    }

    /// What removing script `a` would do now if `who` asked for it ([`World::removal`]).
    pub fn removal(&self, a: &crate::script::AssetId, who: pe_core::MemberKey) -> Option<crate::removal::Removal> {
        self.world.removal(a, who)
    }

    /// [`World::script_fits`] at this frame.
    pub fn script_fits(&self, a: Option<&crate::script::AssetId>) -> bool {
        self.world.script_fits(a)
    }

    /// What the edit path would give `tx` from `draft` at this snapshot, changing nothing (7.6; api.md 9.2 step 3).
    /// See [`World::dry_run_draft`] for what in the outcome is provisional. `frame` is the frame the entry would be
    /// applied at, which is never before this snapshot's [`WorldSnapshot::frame`]; it only dates the tombstones a
    /// delete would leave (@chunks-reviewer's Low 2).
    pub fn dry_run(&self, frame: Frame, draft: &Draft, tx: &Transaction) -> pe_seams::Outcome {
        self.world.dry_run_draft(frame, draft, tx)
    }

    /// [`WorldSnapshot::dry_run`], with the world after the draft as a snapshot (this one's final frame), so a
    /// caller reads created objects' versions with [`WorldSnapshot::info`], from pe-world's own rules (api-eng). Those versions name the draft's stand-in entry id, so they are provisional; for a refused
    /// draft the snapshot equals this one.
    pub fn dry_run_state(
        &self,
        frame: Frame,
        draft: &Draft,
        tx: &Transaction,
    ) -> (pe_seams::Outcome, Arc<WorldSnapshot>) {
        let (outcome, w) = self.world.dry_run_draft_state(frame, draft, tx);
        (outcome, w.snapshot(self.final_frame))
    }

    pub fn frame(&self) -> Frame {
        self.store.frame()
    }

    /// The newest final frame known when this was published.
    pub fn final_frame(&self) -> Frame {
        self.final_frame
    }

    /// The store at this frame, with [`World::per_player_view`] and the script row checks of the same state: what this
    /// machine's local scripts run over (logic.md 7.5).
    pub fn store(&self) -> &SimStore {
        &self.store
    }

    /// [`World::drawn_from`] at this frame.
    pub fn drawn_from(&self) -> Option<u32> {
        self.world.drawn_from()
    }

    /// [`World::top_cubes`] at this frame.
    pub fn top_cubes(&self) -> std::collections::BTreeSet<pe_core::coords::CellKey> {
        self.world.top_cubes()
    }

    /// [`World::has_ranges`] at this frame.
    pub fn has_ranges(&self) -> bool {
        self.world.has_ranges()
    }

    /// [`World::limits_by_cell`] at this frame.
    pub fn limits_by_cell(&self) -> bool {
        self.world.limits_by_cell()
    }

    /// [`World::is_part`] at this frame.
    pub fn is_part(&self) -> bool {
        self.world.is_part()
    }

    /// [`World::body_of`] at this frame.
    pub fn body_of(&self, member: pe_core::MemberKey) -> Option<ObjectId> {
        self.world.body_of(member)
    }

    /// `member`'s body of the visit that began when they were let in at `since`: the one of their newest arrival. One that is left of an earlier visit, in a
    /// place that nobody has been in since, isn't theirs any more, and goes as soon as its place goes on. Nor is any while they are here only from that
    /// earlier visit ([`Self::is_from_before`]).
    pub fn body_of_this_visit(&self, member: pe_core::MemberKey, since: pe_core::Frame) -> Option<ObjectId> {
        if self.is_from_before(member, since) {
            return None;
        }
        self.world.arrivals().get(&member).map(|a| a.body).filter(|b| self.store.exists(*b))
    }

    /// Whether `member`, who was let in at `since`, is here from an earlier visit still: this world hasn't had the end of that one yet. It comes, since nobody is let in
    /// who is in, but it may take long: nobody may have all that they did just before.
    pub fn is_from_before(&self, member: pe_core::MemberKey, since: pe_core::Frame) -> bool {
        self.member_since(member).is_some_and(|f| f < since)
    }

    /// The frame at which `member` became one, if they are.
    pub fn member_since(&self, member: pe_core::MemberKey) -> Option<pe_core::Frame> {
        self.world.gov.members().get(&member).map(|m| m.since)
    }

    /// Whether object `id` is switched off, itself or by something above it ([`crate::switch`]).
    pub fn off(&self, id: ObjectId) -> bool {
        crate::switch::off_in(&self.store, id)
    }

    pub fn per_player_view(&self) -> Option<crate::per_player::PerPlayerView> {
        self.world.per_player_view()
    }

    pub fn script_row_checker(&self) -> impl Fn(pe_sim::ComponentId, ObjectId, &[u8]) -> Result<(), String> + use<> {
        self.world.script_row_checker()
    }

    /// The per-player tables at this frame (logic.md 7.4): the field modes, and each member's published values.
    pub fn per_player(&self) -> &crate::per_player::Tables {
        self.world.per_player()
    }

    /// [`WorldSnapshot::per_player`], to keep without the rest of the snapshot.
    pub fn per_player_shared(&self) -> &Arc<crate::per_player::Tables> {
        &self.world.per_player
    }

    /// [`WorldSnapshot::idle_scripts`], to keep: the same one means that none came, went or changed.
    pub fn idle_shared(&self) -> &Arc<BTreeMap<crate::script::AssetId, crate::script::IdleScript>> {
        &self.world.idle
    }

    pub fn exists(&self, id: ObjectId) -> bool {
        self.store.exists(id)
    }

    /// Root objects, in id order.
    pub fn roots(&self) -> Vec<ObjectId> {
        self.store.roots().collect()
    }

    /// Every object, in id order (the order paging follows).
    pub fn all(&self) -> Vec<ObjectId> {
        // In a part: what is here, for whoever lists or draws it.
        self.store.objects().collect()
    }

    /// A mark of which direct children `id` has, for [`crate::edit::Precondition::Children`]; 0 for none. It costs a lookup,
    /// however many there are.
    pub fn children_mark(&self, id: ObjectId) -> u128 {
        self.store.children_mark(id)
    }

    /// What a deleted object hung under when it was deleted, while this frame still remembers it.
    pub fn deleted_from(&self, id: ObjectId) -> Option<ObjectId> {
        self.world.tombstones.get(&id)?.parent
    }

    /// Children in their order. Empty for an unknown object.
    pub fn children(&self, id: ObjectId) -> Vec<ObjectId> {
        if !self.store.exists(id) {
            return Vec::new();
        }
        self.store.children(id).collect()
    }

    pub fn parent(&self, id: ObjectId) -> Option<ObjectId> {
        self.store.parent(id)
    }

    /// The component descriptions: the schema WorldApi publishes (3.2).
    pub fn schema(&self) -> impl Iterator<Item = &ComponentDesc> {
        self.store.registry().iter()
    }

    /// The first registered component named `name`. A name need not single out one component: the registry keeps
    /// every script version's components, each version has its own `pe.tag`, and two scripts can declare the same
    /// name. Name script components by id ([`Self::component_desc`], [`Self::components_on`], [`Self::fields_of`]).
    pub fn component(&self, name: &str) -> Option<&ComponentDesc> {
        self.store.registry().iter().find(|d| d.name() == name)
    }

    /// A component's description by id, `None` if it isn't registered.
    pub fn component_desc(&self, c: ComponentId) -> Option<&ComponentDesc> {
        use crate::components::ids::{ACCESS, SIM_RANGE};
        static RANGE: std::sync::LazyLock<ComponentDesc> =
            std::sync::LazyLock::new(<crate::components::SimRange as pe_sim::Component>::desc);
        let known = self.store.registry();
        // An edit registers it where the domain has settings ([`crate::components::SimRange`]).
        let range = || (c == SIM_RANGE && known.get(ACCESS).is_some()).then(|| &*RANGE);
        known.get(c).or_else(range)
    }

    /// The rows that can name a blob, kept to find later which of them differ ([`WorldSnapshot::blob_rows_changed`]).
    pub fn blob_rows(&self) -> pe_sim::KeptRows {
        self.store.keep_rows(&self.blobless())
    }

    /// The objects with a row that can name a blob and isn't as `was` has it, those that went among them, in id order:
    /// all that have such a row, for the rows of no state (the default). It costs what differs between the two states,
    /// whatever led from one to the other.
    pub fn blob_rows_changed(&self, was: &pe_sim::KeptRows) -> Vec<ObjectId> {
        self.store.changed_since(was, &self.blobless())
    }

    /// The components no field of which names a blob.
    fn blobless(&self) -> Vec<ComponentId> {
        let names =
            |d: &ComponentDesc| d.fields().iter().any(|f| matches!(f.kind, FieldKind::BlobRef | FieldKind::SimBlobRef));
        self.store.registry().iter().filter(|d| !names(d)).map(|d| d.id()).collect()
    }

    /// The components with a row on the object, in the order of [`ObjectInfo::types`] (registry order) and without
    /// the internal `Node`; empty if the object doesn't exist (@api-eng).
    pub fn components_on(&self, id: ObjectId) -> Vec<ComponentId> {
        if !self.store.exists(id) {
            return Vec::new();
        }
        self.store
            .registry()
            .iter()
            .map(|d| d.id())
            .filter(|&c| c != ComponentId::NODE && self.store.get_raw(c, id).is_some())
            .collect()
    }

    /// A blob's bytes, if this machine has them.
    pub fn blob(&self, r: &BlobRef) -> Option<Arc<[u8]>> {
        self.blobs.get(r)
    }

    /// The machine's blob store, which every world and snapshot on the machine shares: pe-app's `put_blobs` puts a
    /// change's blobs into it before the change is queued (api.md 9.2; app.md 3.1).
    pub fn blob_store(&self) -> &BlobStore {
        &self.blobs
    }

    /// The governance member list (5.4) with each member's permission bits ([`crate::perm`]), in key order: what
    /// the edit path checks at this frame. Roles are not stored, only their bits.
    pub fn members(&self) -> impl Iterator<Item = (pe_core::MemberKey, u32)> + '_ {
        self.world.members.iter().map(|(k, p)| (*k, *p))
    }

    /// What admins said of joining another history with this one ([`crate::World::agreed`]).
    pub fn agreed(&self, whose: &crate::agreed::Whose) -> Option<&crate::agreed::Agreed> {
        self.world.agreed(whose)
    }

    /// The agreed table of roles at this frame (pe-seams table.rs): each player's role, the matrix, and what an admin chose.
    pub fn gov(&self) -> &pe_seams::GovTable {
        &self.world.gov
    }

    /// [`World::member_list`] at this frame: after a frame's end, nobody has joined or left.
    pub fn member_list(&self) -> crate::MemberList {
        self.world.member_list()
    }

    /// Who may join by address at this frame (M2, [`crate::components::Access`]).
    pub fn visibility(&self) -> crate::components::Visibility {
        self.world.visibility()
    }

    /// Whether the domain may be browsed without joining at this frame (Q6, [`crate::components::Access`]).
    pub fn browsable(&self) -> bool {
        self.world.browsable()
    }

    /// Who may join or browse the domain at this frame ([`crate::components::Access`]).
    pub fn who(&self) -> crate::components::Who {
        self.world.who()
    }

    /// The object that holds the domain's scripts back at this frame, if it was opened without them
    /// ([`crate::components::ScriptsHeld`]).
    pub fn scripts_held(&self) -> Option<ObjectId> {
        self.world.scripts_held()
    }

    /// The invited list at this frame (the Private item, [`crate::components::Invited`]), in the order keys were added.
    pub fn invited(&self) -> Vec<pe_core::MemberKey> {
        self.world.invited()
    }

    /// Those of them whom an admin invited by name ([`crate::World::invited_by_name`]).
    pub fn invited_by_name(&self) -> Vec<pe_core::MemberKey> {
        self.world.invited_by_name()
    }

    /// Whether the domain is Private, and its invited list ([`crate::World::home_access`]).
    pub fn home_access(&self) -> crate::preset::HomeAccess {
        self.world.home_access()
    }

    /// Every player here with its name, empty without one ([`crate::World::player_names`]).
    pub fn player_names(&self) -> Vec<(pe_core::MemberKey, &str)> {
        self.world.player_names()
    }

    /// The name of the player whose body is `body`, if it has given one ([`crate::World::player_name`]).
    pub fn player_name(&self, body: ObjectId) -> Option<&str> {
        self.world.player_name(body)
    }

    /// [`crate::World::acts_in`].
    pub fn acts_in(
        &self,
        class: pe_seams::Class,
        payload: &[u8],
    ) -> Option<std::collections::BTreeSet<pe_core::coords::CellKey>> {
        self.world.acts_in(class, payload)
    }

    /// [`crate::World::edit_acts_in`].
    pub fn edit_acts_in(
        &self,
        draft: &crate::apply::Draft,
        payload: &[u8],
    ) -> Option<std::collections::BTreeSet<pe_core::coords::CellKey>> {
        self.world.edit_acts_in(draft, payload)
    }

    /// How far joins and browsing reach at this frame (the network access level, [`crate::components::Access`]).
    pub fn reach(&self) -> crate::components::Reach {
        self.world.reach()
    }

    /// A member's permission bits, or `None` if `who` is not a member.
    pub fn perms(&self, who: pe_core::MemberKey) -> Option<u32> {
        self.world.members.get(&who).copied()
    }

    /// Whether `who` holds every bit of `perms` at this frame, as an edit of theirs is judged (an admin holds all).
    pub fn permits(&self, who: pe_core::MemberKey, perms: u32) -> bool {
        self.world.permits(who, perms)
    }

    /// Whether `who` may change, remove or start script `a` at this frame (7.8a): with the right to scripts, their own, or
    /// anyone's with the right to change what others made.
    pub fn may_change_script(&self, a: &crate::script::AssetId, who: pe_core::MemberKey) -> bool {
        let theirs = || match self.world.author_of(a) {
            Some(by) => by.key == who,
            None => self.pending().get(a).is_none_or(|p| p.by.key == who),
        };
        self.permits(who, crate::perm::EDIT | crate::perm::SCRIPT)
            && (self.permits(who, crate::perm::OTHERS) || theirs())
    }

    /// The components' layouts at this frame (content's rows read through them, crate::content).
    pub fn registry(&self) -> &pe_sim::Registry {
        self.store.registry()
    }

    pub fn name(&self, id: ObjectId) -> Option<String> {
        let n = self.store.get::<Name>(id)?;
        let bytes = self.blobs.get(&n.text)?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn info(&self, id: ObjectId) -> Option<ObjectInfo> {
        if !self.store.exists(id) {
            return None;
        }
        let n = self.store.node(id);
        let types = self
            .components_on(id)
            .into_iter()
            .filter_map(|c| self.component_desc(c).map(|d| d.name().to_string()))
            .collect();
        Some(ObjectInfo {
            id,
            name: self.name(id),
            parent: self.store.parent(id),
            version: Version { entry: EntryRef(Hash(n.version_entry)), op: n.version_op },
            creator: n.creator,
            held_by: self.claims.get(&id).map(|c| c.member),
            protected_by: self.protected_by(id),
            types,
        })
    }

    /// The claim on an object, if one of its holders' hands holds it.
    pub fn claim(&self, id: ObjectId) -> Option<Claim> {
        self.claims.get(&id).copied()
    }

    /// The objects `hand` holds at `now`: those whose unexpired claim names it (7.2), in id order.
    /// What `owner`'s hands hold at `now`, either hand (My Domain's "Keep", pe-app), sorted.
    pub fn held_by_member(&self, owner: MemberKey, now: Frame) -> Vec<ObjectId> {
        let hands: Vec<ObjectId> =
            // In a part: what of theirs is here, for a display.
            self.store.iter::<crate::components::Hand>().filter(|(_, h)| h.owner == owner).map(|(id, _)| id).collect();
        let mut held: Vec<ObjectId> = hands.iter().flat_map(|&h| self.held_by_hand(h, now)).collect();
        held.sort();
        held.dedup();
        held
    }

    pub fn held_by_hand(&self, hand: ObjectId, now: Frame) -> Vec<ObjectId> {
        // In a part: what of theirs is here, for a display.
        self.claims.iter().filter(|(_, c)| c.hand == hand && c.until > now).map(|(&o, _)| o).collect()
    }

    /// [`World::pick_grab`] in this snapshot: the object a close of `author`'s `hand` would grab, with the hand's
    /// target at `target` in a `Grab` stamped `now`.
    pub fn pick_grab(&self, now: Frame, author: MemberKey, hand: ObjectId, target: Pos) -> Option<ObjectId> {
        self.world.pick_grab(now, author, hand, target)
    }

    /// The owner of the nearest `Protection` at or above `id`. Iterative and bounded (3.3).
    pub fn protected_by(&self, id: ObjectId) -> Option<MemberKey> {
        crate::apply::protector(&self.store, id)
    }

    /// One component's fields, by name, decoded through the registry, without padding fields. `None` if the object
    /// has no such row, or for `Node` (the hierarchy is read through [`WorldSnapshot::info`] and
    /// [`WorldSnapshot::children`]).
    ///
    /// `Transform` is special: its `chunk` and `pos` come out as one `pos` field, a [`Value::Pos`] for an object
    /// without a frame and a [`Value::Offset`] in its frame's space otherwise, so no position is ever three numbers.
    pub fn fields(&self, id: ObjectId, component: &str) -> Option<Vec<(String, Value)>> {
        self.fields_of(id, self.component(component)?.id())
    }

    /// [`Self::fields`] by component id, for a component whose name doesn't single it out (a script's, after a
    /// second version or beside another script's of the same name; @api-eng). `None` for `Node`, an
    /// unregistered id, or an object without the row.
    pub fn fields_of(&self, id: ObjectId, component: ComponentId) -> Option<Vec<(String, Value)>> {
        let desc = self.component_desc(component)?;
        if desc.id() == ComponentId::NODE {
            return None;
        }
        if desc.id() == ComponentId::TRANSFORM {
            let t = self.store.get::<Transform>(id)?;
            let pos = if self.store.frame_of(id).is_some() {
                Value::Offset(Offset(t.pos))
            } else {
                Value::Pos(t.root_pos()?)
            };
            return Some(vec![
                ("pos".into(), pos),
                ("rot".into(), Value::List(t.rot.iter().map(|&v| Value::F(v as f64)).collect())),
                ("scale".into(), Value::List(t.scale.iter().map(|&v| Value::F(v as f64)).collect())),
            ]);
        }
        let row = self.store.get_raw(desc.id(), id)?;
        Some(decode_row(desc, row))
    }

    /// An object's row of a component as the store holds it, for comparing it with one an edit would write.
    pub fn raw_row(&self, id: ObjectId, component: ComponentId) -> Option<&[u8]> {
        self.store.get_raw(component, id)
    }

    /// A field's per-player mode on an object, its own or its component's (logic.md 7.4); `None`: everyone shares it.
    pub fn field_mode(&self, id: ObjectId, component: ComponentId, field: u16) -> Option<crate::per_player::ModeRow> {
        self.world.per_player().mode_of(id, component, field)
    }

    /// A row's instance tag (world-model.md 7.6), which a `RemoveRow` names; `None` if the object has no such row.
    pub fn row_tag(&self, id: ObjectId, component: &str) -> Option<u128> {
        let desc = self.component(component)?;
        self.store.row_version(desc.id(), id).map(|v| v.tag())
    }

    /// A row's instance tag by component id, for a component whose name doesn't single it out (every script's tag is
    /// named `pe.tag`; @api-eng); `None` if the object has no such row.
    pub fn row_tag_of(&self, id: ObjectId, component: ComponentId) -> Option<u128> {
        self.store.row_version(component, id).map(|v| v.tag())
    }

    /// A row's edit version, the one a `Version` precondition compares (world-model.md 7.6): [`crate::GENESIS`] (all
    /// zero) when the object has no such row, and also for a row only ever stored by a trusted write
    /// (`World::insert`), never edited; any edit gives it its own.
    pub fn row_version_of(&self, id: ObjectId, component: ComponentId) -> Version {
        self.store
            .row_version(component, id)
            .map_or(crate::GENESIS, |v| Version { entry: EntryRef(Hash(v.entry)), op: v.op })
    }

    /// `bytes` read as a row of `component`, field by field as [`Self::fields_of`] gives a stored row: what an edit's
    /// whole row would read as (@api-eng, F6). `None` for `Node`, `Transform` (stored apart), an unregistered id or
    /// bytes of another size.
    pub fn decode_row_of(&self, component: ComponentId, bytes: &[u8]) -> Option<Vec<(String, Value)>> {
        let desc = self.component_desc(component)?;
        if desc.id() == ComponentId::NODE || desc.id() == ComponentId::TRANSFORM || bytes.len() != desc.size() {
            return None;
        }
        Some(decode_row(desc, bytes))
    }

    /// (The domain browsing services) `id`'s `Collider` row, if it has one: what pe-app's domain index sizes an object
    /// by and the menu's globe draws.
    pub fn collider(&self, id: ObjectId) -> Option<crate::components::Collider> {
        self.store.get::<crate::components::Collider>(id).copied()
    }

    /// `id`'s [`crate::components::outline`]: what pe-app's domain index sizes an object by.
    pub fn outline(&self, id: ObjectId) -> Option<(u32, [f32; 3])> {
        crate::components::outline(self.store.get(id), self.store.get(id))
    }

    /// The object's world transform, or `None` if it has no `Transform` or its composed position leaves the range.
    pub fn world_transform(&self, id: ObjectId) -> Option<WorldTransform> {
        self.store.world_transform(id)
    }

    /// Where `id` is in `frame`'s space (rotation and scale undone): what "0.5 m above the table" means. With
    /// `frame == None`, the offset from the world origin, `pos - Pos::ORIGIN` (4.2).
    pub fn offset_in(&self, id: ObjectId, frame: Option<ObjectId>) -> Option<Offset> {
        let w = self.world_transform(id)?;
        match frame {
            None => Some(w.pos - Pos::ORIGIN),
            Some(f) => {
                let fw = self.world_transform(f)?;
                Some(Offset(w.local_in(Some(&fw)).pos))
            }
        }
    }

    /// The distance in metres between two objects' world positions.
    pub fn distance(&self, a: ObjectId, b: ObjectId) -> Option<f64> {
        let pa = self.world_transform(a)?.pos;
        let pb = self.world_transform(b)?.pos;
        Some((pa - pb).length())
    }
}

/// Decodes every non-padding field of a row. Total: a field that runs past the row is skipped (the registry's
/// layout check makes that impossible), and an invalid stored `Pos` is skipped rather than shown as numbers.
fn decode_row(desc: &ComponentDesc, row: &[u8]) -> Vec<(String, Value)> {
    let mut out = Vec::with_capacity(desc.fields().len());
    for f in desc.fields() {
        if f.name.starts_with('_') {
            continue;
        }
        let w = f.kind.size() as usize;
        let mut items = Vec::with_capacity(f.count as usize);
        for k in 0..f.count as usize {
            let start = f.offset as usize + k * w;
            if let Some(v) = row.get(start..start + w).and_then(|b| decode(f.kind, b)) {
                items.push(v);
            }
        }
        if items.len() != f.count as usize {
            continue;
        }
        let v = if f.count == 1 { items.pop().expect("one item") } else { Value::List(items) };
        out.push((f.name.clone(), v));
    }
    out
}

fn arr<const N: usize>(b: &[u8]) -> Option<[u8; N]> {
    b.try_into().ok()
}

fn decode(kind: FieldKind, b: &[u8]) -> Option<Value> {
    Some(match kind {
        FieldKind::U8 => Value::U(b[0] as u64),
        FieldKind::U16 => Value::U(u16::from_le_bytes(arr(b)?) as u64),
        FieldKind::U32 => Value::U(u32::from_le_bytes(arr(b)?) as u64),
        FieldKind::U64 => Value::U(u64::from_le_bytes(arr(b)?)),
        FieldKind::I8 => Value::I(b[0] as i8 as i64),
        FieldKind::I16 => Value::I(i16::from_le_bytes(arr(b)?) as i64),
        FieldKind::I32 => Value::I(i32::from_le_bytes(arr(b)?) as i64),
        FieldKind::I64 => Value::I(i64::from_le_bytes(arr(b)?)),
        FieldKind::F32 => Value::F(f32::from_le_bytes(arr(b)?) as f64),
        FieldKind::F64 => Value::F(f64::from_le_bytes(arr(b)?)),
        FieldKind::Bool => Value::Bool(b[0] != 0),
        FieldKind::ObjectRef => {
            let id: ObjectId = bytemuck::pod_read_unaligned(b);
            Value::Object(if id.is_none() { None } else { Some(id) })
        }
        FieldKind::BlobRef | FieldKind::SimBlobRef => {
            let r: BlobRef = bytemuck::pod_read_unaligned(b);
            let r = if r.is_none() { None } else { Some(r) };
            if kind == FieldKind::BlobRef { Value::Blob(r) } else { Value::SimBlob(r) }
        }
        FieldKind::Pos => Value::Pos(Pos::from_row(bytemuck::pod_read_unaligned(b)).ok()?),
        FieldKind::MemberKey => Value::Member(MemberKey(arr(b)?)),
        FieldKind::EntryRef => Value::Entry(EntryRef(Hash(arr(b)?))),
        FieldKind::Hash => Value::Hash(Hash(arr(b)?)),
    })
}

#[cfg(all(test, feature = "test-util"))]
mod tests {
    use pe_core::{Frame, Hash, ObjectId};
    use pe_sim::{ComponentDesc, ComponentId, FieldDesc, FieldKind};

    use crate::script::script_component_id;
    use crate::test_util::five_kinds;
    use crate::{BlobRef, Value};

    /// (@engine-architect) A published view leaves the note on what the body rows are from behind, which can hold a whole
    /// physics image: whoever keeps the view keeps only the world.
    #[test]
    fn a_snapshot_leaves_the_note_on_the_body_rows_behind() {
        let mut w = crate::World::new(1, crate::BlobStore::default());
        w.note_rows(Some(crate::RowsOf::new(7u32)));
        assert!(w.snapshot(Frame(0)).world.rows_of().is_none());
        assert!(w.rows_of().is_some(), "the world itself keeps it");
    }

    /// After a second version of a script, its row lives under the new version's component while the old one,
    /// same name, stays registered: the name-keyed reads find the old one, the id-keyed ones the row
    /// (@api-eng).
    #[test]
    fn id_keyed_reads_single_out_a_component_a_name_does_not() {
        let mut w = five_kinds();
        let lamp = ObjectId::from_u128(100);
        let fields =
            vec![FieldDesc::new("period", FieldKind::F32, 0, 1), FieldDesc::new("phase", FieldKind::F32, 4, 1)];
        // five_kinds' V is its archive's hash (the archive is the 64 bytes of 7s).
        let v1 = script_component_id(&Hash(BlobRef::of(&[7; 64]).hash), "Blink", fields.clone()).expect("valid");
        let v2 = script_component_id(&Hash([8; 32]), "Blink", fields.clone()).expect("valid");
        w.store.register(ComponentDesc::new(v2, "Blink", fields).expect("valid")).expect("a new id");
        let row = w.store.get_raw(v1, lamp).expect("v1's row").to_vec();
        w.store.insert_raw(v2, lamp, &row).expect("registered");
        assert!(w.store.remove_raw(v1, lamp).expect("registered"));
        let s = w.snapshot(Frame(4));

        assert_eq!(s.component("Blink").map(|d| d.id()), Some(v1), "a name finds the first registered");
        assert!(s.fields(lamp, "Blink").is_none(), "v1 has no row left");
        let got = s.fields_of(lamp, v2).expect("v2's row");
        assert_eq!(got, [("period".to_string(), Value::F(2.0)), ("phase".to_string(), Value::F(0.5))]);
        assert!(s.fields_of(lamp, v1).is_none());
        assert_eq!(s.component_desc(v2).map(|d| d.name()), Some("Blink"));

        let on = s.components_on(lamp);
        assert!(on.contains(&v2) && !on.contains(&v1) && !on.contains(&ComponentId::NODE));
        let names: Vec<_> = on.iter().map(|&c| s.component_desc(c).expect("registered").name().to_string()).collect();
        assert_eq!(names, s.info(lamp).expect("live").types, "the same order as info's types");
        assert!(s.components_on(ObjectId::from_u128(999)).is_empty());
        assert!(s.fields_of(lamp, ComponentId::NODE).is_none());
        assert!(s.component_desc(ComponentId(u128::MAX)).is_none());
    }
}
