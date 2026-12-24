//! The object hierarchy (design 16.2): every object has a parent (or none) and an ordered list of
//! children.
//!
//! It is stored as the built-in [`Node`] component, an intrusive doubly linked list of siblings with
//! fixed-size rows, so it snapshots and hashes like any other column. Every live object has a `Node`
//! row; only this module writes its links (pe-world sets the creator, the versions and `born_on`).
//!
//! Traversal order is a function of the state alone: roots in id order, then depth-first with children
//! in list order.

use bytemuck::{Pod, Zeroable};
use core::mem::offset_of;
use pe_core::{Error, MemberKey, ObjectId};

use crate::registry::{Component, ComponentId, FieldDesc, FieldKind};
use crate::store::SimStore;

/// Hierarchy links, and the object's own record (world-model.md 3.2, 7.3, 7.8). [`ObjectId::NONE`] means "none".
/// 192 bytes, no implicit padding.
///
/// The hierarchy API keeps the links; pe-world sets the rest. Versions are an edit's `EntryRef` bytes and the op's
/// index in its transaction; all zero means "never written by an edit" (genesis).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Node {
    pub parent: ObjectId,
    pub first_child: ObjectId,
    pub last_child: ObjectId,
    pub prev_sibling: ObjectId,
    pub next_sibling: ObjectId,
    /// Who created or imported the object: the author of its creating entry (7.8).
    pub creator: MemberKey,
    /// The object version (7.3): the last edit that changed anything about the object.
    pub version_entry: [u8; 32],
    /// The structural version (7.3): the last edit that created it, reparented it or changed its children.
    pub structural_entry: [u8; 32],
    pub version_op: u32,
    pub structural_op: u32,
    /// The line the object was born on, an index into the `lines` table (2.3). TODO(pe-world, with the `lines`
    /// table): a loaded state whose `born_on` is past the table's end is refused (@chunks-reviewer's Low 1).
    pub born_on: u32,
    /// Always zero.
    pub _pad: u32,
}

impl Node {
    pub const ROOT: Node = Node {
        parent: ObjectId::NONE,
        first_child: ObjectId::NONE,
        last_child: ObjectId::NONE,
        prev_sibling: ObjectId::NONE,
        next_sibling: ObjectId::NONE,
        creator: MemberKey([0; 32]),
        version_entry: [0; 32],
        structural_entry: [0; 32],
        version_op: 0,
        structural_op: 0,
        born_on: 0,
        _pad: 0,
    };
}

impl Component for Node {
    const ID: ComponentId = ComponentId::NODE;
    const NAME: &'static str = "Node";
    fn fields() -> Vec<FieldDesc> {
        vec![
            FieldDesc::new("parent", FieldKind::ObjectRef, offset_of!(Node, parent), 1),
            FieldDesc::new("first_child", FieldKind::ObjectRef, offset_of!(Node, first_child), 1),
            FieldDesc::new("last_child", FieldKind::ObjectRef, offset_of!(Node, last_child), 1),
            FieldDesc::new("prev_sibling", FieldKind::ObjectRef, offset_of!(Node, prev_sibling), 1),
            FieldDesc::new("next_sibling", FieldKind::ObjectRef, offset_of!(Node, next_sibling), 1),
            FieldDesc::new("creator", FieldKind::MemberKey, offset_of!(Node, creator), 1),
            FieldDesc::new("version_entry", FieldKind::EntryRef, offset_of!(Node, version_entry), 1),
            FieldDesc::new("structural_entry", FieldKind::EntryRef, offset_of!(Node, structural_entry), 1),
            FieldDesc::new("version_op", FieldKind::U32, offset_of!(Node, version_op), 1),
            FieldDesc::new("structural_op", FieldKind::U32, offset_of!(Node, structural_op), 1),
            FieldDesc::new("born_on", FieldKind::U32, offset_of!(Node, born_on), 1),
            FieldDesc::new("_pad", FieldKind::U32, offset_of!(Node, _pad), 1),
        ]
    }
}

/// Iterates an object's children in order.
pub struct Children<'a> {
    store: &'a SimStore,
    next: ObjectId,
}

impl Iterator for Children<'_> {
    type Item = ObjectId;
    fn next(&mut self) -> Option<ObjectId> {
        let id = self.next.some()?;
        self.next = self.store.node(id).next_sibling;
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

    /// Sets an object's record fields (creator, versions, `born_on`) from `record`, keeping its links. Returns whether
    /// the object exists. pe-world's call; the hierarchy never reads these fields.
    pub fn set_node_record(&mut self, id: ObjectId, record: &Node) -> bool {
        let Some(&n) = self.get::<Node>(id) else { return false };
        let links = Node {
            parent: n.parent,
            first_child: n.first_child,
            last_child: n.last_child,
            prev_sibling: n.prev_sibling,
            next_sibling: n.next_sibling,
            _pad: 0,
            ..*record
        };
        self.set_node(id, links);
        true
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

    /// `id`'s place among `parent`'s children, or `None` if it isn't one. A place lookup, not a walk of the child
    /// list: only `id`'s own `Node` row is noted as read (the single-pass merge's ruling A detaches what a walk
    /// reached, and an index decides no verdict; @design-reviewer).
    pub fn index_in(&self, parent: ObjectId, id: ObjectId) -> Option<usize> {
        self.note(crate::StoreRead::Row(ComponentId::NODE, id));
        if self.places.has(parent) {
            return self.places.place(parent, id);
        }
        self.linked(parent).position(|c| c == id)
    }

    /// The children of `parent` by their links, with no read noted.
    fn linked(&self, parent: ObjectId) -> impl Iterator<Item = ObjectId> + '_ {
        let quiet = |x: ObjectId| -> Node {
            self.row_quiet(ComponentId::NODE, x).map_or(Node::ROOT, |b| *bytemuck::from_bytes(b))
        };
        let mut at = quiet(parent).first_child;
        std::iter::from_fn(move || {
            let c = at.some()?;
            at = quiet(c).next_sibling;
            Some(c)
        })
    }

    /// Counts the children of `parent` out, if they aren't, for [`SimStore::index_in`]: the first edit in a folder after a
    /// load walks it, no later one. No state.
    pub fn list_places(&mut self, parent: ObjectId) {
        if !self.places.has(parent) {
            let children: Vec<ObjectId> = self.linked(parent).collect();
            self.places.list(parent, children);
        }
    }

    pub fn children(&self, id: ObjectId) -> Children<'_> {
        self.note(crate::StoreRead::Children(id));
        Children { store: self, next: self.node(id).first_child }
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

    /// Detaches `id` from its parent and siblings; it becomes a root. Its own children stay with it.
    pub(crate) fn unlink(&mut self, id: ObjectId) {
        let n = self.node(id);
        let Some(p) = n.parent.some() else { return };
        self.list_places(p);
        self.places.remove(p, id);
        if let Some(prev) = n.prev_sibling.some() {
            let mut pn = self.node(prev);
            pn.next_sibling = n.next_sibling;
            self.set_node(prev, pn);
        }
        if let Some(next) = n.next_sibling.some() {
            let mut nn = self.node(next);
            nn.prev_sibling = n.prev_sibling;
            self.set_node(next, nn);
        }
        let mut parent = self.node(p);
        if parent.first_child == id {
            parent.first_child = n.next_sibling;
        }
        if parent.last_child == id {
            parent.last_child = n.prev_sibling;
        }
        self.set_node(p, parent);
        self.set_node(
            id,
            Node { parent: ObjectId::NONE, prev_sibling: ObjectId::NONE, next_sibling: ObjectId::NONE, ..n },
        );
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

    /// Moves `child` under `parent` at position `index` among its children (`None` or past the end:
    /// last), or makes it a root (`parent = None`). Refuses a move that would create a cycle.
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
    pub fn set_parent(&mut self, child: ObjectId, parent: Option<ObjectId>, index: Option<usize>) -> Result<(), Error> {
        self.check_move(child, parent)?;
        let new_frame = parent.and_then(|p| self.frame_or_self(p));
        if new_frame.is_some() && self.frame_of(child).is_none() {
            for o in self.moved_by(child) {
                if self.get::<crate::Transform>(o).unwrap().chunk != [0; 3] {
                    return Err(Error::ChunkUnderFrame { object: o });
                }
            }
        }
        self.relink(child, parent, index);
        Ok(())
    }

    /// [`SimStore::set_parent`], keeping world transforms (review P21-6): the moved transforms are rewritten
    /// for their new frame, with the root chunk recomputed exactly. A move whose rewritten transforms would
    /// break the limits of [`crate::transform`] is refused, and nothing changes. Linear in the objects moved.
    pub fn set_parent_keep_world(
        &mut self,
        child: ObjectId,
        parent: Option<ObjectId>,
        index: Option<usize>,
    ) -> Result<(), Error> {
        self.check_move(child, parent)?;
        // Only a change of frame moves world transforms; the same frame composes to the same result.
        let (old_frame, new_frame) = (self.frame_of(child), parent.and_then(|p| self.frame_or_self(p)));
        let rewritten = if new_frame == old_frame {
            Vec::new()
        } else {
            self.relocalize(&self.moved_by(child), old_frame, new_frame)?
        };
        self.relink(child, parent, index);
        for (o, t) in rewritten {
            self.put_row(ComponentId::TRANSFORM, o, bytemuck::bytes_of(&t));
        }
        Ok(())
    }

    fn relink(&mut self, child: ObjectId, parent: Option<ObjectId>, index: Option<usize>) {
        self.unlink(child);
        let Some(p) = parent else { return };
        self.list_places(p);
        // The sibling to insert before, if any: the list is read, and of the children only that one.
        let before = index.and_then(|i| {
            self.note(crate::StoreRead::Children(p));
            self.places.at(p, i)
        });
        self.places.insert(p, child, before);
        let mut cn = self.node(child);
        cn.parent = p;
        let mut pn = self.node(p);
        match before {
            Some(b) => {
                let mut bn = self.node(b);
                cn.prev_sibling = bn.prev_sibling;
                cn.next_sibling = b;
                match bn.prev_sibling.some() {
                    Some(prev) => {
                        let mut prevn = self.node(prev);
                        prevn.next_sibling = child;
                        self.set_node(prev, prevn);
                    }
                    None => pn.first_child = child,
                }
                bn.prev_sibling = child;
                self.set_node(b, bn);
            }
            None => {
                cn.prev_sibling = pn.last_child;
                cn.next_sibling = ObjectId::NONE;
                match pn.last_child.some() {
                    Some(last) => {
                        let mut ln = self.node(last);
                        ln.next_sibling = child;
                        self.set_node(last, ln);
                    }
                    None => pn.first_child = child,
                }
                pn.last_child = child;
            }
        }
        self.set_node(p, pn);
        self.set_node(child, cn);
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

    /// Every object depth-first: roots in id order, children in list order.
    pub fn depth_first(&self) -> Vec<ObjectId> {
        let roots: Vec<ObjectId> = self.roots().collect();
        let mut out = Vec::with_capacity(self.count(ComponentId::NODE));
        for r in roots {
            out.extend(self.subtree(r));
        }
        out
    }
}
