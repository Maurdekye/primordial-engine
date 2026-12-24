//! Which bodies a change of the rows can touch: for whatever is kept about bodies and follows the world by comparing its
//! rows ([`pe_sim::KeptRows`]) instead of going over all bodies ([`crate::near`], [`World::physical_changed`]).

use std::collections::BTreeSet;

use pe_core::ObjectId;
use pe_sim::{Component, ComponentId, KeptRows, Node, SimStore};

use crate::components::{Active, Collider, Folder, Name, RigidBody};
use crate::world::{DEPTH_LIMIT_MAX, World};

/// The bodies found so far, between the state `kept` and `s`: bodies of either.
pub(crate) struct Touched<'a> {
    s: &'a SimStore,
    kept: &'a KeptRows,
    pub found: BTreeSet<ObjectId>,
}

impl<'a> Touched<'a> {
    pub fn new(s: &'a SimStore, kept: &'a KeptRows) -> Touched<'a> {
        Touched { s, kept, found: BTreeSet::new() }
    }

    pub fn rows(&self, c: ComponentId) -> Vec<ObjectId> {
        self.s.changed_rows(self.kept, c)
    }

    /// Whether `x` was a body as things stood then: one that was off was none.
    fn was_body(&self, x: ObjectId) -> bool {
        self.kept.get::<RigidBody>(x).is_some_and(|b| b.active != 0) && !self.was_off(x)
    }

    /// Whether `x` was switched off then, by itself or by something above it.
    fn was_off(&self, x: ObjectId) -> bool {
        let up = |x: &ObjectId| self.kept.get::<Node>(*x).and_then(|n| n.parent.some());
        std::iter::successors(Some(x), up)
            .take(DEPTH_LIMIT_MAX as usize + 1)
            .any(|x| self.kept.get::<Active>(x).is_some_and(|a| a.on == 0))
    }

    /// The objects whose switches changed: all below each can have come or gone. The body above each is found, which has
    /// other shapes then.
    pub fn switched(&mut self) -> Vec<ObjectId> {
        let out = self.rows(Active::ID);
        for &x in &out {
            self.owner(self.s.parent(x));
        }
        out
    }

    /// The body a shape on `x` belongs to: `x`, or the first one above it.
    pub fn owner(&mut self, x: Option<ObjectId>) {
        let mut at = x;
        while let Some(x) = at.filter(|&x| RigidBody::on(self.s, x).is_none()) {
            at = self.s.parent(x);
        }
        self.found.extend(at);
    }

    /// The objects that hang elsewhere than they did, those that came and those that went. The body each was a part of,
    /// as things hung then, has lost it, so it is found.
    ///
    /// Any edit below a parent writes the parent's links too, so of a `Node` row only the parent counts.
    pub fn rehung(&mut self) -> Vec<ObjectId> {
        let up = |n: Option<&Node>| n.map(|n| n.parent);
        let mut out = Vec::new();
        for x in self.rows(ComponentId::NODE) {
            let was = up(self.kept.get::<Node>(x));
            if was == up(self.s.get::<Node>(x)) {
                continue;
            }
            out.push(x);
            let mut at = was.and_then(ObjectId::some);
            while let Some(p) = at.filter(|&p| !self.was_body(p)) {
                at = self.kept.get::<Node>(p).and_then(|n| n.parent.some());
            }
            self.found.extend(at);
        }
        out
    }

    /// The bodies at and below each of `tops`, and the one each is a part of.
    pub fn below(&mut self, tops: Vec<ObjectId>) {
        let mut seen = BTreeSet::new();
        for x in tops {
            self.owner(Some(x));
            let mut stack = vec![x];
            while let Some(y) = stack.pop() {
                if !seen.insert(y) {
                    continue;
                }
                if RigidBody::on(self.s, y).is_some() || self.was_body(y) {
                    self.found.insert(y);
                }
                stack.extend(self.s.children(y));
            }
        }
    }

    /// The bodies whose row changed: that came or went, or were switched on or off, and the one above each, which gives its shapes to it or takes them.
    pub fn bodies(&mut self) {
        for x in self.rows(RigidBody::ID) {
            self.found.insert(x);
            self.owner(self.s.parent(x));
        }
    }
}

/// The rows [`World::is_physical`] reads.
const PHYSICAL: [ComponentId; 6] = [ComponentId::NODE, RigidBody::ID, Collider::ID, Name::ID, Folder::ID, Active::ID];

impl World {
    /// This state, to find later which objects' answer to [`World::is_physical`] can have changed.
    pub fn physical_rows(&self) -> KeptRows {
        self.store.keep_columns(&PHYSICAL)
    }

    /// The objects whose answer to [`World::is_physical`] can be another here than in the state `kept` was taken of, in id
    /// order: no others' is. It costs what changed, not what there is.
    pub fn physical_changed(&self, kept: &KeptRows) -> Vec<ObjectId> {
        let mut t = Touched::new(&self.store, kept);
        let mut tops = t.rehung();
        tops.extend(t.switched());
        // A name counts on a template folder's root alone, and a folder counts for all below it.
        let folder = |n: Option<&Name>| n.is_some_and(|n| crate::templates::is_folder_name_ref(&n.text));
        for x in t.rows(Name::ID) {
            if folder(kept.get::<Name>(x)) != folder(self.store.get::<Name>(x)) {
                tops.push(x);
            }
        }
        tops.extend(t.rows(Folder::ID));
        t.below(tops);
        for x in t.rows(Collider::ID) {
            if kept.get::<Collider>(x).is_some_and(|c| c.active != 0) != self.solid(x).is_some() {
                t.owner(Some(x));
            }
        }
        t.bodies();
        t.found.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::ids;
    use crate::{BlobRef, BlobStore, GENESIS};
    use pe_core::MemberKey;
    use pe_sim::Transform;

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    /// Whatever changes, the objects whose answer changed are among those named, and [`World::physical`] is the objects
    /// that say yes. Between any two states: also from a later one back to an earlier.
    #[test]
    fn every_object_whose_answer_changes_is_named() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut changes = 0;
        for round in 0..6 {
            let mut w = World::new(1, BlobStore::default());
            w.register_folders();
            for id in 1..=30 {
                w.create(oid(id), None, MemberKey([1; 32]), GENESIS).expect("made");
                w.insert(oid(id), Transform::IDENTITY).expect("placed");
            }
            let mut states = vec![w.clone()];
            for step in 0..250 {
                let id = oid(1 + u128::from(next(36)));
                if !w.store.exists(id) {
                    w.create(id, None, MemberKey([1; 32]), GENESIS).expect("made");
                }
                match next(12) {
                    10 | 11 => {
                        let off = (next(2) == 0).then_some(ids::FOLDER);
                        let a = Active { on: u8::from(next(3) > 0), ..Active::default() }.listing(off).expect("room");
                        w.insert(id, a).expect("a switch");
                    }
                    0 | 1 => w
                        .insert(id, RigidBody { active: u8::from(next(4) > 0), ..RigidBody::default() })
                        .expect("a body"),
                    2 => drop(w.store.remove::<RigidBody>(id)),
                    3 => w
                        .insert(
                            id,
                            Collider {
                                size: [1.0 + step as f32; 3],
                                active: u8::from(next(4) > 0),
                                ..Collider::default()
                            },
                        )
                        .expect("a shape"),
                    4 => drop(w.store.remove::<Collider>(id)),
                    5 | 6 => {
                        // Refused below itself: then nothing changes.
                        let to = oid(1 + u128::from(next(36)));
                        let to = (next(3) > 0).then_some(to);
                        let _ = w.store.set_parent(id, to, None);
                    }
                    7 => {
                        let text = if next(2) == 0 { crate::templates::FOLDER } else { "a name" };
                        w.insert(id, Name { text: BlobRef::of(text.as_bytes()) }).expect("named");
                    }
                    8 if next(2) == 0 => w.insert(id, Folder::default()).expect("a folder"),
                    8 => drop(w.store.remove::<Folder>(id)),
                    _ => w.store.destroy(id).expect("removed"),
                }
                let all: Vec<ObjectId> = w.store.objects().collect();
                let yes: Vec<ObjectId> = all.into_iter().filter(|&id| w.is_physical(id)).collect();
                assert_eq!(w.physical(), yes, "round {round}, step {step}");
                states.push(w.clone());
                let (a, b) = (&states[next(states.len() as u64) as usize], &states[states.len() - 1]);
                for (was, now) in [(a, b), (b, a)] {
                    let named = now.physical_changed(&was.physical_rows());
                    for id in (1..=36).map(oid).filter(|&id| was.is_physical(id) != now.is_physical(id)) {
                        assert_ne!(was.physical_key(), now.physical_key(), "round {round}, step {step}: {id:?}");
                        assert!(named.contains(&id), "round {round}, step {step}: {id:?} isn't named in {named:?}");
                        changes += 1;
                    }
                }
            }
            let last = states.last().expect("states");
            assert_eq!(last.physical_changed(&last.physical_rows()), []);
        }
        assert!(changes > 1000, "{changes} answers changed");
    }
}
