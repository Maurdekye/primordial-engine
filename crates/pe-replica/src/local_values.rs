//! A player's own values of per-player fields, and what of them is sent (docs/spec/logic.md 7.4 and 7.5; world-model.md
//! 3.7). Both live on that player's machine only: never in the store, a root, a save or a rollback.
//!
//! - [`LocalValues`] holds the value each per-player field has for this machine's player. A local script writes them,
//!   once per display frame or per step; the renderer and the player's own reads take them from here.
//! - [`Publisher`] samples them once per new step and says which to send as `Input::Publish`: a change at once, then at
//!   most every [`PUBLISH_EVERY`] while the value keeps changing, then the final value. So how often a value is
//!   written, which follows the display's rate, never changes how often it is sent.
//!
//! The publisher compares against what this machine last **sent**, never against the predicted store: a rollback that
//! takes a publish back for a moment must not send it again. A replay never calls it.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_seams::{HostTime, ObjectId};
use pe_sim::{ComponentDesc, ComponentId};
use pe_world::WorldSnapshot;
use pe_world::per_player::MAX_VALUE;
use pe_world::script::{AssetId, Kind, SCRIPT_ID_FLOOR, heir, map_field};

/// The least time between two publishes of one field while its value keeps changing (logic.md 7.4).
pub const PUBLISH_EVERY: Duration = Duration::from_millis(100);

/// The most values one step sends (each is one entry). Two hands and a `Move` already take three entries a frame, and
/// agreement.md 2's rate passes 3.75 a frame plus 30 a second, so a fourth fits at every world rate. Fields past it
/// wait their turn, the longest unsent first.
pub const PUBLISH_PER_STEP: usize = 1;

/// One field of one component on one object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Field {
    pub object: ObjectId,
    pub component: ComponentId,
    /// The field's index in the component's description, as `Input::Publish` names it.
    pub field: u16,
}

/// This player's values of per-player fields, as the fields' bytes.
#[derive(Clone, Debug, Default)]
pub struct LocalValues {
    values: BTreeMap<Field, Vec<u8>>,
    /// How many times a value changed: [`LocalValues::changes`].
    changes: u64,
}

impl LocalValues {
    /// Sets a value. The caller has checked that the field is per-player on the object and that the bytes are a value
    /// the row's rules accept.
    pub fn set(&mut self, at: Field, value: &[u8]) {
        match self.values.get_mut(&at) {
            Some(v) if v.as_slice() == value => return,
            Some(v) => {
                v.clear();
                v.extend_from_slice(value);
            }
            None => {
                self.values.insert(at, value.to_vec());
            }
        }
        self.changes += 1;
    }

    /// Moves on whenever a value changes, so a reader that saw this number has nothing new to read.
    pub fn changes(&self) -> u64 {
        self.changes
    }

    pub fn get(&self, at: &Field) -> Option<&[u8]> {
        self.values.get(at).map(Vec::as_slice)
    }

    pub fn remove(&mut self, at: &Field) {
        self.changes += u64::from(self.values.remove(at).is_some());
    }

    /// Drops every value of an object whose removal is final. A delete that a rollback may still undo keeps them.
    pub fn forget(&mut self, object: ObjectId) {
        let had = self.values.len();
        self.values.retain(|f, _| f.object != object);
        self.changes += u64::from(self.values.len() != had);
    }

    /// Moves each value to the field `to` gives for its own, or drops it.
    fn rekey(&mut self, to: impl Fn(&Field) -> Option<Field>) {
        self.changes += u64::from(rekey(&mut self.values, to));
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Field, &[u8])> {
        self.values.iter().map(|(f, v)| (f, v.as_slice()))
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// Moves each entry to the field `to` gives for its own, or drops it. An entry that is already there stays: it was set
/// for that field itself. Says whether anything changed.
fn rekey<T>(map: &mut BTreeMap<Field, T>, to: impl Fn(&Field) -> Option<Field>) -> bool {
    let away: Vec<(Field, Option<Field>)> = map.keys().map(|f| (*f, to(f))).filter(|(f, to)| *to != Some(*f)).collect();
    for (from, to) in &away {
        if let (Some(v), Some(to)) = (map.remove(from), to) {
            map.entry(*to).or_insert(v);
        }
    }
    !away.is_empty()
}

/// Carries a player's values over to a new version of a script or a player's shader, as the world re-keys its rows (logic.md
/// 7.4, 7.5): each version's components have ids of their own.
#[derive(Clone, Debug, Default)]
pub struct Versions {
    /// The components of each script's and shader's version in the last world seen: the ids the values are under. The descriptions
    /// are kept, since a rollback can take a version out of the world again.
    seen: BTreeMap<AssetId, Vec<ComponentDesc>>,
}

impl Versions {
    /// `world` is the newest predicted state. The values of a script whose version changed move to the component that takes
    /// over ([`heir`]: the one of the same name, or a shader's only one), at the field of the same name, kind, count and unit, if that is per-player there; the others go. Call
    /// it before the local scripts see the state, so that a new version starts from the old one's values. A removed
    /// script's go (world-model.md 7.9a), so that it starts afresh if it comes back; one that a rollback took away keeps
    /// them, and is told apart by its components, which a removal leaves registered.
    pub fn follow(&mut self, world: &WorldSnapshot, values: &mut LocalValues, publisher: &mut Publisher) {
        let removed: Vec<AssetId> = (self.seen.iter())
            .filter(|(a, was)| !world.has_script(a) && was.iter().any(|d| world.component_desc(d.id()).is_some()))
            .map(|(a, _)| *a)
            .collect();
        for asset in removed {
            let was = self.seen.remove(&asset).unwrap_or_default();
            let to = |f: &Field| (!was.iter().any(|d| d.id() == f.component)).then_some(*f);
            values.rekey(to);
            rekey(&mut publisher.sent, to);
        }
        let scripts = world.modules().iter().map(|(a, m)| (a, &m.components[..]));
        let shaders = world.idle_scripts().iter().filter(|(_, i)| i.kind == Kind::Shader);
        for (asset, components) in scripts.chain(shaders.map(|(a, i)| (a, &i.components[..]))) {
            let ids = components.iter().copied();
            if self.seen.get(asset).is_some_and(|was| was.iter().map(ComponentDesc::id).eq(ids.clone())) {
                continue;
            }
            let now: Vec<ComponentDesc> = ids.filter_map(|c| world.component_desc(c).cloned()).collect();
            if let Some(was) = self.seen.get(asset) {
                let to = |f: &Field| {
                    let Some(old) = was.iter().find(|d| d.id() == f.component) else { return Some(*f) };
                    let new = heir(old, &now)?;
                    let to = Field { component: new.id(), field: map_field(old, new, f.field)?, ..*f };
                    // An object that is gone for now has lost the modes set on it, and may come back with them.
                    let mode = world.per_player().mode_of(to.object, to.component, to.field);
                    (mode.is_some() || !world.exists(to.object)).then_some(to)
                };
                values.rekey(to);
                rekey(&mut publisher.sent, to);
            }
            self.seen.insert(*asset, now);
        }
    }

    /// Drops the values under no script's or shader's current version: what a pass that was still running when its script's version
    /// changed wrote after the others had moved.
    pub fn prune(&self, values: &mut LocalValues) {
        let current: BTreeSet<ComponentId> = self.seen.values().flatten().map(ComponentDesc::id).collect();
        values.rekey(|f| (f.component.0 < SCRIPT_ID_FLOOR || current.contains(&f.component)).then_some(*f));
    }
}

/// The player's values as the local scripts' thread, the publisher and the renderer share them. Each holds the lock
/// only to copy values in or out.
pub type SharedValues = std::sync::Arc<std::sync::Mutex<LocalValues>>;

/// The values, whatever became of a thread that held them.
pub fn lock(v: &SharedValues) -> std::sync::MutexGuard<'_, LocalValues> {
    v.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where a local script's pass reads and puts its player's values (logic.md 7.5).
#[cfg(feature = "logic")]
impl pe_logic::run::local::OwnValues for LocalValues {
    fn get(&self, (object, component, field): pe_logic::run::local::FieldAt) -> Option<Vec<u8>> {
        LocalValues::get(self, &Field { object, component, field }).map(<[u8]>::to_vec)
    }

    fn set(&mut self, (object, component, field): pe_logic::run::local::FieldAt, value: &[u8]) {
        LocalValues::set(self, Field { object, component, field }, value);
    }
}

/// What the publisher asks about the world, answered from the newest predicted state.
pub trait Wiring {
    /// Whether the field is decoupled on its object and an active shared script could read its component (it binds
    /// the component or names it in `reads_other` or `sets`). False for a desynchronized field: its value never leaves.
    fn wired(&self, at: &Field) -> bool;
    /// This player's published value of the field in the record, if there is one.
    fn published(&self, at: &Field) -> Option<Vec<u8>>;
}

#[derive(Clone, Debug)]
struct Sent {
    value: Vec<u8>,
    at: HostTime,
}

/// Decides what this machine publishes, and when.
#[derive(Clone, Debug, Default)]
pub struct Publisher {
    sent: BTreeMap<Field, Sent>,
}

impl Publisher {
    /// The values to send at a new step, at most [`PUBLISH_PER_STEP`]: call it once per step this machine steps for the
    /// first time. The caller sends each and reports it with [`Publisher::sent`]; one it couldn't send is offered again
    /// at the next step, with the value as it is then.
    pub fn due(&self, now: HostTime, values: &LocalValues, world: &dyn Wiring) -> Vec<(Field, Vec<u8>)> {
        let mut due: Vec<(Option<HostTime>, Field, &[u8])> = Vec::new();
        for (at, value) in values.iter() {
            if value.len() > MAX_VALUE {
                continue;
            }
            let last = self.sent.get(at);
            // Cheapest first: most values are unchanged since they were sent.
            if last.is_some_and(|s| s.value == value || now < s.at.plus(PUBLISH_EVERY)) || !world.wired(at) {
                continue;
            }
            // Nothing sent this session: the record may already hold this value, from before a rejoin.
            if last.is_none() && world.published(at).is_some_and(|p| p == value) {
                continue;
            }
            due.push((last.map(|s| s.at), *at, value));
        }
        // Never sent first, then the longest since it was sent, so no field starves another.
        due.sort_by_key(|(at, f, _)| (*at, *f));
        due.truncate(PUBLISH_PER_STEP);
        due.into_iter().map(|(_, f, v)| (f, v.to_vec())).collect()
    }

    /// This machine sent `value` for the field: a publish it made, or its player's own hand edit of the field.
    pub fn sent(&mut self, at: Field, value: Vec<u8>, now: HostTime) {
        self.sent.insert(at, Sent { value, at: now });
    }

    /// The record no longer holds what was sent (the object is gone for good, or its field stopped being decoupled), so
    /// the next comparison is with the record.
    pub fn forget(&mut self, gone: impl Fn(&Field) -> bool) {
        self.sent.retain(|f, _| !gone(f));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;

    fn field(object: u128) -> Field {
        Field { object: ObjectId::from_u128(object), component: ComponentId(7), field: 0 }
    }

    #[derive(Default)]
    struct Record {
        unwired: BTreeSet<Field>,
        published: BTreeMap<Field, Vec<u8>>,
    }

    impl Wiring for Record {
        fn wired(&self, at: &Field) -> bool {
            !self.unwired.contains(at)
        }
        fn published(&self, at: &Field) -> Option<Vec<u8>> {
            self.published.get(at).cloned()
        }
    }

    /// One new step at `now`: what was sent, as (field, value).
    fn step(p: &mut Publisher, now: i64, v: &LocalValues, r: &Record) -> Vec<(Field, Vec<u8>)> {
        let due = p.due(HostTime(now), v, r);
        for (f, value) in &due {
            p.sent(*f, value.clone(), HostTime(now));
        }
        due
    }

    /// A display of `display` Hz changes a value every frame for `moving` seconds, beside a 60 Hz world: the times of
    /// the sends, in ns, the last value sent and the last value written.
    fn run(display: i64, moving: i64) -> (Vec<i64>, Vec<u8>, Vec<u8>) {
        let (mut v, mut p, r) = (LocalValues::default(), Publisher::default(), Record::default());
        let (mut frame, mut times, mut last) = (0i64, Vec::new(), Vec::new());
        for k in 0..(moving + 1) * 60 {
            let now = k * 1000 * MS / 60;
            while frame * 1000 * MS / display <= now && frame < moving * display {
                v.set(field(1), &(frame as u32 + 1).to_le_bytes());
                frame += 1;
            }
            for (_, value) in step(&mut p, now, &v, &r) {
                times.push(now);
                last = value;
            }
        }
        (times, last, v.get(&field(1)).unwrap().to_vec())
    }

    #[test]
    fn a_72_hz_and_a_144_hz_display_send_at_the_same_times_and_end_on_the_final_value() {
        let (at72, last72, end72) = run(72, 3);
        let (at144, last144, end144) = run(144, 3);
        assert_eq!(at72, at144, "the display's rate doesn't change when values are sent");
        assert!(at72.windows(2).all(|w| w[1] - w[0] >= 100 * MS), "at most every 100 ms: {at72:?}");
        assert!((28..=32).contains(&at72.len()), "it keeps sending while the value changes: {}", at72.len());
        assert_eq!((last72, last144), (end72, end144), "the final value is sent");
    }

    #[test]
    fn a_change_is_sent_at_once_and_an_unchanged_value_once() {
        let (mut v, mut p, r) = (LocalValues::default(), Publisher::default(), Record::default());
        v.set(field(1), &[1]);
        assert_eq!(step(&mut p, 0, &v, &r), [(field(1), vec![1])]);
        for k in 1..100 {
            assert_eq!(step(&mut p, k * 17 * MS, &v, &r), []);
        }
        v.set(field(1), &[2]);
        assert_eq!(step(&mut p, 1700 * MS, &v, &r), [(field(1), vec![2])]);
    }

    #[test]
    fn an_unwired_field_sends_nothing_until_a_reader_comes() {
        let (mut v, mut p, mut r) = (LocalValues::default(), Publisher::default(), Record::default());
        r.unwired.insert(field(1));
        v.set(field(1), &[1]);
        assert_eq!(step(&mut p, 0, &v, &r), []);
        r.unwired.clear();
        assert_eq!(step(&mut p, 17 * MS, &v, &r), [(field(1), vec![1])]);
    }

    /// The record is asked only before the first send: after it, a rollback that takes the publish back for a moment
    /// sends nothing.
    #[test]
    fn it_compares_with_what_it_sent_not_with_the_predicted_record() {
        let (mut v, mut p, mut r) = (LocalValues::default(), Publisher::default(), Record::default());
        r.published.insert(field(1), vec![1]);
        v.set(field(1), &[1]);
        assert_eq!(step(&mut p, 0, &v, &r), [], "the record holds it already, from before a rejoin");
        v.set(field(1), &[2]);
        assert_eq!(step(&mut p, 17 * MS, &v, &r).len(), 1);
        r.published.clear();
        assert_eq!(step(&mut p, 1000 * MS, &v, &r), []);
    }

    #[test]
    fn many_changing_fields_take_turns_within_the_step_s_budget() {
        let (mut v, mut p, r) = (LocalValues::default(), Publisher::default(), Record::default());
        let mut counts: BTreeMap<Field, u32> = BTreeMap::new();
        for k in 0..200i64 {
            for o in 1..=20 {
                v.set(field(o), &k.to_le_bytes());
            }
            let sent = step(&mut p, k * 17 * MS, &v, &r);
            assert!(sent.len() <= PUBLISH_PER_STEP);
            sent.into_iter().for_each(|(f, _)| *counts.entry(f).or_default() += 1);
        }
        assert_eq!(counts.values().copied().collect::<Vec<_>>(), [10; 20], "every field gets the same share");
    }

    #[test]
    fn a_value_that_could_not_be_sent_is_offered_again_as_it_is_then() {
        let (mut v, p, r) = (LocalValues::default(), Publisher::default(), Record::default());
        v.set(field(1), &[1]);
        assert_eq!(p.due(HostTime(0), &v, &r), [(field(1), vec![1])]);
        v.set(field(1), &[2]);
        assert_eq!(p.due(HostTime(17 * MS), &v, &r), [(field(1), vec![2])]);
    }

    /// A player's shader has its versions beside the scripts', with one component in each. An own value of an input stays
    /// while nothing changes, and goes along to a version with another name.
    #[test]
    fn an_own_value_of_a_shader_s_input_follows_to_a_version_with_another_name() {
        use pe_world::script::Author;
        use pe_world::shader::{Input, Inputs, Shader, What};
        let world = |name: &str, inputs: &[&str]| {
            let what = What::F32 { default: vec![0.5], color: false, range: None };
            let input = |n: &&str| Input { name: (*n).into(), what: what.clone(), about: String::new() };
            let list = Inputs::new(name, "", inputs.iter().map(input).collect()).expect("a list");
            let s = Shader { helpers: 1, inputs: list, text: "x".into() };
            let mut w = pe_world::World::new(1, pe_world::BlobStore::default());
            let source = w.blobs().put(&s.pack());
            let desc = s.component(&[7; 32], &pe_seams::Hash(source.hash));
            w.add_idle_script([7; 32], source, Kind::Shader, std::slice::from_ref(&desc), &[], None, Author::LOGIC)
                .expect("a shader");
            (w.snapshot(pe_seams::Frame(1)), desc)
        };
        // The object is in neither world, as one that a rollback took away for now.
        let speed = |d: &ComponentDesc| {
            let field = d.fields().iter().position(|f| f.name == "speed").expect("a field") as u16;
            Field { object: ObjectId::from_u128(1), component: d.id(), field }
        };
        let ((one, was), (two, now)) = (world("Water", &["deep", "speed"]), world("Lake", &["speed"]));
        let (mut versions, mut v, mut p) = (Versions::default(), LocalValues::default(), Publisher::default());
        versions.follow(&one, &mut v, &mut p);
        v.set(speed(&was), &[1, 2, 3, 4]);
        versions.follow(&one, &mut v, &mut p);
        versions.prune(&mut v);
        assert_eq!(v.get(&speed(&was)), Some(&[1, 2, 3, 4][..]), "it is the current version's");
        versions.follow(&two, &mut v, &mut p);
        versions.prune(&mut v);
        assert_eq!((v.get(&speed(&now)), v.len()), (Some(&[1, 2, 3, 4][..]), 1));
    }

    #[test]
    fn a_forgotten_object_loses_its_values_and_what_was_sent() {
        let (mut v, mut p, r) = (LocalValues::default(), Publisher::default(), Record::default());
        v.set(field(1), &[1]);
        v.set(field(2), &[1]);
        step(&mut p, 0, &v, &r);
        v.forget(ObjectId::from_u128(1));
        p.forget(|f| f.object == ObjectId::from_u128(1));
        assert_eq!((v.get(&field(1)), v.len()), (None, 1));
        v.set(field(1), &[1]);
        assert_eq!(p.due(HostTime(17 * MS), &v, &r), [(field(1), vec![1])], "as if it had never been sent");
    }
}
