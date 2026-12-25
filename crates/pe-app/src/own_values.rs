//! The local player's own values of per-player fields in one domain, and sending them (docs/spec/logic.md 7.4, 7.5):
//! pe-replica's `LocalValues` and [`Publisher`], wired to the predicted world and to the scripts that read it.
//!
//! Step 2 asks [`OwnValues::due`] once per frame it sends inputs for, and sends each value as an `Input::Publish` on
//! the player's chain. Nothing here is world state, and no replay calls it.

use std::collections::BTreeSet;
use std::sync::Arc;

use pe_logic::manifest::Manifest;
use pe_replica::local_values::{Field, Publisher, SharedValues, Versions, Wiring, lock};
use pe_seams::replica::OrderInputs;
use pe_seams::{HostTime, MemberKey};
use pe_sim::ComponentId;
use pe_world::WorldSnapshot;
use pe_world::edit::{Op, Scope, Target, Transaction};
use pe_world::per_player::{FeedKey, Mode};

#[derive(Default)]
pub struct OwnValues {
    /// Shared with the local scripts' thread ([`crate::local_scripts`]), which writes them.
    pub values: SharedValues,
    publisher: Publisher,
    versions: Versions,
    /// The components shared scripts read, and the order inputs they were taken from.
    readers: Option<(Arc<OrderInputs>, BTreeSet<ComponentId>)>,
    /// Components read by a shared script that a test hasn't got.
    #[cfg(test)]
    pub also_read: BTreeSet<ComponentId>,
}

/// The components the bound shared scripts read: those a system binds, or names in `reads_other` or `sets`. A script
/// binds a component to write it too, or sets it on another object, but its call sees the row, so that counts as a read.
pub fn readers(inputs: &OrderInputs) -> BTreeSet<ComponentId> {
    let mut out = BTreeSet::new();
    for s in &inputs.scripts {
        // The runner bound this manifest, so it decodes; one that didn't would read nothing.
        let Ok(m) = pe_logic::manifest::decode(&s.manifest) else { continue };
        out.extend(read_by(&m, &s.ids));
    }
    out
}

/// The components a script with manifest `m` reads, whose components are bound as `ids`.
fn read_by(m: &Manifest, ids: &[u128]) -> BTreeSet<ComponentId> {
    let mut named: BTreeSet<&str> = BTreeSet::new();
    for y in &m.systems {
        named.extend(y.bound.iter().map(|(n, _)| n.as_str()));
        named.extend(y.reads_other.iter().map(String::as_str));
        named.extend(y.sets.iter().map(|(n, _)| n.as_str()));
    }
    let ids = m.components.iter().zip(ids);
    ids.filter(|(c, _)| named.contains(c.name.as_str())).map(|(_, &id)| ComponentId(id)).collect()
}

fn decoupled(world: &WorldSnapshot, at: &Field) -> bool {
    world.exists(at.object)
        && world.per_player().mode_of(at.object, at.component, at.field).is_some_and(|m| m.mode == Mode::Decoupled)
}

struct Wired<'a> {
    me: MemberKey,
    world: &'a WorldSnapshot,
    readers: &'a BTreeSet<ComponentId>,
}

impl Wiring for Wired<'_> {
    fn wired(&self, at: &Field) -> bool {
        self.readers.contains(&at.component) && decoupled(self.world, at)
    }

    fn published(&self, at: &Field) -> Option<Vec<u8>> {
        let key = FeedKey { object: at.object, component: at.component, field: at.field, member: self.me };
        self.world.per_player().feed.get(&key).map(|v| v.value.clone())
    }
}

impl OwnValues {
    /// What to send for this frame: `world` is the newest predicted state, `inputs` what the shared scripts' order was
    /// computed from. The caller reports each value agreement took with [`OwnValues::sent`].
    pub fn due(
        &mut self,
        now: HostTime,
        me: MemberKey,
        world: &WorldSnapshot,
        inputs: &Arc<OrderInputs>,
    ) -> Vec<(Field, Vec<u8>)> {
        if self.readers.as_ref().is_none_or(|(from, _)| !Arc::ptr_eq(from, inputs)) {
            #[cfg_attr(not(test), allow(unused_mut))]
            let mut read = readers(inputs);
            #[cfg(test)]
            read.extend(self.also_read.iter().copied());
            self.readers = Some((inputs.clone(), read));
        }
        let readers = &self.readers.as_ref().expect("set above").1;
        self.publisher.due(now, &lock(&self.values), &Wired { me, world, readers })
    }

    pub fn sent(&mut self, at: Field, value: Vec<u8>, now: HostTime) {
        self.publisher.sent(at, value, now);
    }

    /// The player's own edit went out in `tx`: a hand edit of a per-player field sets their own value (logic.md 7.4),
    /// so it becomes the local value too, and counts as sent. `world` says which fields are decoupled.
    pub fn edited(&mut self, me: MemberKey, tx: &Transaction, world: &WorldSnapshot, now: HostTime) {
        for op in &tx.ops {
            let (at, value) = match op {
                Op::SetField { id: Target::Existing(o), component, field, value, .. }
                | Op::SetFieldIn {
                    id: Target::Existing(o),
                    component,
                    field,
                    value,
                    scope: Scope::ByMode | Scope::Mine,
                    ..
                } => (Field { object: *o, component: *component, field: *field }, Some(value)),
                Op::RestoreFeed { id, component, field, member, row } if *member == me => {
                    (Field { object: *id, component: *component, field: *field }, row.as_ref().map(|r| &r.value))
                }
                _ => continue,
            };
            if !decoupled(world, &at) {
                continue;
            }
            match value {
                Some(v) => {
                    lock(&self.values).set(at, v);
                    self.publisher.sent(at, v.clone(), now);
                }
                None => {
                    lock(&self.values).remove(&at);
                    self.publisher.forget(|f| *f == at);
                }
            }
        }
    }

    /// Carries the values over to each script's version in `world`, the newest predicted state. The local scripts must
    /// not have seen that state yet ([`Versions::follow`]).
    pub fn follow(&mut self, world: &WorldSnapshot) {
        self.versions.follow(world, &mut lock(&self.values), &mut self.publisher);
    }

    /// Follows `world`, and drops what is left under a script's version before. Then drops the values of objects gone
    /// for good: absent from the predicted world and from the agreed one, so no rollback brings them back with the
    /// agreed state. Last, forgets what was sent for fields decoupled in neither.
    pub fn tidy(&mut self, world: &WorldSnapshot, agreed: &WorldSnapshot) {
        self.follow(world);
        let mut values = lock(&self.values);
        self.versions.prune(&mut values);
        let gone: BTreeSet<_> =
            (values.iter().map(|(f, _)| f.object)).filter(|&o| !world.exists(o) && !agreed.exists(o)).collect();
        for o in gone {
            values.forget(o);
        }
        drop(values);
        self.publisher.forget(|f| !decoupled(world, f) && !decoupled(agreed, f));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_logic::manifest::{Access, Component, Fields, Grain, System};

    /// A player's own value goes out if a script only sets the component on other objects: `ctx.set` shows it the row.
    #[test]
    fn a_script_reads_what_it_sets_on_others() {
        let component = |name: &str| Component { name: name.into(), size: 4, align: 4, fields: Vec::new() };
        let grain = Grain { reads: Fields::none(), writes: Fields::All, prev: Fields::none() };
        let m = Manifest {
            abi: 1,
            sdk: 6,
            batch_addr: 0,
            batch_cap: 256,
            uses: Vec::new(),
            components: ["Button", "Lamp", "Door", "Score"].map(component).to_vec(),
            systems: vec![System {
                bound: vec![("Button".into(), Access::Read)],
                reads_other: vec!["Lamp".into()],
                sets: vec![("Door".into(), grain)],
                ..System::default()
            }],
            modes: Vec::new(),
            bytes: Arc::from([]),
        };
        assert_eq!(read_by(&m, &[1, 2, 3, 4]), [1, 2, 3].map(ComponentId).into());
    }
}
