//! Setting fields of other objects (docs/spec/logic.md 3.3b): `sets: [Door { mut angle }]` and `ctx.set`.
//!
//! - **When a call asks for a row,** it hears at once whether the object can be set, and gets the row as the call found it,
//!   with zeros in every field it doesn't declare ([`Sets::status`], [`Sets::shown`]).
//! - **When its command applies,** only the fields named with `mut` go into the row as it is then ([`Set::into`]). So what others
//!   wrote to its other fields stays, and of two that set the same field the later one counts.
//! - **On which objects:** those with the script's tag, and if a guest made the object the call runs on, only on what that
//!   guest made too (world-model.md 7.8a).

use std::ops::Range;

use pe_sdk::layout::set as status;

use super::*;

/// One component of a system's `sets:`.
#[derive(Clone, Debug)]
pub(super) struct Sets {
    id: ComponentId,
    size: usize,
    /// The engine's: what is set passes the world's checks.
    engine: bool,
    /// Where the fields lie that it sets, and those it only reads.
    set: Vec<Range<usize>>,
    read: Vec<Range<usize>>,
}

impl Sets {
    pub(super) fn new(
        c: &manifest::Component,
        (id, size): (ComponentId, usize),
        g: &manifest::Grain,
        engine: bool,
    ) -> Sets {
        let of = |fields: &manifest::Fields| {
            let named = c.fields.iter().enumerate().filter(|(i, _)| fields.has(*i as u32));
            named.map(|(_, f)| f.offset as usize..(f.offset + f.kind.size() * f.count) as usize).collect()
        };
        Sets { id, size, engine, set: of(&g.writes), read: of(&g.reads) }
    }

    pub(super) fn size(&self) -> usize {
        self.size
    }

    /// Whether a call of a script with `tag`, for `by`, may set it on `object`: a [`pe_sdk::layout::set`] status.
    pub(super) fn status(&self, store: &SimStore, tag: ComponentId, by: Giver, object: ObjectId) -> i32 {
        match () {
            _ if !store.exists(object) => status::GONE,
            _ if store.get_raw(tag, object).is_none() => status::NOT_MARKED,
            _ if !by.may_change(store, object) => status::NOT_YOURS,
            _ if store.get_raw(self.id, object).is_none() => status::MISSING,
            _ => status::OK,
        }
    }

    /// The row a script is given, a per-player field as its plain read (7.4). `object` has one.
    pub(super) fn shown(&self, store: &SimStore, per_player: Option<&dyn PerPlayer>, object: ObjectId) -> Vec<u8> {
        let mut row = vec![0; self.size];
        // No pose, so it charges nothing and can't fail.
        let read = read_row(store, per_player, self.id, object, &mut row, &mut 0);
        debug_assert_eq!(read, Ok(true));
        let mut out = vec![0; self.size];
        self.set.iter().chain(&self.read).for_each(|at| out[at.clone()].copy_from_slice(&row[at.clone()]));
        out
    }

    /// For [`Services::for_set`]: the status, and with [`status::OK`] the row in `dst`.
    pub(super) fn ask(
        &self,
        store: &SimStore,
        per_player: Option<&dyn PerPlayer>,
        tag: ComponentId,
        (by, object): (ObjectId, ObjectId),
        dst: &mut [u8],
    ) -> Result<i32, Fault> {
        if dst.len() != self.size {
            return Err(Fault::Other("set: the row has another size".into()));
        }
        let status = self.status(store, tag, Giver::of(store, by, None), object);
        if status == status::OK {
            dst.copy_from_slice(&self.shown(store, per_player, object));
        }
        Ok(status)
    }

    /// The command to set `row`, which a script made of the one it was given.
    pub(super) fn command(
        &self,
        store: &SimStore,
        per_player: Option<&dyn PerPlayer>,
        object: ObjectId,
        row: &[u8],
    ) -> Set {
        let mut at = self.set.clone();
        // A per-player field left as it was read keeps its base value, as a bound one does (7.4).
        if per_player.is_some_and(|w| w.any(self.id)) {
            let (shown, base) = (self.shown(store, per_player, object), store.get_raw(self.id, object).expect("asked"));
            at.retain(|r| row[r.clone()] != shown[r.clone()] || shown[r.clone()] == base[r.clone()]);
        }
        Set { component: self.id, engine: self.engine, object, at, row: row.to_vec() }
    }
}

/// Fields to set on an object.
#[derive(Clone, Debug)]
pub(super) struct Set {
    component: ComponentId,
    engine: bool,
    object: ObjectId,
    at: Vec<Range<usize>>,
    row: Vec<u8>,
}

impl Set {
    pub(super) fn object(&self) -> ObjectId {
        self.object
    }

    /// The object's row with its fields set; `None` if that changes nothing or the row is gone by now, which an earlier
    /// command can have done.
    fn into(&self, store: &SimStore) -> Option<Vec<u8>> {
        let old = store.get_raw(self.component, self.object)?;
        let mut new = old.to_vec();
        self.at.iter().for_each(|at| new[at.clone()].copy_from_slice(&self.row[at.clone()]));
        (new != old).then_some(new)
    }
}

impl Apply<'_> {
    /// Sets the fields, checked as a bound row's write is ([`check_row`]): a held object keeps its place, which is reported,
    /// and a row the world refuses faults the call.
    pub(super) fn set(&mut self, store: &mut SimStore, ctx: &StageCtx<'_>, s: &Set) -> Result<(), Fault> {
        self.cost += work::command(1);
        let Some(new) = s.into(store) else { return Ok(()) };
        let (c, object) = (s.component, s.object);
        if c == ComponentId::TRANSFORM && ctx.guard.as_ref().is_some_and(|g| g(object)) {
            self.report.refused.push((object, Refused::Guarded(object)));
            return Ok(());
        }
        let desc = store.registry().get(c).expect("bound at bind").clone();
        let bad = |field: String| Fault::InvalidRow { component: desc.name().into(), field };
        if let Some(field) = desc.invalid_field(&new) {
            return Err(bad(field.into()));
        }
        if s.engine {
            let no = || bad("no world check (StageCtx::validate) for an engine row".into());
            ctx.validate.as_ref().ok_or_else(no)?(c, object, &new).map_err(bad)?;
        }
        self.cost += work::row(new.len());
        store.insert_raw(c, object, &new).map_err(|e| Fault::Other(format!("set: {e}")))?;
        self.report.written.push((c, object));
        Ok(())
    }
}
