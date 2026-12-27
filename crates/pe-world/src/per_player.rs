//! Per-player fields (logic.md 7.4; world-model.md 3.7; the design @world-model reviewed): two world
//! tables (5.4), so they are hashed, rolled back, saved and joined with the world.
//!
//! - **Field modes:** which fields are per-player, keyed (component, field, scope, object). A component-wide row
//!   (scope 0) comes from a script version's manifest; an object row (scope 1), from a `SetFieldMode` edit, and
//!   overrides it. A synchronized field has no row. A field's mode is not in its component description, so a mode
//!   change re-keys nothing and the field's base value (the shared row) stays as it was.
//! - **The feed:** each member's last published value of a decoupled field, keyed (object, component, field,
//!   member), with the frame and the input's index in that frame's applied order at which it was accepted. "Live" is
//!   not stored: it is whether the member is in the governance table.
//!
//! Caps: at most [`MAX_PER_OBJECT`] per-player fields per object (object rows); a published value is at most
//! [`MAX_VALUE`] bytes. Component-wide rows come only from manifests, which their own limits bound.

use std::collections::{BTreeMap, BTreeSet};

use pe_core::{Frame, MemberKey, ObjectId};
use pe_sim::ComponentId;

use crate::by_object::{ByObject, Named};

/// At most this many per-player fields on one object (object-scope rows).
pub const MAX_PER_OBJECT: usize = 16;
/// The largest published value: a `Pos` (48 bytes) or a colour fits.
pub const MAX_VALUE: usize = 64;
/// At most this many declared modes in one `Register` (a script version's component-wide rows).
pub const MAX_DECLARED: usize = 64;

/// A component-wide mode a script version declares in its schema (`#[decoupled]`, `#[desynchronized]`; logic.md
/// 7.4). It travels in the version's `Register`, in a list beside the descriptions, never inside one and never in a
/// component id (@shader-reviewer): changing a field's mode re-keys nothing. The commit keeps the list until
/// activation, which writes it as the components' component-wide rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Declared {
    pub component: ComponentId,
    /// The field's index in its description (fields in offset order).
    pub field: u16,
    pub row: ModeRow,
}

/// Whether `d` is one encoding of a `Register`'s declared modes: strictly ascending by (component, field), each
/// component one of `components` and each field index in range, at most [`MAX_DECLARED`], and no selector that names
/// a member, which a schema can't express. Synchronized has no row (`Declared` can't carry one). Eligibility and the
/// selector's fit are `Register`'s apply checks.
pub(crate) fn declared_canonical(d: &[Declared], components: &[pe_sim::ComponentDesc]) -> bool {
    let in_range =
        |x: &Declared| components.iter().any(|c| c.id() == x.component && usize::from(x.field) < c.fields().len());
    d.len() <= MAX_DECLARED
        && d.windows(2).all(|w| (w[0].component, w[0].field) < (w[1].component, w[1].field))
        && d.iter().all(|x| in_range(x) && !matches!(x.row.selector, Selector::Member(_)))
}

/// A declared mode's bytes, in a `Register` and in a pending commit's record: component `u128` LE, field `u16` LE,
/// then the field modes table's value bytes (34).
pub(crate) fn declared_bytes(out: &mut Vec<u8>, d: &Declared) {
    out.extend_from_slice(&d.component.0.to_le_bytes());
    out.extend_from_slice(&d.field.to_le_bytes());
    out.extend_from_slice(&mode_value_bytes(&d.row));
}

/// [`declared_bytes`]'s inverse for one declared mode (52 bytes); `None` unless canonical and a decoupled or
/// desynchronized row.
pub(crate) fn declared_from(b: &[u8; 52]) -> Option<Declared> {
    let component = ComponentId(u128::from_le_bytes(b[..16].try_into().ok()?));
    let field = u16::from_le_bytes(b[16..18].try_into().ok()?);
    let row = decode_mode(b[18], || b[19..].try_into().ok())??;
    Some(Declared { component, field, row })
}

/// A per-player field's mode (the user's names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mode {
    Decoupled = 1,
    /// Decoupled and locked: never published.
    Desynchronized = 2,
}

impl Mode {
    pub fn from_code(c: u8) -> Option<Mode> {
        match c {
            1 => Some(Mode::Decoupled),
            2 => Some(Mode::Desynchronized),
            _ => None,
        }
    }
}

/// What a shared script's plain read of a decoupled field returns (logic.md 7.1); pe-logic's `feed::Selector`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Selector {
    Latest,
    Any,
    All,
    Sum,
    Average,
    Min,
    Max,
    Member(MemberKey),
    Holder,
    Owner,
}

impl Selector {
    /// Its code and member bytes (zero unless it names a member).
    pub fn code(&self) -> (u8, [u8; 32]) {
        match self {
            Selector::Latest => (0, [0; 32]),
            Selector::Any => (1, [0; 32]),
            Selector::All => (2, [0; 32]),
            Selector::Sum => (3, [0; 32]),
            Selector::Average => (4, [0; 32]),
            Selector::Min => (5, [0; 32]),
            Selector::Max => (6, [0; 32]),
            Selector::Member(m) => (7, m.0),
            Selector::Holder => (8, [0; 32]),
            Selector::Owner => (9, [0; 32]),
        }
    }

    /// The selector a code and member bytes name; `None` for an unknown code, or member bytes on a selector that names
    /// no member (one encoding per selector).
    pub fn from_code(c: u8, member: [u8; 32]) -> Option<Selector> {
        let none = member == [0; 32];
        Some(match c {
            0 if none => Selector::Latest,
            1 if none => Selector::Any,
            2 if none => Selector::All,
            3 if none => Selector::Sum,
            4 if none => Selector::Average,
            5 if none => Selector::Min,
            6 if none => Selector::Max,
            7 => Selector::Member(MemberKey(member)),
            8 if none => Selector::Holder,
            9 if none => Selector::Owner,
            _ => return None,
        })
    }
}

/// A field modes row's key: the component, the field's index in its description (fields in offset order), and the
/// object for an object row (`None`: component-wide).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModeKey {
    pub component: ComponentId,
    pub field: u16,
    pub object: Option<ObjectId>,
}

/// A field modes row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeRow {
    pub mode: Mode,
    pub selector: Selector,
}

/// A feed row's key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FeedKey {
    pub object: ObjectId,
    pub component: ComponentId,
    pub field: u16,
    pub member: MemberKey,
}

/// A member's last published value of a field, and where in the agreed order it was accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedValue {
    pub value: Vec<u8>,
    pub frame: Frame,
    /// Where it stands among the others' of that frame ([`crate::World::index_in`]).
    pub index: u32,
}

/// Both tables.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tables {
    pub modes: Modes,
    pub feed: Feed,
}

/// The field modes: the component-wide rows, and each object's. Finding, writing and comparing an object's rows costs
/// nothing for the other objects that have some.
#[derive(Clone, Debug, Default)]
pub struct Modes {
    wide: BTreeMap<(ComponentId, u16), ModeRow>,
    objects: ByObject<(ComponentId, u16), ModeRow>,
    /// The objects with a row of each component.
    named: Named,
}

impl PartialEq for Modes {
    fn eq(&self, other: &Self) -> bool {
        self.wide == other.wide && self.objects == other.objects
    }
}

impl Modes {
    pub fn get(&self, k: &ModeKey) -> Option<&ModeRow> {
        let at = (k.component, k.field);
        match k.object {
            None => self.wide.get(&at),
            Some(o) => self.objects.get(o, &at),
        }
    }

    pub fn contains_key(&self, k: &ModeKey) -> bool {
        self.get(k).is_some()
    }

    pub fn insert(&mut self, k: ModeKey, row: ModeRow) -> Option<ModeRow> {
        let at = (k.component, k.field);
        let Some(o) = k.object else { return self.wide.insert(at, row) };
        let old = self.objects.insert(o, at, row);
        if old.is_none() {
            self.named.add(k.component, o);
        }
        old
    }

    pub fn remove(&mut self, k: &ModeKey) -> Option<ModeRow> {
        let at = (k.component, k.field);
        let Some(o) = k.object else { return self.wide.remove(&at) };
        let old = self.objects.remove(o, &at)?;
        if !self.objects.of(o).any(|((c, _), _)| *c == k.component) {
            self.named.remove(k.component, o);
        }
        Some(old)
    }

    /// Takes out `object`'s rows; with `None`, the component-wide ones.
    pub(crate) fn drop_of(&mut self, object: Option<ObjectId>) {
        let Some(o) = object else { return self.wide.clear() };
        for (c, _) in self.objects.drop_object(o).keys() {
            self.named.remove(*c, o);
        }
    }

    /// Puts in all of `rows`.
    pub(crate) fn add(&mut self, rows: Modes) {
        if self.is_empty() {
            *self = rows;
            return;
        }
        for (k, r) in rows.iter() {
            self.insert(k, *r);
        }
    }

    /// Every row: the component-wide ones, then each object's.
    pub fn iter(&self) -> impl Iterator<Item = (ModeKey, &ModeRow)> + '_ {
        let wide = self.wide.iter().map(|(&(component, field), r)| (ModeKey { component, field, object: None }, r));
        wide.chain(
            self.objects
                .iter()
                .map(|(object, &(component, field), r)| (ModeKey { component, field, object: Some(object) }, r)),
        )
    }

    pub fn keys(&self) -> impl Iterator<Item = ModeKey> + '_ {
        self.iter().map(|(k, _)| k)
    }

    /// The object rows of `object`, in key order.
    pub fn of(&self, object: ObjectId) -> impl Iterator<Item = (ModeKey, ModeRow)> + '_ {
        let key = move |(component, field)| ModeKey { component, field, object: Some(object) };
        self.objects.of(object).map(move |(&at, r)| (key(at), *r))
    }

    /// The objects whose rows differ from those in `before`. It costs what differs.
    pub(crate) fn changed_objects(&self, before: &Modes) -> Vec<ObjectId> {
        self.objects.changed_since(&before.objects)
    }

    pub(crate) fn same_wide(&self, other: &Modes) -> bool {
        self.wide == other.wide
    }

    pub fn len(&self) -> usize {
        self.wide.len() + self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Puts out the component-wide rows of `components`.
    pub(crate) fn clear_wide(&mut self, components: &[ComponentId]) {
        self.wide.retain(|(c, _), _| !components.contains(c));
    }
}

impl FromIterator<(ModeKey, ModeRow)> for Modes {
    fn from_iter<I: IntoIterator<Item = (ModeKey, ModeRow)>>(rows: I) -> Modes {
        let mut m = Modes::default();
        for (k, r) in rows {
            m.insert(k, r);
        }
        m
    }
}

/// The published values, each object's together, as [`Modes`]' object rows.
#[derive(Clone, Debug, Default)]
pub struct Feed {
    objects: ByObject<(ComponentId, u16, MemberKey), FeedValue>,
    /// The objects with a value of each component.
    named: Named,
}

impl PartialEq for Feed {
    fn eq(&self, other: &Self) -> bool {
        self.objects == other.objects
    }
}

impl Feed {
    pub fn get(&self, k: &FeedKey) -> Option<&FeedValue> {
        self.objects.get(k.object, &(k.component, k.field, k.member))
    }

    pub fn insert(&mut self, k: FeedKey, v: FeedValue) -> Option<FeedValue> {
        let old = self.objects.insert(k.object, (k.component, k.field, k.member), v);
        if old.is_none() {
            self.named.add(k.component, k.object);
        }
        old
    }

    pub fn remove(&mut self, k: &FeedKey) -> Option<FeedValue> {
        let old = self.objects.remove(k.object, &(k.component, k.field, k.member))?;
        if !self.objects.of(k.object).any(|((c, ..), _)| *c == k.component) {
            self.named.remove(k.component, k.object);
        }
        Some(old)
    }

    /// Puts in all of `rows`.
    pub(crate) fn add(&mut self, rows: Feed) {
        if self.is_empty() {
            *self = rows;
            return;
        }
        for (k, v) in rows.iter() {
            self.insert(k, v.clone());
        }
    }

    /// Takes out every value on `object`.
    pub(crate) fn drop_object(&mut self, object: ObjectId) {
        for (c, ..) in self.objects.drop_object(object).keys() {
            self.named.remove(*c, object);
        }
    }

    /// Every value, by object, component, field and member.
    pub fn iter(&self) -> impl Iterator<Item = (FeedKey, &FeedValue)> + '_ {
        self.objects
            .iter()
            .map(|(object, &(component, field, member), v)| (FeedKey { object, component, field, member }, v))
    }

    pub fn keys(&self) -> impl Iterator<Item = FeedKey> + '_ {
        self.iter().map(|(k, _)| k)
    }

    /// The values on `object`, in key order.
    pub fn of(&self, object: ObjectId) -> impl Iterator<Item = (FeedKey, &FeedValue)> + '_ {
        let key = move |(component, field, member)| FeedKey { object, component, field, member };
        self.objects.of(object).map(move |(&at, v)| (key(at), v))
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The objects whose values differ between the two, in id order.
    pub fn changed_since(&self, before: &Feed) -> Vec<ObjectId> {
        self.objects.changed_since(&before.objects)
    }
}

impl std::ops::Index<&FeedKey> for Feed {
    type Output = FeedValue;
    fn index(&self, k: &FeedKey) -> &FeedValue {
        self.get(k).expect("a published value")
    }
}

impl FromIterator<(FeedKey, FeedValue)> for Feed {
    fn from_iter<I: IntoIterator<Item = (FeedKey, FeedValue)>>(rows: I) -> Feed {
        let mut f = Feed::default();
        for (k, v) in rows {
            f.insert(k, v);
        }
        f
    }
}

impl Tables {
    /// The mode of a field on an object: its object row, else its component-wide row, else synchronized (`None`).
    pub fn mode_of(&self, object: ObjectId, component: ComponentId, field: u16) -> Option<ModeRow> {
        let row = |object| self.modes.get(&ModeKey { component, field, object }).copied();
        row(Some(object)).or_else(|| row(None))
    }

    /// The per-player fields of `component` on `object`, by field index, for a component of `fields` fields: each
    /// object row, and each component-wide row no object row overrides. Two lookups a field, whatever other objects
    /// have rows of the component (the runner asks once per row of a column, @shader-reviewer).
    pub fn fields_of(&self, object: ObjectId, component: ComponentId, fields: u16) -> Vec<(u16, ModeRow)> {
        (0..fields).filter_map(|field| self.mode_of(object, component, field).map(|r| (field, r))).collect()
    }

    /// The component-wide rows of `components` as declared modes, in (component, field) order.
    pub fn declared_of(&self, components: &[ComponentId]) -> Vec<Declared> {
        (self.modes.wide.iter())
            .filter(|((c, _), _)| components.contains(c))
            .map(|(&(component, field), r)| Declared { component, field, row: *r })
            .collect()
    }

    /// The objects with a mode row or a published value of any of `components`, in id order.
    pub(crate) fn objects_with(&self, components: &[ComponentId]) -> BTreeSet<ObjectId> {
        let mut out = self.modes.named.of_any(components);
        out.append(&mut self.feed.named.of_any(components));
        out
    }

    /// Whether `object`'s own rows are found by their components.
    pub(crate) fn fits(&self, object: ObjectId) -> bool {
        self.modes.objects.of(object).all(|((c, _), _)| self.modes.named.holds(*c, object))
            && self.feed.objects.of(object).all(|((c, ..), _)| self.feed.named.holds(*c, object))
    }

    /// Lets `object`'s own rows be found by their components again.
    pub(crate) fn name_anew(&mut self, object: ObjectId) {
        let modes: Vec<ComponentId> = self.modes.objects.of(object).map(|((c, _), _)| *c).collect();
        modes.into_iter().for_each(|c| self.modes.named.add(c, object));
        let values: Vec<ComponentId> = self.feed.objects.of(object).map(|((c, ..), _)| *c).collect();
        values.into_iter().for_each(|c| self.feed.named.add(c, object));
    }

    /// Whether any object has a per-player field of `component`.
    pub fn any(&self, component: ComponentId) -> bool {
        let mut wide = self.modes.wide.range((component, 0)..);
        self.modes.named.has(component) || wide.next().is_some_and(|((c, _), _)| *c == component)
    }

    /// The objects with a mode row of their own for a field of `component`, in id order; `None` where a row stands for
    /// the whole component.
    pub fn objects_of(&self, component: ComponentId) -> Option<Vec<ObjectId>> {
        let wide = self.modes.wide.range((component, 0)..).next().is_some_and(|((c, _), _)| *c == component);
        (!wide).then(|| self.modes.named.of(component).collect())
    }

    /// Every member's published value of one field.
    pub fn feed_of(&self, object: ObjectId, component: ComponentId, field: u16) -> Vec<(MemberKey, &FeedValue)> {
        (self.feed.of(object))
            .filter(|(k, _)| k.component == component && k.field == field)
            .map(|(k, v)| (k.member, v))
            .collect()
    }

    /// The object rows of `object`: at most [`MAX_PER_OBJECT`].
    pub fn object_rows(&self, object: ObjectId) -> usize {
        self.modes.of(object).count()
    }

    /// Drops an object's rows in both tables (a delete): its object mode rows, returned for its tombstone, and its
    /// feed rows, which an undelete doesn't bring back (they are inputs; the next publish refills them).
    pub fn drop_object(&mut self, object: ObjectId) -> Vec<(ModeKey, ModeRow)> {
        let gone: Vec<_> = self.modes.of(object).collect();
        for (k, _) in &gone {
            self.modes.remove(k);
        }
        self.feed.drop_object(object);
        gone
    }

    /// Whether `object` has a row in either table.
    pub fn names(&self, object: ObjectId) -> bool {
        self.modes.objects.has(object) || self.feed.objects.has(object)
    }

    /// The objects whose mode rows differ from `before`'s, in id order. Component-wide rows are no object's.
    pub(crate) fn modes_changed_since(&self, before: &Tables) -> Vec<ObjectId> {
        self.modes.objects.changed_since(&before.modes.objects)
    }

    /// The field modes table's entries (6.6): key `component u128 BE ‖ field u16 BE ‖ scope u8 ‖ object u128 BE
    /// (zero for scope 0)`, value `mode u8 ‖ selector u8 ‖ member (32)`. In key order.
    pub fn mode_entries(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut e: Vec<_> = self.modes.iter().map(|(k, r)| (mode_key_bytes(&k), mode_value_bytes(r))).collect();
        e.sort_unstable();
        e
    }

    /// [`Tables::mode_entries`] of the component-wide rows, which no object's row names.
    pub(crate) fn wide_mode_entries(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let entry = |(&(component, field), r): (&(ComponentId, u16), &ModeRow)| {
            (mode_key_bytes(&ModeKey { component, field, object: None }), mode_value_bytes(r))
        };
        self.modes.wide.iter().map(entry).collect()
    }

    /// The leaves of the field modes' trie after `after`, or all of them: the zero id's for the component-wide rows, then
    /// each object with rows of its own.
    pub(crate) fn mode_leaves_after(&self, after: Option<ObjectId>) -> impl Iterator<Item = ObjectId> + '_ {
        let wide = after.is_none() && !self.modes.wide.is_empty();
        wide.then_some(ObjectId::NONE).into_iter().chain(self.modes.objects.objects_after(after))
    }

    /// The objects with a published value after `after`, or all of them.
    pub(crate) fn feed_objects_after(&self, after: Option<ObjectId>) -> impl Iterator<Item = ObjectId> + '_ {
        self.feed.objects.objects_after(after)
    }

    /// Whether the component-wide rows are `before`'s.
    pub(crate) fn same_wide_modes(&self, before: &Tables) -> bool {
        self.modes.wide == before.modes.wide
    }

    /// [`Tables::mode_entries`] of `object`'s own rows.
    pub(crate) fn mode_entries_of(&self, object: ObjectId) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.modes.of(object).map(|(k, r)| (mode_key_bytes(&k), mode_value_bytes(&r))).collect()
    }

    /// The feed table's entries (6.6): key `object u128 BE ‖ component u128 BE ‖ field u16 BE ‖ member (32)`, value
    /// `value bytes ‖ frame u64 LE ‖ index u32 LE`.
    pub fn feed_entries(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.feed.iter().map(feed_entry).collect()
    }

    /// [`Tables::feed_entries`] of `object`.
    pub(crate) fn feed_entries_of(&self, object: ObjectId) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.feed.of(object).map(feed_entry).collect()
    }

    /// The field modes table from its entries; `None` if one doesn't decode canonically.
    pub fn modes_from(entries: &[(&[u8], &[u8])]) -> Option<Modes> {
        let mut m = Modes::default();
        for (k, v) in entries {
            if k.len() != 35 || v.len() != 34 {
                return None;
            }
            let component = ComponentId(u128::from_be_bytes(k[..16].try_into().ok()?));
            let field = u16::from_be_bytes(k[16..18].try_into().ok()?);
            let o = u128::from_be_bytes(k[19..35].try_into().ok()?);
            let object = match k[18] {
                0 if o == 0 => None,
                1 => Some(ObjectId::from_u128(o)),
                _ => return None,
            };
            let row = ModeRow {
                mode: Mode::from_code(v[0])?,
                selector: Selector::from_code(v[1], v[2..34].try_into().ok()?)?,
            };
            let key = ModeKey { component, field, object };
            if mode_key_bytes(&key) != *k || m.insert(key, row).is_some() {
                return None;
            }
        }
        // The cap per object (16), as a live table holds it, so a world accepted here is one whose tombstones (which
        // hold an object's rows) decode again after a delete (@world-model's M3).
        let mut per: BTreeMap<ObjectId, usize> = BTreeMap::new();
        for k in m.keys() {
            if let Some(o) = k.object {
                let n = per.entry(o).or_default();
                *n += 1;
                if *n > MAX_PER_OBJECT {
                    return None;
                }
            }
        }
        Some(m)
    }

    /// The feed table from its entries; `None` if one doesn't decode.
    pub fn feed_from(entries: &[(&[u8], &[u8])]) -> Option<Feed> {
        let mut m = Feed::default();
        for (k, v) in entries {
            if k.len() != 66 || v.len() < 12 || v.len() - 12 > MAX_VALUE {
                return None;
            }
            let key = FeedKey {
                object: ObjectId::from_u128(u128::from_be_bytes(k[..16].try_into().ok()?)),
                component: ComponentId(u128::from_be_bytes(k[16..32].try_into().ok()?)),
                field: u16::from_be_bytes(k[32..34].try_into().ok()?),
                member: MemberKey(k[34..66].try_into().ok()?),
            };
            let n = v.len() - 12;
            let value = FeedValue {
                value: v[..n].to_vec(),
                frame: Frame(u64::from_le_bytes(v[n..n + 8].try_into().ok()?)),
                index: u32::from_le_bytes(v[n + 8..].try_into().ok()?),
            };
            if m.insert(key, value).is_some() {
                return None;
            }
        }
        Some(m)
    }
}

/// Why a component's fields may not be per-player (logic.md 7.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotPerPlayer {
    /// The fixed step reads it (the user's ruling, 2026-11-29): transforms, the tree, physics, hands and bodies.
    StepRead,
    /// The world's own rules read it (edit rights, limits, who may join), always as the shared value, so a per-player
    /// value would show a player a rule that doesn't apply to them (@coordinator-opus, 2026-11-30).
    RuleRead,
    /// A rule spans it and other fields of its row, which a row assembled field by field can break: a script would
    /// read a row that can't exist (@coordinator-opus, 2026-12-01).
    CrossField,
    /// An enum stored as a number: a gathered value (two spots summed) would read as another variant.
    Enum,
    /// Reserved, always 0 until it is given a meaning: padding in all but name.
    Reserved,
}

/// What no field mode may name, each with why: a whole component (`None`) or one field of it. The one list to change
/// when a ruling moves one.
pub(crate) const NOT_PER_PLAYER: [(ComponentId, Option<&str>, NotPerPlayer); 34] = {
    use crate::components::ids;
    use NotPerPlayer::{CrossField, Enum, Reserved, RuleRead, StepRead};
    [
        (ComponentId::NODE, None, StepRead),
        (ComponentId::TRANSFORM, None, StepRead),
        // A root named "Templates" makes its subtree inert (templates.rs), whatever opens references later.
        (ids::NAME, None, StepRead),
        (ids::BODY_STATE, None, StepRead),
        (ids::HAND, None, StepRead),
        (ids::SIM_SIZE, None, StepRead),
        (ids::PLAYER, None, StepRead),
        // Everyone sees one name for a player, and tells two alike apart by it.
        (ids::PLAYER_NAME, None, RuleRead),
        (ids::PROTECTION, None, RuleRead),
        (ids::MADE, None, RuleRead),
        (ids::LIMITS, None, RuleRead),
        (ids::ACCESS, None, RuleRead),
        (ids::INVITED, None, RuleRead),
        (ids::SCRIPTS_HELD, None, RuleRead),
        (ids::SIM_RANGE, None, RuleRead),
        (ids::LIGHT, Some("kind"), Enum),
        // `Light::invalid_angle`: a spot's 0 <= inner <= outer <= pi/2, any other kind's angles 0.
        (ids::LIGHT, Some("inner_angle"), CrossField),
        (ids::LIGHT, Some("outer_angle"), CrossField),
        (ids::SOUND, Some("kind"), Enum),
        (ids::SOUND, Some("generator"), Enum),
        // Bits: a gathered value (two summed) would set others.
        (ids::SOUND, Some("flags"), Enum),
        // `Sound::invalid_field`: the generator decides how many are used, their range, and that the rest are 0.
        (ids::SOUND, Some("params"), CrossField),
        // `File`: its length and kind describe its content, one file for everyone.
        (ids::FILE, None, CrossField),
        // `Playback`: a position means nothing without its anchor, and every write settles the whole row (3.2).
        (ids::PLAYBACK, None, CrossField),
        // `Playlist`: its clips, their lengths and the gap make one cycle.
        (ids::PLAYLIST, None, CrossField),
        // What is solid and how it moves, until a player's own collider is built (component-fields design, section 5).
        (ids::COLLIDER, None, StepRead),
        (ids::RIGID_BODY, None, StepRead),
        (ids::ACTIVE, None, StepRead),
        // The shader says which inputs count.
        (ids::MATERIAL, Some("shader"), CrossField),
        (ids::MATERIAL, Some("blend"), Enum),
        (ids::STANDARD, Some("flags"), Enum),
        (ids::FOLDER, Some("flags"), Reserved),
        (ids::ONE_THING, Some("flags"), Reserved),
        (ids::SEPARATE, Some("flags"), Reserved),
    ]
};

/// Why field `f` of component `c` may not be per-player, if [`NOT_PER_PLAYER`] says so.
pub(crate) fn not_per_player(c: ComponentId, f: &str) -> Option<NotPerPlayer> {
    NOT_PER_PLAYER.iter().find(|&&(n, field, _)| n == c && field.is_none_or(|x| x == f)).map(|&(_, _, why)| why)
}

/// Whether a field of this kind may be per-player: a value, never a reference. An object or blob reference must keep
/// its target alive and fetched for each player, which the existence and blob rules don't cover yet (a later ruling,
/// @coordinator-opus 2026-11-30).
pub(crate) fn value_kind(kind: pe_sim::FieldKind) -> bool {
    use pe_sim::FieldKind as K;
    !matches!(kind, K::ObjectRef | K::BlobRef | K::SimBlobRef)
}

/// Whether a field of this kind is a number, for the gathering selectors (sum, average, min, max).
pub(crate) fn number_kind(kind: pe_sim::FieldKind) -> bool {
    use pe_sim::FieldKind as K;
    matches!(kind, K::U8 | K::U16 | K::U32 | K::U64 | K::I8 | K::I16 | K::I32 | K::I64 | K::F32 | K::F64)
}

/// The per-player tables as a logic stage reads them (logic.md 7.4): a snapshot at the stage's start, with what the
/// selectors need from the rest of the world. [`crate::World::per_player_view`] makes it.
#[derive(Clone, Debug)]
pub struct PerPlayerView {
    pub tables: std::sync::Arc<Tables>,
    /// The world's members, in key order (Q-A2's member order).
    pub members: Vec<MemberKey>,
    /// Each held object's holder (the claims table).
    pub holders: BTreeMap<ObjectId, MemberKey>,
    /// The state at the stage's start, which shares its rows with the world: what [`PerPlayerView::owner`] reads.
    store: pe_sim::SimStore,
}

impl PerPlayerView {
    /// The owner of `object` (world-model.md 7.8: its own `Protection`'s, else its nearest protected ancestor's).
    pub fn owner(&self, object: ObjectId) -> Option<MemberKey> {
        crate::apply::protector(&self.store, object)
    }
}

impl PerPlayerView {
    /// The objects of which a per-player field may read otherwise than under `was`, in id order; `None` if any object's
    /// may: someone joined or left, or a mode for a whole component changed. It costs what changed between the two, and
    /// the held objects.
    pub fn changed_since(&self, was: &PerPlayerView) -> Option<Vec<ObjectId>> {
        if self.members != was.members || self.tables.modes.wide != was.tables.modes.wide {
            return None;
        }
        let mut out: BTreeSet<ObjectId> = BTreeSet::new();
        // Every stage has a view of its own, mostly of the same tables.
        if !std::sync::Arc::ptr_eq(&self.tables, &was.tables) {
            out.extend(self.tables.modes.objects.changed_since(&was.tables.modes.objects));
            out.extend(self.tables.feed.changed_since(&was.tables.feed));
        }
        let holder = |v: &PerPlayerView, o| v.holders.get(o).copied();
        out.extend(self.holders.keys().chain(was.holders.keys()).filter(|o| holder(self, o) != holder(was, o)));
        // An object's owner changes with its own protection, or with one above it that came, went or is another now.
        let protection = crate::components::ids::PROTECTION;
        let kept = was.store.keep_columns(&[protection, ComponentId::NODE]);
        let mut tops = self.store.changed_rows(&kept, protection);
        // Of a `Node` row only the parent counts: an edit of any row writes it too.
        let mut moved = self.store.changed_rows(&kept, ComponentId::NODE);
        moved.retain(|&o| self.store.parent(o) != was.store.parent(o));
        tops.append(&mut moved);
        let mut below = BTreeSet::new();
        while let Some(o) = tops.pop() {
            if below.insert(o) {
                tops.extend(self.store.children(o));
            }
        }
        out.extend(below.into_iter().filter(|&o| self.tables.feed.of(o).next().is_some()));
        Some(out.into_iter().collect())
    }
}

impl crate::World {
    /// The stage's [`PerPlayerView`], or `None` when no field is per-player anywhere, so the runner skips the
    /// per-player path entirely.
    pub fn per_player_view(&self) -> Option<PerPlayerView> {
        if self.per_player.modes.is_empty() {
            return None;
        }
        Some(PerPlayerView {
            tables: std::sync::Arc::clone(&self.per_player),
            members: self.members.keys().copied().collect(),
            // In a part: of what is here, for what is here.
            holders: self.claims.iter().map(|(o, c)| (*o, c.member)).collect(),
            store: self.store.clone(),
        })
    }
}

/// Whether field `f` of component `c` may be per-player (logic.md 7.4; the user's ruling of 2026-11-29, "arbitrary
/// fields on components ought to be decoupleable in isolation of scripts writing to them or not"): any value field of
/// any component, a script's or the engine's, except a script's tag (`tag`), a component in [`NOT_PER_PLAYER`] and a
/// reference ([`value_kind`]). Padding never.
pub(crate) fn eligible(c: ComponentId, tag: bool, f: &pe_sim::FieldDesc) -> bool {
    !f.name.starts_with('_') && !tag && value_kind(f.kind) && not_per_player(c, &f.name).is_none()
}

/// Whether `selector` reads a field of this kind (logic.md 7.4): any and all gather bools; sum, average, min and max
/// gather numbers (a colour is numbers); the rest pick one value, so they read any kind.
pub(crate) fn selector_fits(selector: Selector, f: &pe_sim::FieldDesc) -> bool {
    use pe_sim::FieldKind as K;
    match selector {
        Selector::Any | Selector::All => f.kind == K::Bool,
        Selector::Sum | Selector::Average | Selector::Min | Selector::Max => number_kind(f.kind),
        Selector::Latest | Selector::Member(_) | Selector::Holder | Selector::Owner => true,
    }
}

/// Whether a value of `f` fits what mode `r` needs of it: a decoupled field's is published, so it is at most
/// [`MAX_VALUE`] bytes. A desynchronized one never leaves its machine, so any size does. Checked where a mode is set,
/// not in a stored table: a world saved with a longer decoupled field still opens, and reads its base value.
pub(crate) fn value_fits(r: &ModeRow, f: &pe_sim::FieldDesc) -> bool {
    r.mode != Mode::Decoupled || value_bytes(f) <= MAX_VALUE as u64
}

fn value_bytes(f: &pe_sim::FieldDesc) -> u64 {
    u64::from(f.kind.size()) * u64::from(f.count)
}

/// Why a script version declaring `modes` on `components` would be refused for a decoupled field too long to publish
/// ([`MAX_VALUE`]), for its author; `None` if every one fits. The first such field, in `modes`' order.
pub fn too_long(components: &[pe_sim::ComponentDesc], modes: &[Declared]) -> Option<String> {
    modes.iter().find_map(|d| {
        let c = components.iter().find(|c| c.id() == d.component)?;
        let f = c.fields().get(usize::from(d.field))?;
        (!value_fits(&d.row, f)).then(|| {
            format!(
                "{}.{} is decoupled and {} bytes long; a published value is at most {MAX_VALUE} bytes.",
                c.name(),
                f.name,
                value_bytes(f)
            )
        })
    })
}

/// A `SetFieldMode`'s mode in its op (world-model.md 6.6's value bytes, or a lone 0 for synchronized): canonical, so
/// a desynchronized mode carries the latest selector, which it never reads.
pub(crate) fn encode_mode(out: &mut Vec<u8>, mode: &Option<ModeRow>) {
    match mode {
        None => out.push(0),
        Some(r) => out.extend_from_slice(&mode_value_bytes(r)),
    }
}

/// [`encode_mode`]'s inverse; `None` (the outer one) for bytes that aren't canonical.
pub(crate) fn decode_mode(first: u8, rest: impl FnOnce() -> Option<[u8; 33]>) -> Option<Option<ModeRow>> {
    if first == 0 {
        return Some(None);
    }
    let mode = Mode::from_code(first)?;
    let b = rest()?;
    let selector = Selector::from_code(b[0], b[1..].try_into().ok()?)?;
    if mode == Mode::Desynchronized && selector != Selector::Latest {
        return None;
    }
    Some(Some(ModeRow { mode, selector }))
}

impl Tables {
    /// The rows that name no object: whole components' modes.
    pub(crate) fn of_no_object(&self) -> Tables {
        Tables { modes: Modes { wide: self.modes.wide.clone(), ..Modes::default() }, feed: Feed::default() }
    }

    /// These, with the rows that name no object as `from` has them.
    pub(crate) fn with_no_object_of(&self, from: &Tables) -> Tables {
        Tables { modes: Modes { wide: from.modes.wide.clone(), ..self.modes.clone() }, feed: self.feed.clone() }
    }
}

/// A delete's tombstones take their objects' object-scope mode rows, and the objects' rows leave both tables
/// (world-model.md 7.5; @world-model). A no-op, with no copy of the tables, when none has any.
pub(crate) fn bury(tables: &mut std::sync::Arc<Tables>, stones: &mut [(ObjectId, crate::world::Tombstone)]) {
    if !stones.iter().any(|(o, _)| tables.names(*o)) {
        return;
    }
    let t = std::sync::Arc::make_mut(tables);
    for (o, stone) in stones.iter_mut() {
        stone.modes = t.drop_object(*o);
    }
}

/// A put-back's copy of one object's rows of both tables (`crate::putback`): its object-scope mode rows and its feed
/// values become `from`'s, or none. A component-wide row is the component's and stays. No copy of the tables if
/// nothing differs.
pub(crate) fn copy_object(tables: &mut std::sync::Arc<Tables>, from: &Tables, x: ObjectId) {
    if tables.modes.of(x).eq(from.modes.of(x)) && tables.feed.of(x).eq(from.feed.of(x)) {
        return;
    }
    let t = std::sync::Arc::make_mut(tables);
    t.drop_object(x);
    for (k, r) in from.modes.of(x) {
        t.modes.insert(k, r);
    }
    for (k, v) in from.feed.of(x) {
        t.feed.insert(k, v.clone());
    }
}

/// An undelete puts an object's mode rows back from its tombstone.
pub(crate) fn unbury(tables: &mut std::sync::Arc<Tables>, modes: &[(ModeKey, ModeRow)]) {
    if modes.is_empty() {
        return;
    }
    let t = std::sync::Arc::make_mut(tables);
    for (k, r) in modes {
        t.modes.insert(*k, *r);
    }
}

/// A tombstone's mode rows in its record (6.6): nothing when it has none; otherwise a count `u32`, then each row's
/// key and value bytes as the field modes table has them.
pub(crate) fn tombstone_modes_bytes(out: &mut Vec<u8>, modes: &[(ModeKey, ModeRow)]) {
    if modes.is_empty() {
        return;
    }
    out.extend_from_slice(&(modes.len() as u32).to_le_bytes());
    for (k, r) in modes {
        out.extend_from_slice(&mode_key_bytes(k));
        out.extend_from_slice(&mode_value_bytes(r));
    }
}

/// The length [`tombstone_modes_bytes`] writes.
pub(crate) fn tombstone_modes_len(modes: &[(ModeKey, ModeRow)]) -> usize {
    if modes.is_empty() { 0 } else { 4 + modes.len() * (35 + 34) }
}

fn mode_key_bytes(k: &ModeKey) -> Vec<u8> {
    let mut b = k.component.0.to_be_bytes().to_vec();
    b.extend_from_slice(&k.field.to_be_bytes());
    match k.object {
        None => {
            b.push(0);
            b.extend_from_slice(&[0; 16]);
        }
        Some(o) => {
            b.push(1);
            b.extend_from_slice(&o.to_u128().to_be_bytes());
        }
    }
    b
}

fn feed_entry((k, v): (FeedKey, &FeedValue)) -> (Vec<u8>, Vec<u8>) {
    let mut key = k.object.to_u128().to_be_bytes().to_vec();
    key.extend_from_slice(&k.component.0.to_be_bytes());
    key.extend_from_slice(&k.field.to_be_bytes());
    key.extend_from_slice(&k.member.0);
    let mut val = v.value.clone();
    val.extend_from_slice(&v.frame.0.to_le_bytes());
    val.extend_from_slice(&v.index.to_le_bytes());
    (key, val)
}

fn mode_value_bytes(r: &ModeRow) -> Vec<u8> {
    let (code, member) = r.selector.code();
    let mut b = vec![r.mode as u8, code];
    b.extend_from_slice(&member);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables() -> Tables {
        let mut t = Tables::default();
        let c = ComponentId(2000);
        let o = ObjectId::from_u128(5);
        t.modes.insert(
            ModeKey { component: c, field: 1, object: None },
            ModeRow { mode: Mode::Decoupled, selector: Selector::Latest },
        );
        t.modes.insert(
            ModeKey { component: c, field: 1, object: Some(o) },
            ModeRow { mode: Mode::Desynchronized, selector: Selector::Member(MemberKey([3; 32])) },
        );
        t.modes.insert(
            ModeKey { component: ComponentId(2001), field: 0, object: Some(o) },
            ModeRow { mode: Mode::Decoupled, selector: Selector::Any },
        );
        t.feed.insert(
            FeedKey { object: o, component: c, field: 1, member: MemberKey([1; 32]) },
            FeedValue { value: vec![1, 2, 3, 4], frame: Frame(9), index: 2 },
        );
        t
    }

    #[test]
    fn the_objects_with_a_mode_of_their_own_are_named_unless_the_whole_component_has_one() {
        let (mut t, o) = (tables(), ObjectId::from_u128);
        assert_eq!(t.objects_of(ComponentId(2000)), None, "a component-wide row");
        assert_eq!(t.objects_of(ComponentId(2001)), Some(vec![o(5)]));
        assert_eq!(t.objects_of(ComponentId(2002)), Some(vec![]));
        let row = ModeRow { mode: Mode::Decoupled, selector: Selector::Any };
        for (field, object) in [(1, 9), (1, 3), (2, 9)] {
            t.modes.insert(ModeKey { component: ComponentId(2001), field, object: Some(o(object)) }, row);
        }
        assert_eq!(t.objects_of(ComponentId(2001)), Some(vec![o(3), o(5), o(9)]));
    }

    /// Every engine component is either in [`NOT_PER_PLAYER`] or open (the 11-29 ruling), so a new one needs a
    /// decision here; an open one's value fields are eligible, its references and padding never, and an excluded
    /// one's fields never.
    #[test]
    fn every_engine_component_is_open_or_excluded_by_name() {
        use crate::components::{
            Access, Folder, Invited, Limits, Made, Player, PlayerName, ScriptsHeld, SimRange, Starter,
        };
        use pe_sim::Component;
        let mut descs: Vec<pe_sim::ComponentDesc> = crate::components::engine_registry().iter().cloned().collect();
        descs.extend([
            Limits::desc(),
            Folder::desc(),
            Starter::desc(),
            Access::desc(),
            Invited::desc(),
            ScriptsHeld::desc(),
            SimRange::desc(),
            Made::desc(),
            Player::desc(),
            PlayerName::desc(),
        ]);
        let open = ["Light", "Sound", "Folder", "Starter", "Renderer", "Material", "Standard", "OneThing", "Separate"];
        // A whole component's entry; a field's entry is checked per field below.
        let excluded = |c| NOT_PER_PLAYER.iter().find(|&&(n, f, _)| n == c && f.is_none()).map(|&(_, _, why)| why);
        // Every engine id is described here, so a new engine component fails until it is classified.
        let ids: Vec<u128> = descs.iter().map(|d| d.id().0).collect();
        assert_eq!(ids.len(), descs.len());
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        let last = crate::components::ids::LAST.0;
        let reserved: Vec<u128> =
            (crate::components::ids::RESERVED.iter().chain(&crate::components::old::IDS)).map(|c| c.0).collect();
        let all: Vec<u128> = (1..=last).filter(|c| !reserved.contains(c)).collect();
        assert_eq!(sorted, all, "the engine's components are ids 1..={last} but the reserved ones");
        for d in &descs {
            assert!(
                excluded(d.id()).is_some() != open.contains(&d.name()),
                "{} is neither open nor excluded, or both",
                d.name()
            );
            for f in d.fields() {
                let want = not_per_player(d.id(), &f.name).is_none() && value_kind(f.kind) && !f.name.starts_with('_');
                assert_eq!(eligible(d.id(), false, f), want, "{}.{}", d.name(), f.name);
                assert!(!eligible(d.id(), true, f), "a tag's field is never per-player");
            }
        }
        assert_eq!(excluded(crate::components::ids::ACCESS), Some(NotPerPlayer::RuleRead));
        assert_eq!(excluded(ComponentId::TRANSFORM), Some(NotPerPlayer::StepRead));
        // A field's entry names a real field of its component, and its component is open.
        for &(c, field, _) in NOT_PER_PLAYER.iter().filter(|e| e.1.is_some()) {
            let d = descs.iter().find(|d| d.id() == c).expect("an engine component");
            assert!(d.fields().iter().any(|f| Some(f.name.as_str()) == field), "{}.{field:?}", d.name());
            assert!(excluded(c).is_none(), "{} is excluded whole", d.name());
        }
        let light = descs.iter().find(|d| d.name() == "Light").unwrap();
        let open_light: Vec<&str> =
            light.fields().iter().filter(|f| eligible(light.id(), false, f)).map(|f| f.name.as_str()).collect();
        assert_eq!(open_light, ["intensity", "range", "color"]);
        assert_eq!(not_per_player(light.id(), "kind"), Some(NotPerPlayer::Enum));
        assert_eq!(not_per_player(crate::components::ids::FOLDER, "flags"), Some(NotPerPlayer::Reserved));
        let name = descs.iter().find(|d| d.name() == "Name").unwrap();
        assert!(!eligible(name.id(), false, &name.fields()[0]), "the step reads a name");
    }

    #[test]
    fn the_tables_round_trip_through_their_entries() {
        let t = tables();
        let m = t.mode_entries();
        let m: Vec<(&[u8], &[u8])> = m.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(Tables::modes_from(&m).unwrap(), t.modes);
        let f = t.feed_entries();
        let f: Vec<(&[u8], &[u8])> = f.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(Tables::feed_from(&f).unwrap(), t.feed);
        // The hashed record is in key order.
        let keys: Vec<_> = t.mode_entries().into_iter().map(|(k, _)| k).collect();
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn an_object_row_overrides_the_component_wide_one() {
        let t = tables();
        let (c, o) = (ComponentId(2000), ObjectId::from_u128(5));
        assert_eq!(t.mode_of(o, c, 1).unwrap().mode, Mode::Desynchronized);
        assert_eq!(t.mode_of(ObjectId::from_u128(6), c, 1).unwrap().mode, Mode::Decoupled);
        assert_eq!(t.mode_of(o, c, 0), None);
        assert_eq!(t.fields_of(o, c, 4).len(), 1);
        assert!(t.any(c) && t.any(ComponentId(2001)) && !t.any(ComponentId(1999)));
    }

    #[test]
    fn fields_of_looks_up_its_own_fields_among_many_objects_rows() {
        // Hundreds of objects with object rows on one component (@shader-reviewer): each object's answer is its own
        // rows over the component-wide ones, found by lookup, not by walking the others' rows.
        let mut t = tables();
        let c = ComponentId(2000);
        let own = ModeRow { mode: Mode::Decoupled, selector: Selector::Sum };
        for i in 100..400 {
            t.modes.insert(ModeKey { component: c, field: 2, object: Some(ObjectId::from_u128(i)) }, own);
        }
        let wide = ModeRow { mode: Mode::Decoupled, selector: Selector::Latest };
        for i in 100..400 {
            assert_eq!(t.fields_of(ObjectId::from_u128(i), c, 3), vec![(1, wide), (2, own)], "object {i}");
        }
        assert_eq!(t.fields_of(ObjectId::from_u128(7), c, 3), vec![(1, wide)], "an object without rows");
        assert_eq!(t.fields_of(ObjectId::from_u128(150), c, 2), vec![(1, wide)], "only the description's fields");
    }

    #[test]
    fn a_delete_takes_both_tables_rows() {
        let mut t = tables();
        let o = ObjectId::from_u128(5);
        let gone = t.drop_object(o);
        assert_eq!(gone.len(), 2);
        assert!(t.feed.is_empty());
        assert_eq!(t.modes.len(), 1, "the component-wide row stays");
    }

    #[test]
    fn malformed_entries_are_refused() {
        let bad_scope = {
            let mut k = mode_key_bytes(&ModeKey { component: ComponentId(1), field: 0, object: None });
            k[18] = 2;
            k
        };
        let v = mode_value_bytes(&ModeRow { mode: Mode::Decoupled, selector: Selector::Latest });
        assert!(Tables::modes_from(&[(&bad_scope, &v)]).is_none());
        let mut member_on_latest = v.clone();
        member_on_latest[2] = 1;
        let k = mode_key_bytes(&ModeKey { component: ComponentId(1), field: 0, object: None });
        assert!(Tables::modes_from(&[(&k, &member_on_latest)]).is_none());
        assert!(Tables::feed_from(&[(&[0u8; 66], &[0u8; 11])]).is_none());
    }

    /// An object whose row isn't found by its component any more is noticed, and found again after.
    #[test]
    fn a_row_no_longer_found_by_its_component_is_noticed() {
        let (object, component) = (ObjectId::from_u128(5), ComponentId(1 << 70));
        let mut t = Tables::default();
        let row = ModeRow { mode: Mode::Decoupled, selector: Selector::Latest };
        t.modes.insert(ModeKey { component, field: 0, object: Some(object) }, row);
        assert!(t.fits(object) && t.fits(ObjectId::from_u128(6)));
        t.modes.named.remove(component, object);
        assert!(!t.fits(object));
        t.name_anew(object);
        assert!(t.fits(object) && t.modes.named.of(component).eq([object]));
    }
}
