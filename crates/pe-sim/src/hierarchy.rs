//! The object hierarchy (design 16.2): every object has a parent (or none) and an ordered list of
//! children.
//!
//! It is stored as the built-in [`Node`] component: an object names its parent and its own [`Place`] among the parent's
//! children, and no other object's row says anything about it. The lists of children follow from the rows and are kept
//! beside them ([`crate::order`]). Every live object has a `Node` row; only this module writes its parent and place
//! (pe-world sets the creator, the version and `made`).
//!
//! Traversal order is a function of the state alone: roots in id order, then depth-first with children
//! in the order of their places.

use bytemuck::{Pod, Zeroable};
use core::mem::offset_of;
use pe_core::{Error, MemberKey, ObjectId};

use crate::order::{ListIter, Place};
use crate::registry::{Component, ComponentId, FieldDesc, FieldKind};
use crate::store::SimStore;

/// An object's parent and place, and its own record (world-model.md 3.2, 7.3, 7.8). [`ObjectId::NONE`] means "none".
/// 112 bytes.
///
/// The hierarchy API keeps the parent and the place; pe-world sets the rest. The version is an edit's `EntryRef` bytes and
/// the op's index in its transaction; all zero means "never written by an edit" (genesis).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Node {
    pub parent: ObjectId,
    /// Where it stands among its parent's children.
    pub place: Place,
    /// Who created or imported the object: the author of its creating entry (7.8).
    pub creator: MemberKey,
    /// The object version (7.3): the last edit that changed anything about the object itself.
    pub version_entry: [u8; 32],
    pub version_op: u32,
    /// When it was made: the domain's steps then, by [`Node::STEPS`]. 0 is also what is from the beginning, or from before
    /// this was kept.
    pub made: u32,
    /// 1 once something below it came by itself, for good: in a part of a world there can be more below it than what is
    /// there. 0: all of it is wherever the object is. pe-world says when ([`SimStore::set_apart`]); the one thing in a row
    /// that others decide.
    pub apart: u32,
    /// Always zero.
    pub _pad: u32,
}

impl Node {
    pub const ROOT: Node = Node {
        parent: ObjectId::NONE,
        place: Place::NONE,
        creator: MemberKey([0; 32]),
        version_entry: [0; 32],
        version_op: 0,
        made: 0,
        apart: 0,
        _pad: 0,
    };

    /// How many of the domain's steps are one of [`Node::made`]: about a second.
    pub const STEPS: u64 = 64;

    /// [`Node::made`] of what is made at `step` of the domain.
    pub fn made_at(step: u64) -> u32 {
        u32::try_from(step / Node::STEPS).unwrap_or(u32::MAX)
    }
}

impl Component for Node {
    const ID: ComponentId = ComponentId::NODE;
    const NAME: &'static str = "Node";
    fn fields() -> Vec<FieldDesc> {
        vec![
            FieldDesc::new("parent", FieldKind::ObjectRef, offset_of!(Node, parent), 1),
            FieldDesc::new("place", FieldKind::U64, offset_of!(Node, place), 2),
            FieldDesc::new("creator", FieldKind::MemberKey, offset_of!(Node, creator), 1),
            FieldDesc::new("version_entry", FieldKind::EntryRef, offset_of!(Node, version_entry), 1),
            FieldDesc::new("version_op", FieldKind::U32, offset_of!(Node, version_op), 1),
            FieldDesc::new("made", FieldKind::U32, offset_of!(Node, made), 1),
            FieldDesc::new("apart", FieldKind::U32, offset_of!(Node, apart), 1),
            FieldDesc::new("_pad", FieldKind::U32, offset_of!(Node, _pad), 1),
        ]
    }
}

/// Iterates an object's children in order.
pub struct Children<'a> {
    store: &'a SimStore,
    list: ListIter<'a>,
}

impl Iterator for Children<'_> {
    type Item = ObjectId;
    fn next(&mut self) -> Option<ObjectId> {
        let id = self.list.next()?;
        // Whoever walks a list has read of each child that it hangs there.
        self.store.note(crate::StoreRead::Row(ComponentId::NODE, id));
        Some(id)
    }
}

impl SimStore {
    /// The hierarchy links of a live object (`Node::ROOT` for an unknown id).
    pub fn node(&self, id: ObjectId) -> Node {
        self.get::<Node>(id).copied().unwrap_or(Node::ROOT)
    }

    fn set_node(&mut self, id: ObjectId, n: Node) {
        self.put_row(ComponentId::NODE, id, bytemuck::bytes_of(&n));
        self.log_node(id);
    }

    /// Sets an object's record fields (creator, version, `made`) from `record`, keeping its parent and place, and
    /// [`Node::apart`] if it has it already. Returns whether the object exists. pe-world's call; the hierarchy never reads
    /// these fields.
    pub fn set_node_record(&mut self, id: ObjectId, record: &Node) -> bool {
        let Some(&n) = self.get::<Node>(id) else { return false };
        self.set_node(id, Node { parent: n.parent, place: n.place, apart: n.apart | record.apart, ..*record });
        true
    }

    /// Sets [`Node::apart`] of a live object, or takes it off. pe-world's call.
    pub fn set_apart(&mut self, id: ObjectId, on: bool) {
        let Some(&n) = self.get::<Node>(id) else { return };
        if n.apart != u32::from(on) {
            self.set_node(id, Node { apart: u32::from(on), ..n });
        }
    }

    pub fn parent(&self, id: ObjectId) -> Option<ObjectId> {
        self.node(id).parent.some()
    }

    /// [`SimStore::parent`] of each of `ids` (rising), in one pass. Nothing is noted as read: for trusted code that asks for
    /// many.
    pub fn parents(&self, ids: &[ObjectId]) -> Vec<Option<ObjectId>> {
        let mut nodes = self.columns.get(&ComponentId::NODE).map(|col| col.rows.iter());
        let mut parent = |id: ObjectId| bytemuck::from_bytes::<Node>(nodes.as_mut()?.seek(id)?).parent.some();
        ids.iter().map(|&id| parent(id)).collect()
    }

    pub fn children(&self, id: ObjectId) -> Children<'_> {
        self.note(crate::StoreRead::Children(id));
        self.note(crate::StoreRead::Row(ComponentId::NODE, id));
        Children { store: self, list: self.lists.iter(id) }
    }

    /// A mark of which children `id` has, whatever their order; 0 for none. Two different sets have the same one only by an
    /// accident nobody will see. It costs a lookup, however many there are; while reads are recorded, a walk of the list,
    /// since the answer depends on each of them.
    pub fn children_mark(&self, id: ObjectId) -> u128 {
        self.note_list(id);
        if self.recording() {
            self.children(id).for_each(drop);
        }
        self.lists.mark(id)
    }

    /// Where `child` goes to stand at `index` among `parent`'s other children (past the end: last), and the siblings that
    /// have to move for it if there is no room, with their new places: as few of those behind it as make some. For whoever
    /// writes the edit and sees the list; the edit itself holds the places.
    pub fn place_at(&self, parent: ObjectId, child: ObjectId, index: usize) -> (Place, Vec<(ObjectId, Place)>) {
        let mut others = self.children(parent).filter(|&c| c != child).map(|c| (c, self.node(c).place));
        let before = index.checked_sub(1).and_then(|k| others.by_ref().take(k + 1).last()).map(|(_, p)| p);
        let mut next = others.next();
        if let Some(p) = Place::between(before, next.map(|x| x.1)) {
            return (p, Vec::new());
        }
        let floor = before.map_or(0, Place::to_u128);
        let mut moved: Vec<ObjectId> = Vec::new();
        while let Some((c, _)) = next {
            moved.push(c);
            next = others.next();
            let gaps = moved.len() as u128 + 2;
            // Spread evenly up to the first sibling that can stay.
            let gap = match next {
                Some((_, p)) => p.to_u128().saturating_sub(floor) / gaps,
                None => (Place::after(before).to_u128() - floor).min((u128::MAX - floor) / gaps),
            };
            if gap > 0 {
                let at = |k: u128| Place::from_u128(floor + gap * k);
                return (at(1), moved.into_iter().zip(2..).map(|(c, k)| (c, at(k))).collect());
            }
        }
        // Behind the very last place there is.
        (Place::from_u128(u128::MAX), Vec::new())
    }

    /// Roots (objects without a parent), in id order.
    pub fn roots(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.roots.keys().copied()
    }

    /// Whether `ancestor` is `id` or one of its ancestors.
    pub fn is_ancestor_or_self(&self, ancestor: ObjectId, id: ObjectId) -> bool {
        let mut at = id.some();
        while let Some(a) = at {
            if a == ancestor {
                return true;
            }
            at = self.parent(a);
        }
        false
    }

    fn check_move(&self, child: ObjectId, parent: Option<ObjectId>) -> Result<(), Error> {
        if !self.exists(child) {
            return Err(Error::UnknownObject(child));
        }
        if let Some(p) = parent {
            if !self.exists(p) {
                return Err(Error::UnknownObject(p));
            }
            if self.is_ancestor_or_self(child, p) {
                return Err(Error::Cycle { child, parent: p });
            }
        }
        Ok(())
    }

    /// The objects whose frame a move of `child` changes: `child` if it has a `Transform`, else the
    /// transformed objects below it.
    pub(crate) fn moved_by(&self, child: ObjectId) -> Vec<ObjectId> {
        if self.has::<crate::Transform>(child) { vec![child] } else { self.frame_children(child) }
    }

    /// Moves `child` under `parent`, at `place` among its children, or makes it a root (`parent = None`). Refuses a move
    /// that would create a cycle. Without a `place` it goes behind the last child there is: for what is made outside a
    /// session, or where the whole list is at hand. An edit always gives one.
    ///
    /// A data edit (review P21R-3): local transforms stay as they are, so world transforms follow the new
    /// frame. Refused with [`Error::ChunkUnderFrame`] if a moved object without a frame has a non-zero
    /// `chunk` and would gain one: that includes any root `maintain_transforms` has rebased (any negative
    /// coordinate, or one past 1,024 m), so such a move needs [`SimStore::set_parent_keep_world`] (review
    /// P21S-2).
    ///
    /// Cost: O(depth) for the frame lookups and the cycle check, plus the objects moved (review P21S-4).
    /// The cycle check walks up from `parent`, so a loader that builds a long chain should link it from
    /// the bottom up, each parent still a root when its child is attached: linked top-down, every link
    /// walks the whole chain above it and the build is quadratic. A plain insert of a `Transform` onto
    /// an object without a frame also visits that object's untransformed subtree.
    pub fn set_parent(&mut self, child: ObjectId, parent: Option<ObjectId>, place: Option<Place>) -> Result<(), Error> {
        self.check_move(child, parent)?;
        let new_frame = parent.and_then(|p| self.frame_or_self(p));
        if new_frame.is_some() && self.frame_of(child).is_none() {
            for o in self.moved_by(child) {
                if self.get::<crate::Transform>(o).unwrap().chunk != [0; 3] {
                    return Err(Error::ChunkUnderFrame { object: o });
                }
            }
        }
        self.relink(child, parent, place);
        Ok(())
    }

    /// [`SimStore::set_parent`], keeping world transforms (review P21-6): the moved transforms are rewritten
    /// for their new frame, with the root chunk recomputed exactly. A move whose rewritten transforms would
    /// break the limits of [`crate::transform`] is refused, and nothing changes. Linear in the objects moved.
    pub fn set_parent_keep_world(
        &mut self,
        child: ObjectId,
        parent: Option<ObjectId>,
        place: Option<Place>,
    ) -> Result<(), Error> {
        self.check_move(child, parent)?;
        // Only a change of frame moves world transforms; the same frame composes to the same result.
        let (old_frame, new_frame) = (self.frame_of(child), parent.and_then(|p| self.frame_or_self(p)));
        let rewritten = if new_frame == old_frame {
            Vec::new()
        } else {
            self.relocalize(&self.moved_by(child), old_frame, new_frame)?
        };
        self.relink(child, parent, place);
        for (o, t) in rewritten {
            self.put_row(ComponentId::TRANSFORM, o, bytemuck::bytes_of(&t));
        }
        Ok(())
    }

    /// [`SimStore::set_parent`] at `index` among `parent`'s other children (past the end: last), with whatever has to move
    /// for it. For tests and offline work: an edit names places ([`SimStore::place_at`]).
    pub fn set_parent_at(&mut self, child: ObjectId, parent: ObjectId, index: usize) -> Result<(), Error> {
        let (place, moved) = self.place_at(parent, child, index);
        self.set_parent(child, Some(parent), Some(place))?;
        for (c, p) in moved {
            self.relink(c, Some(parent), Some(p));
        }
        Ok(())
    }

    fn relink(&mut self, child: ObjectId, parent: Option<ObjectId>, place: Option<Place>) {
        let n = self.node(child);
        let (parent, place) = match parent {
            None => (ObjectId::NONE, Place::NONE),
            Some(p) => {
                let last = || self.lists.last_but(p, child).map(|c| self.node(c).place);
                (p, place.unwrap_or_else(|| Place::after(last())))
            }
        };
        if (n.parent, n.place) != (parent, place) {
            self.set_node(child, Node { parent, place, ..n });
        }
    }

    /// `id` and all its descendants, depth-first, children in order.
    pub fn subtree(&self, id: ObjectId) -> Vec<ObjectId> {
        let mut out = Vec::new();
        let mut stack = vec![id];
        while let Some(x) = stack.pop() {
            out.push(x);
            let kids: Vec<ObjectId> = self.children(x).collect();
            stack.extend(kids.into_iter().rev());
        }
        out
    }

    /// Every object depth-first: roots in id order, children in their order.
    pub fn depth_first(&self) -> Vec<ObjectId> {
        let roots: Vec<ObjectId> = self.roots().collect();
        let mut out = Vec::with_capacity(self.count(ComponentId::NODE));
        for r in roots {
            out.extend(self.subtree(r));
        }
        out
    }
}
