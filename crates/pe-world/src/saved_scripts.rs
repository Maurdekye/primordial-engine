//! The scripts a saved domain carries (world-model.md 2.5;
//! @ticket:primordial-engine/a-saved-domain-and-a-saved-object-keep-their-scr): each script's source and the layouts of its
//! components, its rows on the saved objects, the per-player settings, and the order's pins.
//!
//! - **A component's id follows from the script's source** ([`script_component_id`]), so the rows fit the world they're put
//!   into before the script is built there, and stay as ordinary data when it can't be. Reading checks each id.
//! - **What names an object goes by its place among the items,** as the engine components' links do.
//! - **No built module is saved,** and no player's own values: the first is made from the source on each machine, the
//!   second were never shared.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{Hash, ObjectId};
use pe_sim::{ComponentDesc, ComponentId};

use crate::components::BlobRef;
use crate::cycle_pins::{PinKey, Pins};
use crate::edit::MAX_ROW_BYTES;
use crate::links::{links, relink};
use crate::per_player::{
    Declared, MAX_DECLARED, MAX_PER_OBJECT, Mode, ModeKey, ModeRow, Selector, declared_bytes, declared_canonical,
    declared_from,
};
use crate::script::{AssetId, Author, Kind, MAX_SCRIPTS, Ran, declared_fit, is_kept_for_it, script_component_id};
use crate::world::World;

/// The most components one saved script may declare, its tag among them.
const MAX_COMPONENTS: usize = 1024;

/// One script: what a world needs to hold its rows and to build it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedScript {
    pub asset: AssetId,
    /// The source archive of the version that ran; its bytes are among the content's blobs.
    pub source: BlobRef,
    pub kind: Kind,
    /// Its components, in id order, its tag among them.
    pub components: Vec<ComponentDesc>,
    /// The modes its version declares for its components' fields, in (component, field) order.
    pub declared: Vec<Declared>,
    /// When it ran in this domain, in its steps; `None` for one that never has.
    pub ran: Option<Ran>,
    /// Whose it is. Only a home's file has it ([`Kept`]): players hand single objects on.
    pub by: Author,
}

/// What content carries of scripts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scripts {
    /// In asset order.
    pub scripts: Vec<SavedScript>,
    /// The scripts' rows: the item, the component and the bytes, in that order, links by place ([`super::content`]).
    pub rows: Vec<(u32, ComponentId, Vec<u8>)>,
    /// The per-player settings on the items, of the engine's components too: the item, the component, the field's index.
    pub modes: BTreeMap<(u32, ComponentId, u16), ModeRow>,
    pub pins: Pins,
}

/// A script with its pins, as a home's growing file has it ([`crate::savelog`]): what it holds on an object is with the
/// object there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub script: SavedScript,
    pub pins: Pins,
}

impl Kept {
    /// [`Scripts::encode`]'s bytes of one script, without rows or settings, then whose it is if `by`.
    pub(crate) fn encode(&self, by: bool) -> Vec<u8> {
        let mut w = Scripts { pins: self.pins.clone(), ..Scripts::default() }.encode_one(&self.script);
        if by {
            w.extend_from_slice(&self.script.by.bytes());
        }
        w
    }

    /// Reads [`Kept::encode`]'s bytes; without `by`, it is world logic's. Whether its source is there is for the caller to
    /// look.
    pub(crate) fn decode(bytes: &[u8], by: bool) -> Option<Kept> {
        let (bytes, by) = if by {
            let (bytes, last) = bytes.split_last_chunk()?;
            (bytes, Author::from(*last)?)
        } else {
            (bytes, Author::LOGIC)
        };
        let mut o = Scripts::decode_one(bytes, 0, |_| true)?;
        Some(Kept { script: SavedScript { by, ..o.scripts.pop()? }, pins: o.pins })
    }
}

/// The scripts a save of `world` holds, in asset order: every one whose source is here, running or not. Without its source a
/// script could never be built again.
pub(crate) fn scripts_of(world: &World) -> BTreeMap<AssetId, SavedScript> {
    let registry = world.store().registry();
    let running = world.modules().iter().map(|(a, m)| {
        (a, m.source, Kind::of(m.local), &m.components, Some(Ran { born: m.born, changed: m.changed }), m.by)
    });
    let idle = world.idle_scripts().iter().map(|(a, i)| (a, i.source, i.kind, &i.components, i.ran, i.by));
    (running.chain(idle))
        .filter(|(_, source, ..)| world.blobs().get(source).is_some())
        .map(|(&asset, source, kind, ids, ran, by)| {
            let components = ids.iter().filter_map(|&c| registry.get(c).cloned()).collect();
            let declared = world.per_player().declared_of(ids);
            (asset, SavedScript { asset, source, kind, components, declared, ran, by })
        })
        .collect()
}

fn pins_of(pins: &Pins, asset: &AssetId) -> Pins {
    pins.iter().filter(|(k, _)| k.script == *asset).map(|(k, r)| (k.clone(), *r)).collect()
}

/// [`scripts_of`], each with its pins.
pub(crate) fn kept_of(world: &World) -> Vec<Kept> {
    let pins = world.cycle_pins();
    scripts_of(world).into_values().map(|script| Kept { pins: pins_of(pins, &script.asset), script }).collect()
}

/// Whether a save may hold `row` of a script's component `desc`. Marks say something of one object in one world, so none
/// does, like a copy.
pub(crate) fn row_fits(desc: &ComponentDesc, row: &[u8]) -> bool {
    !is_kept_for_it(desc.name()) && row.len() == desc.size() && desc.invalid_field(row).is_none()
}

/// A per-player setting on an object: the component, the field's index and the setting.
pub type ModeOn = (ComponentId, u16, ModeRow);

/// One object's settings as bytes, and back.
pub(crate) fn modes_bytes(modes: &[ModeOn]) -> Vec<u8> {
    let mut w = Vec::new();
    modes.iter().for_each(|m| mode_bytes(&mut w, m));
    w
}

pub(crate) fn modes_from(bytes: &[u8]) -> Option<Vec<ModeOn>> {
    let mut r = Rd(bytes);
    let mut out: Vec<ModeOn> = Vec::new();
    while !r.0.is_empty() {
        let m = mode_from(&mut r)?;
        if out.last().is_some_and(|l| (l.0, l.1) >= (m.0, m.1)) || out.len() == MAX_PER_OBJECT {
            return None;
        }
        out.push(m);
    }
    Some(out)
}

fn mode_bytes(w: &mut Vec<u8>, (c, field, m): &ModeOn) {
    w.extend_from_slice(&c.0.to_le_bytes());
    w.extend_from_slice(&field.to_le_bytes());
    w.push(m.mode as u8);
    let (code, member) = m.selector.code();
    w.push(code);
    w.extend_from_slice(&member);
}

fn mode_from(r: &mut Rd) -> Option<ModeOn> {
    let (c, field) = (ComponentId(u128::from_le_bytes(r.arr()?)), u16::from_le_bytes(r.arr()?));
    let mode = Mode::from_code(r.arr::<1>()?[0])?;
    let code = r.arr::<1>()?[0];
    let selector = Selector::from_code(code, r.arr()?)?;
    Some((c, field, ModeRow { mode, selector }))
}

impl Scripts {
    /// Each script with its pins.
    pub(crate) fn kept(&self) -> impl Iterator<Item = Kept> + '_ {
        self.scripts.iter().map(|s| Kept { script: s.clone(), pins: pins_of(&self.pins, &s.asset) })
    }

    pub fn is_empty(&self) -> bool {
        self.scripts.is_empty() && self.rows.is_empty() && self.modes.is_empty() && self.pins.is_empty()
    }

    /// The scripts of `world` with what they hold on the objects of `index`, which gives each its place: every script, the
    /// ones that don't run and those no object holds a row of too.
    pub(crate) fn of_world(world: &World, index: &BTreeMap<ObjectId, u32>) -> Scripts {
        let store = world.store();
        let mut out = Scripts::default();
        let scripts = scripts_of(world);
        let to = |id: ObjectId| index.get(&id).map_or(ObjectId::NONE, |&i| crate::content::at_item(i));
        // Marks say something of one object in one world, so a save has none, like a copy.
        let kept = |d: &&ComponentDesc| !is_kept_for_it(d.name());
        for desc in scripts.values().flat_map(|s| &s.components).filter(kept) {
            for (&x, &item) in index {
                if let Some(row) = store.get_raw(desc.id(), x) {
                    let mut row = row.to_vec();
                    relink(desc, &mut row, to);
                    out.rows.push((item, desc.id(), row));
                }
            }
        }
        out.rows.sort_by_key(|r| (r.0, r.1));
        let theirs: BTreeSet<ComponentId> = scripts.values().flat_map(|s| &s.components).map(|d| d.id()).collect();
        let ours = |c: ComponentId| c.0 < ComponentId::FIRST_USER || theirs.contains(&c);
        for (k, row) in world.per_player().modes.iter() {
            if let Some(&item) = k.object.and_then(|o| index.get(&o))
                && ours(k.component)
            {
                out.modes.insert((item, k.component, k.field), *row);
            }
        }
        let pins = world.cycle_pins().iter().filter(|(k, _)| scripts.contains_key(&k.script));
        out.pins = pins.map(|(k, r)| (k.clone(), *r)).collect();
        out.scripts = scripts.into_values().collect();
        out
    }

    /// The description of a saved script's component `c`.
    pub fn desc(&self, c: ComponentId) -> Option<&ComponentDesc> {
        self.scripts.iter().flat_map(|s| &s.components).find(|d| d.id() == c)
    }

    /// Adds these scripts to `w` as ones that don't run yet ([`World::add_idle_script`]) and puts their rows, settings and
    /// pins on the objects `real` gives for the items: the scripts' data is there from the first step. World logic's writes
    /// at genesis, so no right is asked. An item left out of the world loses its rows. Returns the scripts the world
    /// refused, whose rows stay out too. A link for which `outward` is true leads out of this content and stays as it is.
    pub(crate) fn put_into(
        &self,
        w: &mut World,
        real: impl Fn(u32) -> Option<ObjectId>,
        outward: impl Fn(ObjectId) -> bool,
    ) -> Vec<AssetId> {
        let mut refused = Vec::new();
        for s in &self.scripts {
            if w.add_idle_script(s.asset, s.source, s.kind, &s.components, &s.declared, s.ran, s.by).is_err() {
                refused.push(s.asset);
            }
        }
        let descs: BTreeMap<ComponentId, ComponentDesc> = (self.scripts.iter())
            .filter(|s| !refused.contains(&s.asset))
            .flat_map(|s| &s.components)
            .map(|d| (d.id(), d.clone()))
            .collect();
        self.rows_into(w, real, outward, &descs);
        for (k, row) in &self.pins {
            if !refused.contains(&k.script) {
                Arc::make_mut(&mut w.cycle_pins).insert(k.clone(), *row);
            }
        }
        refused
    }

    /// Puts the rows of the components in `descs` and the settings on the objects `real` gives for the items, as
    /// [`Self::put_into`] does.
    pub(crate) fn rows_into(
        &self,
        w: &mut World,
        real: impl Fn(u32) -> Option<ObjectId>,
        outward: impl Fn(ObjectId) -> bool,
        descs: &BTreeMap<ComponentId, ComponentDesc>,
    ) {
        let live = |w: &World, item: u32| real(item).filter(|&x| w.store().exists(x));
        for (item, c, row) in &self.rows {
            let (Some(x), Some(desc)) = (live(w, *item), descs.get(c)) else { continue };
            let mut row = row.clone();
            let here = |id| crate::content::item_at(id).and_then(|i| live(w, i)).unwrap_or(ObjectId::NONE);
            relink(desc, &mut row, |id| if outward(id) { id } else { here(id) });
            // Its bytes were checked as they were read, and the object is there.
            let _ = w.store.insert_raw(*c, x, &row);
        }
        let mut per: BTreeMap<u32, usize> = BTreeMap::new();
        for (&(item, component, field), row) in &self.modes {
            let Some(x) = live(w, item) else { continue };
            let known = component.0 < ComponentId::FIRST_USER || descs.contains_key(&component);
            let fits =
                w.store().registry().get(component).and_then(|d| d.fields().get(usize::from(field))).is_some_and(|f| {
                    crate::per_player::eligible(component, w.is_tag(component), f)
                        && crate::per_player::selector_fits(row.selector, f)
                        && crate::per_player::value_fits(row, f)
                });
            let n = per.entry(item).or_default();
            if known && fits && *n < MAX_PER_OBJECT {
                *n += 1;
                let key = ModeKey { component, field, object: Some(x) };
                Arc::make_mut(&mut w.per_player).modes.insert(key, *row);
            }
        }
    }

    /// The items stand elsewhere now, the one at place `i` at `now[i]`, in the same order: what the scripts hold on them
    /// goes along.
    pub(crate) fn move_items(&mut self, now: &[u32]) {
        let to =
            |id| crate::content::item_at(id).and_then(|i| now.get(i as usize)).map(|&i| crate::content::at_item(i));
        let mut rows = std::mem::take(&mut self.rows);
        for (item, c, row) in &mut rows {
            *item = now[*item as usize];
            if let Some(desc) = self.desc(*c) {
                relink(desc, row, |id| to(id).unwrap_or(ObjectId::NONE));
            }
        }
        self.rows = rows;
        let modes = std::mem::take(&mut self.modes);
        self.modes = modes.into_iter().map(|((item, c, f), row)| ((now[item as usize], c, f), row)).collect();
    }

    /// The bytes of content's `scripts` section: each script by itself, its length first, with its rows, settings and pins,
    /// and then the settings of the engine's components. Counts and lengths are `u32`, everything little-endian and in
    /// order.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut w = Vec::new();
        count(&mut w, self.scripts.len());
        for s in &self.scripts {
            lp(&mut w, &self.encode_one(s));
        }
        self.encode_modes(&mut w, |c| c.0 < ComponentId::FIRST_USER);
        w
    }

    fn encode_one(&self, s: &SavedScript) -> Vec<u8> {
        let mut w = Vec::new();
        w.extend_from_slice(&s.asset);
        w.extend_from_slice(&s.source.hash);
        w.extend_from_slice(&s.source.len.to_le_bytes());
        w.push(s.kind as u8);
        count(&mut w, s.components.len());
        for d in &s.components {
            w.extend_from_slice(&d.id().0.to_le_bytes());
            lp(&mut w, &crate::tree::desc_bytes(d));
        }
        count(&mut w, s.declared.len());
        for d in &s.declared {
            declared_bytes(&mut w, d);
        }
        w.push(u8::from(s.ran.is_some()));
        if let Some(Ran { born, changed }) = s.ran {
            w.extend_from_slice(&born.to_le_bytes());
            w.extend_from_slice(&changed.to_le_bytes());
        }
        let own = |c: ComponentId| s.components.binary_search_by_key(&c, |d| d.id()).is_ok();
        count(&mut w, self.rows.iter().filter(|r| own(r.1)).count());
        for (item, c, row) in self.rows.iter().filter(|r| own(r.1)) {
            w.extend_from_slice(&item.to_le_bytes());
            w.extend_from_slice(&c.0.to_le_bytes());
            lp(&mut w, row);
        }
        self.encode_modes(&mut w, own);
        let pins = crate::cycle_pins::entries(&pins_of(&self.pins, &s.asset));
        count(&mut w, pins.len());
        for (k, v) in &pins {
            lp(&mut w, k);
            lp(&mut w, v);
        }
        w
    }

    /// The settings of the components `of` picks.
    fn encode_modes(&self, w: &mut Vec<u8>, of: impl Fn(ComponentId) -> bool) {
        count(w, self.modes.keys().filter(|k| of(k.1)).count());
        for ((item, c, field), m) in self.modes.iter().filter(|(k, _)| of(k.1)) {
            w.extend_from_slice(&item.to_le_bytes());
            mode_bytes(w, &(*c, *field, *m));
        }
    }

    /// Reads [`Scripts::encode`]'s bytes for content of `items` items whose blobs `has` knows, with the places of the
    /// scripts it can't read, which cost only themselves. `None` if the section itself isn't one. (The bytes aren't
    /// damaged: content's own hash covers them. A script that can't be read was written by another build, or wrongly.)
    pub(crate) fn decode(bytes: &[u8], items: usize, has: impl Fn(&BlobRef) -> bool) -> Option<(Scripts, Vec<usize>)> {
        let mut r = Rd(bytes);
        let mut out = Scripts::default();
        let mut bad = Vec::new();
        for i in 0..r.count(usize::MAX)? {
            let one = r.lp()?;
            let fits = out.scripts.len() < MAX_SCRIPTS;
            match Scripts::decode_one(one, items, &has).filter(|o| fits && out.takes(o)) {
                Some(o) => {
                    out.scripts.extend(o.scripts);
                    out.rows.extend(o.rows);
                    out.modes.extend(o.modes);
                    out.pins.extend(o.pins);
                }
                None => bad.push(i),
            }
        }
        out.modes.extend(decode_modes(&mut r, items, |c| c.0 < ComponentId::FIRST_USER)?);
        if !r.0.is_empty() || out.pins.len() > crate::cycle_pins::MAX_PINS {
            return None;
        }
        out.rows.sort_by_key(|r| (r.0, r.1));
        Some((out, bad))
    }

    /// Whether the one script of `o` can join these: it comes after them, and none of its components is another's.
    fn takes(&self, o: &Scripts) -> bool {
        let new = |s: &SavedScript| self.scripts.last().is_none_or(|l| l.asset < s.asset);
        o.scripts.iter().all(|s| new(s) && s.components.iter().all(|d| self.desc(d.id()).is_none()))
    }

    /// One script's bytes. `None` for anything [`Scripts::encode_one`] wouldn't write, and for a component whose id doesn't
    /// follow from the script's source.
    fn decode_one(bytes: &[u8], items: usize, has: impl Fn(&BlobRef) -> bool) -> Option<Scripts> {
        let mut r = Rd(bytes);
        let asset: AssetId = r.arr()?;
        let source = BlobRef { hash: r.arr()?, len: u64::from_le_bytes(r.arr()?) };
        let kind = Kind::from_code(r.arr::<1>()?[0])?;
        if source.len > u64::from(crate::source::MAX_SOURCE_BYTES) || !has(&source) {
            return None;
        }
        let v = Hash(source.hash);
        let v = if kind == Kind::Shader { crate::shader::of_asset(&asset, &v) } else { v };
        let mut components: Vec<ComponentDesc> = Vec::new();
        for _ in 0..r.count(MAX_COMPONENTS)? {
            let id = ComponentId(u128::from_le_bytes(r.arr()?));
            let d = crate::import::decode_desc(id, r.lp()?)?;
            let derived = script_component_id(&v, d.name(), d.fields().to_vec());
            // Only a shader's has defaults: no commit makes a script's with one.
            let default = kind != Kind::Shader && d.default_row().is_some();
            if default || derived != Some(id) || components.last().is_some_and(|l| l.id() >= id) {
                return None;
            }
            components.push(d);
        }
        let mut declared: Vec<Declared> = Vec::new();
        for _ in 0..r.count(MAX_DECLARED)? {
            declared.push(declared_from(&r.arr()?)?);
        }
        if !declared_canonical(&declared, &components) || !declared_fit(&components, &declared) {
            return None;
        }
        let ran = match r.flag()? {
            false => None,
            true => Some(Ran { born: u64::from_le_bytes(r.arr()?), changed: u64::from_le_bytes(r.arr()?) }),
        };
        if ran.is_some_and(|r| r.born > r.changed) {
            return None;
        }
        let of = |c: ComponentId| components.binary_search_by_key(&c, |d| d.id()).ok().map(|i| &components[i]);
        let known = |id| crate::content::item_at(id).is_some_and(|i| (i as usize) < items);
        let mut rows: Vec<(u32, ComponentId, Vec<u8>)> = Vec::new();
        for _ in 0..r.count(usize::MAX)? {
            let (item, c) = (u32::from_le_bytes(r.arr()?), ComponentId(u128::from_le_bytes(r.arr()?)));
            let row = r.lp().filter(|b| b.len() <= MAX_ROW_BYTES)?;
            let desc = of(c)?;
            let right = (item as usize) < items && row_fits(desc, row) && links(desc, row).all(known);
            if !right || rows.last().is_some_and(|l| (l.0, l.1) >= (item, c)) {
                return None;
            }
            rows.push((item, c, row.to_vec()));
        }
        let modes = decode_modes(&mut r, items, |c| of(c).is_some())?;
        let mut pins: Vec<(&[u8], &[u8])> = Vec::new();
        for _ in 0..r.count(crate::cycle_pins::MAX_PINS)? {
            pins.push((r.lp()?, r.lp()?));
        }
        let sorted = pins.windows(2).all(|w| w[0].0 < w[1].0);
        let pins = crate::cycle_pins::from_entries(&pins)?;
        if !sorted || !pins.keys().all(|k| k.script == asset) || !r.0.is_empty() {
            return None;
        }
        // A shader has its one component and never ran (7.9c).
        if kind == Kind::Shader && (components.len(), declared.len(), pins.len(), ran) != (1, 0, 0, None) {
            return None;
        }
        Some(Scripts {
            scripts: vec![SavedScript { asset, source, kind, components, declared, ran, by: Author::LOGIC }],
            rows,
            modes,
            pins,
        })
    }

    /// These scripts joined by `other`, whose items were appended after `base` others: a script both
    /// have in the same version stays as these have it. One they have in another version is left out with its rows, which
    /// are counted. One whose source another script here has joins that script, under its id: a component's id follows
    /// from the source alone, so a second script of the same source couldn't hold its own rows. (A shader's follows from its
    /// own id too, so it stays one of its own.) One that is new here has never run here: the steps it ran at were another domain's.
    pub(crate) fn appended(&mut self, other: &Scripts, base: u32) -> usize {
        let mut lost = 0;
        // `other`'s scripts that are here now, each with its id here.
        let mut taken: BTreeMap<AssetId, AssetId> = BTreeMap::new();
        for s in &other.scripts {
            let same = |m: &&SavedScript| m.source == s.source && (m.asset == s.asset || s.kind != Kind::Shader);
            if let Some(m) = self.scripts.iter().find(same) {
                taken.insert(s.asset, m.asset);
            } else if let Err(i) = self.scripts.binary_search_by_key(&s.asset, |m| m.asset) {
                self.scripts.insert(i, SavedScript { ran: None, by: Author::LOGIC, ..s.clone() });
                taken.insert(s.asset, s.asset);
            }
        }
        let of = |c: ComponentId| other.scripts.iter().find(|s| s.components.iter().any(|d| d.id() == c));
        let ours = |c: ComponentId| of(c).is_some_and(|s| taken.contains_key(&s.asset));
        let moved = |id| crate::content::item_at(id).map_or(ObjectId::NONE, |i| crate::content::at_item(i + base));
        for (item, c, row) in &other.rows {
            let Some(desc) = other.desc(*c).filter(|_| ours(*c)) else {
                lost += 1;
                continue;
            };
            let mut row = row.clone();
            relink(desc, &mut row, moved);
            self.rows.push((item + base, *c, row));
        }
        for (&(item, c, field), row) in &other.modes {
            if c.0 < ComponentId::FIRST_USER || ours(c) {
                self.modes.insert((item + base, c, field), *row);
            }
        }
        for (k, row) in &other.pins {
            if let Some(&script) = taken.get(&k.script) {
                self.pins.entry(PinKey { script, ..k.clone() }).or_insert(*row);
            }
        }
        lost
    }
}

type Modes = BTreeMap<(u32, ComponentId, u16), ModeRow>;

/// Reads [`Scripts::encode_modes`]'s bytes; `None` for a component `of` doesn't pick.
fn decode_modes(r: &mut Rd, items: usize, of: impl Fn(ComponentId) -> bool) -> Option<Modes> {
    let mut modes = Modes::new();
    for _ in 0..r.count(usize::MAX)? {
        let item = u32::from_le_bytes(r.arr()?);
        let (c, field, row) = mode_from(r)?;
        let key = (item, c, field);
        if item as usize >= items || !of(key.1) || modes.last_key_value().is_some_and(|(l, _)| *l >= key) {
            return None;
        }
        modes.insert(key, row);
    }
    Some(modes)
}

fn count(w: &mut Vec<u8>, n: usize) {
    w.extend_from_slice(&(n as u32).to_le_bytes());
}

/// `bytes` with their length first.
fn lp(w: &mut Vec<u8>, bytes: &[u8]) {
    count(w, bytes.len());
    w.extend_from_slice(bytes);
}

/// A bounds-checked reader of the section's bytes.
struct Rd<'a>(&'a [u8]);

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn arr<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn flag(&mut self) -> Option<bool> {
        match self.arr::<1>()?[0] {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn count(&mut self, max: usize) -> Option<usize> {
        Some(u32::from_le_bytes(self.arr()?) as usize).filter(|&n| n <= max)
    }
    fn lp(&mut self) -> Option<&'a [u8]> {
        let n = self.count(usize::MAX)?;
        self.take(n)
    }
}
