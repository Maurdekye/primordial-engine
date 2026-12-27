//! Taking a script out of the world (world-model.md 7.9a): what goes with it, who may, and the removal itself. It is a
//! re-key to nothing: the script's data and mark leave every object, live or deleted, with the modes, the players' own
//! values and the pins of its components, and its rows in the modules table. Its component types stay registered, since
//! the registry only grows, so a rollback or a late joiner knows every type it can meet.

use std::collections::BTreeSet;
use std::sync::Arc;

use pe_core::{MemberKey, ObjectId};
use pe_seams::Version;
use pe_sim::ComponentId;

use crate::apply::node_version;
use crate::components::ids;
use crate::script::{AssetId, PerPlayerDrop, PinDrop, TAG_NAME};
use crate::world::World;

/// What removing a script does, or would do ([`World::removal`]): every list in order, each object once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Removal {
    /// The live objects that lose data of the script and stay.
    pub data: Vec<ObjectId>,
    /// The live objects that lose only its mark.
    pub marked: Vec<ObjectId>,
    /// The live objects that go: they have data of the script, and without it no row but the size every object has, and
    /// no child that stays.
    pub gone: Vec<ObjectId>,
    /// The objects someone else protects that would lose data that isn't as a new row starts, deleted ones too, or that would go.
    /// For a guest (7.8a), those that somebody else made and that would go, too. With one of these, only an admin may
    /// remove the script.
    pub protected: Vec<ObjectId>,
    /// The per-player modes and values that go.
    pub per_player: Vec<PerPlayerDrop>,
    /// The cycle pins that go: on its components, whichever script's system they name, and on its own systems.
    pub pins: Vec<PinDrop>,
}

/// What [`World::remove_script`] took away: the live rows, and the version each object it touched had before, in object
/// order.
pub(crate) type Taken = (Vec<(ObjectId, ComponentId)>, Vec<(ObjectId, Version)>);

impl World {
    /// Every component type asset `a` registered with any of its versions, in id order.
    pub(crate) fn types_of(&self, a: &AssetId) -> Vec<ComponentId> {
        self.script_ids.iter().filter(|(_, x)| *x == a).map(|(c, _)| *c).collect()
    }

    /// Whether the modules table holds anything of asset `a`: a version, an idle entry, or a commit, voided or not.
    pub(crate) fn listed(&self, a: &AssetId) -> bool {
        self.module_of(a).is_some() || self.idle_of(a).is_some() || self.pending_of(a).is_some()
    }

    /// [`World::listed`], or a script that was removed: some type is still registered under it.
    pub(crate) fn knows(&self, a: &AssetId) -> bool {
        self.listed(a) || self.script_ids.values().any(|x| x == a)
    }

    /// Whether `a` is or was a shader ([`crate::script::Kind::Shader`]): every version of a script registered a tag, and no
    /// shader's did. `None` for one the world never had.
    pub(crate) fn was_shader(&self, a: &AssetId) -> Option<bool> {
        let types = self.types_of(a);
        (!types.is_empty()).then(|| !types.iter().any(|&c| self.is_tag(c)))
    }

    /// What removing script `a` would do if `who` asked for it. `None` for a script the world doesn't have. Pure: a dry
    /// run shows it, and the edit applies the same.
    pub fn removal(&self, a: &AssetId, who: MemberKey) -> Option<Removal> {
        if !self.listed(a) {
            return None;
        }
        let types = self.types_of(a);
        let reg = self.store.registry();
        let is_tag = |c: ComponentId| reg.get(c).is_some_and(|d| d.name() == TAG_NAME);
        let (mut data, mut marked, mut loses) = (Vec::new(), Vec::new(), BTreeSet::new());
        // Nobody set what is still as a new row starts: all zero, or a shader's defaults.
        let new_row = |c: ComponentId| reg.get(c).map(|d| d.new_row());
        // What its links last saw (logic.md 3.7) goes too, but it is no data of anybody's.
        for &c in types.iter().filter(|&&c| !self.is_marks(c)) {
            // In a part: fewer than there are, until scripts go by cell (world-model.md 3.5a, "Known limits").
            let new = new_row(c);
            for (o, row) in self.store.rows(c) {
                if self.store.recording() {
                    self.store.note(pe_sim::StoreRead::Row(c, o));
                }
                if is_tag(c) {
                    marked.push(o);
                    continue;
                }
                data.push(o);
                if new.as_deref() != Some(row) {
                    loses.insert(o);
                }
            }
        }
        for v in [&mut data, &mut marked] {
            v.sort_unstable();
            v.dedup();
        }
        let gone = self.left_empty(&data, &types);
        let goes = |o: &ObjectId| gone.binary_search(o).is_ok();
        marked.retain(|o| data.binary_search(o).is_err());
        data.retain(|o| !goes(o));

        // An object is protected by a row on it or above it. Without any such row no live one is.
        let mut protected = BTreeSet::new();
        let others = |o: Option<MemberKey>| o.is_some_and(|o| o != who);
        // In a part: what is above something here is here too.
        if self.store.recording() || self.store.count(ids::PROTECTION) > 0 {
            protected.extend(loses.iter().chain(&gone).filter(|&&o| others(self.protected_by(o))));
        }
        if !self.may_change_others(who) {
            protected.extend(gone.iter().filter(|&&o| self.store.node(o).creator != who));
        }
        // In a part: fewer than there are, until scripts go by cell (world-model.md 3.5a, "Known limits").
        for (o, stone) in self.tombstones.with(&types) {
            let lost = |(c, row, _): &(ComponentId, Vec<u8>, _)| types.contains(c) && new_row(*c).as_ref() != Some(row);
            if stone.rows.iter().any(lost) && others(self.stone_protected_by(o)) {
                protected.insert(o);
            }
        }
        Some(Removal {
            data,
            marked,
            gone,
            protected: protected.into_iter().collect(),
            per_player: self.rekey_per_player(&types, &[], &[], None).1,
            pins: self.pins_without(a, &types).1,
        })
    }

    /// Those of `held` (in id order) with no row but one of `types`, the size every object has and whose count it is in
    /// (`Made`), and no child that isn't one of them too.
    fn left_empty(&self, held: &[ObjectId], types: &[ComponentId]) -> Vec<ObjectId> {
        let ours = |c: ComponentId| [ids::SIM_SIZE, ids::MADE].contains(&c) || types.contains(&c);
        let mut stays: Vec<bool> =
            held.iter().map(|&o| self.store.object_rows(o).iter().any(|&(c, _, _)| !ours(c))).collect();
        // One that stays keeps every object above it, so the marks climb from each child that stays.
        let full = stays.clone();
        for (k, &o) in held.iter().enumerate() {
            if full[k] {
                continue;
            }
            let child_stays = |c: ObjectId| held.binary_search(&c).map_or(true, |i| full[i]);
            if !self.store.children(o).any(child_stays) {
                continue;
            }
            let mut at = Some(k);
            while let Some(i) = at.filter(|&i| !stays[i]) {
                stays[i] = true;
                at = self.store.parent(held[i]).and_then(|p| held.binary_search(&p).ok());
            }
        }
        held.iter().zip(&stays).filter(|(_, s)| !**s).map(|(o, _)| *o).collect()
    }

    /// The cycle pins without those on `types` and those of asset `a`'s own systems, and what goes.
    fn pins_without(&self, a: &AssetId, types: &[ComponentId]) -> (crate::cycle_pins::Pins, Vec<PinDrop>) {
        let (mut pins, mut drops) = self.rekey_pins(types, &[]);
        let reg = self.store.registry();
        pins.retain(|k, _| {
            if k.script == *a {
                drops.push(PinDrop {
                    script: k.script,
                    system: k.system.clone(),
                    component: reg.get(k.component).map_or_else(String::new, |d| d.name().to_string()),
                    field: k.field.clone(),
                });
            }
            k.script != *a
        });
        (pins, drops)
    }

    /// Takes asset `a` out, as `plan` ([`World::removal`] on this very state) says. The objects that stay take `version`
    /// as their edit's, as in a re-key. The ones that go leave no tombstone: there is nothing of them to bring back, and
    /// a record for each could fill the tombstones' table, so a script with many of them couldn't be removed.
    pub(crate) fn remove_script(
        &mut self,
        a: &AssetId,
        plan: &Removal,
        version: Version,
    ) -> Result<Taken, pe_core::Error> {
        let types = self.types_of(a);
        // The tables first: they are judged on the rows as they were.
        let (per_player, _) = self.rekey_per_player(&types, &[], &[], None);
        let (pins, _) = self.pins_without(a, &types);
        let listed = self.relist_off(&types, &[], None);
        let mut rows: Vec<_> = listed.iter().map(|&o| (o, ids::ACTIVE)).collect();
        for &c in &types {
            // In a part: each row by itself, and those of what is here are.
            let held: Vec<ObjectId> = self.store.rows(c).map(|r| r.0).collect();
            for o in held {
                self.store.remove_raw(c, o)?;
                rows.push((o, c));
            }
        }
        let goes = |o: &ObjectId| plan.gone.binary_search(o).is_ok();
        for &o in &plan.gone {
            // Everything beneath one that goes goes too, and may have gone with it already.
            if self.store.exists(o) {
                self.store.destroy(o)?;
            }
        }
        let mut was: Vec<ObjectId> = plan.data.iter().chain(&plan.marked).chain(&listed).copied().collect();
        was.sort_unstable();
        was.dedup();
        let was = was.into_iter().map(|o| (o, node_version(&self.store.node(o)))).collect();
        for &o in plan.data.iter().chain(&plan.marked).chain(&listed) {
            self.touch(o, version);
        }
        // In a part: each row by itself, and those of what is here are.
        if self.claims.iter().any(|(o, c)| goes(o) || goes(&c.hand)) {
            Arc::make_mut(&mut self.claims).retain(|o, c| !goes(o) && !goes(&c.hand));
        }
        self.apply_per_player_rekey(per_player);
        if plan.gone.iter().any(|&o| self.per_player.names(o)) {
            let t = Arc::make_mut(&mut self.per_player);
            for &o in &plan.gone {
                t.drop_object(o);
            }
        }
        // In a part: each row by itself, and those of what is here are.
        let stones: Vec<ObjectId> = self.tombstones.with(&types).map(|t| t.0).collect();
        if !stones.is_empty() {
            let t = Arc::make_mut(&mut self.tombstones);
            for o in stones {
                t.change(&o, |stone| stone.rows.retain(|(c, _, _)| !types.contains(c)));
            }
        }
        if *self.cycle_pins != pins {
            self.cycle_pins = Arc::new(pins);
        }
        Arc::make_mut(&mut self.modules).remove(a);
        Arc::make_mut(&mut self.idle).remove(a);
        Arc::make_mut(&mut self.pending).remove(a);
        Ok((rows, was))
    }
}
