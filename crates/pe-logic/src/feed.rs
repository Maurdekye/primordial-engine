//! Per-player fields read by shared scripts (docs/spec/logic.md 7.4; world-model.md 3.7): a per-player field's
//! value enters a shared script as that player's input, and the script stays shared (the user).
//!
//! - **The plain read**: when the runner copies a column in, or answers `pe.get`, a
//!   decoupled field of that object holds its **selector's result**, not the stored base value. Nothing in the
//!   script says so and nothing is rebuilt when a field becomes per-player.
//! - **The selector** (default latest): the published value accepted last in the agreed order, or the base value if
//!   nobody has published; a gather over the agreed member list (Q-A2: every member at this frame, in member order,
//!   a member who never published counting the base value); or one member's value (a named member, the holder, the
//!   owner), the base value if that member has published none.
//! - **A desynchronized field** reads as its base value: nothing a player holds reaches a shared script.
//! - **A write** by a shared script to a decoupled field sets the base value (Q-A3 (a)). A system that
//!   writes the component but leaves the field as it read it writes nothing there: the runner puts the base value
//!   back before it compares the row.
//!
//! The world's tables (the field modes and the feed, pe-world) reach the runner through [`PerPlayer`], a read-only
//! snapshot of the state at the start of the stage, so every answer is a pure function of that state.

use pe_core::{MemberKey, ObjectId};
use pe_sim::{ComponentDesc, ComponentId, FieldDesc, FieldKind};

/// A per-player field's mode (the user's names). A synchronized field has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Unique per player; its players' values are published when a shared script reads it.
    Decoupled,
    /// Unique per player and never published (the lock).
    Desynchronized,
}

/// What a shared script's plain read of a decoupled field returns (logic.md 7.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selector {
    /// The published value accepted last in the agreed order.
    Latest,
    /// Element by element over the members' values: a `bool` field only.
    Any,
    All,
    /// Element by element over the members' values: a number field only.
    Sum,
    Average,
    Min,
    Max,
    /// One member's published value.
    Member(MemberKey),
    /// The member whose hand holds the object (the claims table).
    Holder,
    /// The object's owner (`Protection`).
    Owner,
}

/// One per-player field of a component on an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PerField {
    /// The field's index in the component's description, in offset order.
    pub field: u16,
    pub mode: Mode,
    pub selector: Selector,
}

/// One member's published value of a field: the value's bytes (lent by the tables, not copied), and the frame and
/// position in the agreed order at which it was accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Published<'a> {
    pub member: MemberKey,
    pub value: &'a [u8],
    pub frame: u64,
    pub order: u64,
}

/// The world's per-player tables, as the runner reads them: a snapshot of the state at the start of the stage.
pub trait PerPlayer: Send + Sync {
    /// Whether any object has a per-player field of `component`: the runner skips the rest for most columns.
    fn any(&self, component: ComponentId) -> bool;
    /// The objects with a per-player field of `component` of their own, in id order; `None` where every object's may be
    /// one. So a walk of the per-player rows needn't go over a whole table.
    fn objects(&self, _component: ComponentId) -> Option<Vec<ObjectId>> {
        None
    }
    /// The per-player fields of `component` (of `fields` fields) on `object`, by field index. The runner asks once
    /// per row of a column, so this costs a lookup or two a field, not a walk of every object's rows.
    fn fields(&self, object: ObjectId, component: ComponentId, fields: u16) -> Vec<PerField>;
    /// Every member's published value of one field, in any order.
    fn feed(&self, object: ObjectId, component: ComponentId, field: u16) -> Vec<Published<'_>>;
    /// The world's member list at this frame (its governance table), in member order.
    fn members(&self) -> &[MemberKey];
    /// The member whose hand holds `object`, if one does.
    fn holder(&self, object: ObjectId) -> Option<MemberKey>;
    /// `object`'s owner, if it has one.
    fn owner(&self, object: ObjectId) -> Option<MemberKey>;
    /// The objects of which a per-player field may read otherwise than under `was`, an earlier or a later snapshot; `None`
    /// if any object's may. It may name too many, never too few.
    fn changed(&self, _was: &dyn PerPlayer) -> Option<Vec<ObjectId>> {
        None
    }
    /// Itself, for [`PerPlayer::changed`] to tell its own kind by.
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }
}

/// The field's bytes a shared script's plain read gives, for a field whose stored (base) bytes are `base`.
pub fn plain_read(
    f: &FieldDesc,
    base: &[u8],
    per: &PerField,
    object: ObjectId,
    c: ComponentId,
    w: &dyn PerPlayer,
) -> Vec<u8> {
    if per.mode == Mode::Desynchronized {
        return base.to_vec();
    }
    // A value that isn't the field's size counts as silence. The world never accepts one (`Publish` checks the
    // size), but a panic here would stop every machine's sim thread at once, so the reads don't rely on it.
    let size = base.len();
    let feed: Vec<Published<'_>> = w.feed(object, c, per.field).into_iter().filter(|p| p.value.len() == size).collect();
    let of = |m: MemberKey| feed.iter().find(|p| p.member == m).map_or(base, |p| p.value);
    let one = match per.selector {
        Selector::Latest => feed.iter().max_by_key(|p| (p.frame, p.order)).map_or(base, |p| p.value),
        Selector::Member(m) => of(m),
        Selector::Holder => w.holder(object).map_or(base, of),
        Selector::Owner => w.owner(object).map_or(base, of),
        gather => {
            let values: Vec<&[u8]> = w.members().iter().map(|&m| of(m)).collect();
            return gathered(f, base, gather, &values).unwrap_or_else(|| base.to_vec());
        }
    };
    one.to_vec()
}

/// A gather over `values` (one per member, in member order), element by element; `None` when the selector doesn't
/// apply to the field's kind (the world refuses such a mode; the runner then gives the base value).
fn gathered(f: &FieldDesc, base: &[u8], sel: Selector, values: &[&[u8]]) -> Option<Vec<u8>> {
    let size = f.kind.size() as usize;
    let mut out = base.to_vec();
    for e in 0..f.count as usize {
        let at = e * size..(e + 1) * size;
        let elems: Vec<&[u8]> = values.iter().map(|v| &v[at.clone()]).collect();
        let r = gather_one(f.kind, sel, &elems)?;
        out[at].copy_from_slice(&r);
    }
    Some(out)
}

macro_rules! numbers {
    ($kind:expr, $sel:expr, $xs:expr, { $($k:ident => $t:ty),* }, { $($fk:ident => $ft:ty),* }) => {
        match $kind {
            $(FieldKind::$k => {
                let v: Vec<$t> = $xs.iter().map(|b| <$t>::from_le_bytes((*b).try_into().unwrap())).collect();
                let r: $t = match $sel {
                    // Integers saturate rather than wrap, so a sum that overflows reads as the field's limit [I].
                    Selector::Sum => v.iter().fold(0 as $t, |a, &x| a.saturating_add(x)),
                    Selector::Average if v.is_empty() => return None,
                    Selector::Average => (v.iter().map(|&x| x as i128).sum::<i128>() / v.len() as i128) as $t,
                    Selector::Min => *v.iter().min()?,
                    Selector::Max => *v.iter().max()?,
                    _ => return None,
                };
                Some(r.to_le_bytes().to_vec())
            })*
            $(FieldKind::$fk => {
                let v: Vec<$ft> = $xs.iter().map(|b| <$ft>::from_le_bytes((*b).try_into().unwrap())).collect();
                // In member order, so the same bits on every machine; the stored values are finite (the store's row
                // rule), and a sum that overflows to infinity gives the base value instead (a row must be finite).
                let r: $ft = match $sel {
                    Selector::Sum => v.iter().fold(0.0, |a, &x| a + x),
                    Selector::Average if v.is_empty() => return None,
                    Selector::Average => v.iter().fold(0.0, |a, &x| a + x) / v.len() as $ft,
                    Selector::Min => v.iter().copied().reduce(|a, x| if x < a { x } else { a })?,
                    Selector::Max => v.iter().copied().reduce(|a, x| if x > a { x } else { a })?,
                    _ => return None,
                };
                if !r.is_finite() {
                    return None;
                }
                Some((if r == 0.0 { 0.0 as $ft } else { r }).to_le_bytes().to_vec())
            })*
            _ => None,
        }
    };
}

fn gather_one(kind: FieldKind, sel: Selector, xs: &[&[u8]]) -> Option<Vec<u8>> {
    if kind == FieldKind::Bool {
        let t = xs.iter().map(|b| b[0] != 0);
        let r = match sel {
            Selector::Any => t.into_iter().any(|x| x),
            Selector::All => t.into_iter().all(|x| x),
            _ => return None,
        };
        return Some(vec![r as u8]);
    }
    numbers!(kind, sel, xs,
        { U8 => u8, U16 => u16, U32 => u32, U64 => u64, I8 => i8, I16 => i16, I32 => i32, I64 => i64 },
        { F32 => f32, F64 => f64 })
}

/// Whether `sel` applies to a field of this kind: what the world checks when a mode is set.
pub fn selector_fits(f: &FieldDesc, sel: Selector) -> bool {
    match sel {
        Selector::Any | Selector::All => f.kind == FieldKind::Bool,
        Selector::Sum | Selector::Average | Selector::Min | Selector::Max => matches!(
            f.kind,
            FieldKind::U8
                | FieldKind::U16
                | FieldKind::U32
                | FieldKind::U64
                | FieldKind::I8
                | FieldKind::I16
                | FieldKind::I32
                | FieldKind::I64
                | FieldKind::F32
                | FieldKind::F64
        ),
        _ => true,
    }
}

/// What the runner put into one row's bytes: for each per-player field, its range and the base bytes it replaced.
#[derive(Clone, Debug, Default)]
pub struct Substituted {
    pub fields: Vec<(std::ops::Range<usize>, Vec<u8>, Vec<u8>)>,
}

/// Puts the plain read of every per-player field of `object`'s row of `desc` into `row` (the stored bytes), and
/// returns what it replaced, so a write column can be compared against the base value afterwards.
pub fn substitute(desc: &ComponentDesc, object: ObjectId, row: &mut [u8], w: &dyn PerPlayer) -> Substituted {
    let mut out = Substituted::default();
    let n = u16::try_from(desc.fields().len()).unwrap_or(u16::MAX);
    for per in w.fields(object, desc.id(), n) {
        let Some(f) = desc.fields().get(per.field as usize) else { continue };
        let at = f.offset as usize..(f.offset + f.kind.size() * f.count) as usize;
        let base = row[at.clone()].to_vec();
        let read = plain_read(f, &base, &per, object, desc.id(), w);
        if read != base {
            row[at.clone()].copy_from_slice(&read);
            out.fields.push((at, base, read));
        }
    }
    out
}

/// After a call, a written row whose per-player fields still hold what the runner put there gets its base bytes
/// back: the script didn't write those fields (Q-A3 (a): only a real write sets the base).
pub fn restore(row: &mut [u8], s: &Substituted) {
    for (at, base, read) in &s.fields {
        if row[at.clone()] == read[..] {
            row[at.clone()].copy_from_slice(base);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A published value the test owns; `Fixed` lends it out as a [`Published`].
    #[derive(Clone)]
    struct Owned {
        member: MemberKey,
        value: Vec<u8>,
        frame: u64,
        order: u64,
    }

    struct Fixed {
        feed: Vec<Owned>,
        members: Vec<MemberKey>,
        per: Vec<PerField>,
    }

    impl PerPlayer for Fixed {
        fn any(&self, _: ComponentId) -> bool {
            true
        }
        fn fields(&self, _: ObjectId, _: ComponentId, _: u16) -> Vec<PerField> {
            self.per.clone()
        }
        fn feed(&self, _: ObjectId, _: ComponentId, _: u16) -> Vec<Published<'_>> {
            (self.feed.iter())
                .map(|o| Published { member: o.member, value: &o.value[..], frame: o.frame, order: o.order })
                .collect()
        }
        fn members(&self) -> &[MemberKey] {
            &self.members
        }
        fn holder(&self, _: ObjectId) -> Option<MemberKey> {
            Some(MemberKey([2; 32]))
        }
        fn owner(&self, _: ObjectId) -> Option<MemberKey> {
            None
        }
    }

    fn m(k: u8) -> MemberKey {
        MemberKey([k; 32])
    }

    fn published(k: u8, v: f32, frame: u64, order: u64) -> Owned {
        Owned { member: m(k), value: v.to_le_bytes().to_vec(), frame, order }
    }

    fn f32_field() -> FieldDesc {
        FieldDesc::new("x", FieldKind::F32, 0, 1)
    }

    fn read(sel: Selector, feed: Vec<Owned>, members: &[u8]) -> f32 {
        let per = PerField { field: 0, mode: Mode::Decoupled, selector: sel };
        let w = Fixed { feed, members: members.iter().map(|&k| m(k)).collect(), per: vec![per] };
        let base = 0.5f32.to_le_bytes();
        let r = plain_read(&f32_field(), &base, &per, ObjectId::from_u128(1), ComponentId(2000), &w);
        f32::from_le_bytes(r.try_into().unwrap())
    }

    #[test]
    fn latest_is_the_last_accepted_and_the_base_before_any() {
        assert_eq!(read(Selector::Latest, vec![], &[1, 2]), 0.5);
        let feed = vec![published(1, 1.0, 5, 0), published(2, 2.0, 5, 1), published(3, 3.0, 4, 9)];
        assert_eq!(read(Selector::Latest, feed, &[1, 2]), 2.0, "frame first, then order; a leaver's can be latest");
    }

    #[test]
    fn gathers_count_members_only_and_the_base_for_silence() {
        let feed = vec![published(1, 1.0, 5, 0), published(3, 30.0, 5, 1)];
        // Members 1 and 2: 1.0 and the base 0.5; member 3 has left and drops out.
        assert_eq!(read(Selector::Sum, feed.clone(), &[1, 2]), 1.5);
        assert_eq!(read(Selector::Average, feed.clone(), &[1, 2]), 0.75);
        assert_eq!(read(Selector::Min, feed.clone(), &[1, 2]), 0.5);
        assert_eq!(read(Selector::Max, feed.clone(), &[1, 2]), 1.0);
        assert_eq!(read(Selector::Member(m(3)), feed.clone(), &[1, 2]), 30.0);
        assert_eq!(read(Selector::Holder, feed.clone(), &[1, 2]), 0.5, "the holder published nothing");
        assert_eq!(read(Selector::Owner, feed, &[1, 2]), 0.5, "no owner");
    }

    #[test]
    fn a_value_of_the_wrong_size_is_silence() {
        // Never accepted by the world, but a read must not panic on one (@shader-reviewer's Low 1).
        let short = Owned { member: m(2), value: vec![1, 2], frame: 9, order: 0 };
        let feed = vec![published(1, 1.0, 5, 0), short];
        assert_eq!(read(Selector::Latest, feed.clone(), &[1, 2]), 1.0, "the short value isn't the latest");
        assert_eq!(read(Selector::Sum, feed.clone(), &[1, 2]), 1.5, "member 2 counts the base");
        assert_eq!(read(Selector::Member(m(2)), feed, &[1, 2]), 0.5);
    }

    #[test]
    fn a_desynchronized_field_reads_its_base_and_a_kept_value_is_restored() {
        let desc = ComponentDesc::new(ComponentId(2000), "C", vec![f32_field()]).unwrap();
        let per = PerField { field: 0, mode: Mode::Desynchronized, selector: Selector::Latest };
        let w = Fixed { feed: vec![published(1, 9.0, 1, 0)], members: vec![m(1)], per: vec![per] };
        let mut row = 0.5f32.to_le_bytes().to_vec();
        assert!(substitute(&desc, ObjectId::from_u128(1), &mut row, &w).fields.is_empty());
        assert_eq!(row, 0.5f32.to_le_bytes());

        let w = Fixed { per: vec![PerField { mode: Mode::Decoupled, ..per }], ..w };
        let s = substitute(&desc, ObjectId::from_u128(1), &mut row, &w);
        assert_eq!(row, 9.0f32.to_le_bytes());
        let mut kept = row.clone();
        restore(&mut kept, &s);
        assert_eq!(kept, 0.5f32.to_le_bytes(), "unchanged by the script: the base stays");
        let mut written = 2.0f32.to_le_bytes().to_vec();
        restore(&mut written, &s);
        assert_eq!(written, 2.0f32.to_le_bytes(), "a real write sets the base");
    }

    #[test]
    fn bools_gather_and_numbers_saturate() {
        let b = FieldDesc::new("b", FieldKind::Bool, 0, 2);
        let vals: Vec<&[u8]> = vec![&[1, 0], &[1, 1]];
        assert_eq!(gathered(&b, &[0, 0], Selector::Any, &vals), Some(vec![1, 1]));
        assert_eq!(gathered(&b, &[0, 0], Selector::All, &vals), Some(vec![1, 0]));
        assert_eq!(gathered(&b, &[0, 0], Selector::Sum, &vals), None);
        let u = FieldDesc::new("u", FieldKind::U8, 0, 1);
        assert_eq!(gathered(&u, &[0], Selector::Sum, &[&[200], &[100]]), Some(vec![255]));
        assert_eq!(gathered(&u, &[0], Selector::Average, &[&[200], &[101]]), Some(vec![150]));
        assert!(!selector_fits(&u, Selector::Any) && selector_fits(&b, Selector::All));
    }
}
