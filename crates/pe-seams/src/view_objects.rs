//! The objects of a [`FrameView`](crate::FrameView) ([`ViewObjects`]).

use std::iter::FusedIterator;
use std::ops::{BitOr, Deref};
use std::sync::Arc;

use pe_core::idmap::{IdMap, Row, Sum};

use crate::ids::ObjectId;
use crate::view::{ViewFlags, ViewObject};

/// What some object of a set is or has: what [`ViewObjects::having`] looks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ViewHas {
    kinds: u8,
    flags: ViewFlags,
}

impl ViewHas {
    /// A hand ([`ViewObject::hand_of`]).
    pub const HAND: ViewHas = ViewHas::kind(1);
    /// A part of a player's body ([`ViewObject::body_of`]).
    pub const BODY: ViewHas = ViewHas::kind(2);
    /// Held by anyone ([`ViewObject::held_by`]).
    pub const HELD: ViewHas = ViewHas::kind(4);
    pub const LIGHT: ViewHas = ViewHas::kind(8);
    pub const SOUND: ViewHas = ViewHas::kind(16);
    pub const FACE: ViewHas = ViewHas::kind(32);
    /// Carries a file ([`ViewObject::file`]), with a card or without.
    pub const FILE: ViewHas = ViewHas::kind(64);
    /// Drawn with a material that has images or a player's shader ([`Material::has_media`](crate::Material::has_media)).
    pub const MAPS: ViewHas = ViewHas::kind(128);

    const fn kind(kinds: u8) -> ViewHas {
        ViewHas { kinds, flags: ViewFlags(0) }
    }

    /// One of `flags`.
    pub const fn flag(flags: ViewFlags) -> ViewHas {
        ViewHas { kinds: 0, flags }
    }

    /// What `o` is and has.
    pub fn of(o: &ViewObject) -> ViewHas {
        let kinds = [
            (o.hand_of.is_some(), ViewHas::HAND),
            (o.body_of.is_some(), ViewHas::BODY),
            (o.held_by.is_some(), ViewHas::HELD),
            (o.light.is_some(), ViewHas::LIGHT),
            (o.sound.is_some(), ViewHas::SOUND),
            (o.face.is_some(), ViewHas::FACE),
            (o.file.is_some(), ViewHas::FILE),
            (o.drawn.as_ref().is_some_and(|d| d.material.has_media()), ViewHas::MAPS),
        ];
        kinds.into_iter().filter(|(has, _)| *has).fold(ViewHas::flag(o.flags), |all, (_, k)| all | k)
    }

    /// Whether the two have anything in common.
    pub fn any(self, of: ViewHas) -> bool {
        self.kinds & of.kinds != 0 || self.flags.0 & of.flags.0 != 0
    }
}

impl BitOr for ViewHas {
    type Output = ViewHas;
    fn bitor(self, o: ViewHas) -> ViewHas {
        ViewHas { kinds: self.kinds | o.kinds, flags: self.flags.with(o.flags) }
    }
}

impl Sum for ViewHas {
    fn add(self, o: ViewHas) -> ViewHas {
        self | o
    }
}

impl Row for ViewObject {
    type Sum = ViewHas;
    fn sum(&self) -> ViewHas {
        ViewHas::of(self)
    }
    fn same(&self, other: &ViewObject) -> bool {
        self == other
    }
}

/// A row that the leaves of an [`IdMap`] point to. An edit copies its leaf and sums it anew, up to 16 rows: with a large
/// row held so, that takes a pointer and a sum for each of the others, and reads none of them.
pub struct Shared<T: Row> {
    row: Arc<T>,
    /// `row`'s, which never changes: an edit makes a new row.
    sum: T::Sum,
}

impl<T: Row> Shared<T> {
    /// The row itself, copied only if another map has it too.
    pub fn take(self) -> T {
        Arc::unwrap_or_clone(self.row)
    }
}

impl<T: Row> Clone for Shared<T> {
    fn clone(&self) -> Shared<T> {
        Shared { row: Arc::clone(&self.row), sum: self.sum }
    }
}

impl<T: Row> Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.row
    }
}

impl<T: Row> From<T> for Shared<T> {
    fn from(row: T) -> Shared<T> {
        Shared { sum: row.sum(), row: Arc::new(row) }
    }
}

/// By value, as the row's own, so two maps built apart still compare as their rows do.
impl<T: Row> Row for Shared<T> {
    type Sum = T::Sum;
    fn sum(&self) -> T::Sum {
        self.sum
    }
    fn same(&self, other: &Shared<T>) -> bool {
        Arc::ptr_eq(&self.row, &other.row) || T::same(self, other)
    }
}

impl<T: Row + PartialEq> PartialEq for Shared<T> {
    fn eq(&self, other: &Shared<T>) -> bool {
        self.row == other.row
    }
}

impl<T: Row + std::fmt::Debug> std::fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        T::fmt(self, f)
    }
}

/// An object that differs between two views' objects ([`ViewObjects::diff`]). At least one of the two is there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Differs<'a> {
    pub id: ObjectId,
    pub now: Option<&'a ViewObject>,
    pub was: Option<&'a ViewObject>,
}

/// A view's objects, in id order and each id once. A copy is one pointer and shares what the two have in common, so a
/// view made from the last one costs what changed, and so does comparing them ([`ViewObjects::diff`]), however many
/// objects the world holds (Isolation Invariance).
#[derive(Clone, Default)]
pub struct ViewObjects(IdMap<Shared<ViewObject>>);

impl ViewObjects {
    pub fn new() -> ViewObjects {
        ViewObjects::default()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, id: ObjectId) -> Option<&ViewObject> {
        self.0.get(&id).map(|o| &**o)
    }

    /// Every object. What needs only some of them asks [`ViewObjects::having`] or [`ViewObjects::diff`]: a walk over
    /// all of them costs what the world holds.
    pub fn iter(&self) -> Iter<'_> {
        Iter(self.0.iter())
    }

    /// The `n`th object in id order, from 0.
    pub fn nth(&self, n: usize) -> Option<&ViewObject> {
        self.0.nth(n).map(|(_, o)| &**o)
    }

    /// The objects that have any of `what`, in id order. Costs what it finds.
    pub fn having(&self, what: ViewHas) -> Vec<&ViewObject> {
        let mut found = Vec::new();
        self.0.visit_if(|s| s.any(what), |_, o| found.push(&**o));
        found
    }

    /// Whether any object has any of `what`. O(1).
    pub fn has(&self, what: ViewHas) -> bool {
        self.0.sum().any(what)
    }

    /// Gives `f` every object that isn't the same here as in `was`, in id order. Between two views of one replica it
    /// costs what changed; between views built apart it compares every object.
    pub fn diff<'a>(&'a self, was: &'a ViewObjects, mut f: impl FnMut(Differs<'a>)) {
        self.0.diff(&was.0, |id, now, was| {
            let [now, was] = [now, was].map(|o| o.map(|o| &**o));
            f(Differs { id, now, was });
        });
    }

    /// Whether the two are one list, so that nothing differs. False for equal ones built apart.
    pub fn ptr_eq(&self, other: &ViewObjects) -> bool {
        self.0.ptr_eq(&other.0)
    }

    /// Puts `o` in, or in the place of the object with its id. One that is there just so stays, and stays shared.
    pub fn put(&mut self, o: ViewObject) {
        if self.get(o.id) != Some(&o) {
            self.0.insert(o.id, o.into());
        }
    }

    /// [`ViewObjects::put`] for many at once, in id order and none twice: quicker than one by one.
    pub fn put_all(&mut self, objects: impl IntoIterator<Item = ViewObject>) {
        let new = objects.into_iter().filter(|o| self.get(o.id) != Some(o)).map(|o| (o.id, Shared::from(o)));
        let new: Vec<(ObjectId, Shared<ViewObject>)> = new.collect();
        self.0.insert_all(new);
    }

    /// Takes an object out.
    pub fn remove(&mut self, id: ObjectId) -> Option<ViewObject> {
        self.0.remove(&id).map(Shared::take)
    }

    /// Changes one object, if it is there. Its id stays.
    pub fn edit(&mut self, id: ObjectId, f: impl FnOnce(&mut ViewObject)) {
        if let Some(mut o) = self.get(id).cloned() {
            f(&mut o);
            o.id = id;
            self.put(o);
        }
    }

    /// Changes each object that has any of `what`.
    pub fn edit_having(&mut self, what: ViewHas, mut f: impl FnMut(&mut ViewObject)) {
        let ids: Vec<ObjectId> = self.having(what).iter().map(|o| o.id).collect();
        for id in ids {
            self.edit(id, &mut f);
        }
    }

    /// Changes every object: for tests, whose views are small.
    pub fn edit_all(&mut self, mut f: impl FnMut(&mut ViewObject)) {
        let ids: Vec<ObjectId> = self.iter().map(|o| o.id).collect();
        for id in ids {
            self.edit(id, &mut f);
        }
    }
}

/// By their values. Quick only for two that share.
impl PartialEq for ViewObjects {
    fn eq(&self, other: &ViewObjects) -> bool {
        let mut same = self.len() == other.len();
        if same {
            self.diff(other, |_| same = false);
        }
        same
    }
}

impl std::fmt::Debug for ViewObjects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// In any order. Of objects with the same id the last one stays.
impl FromIterator<ViewObject> for ViewObjects {
    fn from_iter<I: IntoIterator<Item = ViewObject>>(objects: I) -> ViewObjects {
        ViewObjects(objects.into_iter().map(|o| (o.id, o.into())).collect())
    }
}

impl From<Vec<ViewObject>> for ViewObjects {
    fn from(objects: Vec<ViewObject>) -> ViewObjects {
        objects.into_iter().collect()
    }
}

impl<'a> IntoIterator for &'a ViewObjects {
    type Item = &'a ViewObject;
    type IntoIter = Iter<'a>;
    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

/// [`ViewObjects::iter`]'s objects.
pub struct Iter<'a>(<&'a IdMap<Shared<ViewObject>> as IntoIterator>::IntoIter);

impl<'a> Iterator for Iter<'a> {
    type Item = &'a ViewObject;
    fn next(&mut self) -> Option<&'a ViewObject> {
        self.0.next().map(|(_, o)| &**o)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl ExactSizeIterator for Iter<'_> {}
impl FusedIterator for Iter<'_> {}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use pe_core::idmap::visits;

    use super::*;
    use crate::Pos;
    use crate::view::{Light, LightKind, ObjectClass};

    fn object(n: u64) -> ViewObject {
        ViewObject {
            // As the engine's ids are: spread over all the bits.
            id: id(n),
            class: ObjectClass::World,
            pos: Pos::ORIGIN,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            shape: None,
            light: None,
            sound: None,
            drawn: None,
            face: None,
            file: None,
            radius: 0.0,
            hand_of: None,
            body_of: None,
            held_by: None,
            grip: None,
            fingers: None,
            flags: ViewFlags::default(),
            version: None,
        }
    }

    fn id(n: u64) -> ObjectId {
        let h = blake3::hash(&n.to_le_bytes());
        ObjectId::from_u128(u128::from_le_bytes(h.as_bytes()[..16].try_into().unwrap()))
    }

    /// What going over both finds.
    fn plain(now: &ViewObjects, was: &ViewObjects) -> Vec<ObjectId> {
        let (a, b): (BTreeMap<_, _>, BTreeMap<_, _>) =
            (now.iter().map(|o| (o.id, o)).collect(), was.iter().map(|o| (o.id, o)).collect());
        let ids: std::collections::BTreeSet<ObjectId> = a.keys().chain(b.keys()).copied().collect();
        ids.into_iter().filter(|id| a.get(id) != b.get(id)).collect()
    }

    fn differing(now: &ViewObjects, was: &ViewObjects) -> Vec<ObjectId> {
        let mut out = Vec::new();
        now.diff(was, |d| {
            assert_eq!((d.now, d.was), (now.get(d.id), was.get(d.id)));
            out.push(d.id);
        });
        out
    }

    /// Between any two of a run of views, near or far apart, comparing finds what going over both finds.
    #[test]
    fn a_comparison_finds_what_going_over_both_views_finds() {
        let mut views = vec![(0..300).map(object).collect::<ViewObjects>()];
        for k in 1..40u64 {
            let mut v = views.last().unwrap().clone();
            for j in 0..k % 7 {
                let n = (k * 31 + j * 97) % 330;
                match (k + j) % 4 {
                    0 => drop(v.remove(id(n))),
                    1 => v.put(object(n)),
                    _ => v.edit(id(n), |o| o.radius = k as f32),
                }
            }
            views.push(v);
        }
        // One built apart, and an empty one.
        views.push(views[20].iter().cloned().collect());
        views.push(ViewObjects::new());
        for a in &views {
            for b in &views {
                assert_eq!(differing(a, b), plain(a, b));
                assert_eq!(a == b, plain(a, b).is_empty());
            }
        }
        assert!(differing(&views[39], &views[0]).len() > 20, "the run changed something");
    }

    /// One object of many changes: neither making the next view nor comparing the two goes over the others.
    #[test]
    fn a_change_costs_the_same_in_a_world_of_any_size() {
        let cost = |n: u64| {
            let was: ViewObjects = (0..n).map(object).collect();
            let from = visits();
            let mut now = was.clone();
            now.edit(id(7), |o| o.radius = 1.0);
            // A resting hand is built again each time, and is as it was.
            now.put(object(8));
            let mut found = 0;
            now.diff(&was, |_| found += 1);
            assert_eq!(found, 1);
            assert!(now.having(ViewHas::LIGHT).is_empty());
            visits() - from
        };
        assert!(cost(20_000) <= 40, "{} nodes", cost(20_000));
    }

    #[test]
    fn the_objects_of_a_kind_are_those_going_over_all_finds() {
        let mut v: ViewObjects = (0..500).map(object).collect();
        let light = Light { kind: LightKind::Point, color: [1.0; 3], intensity: 1.0, range: 1.0 };
        for n in [3, 77, 412] {
            v.edit(id(n), |o| o.light = Some(light));
        }
        v.edit(id(9), |o| o.flags = ViewFlags::OWN_HAND);
        v.edit(id(77), |o| o.flags = ViewFlags::CORRECTED);
        let check = |v: &ViewObjects, what: ViewHas| {
            let all: Vec<_> = v.iter().filter(|o| ViewHas::of(o).any(what)).collect();
            assert_eq!(v.having(what), all);
            assert_eq!(v.has(what), !all.is_empty());
            all.len()
        };
        let own = ViewHas::flag(ViewFlags::OWN_HAND);
        assert_eq!([ViewHas::LIGHT, own, ViewHas::LIGHT | own, ViewHas::FACE].map(|w| check(&v, w)), [3, 1, 4, 0]);
        v.edit_having(ViewHas::LIGHT, |o| o.light = None);
        assert_eq!(check(&v, ViewHas::LIGHT), 0, "gone from every branch");
    }

    /// An edit copies none of the objects beside it: both views hold the very same ones.
    #[test]
    fn an_edit_copies_no_other_object() {
        let was: ViewObjects = (0..500).map(object).collect();
        let mut now = was.clone();
        now.edit(id(7), |o| o.radius = 1.0);
        let copied: Vec<ObjectId> =
            was.iter().zip(&now).filter(|(a, b)| !std::ptr::eq(*a, *b)).map(|(a, _)| a.id).collect();
        assert_eq!(copied, [id(7)]);
    }

    #[test]
    fn an_object_put_as_it_was_stays_shared() {
        let was: ViewObjects = (0..100).map(object).collect();
        let mut now = was.clone();
        now.put(object(5));
        now.put_all([object(5)]);
        assert!(now.ptr_eq(&was));
    }
}
