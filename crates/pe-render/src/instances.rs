//! What the scene's shapes and meshes are drawn from (render.md 6, "The kept world"): one record per drawn thing on the
//! graphics card, and per picture a list of the records it draws.
//!
//! - **The kept world's records stay on the card** ([`Resting`]). Each is written when its object changes and at no
//!   other time, a moving head included: its place is relative to the middle of its region (regions.rs), and a picture
//!   gives each region it draws one offset from the frame's anchor.
//! - **A picture lists what lies in the regions it sees,** once for the views and once for the key light's shadow box.
//!   Regions out of both aren't looked at.
//! - **Everything else is loose:** hands, what they hold, cues, a capture's world. Written anew for each picture,
//!   relative to the anchor.
//! - **One draw per mesh** (and per [`PAGE`] of kept records), however many regions are in view.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::ops::Range;

use bytemuck::{Pod, Zeroable};
use glam::{DMat3, DVec3};
use pe_seams::idmap::IdMap;
use pe_seams::{BlobRef, ObjectId, Pos};

use crate::camera::ViewVolume;
use crate::faces::FaceItem;
use crate::kept::KeptObject;
use crate::pose::{WorldPose, offset_vec};
use crate::regions::{Regions, region_of};
use crate::scene::{DrawItem, LightItem, MeshKey};

/// The kept records in one buffer: 6 MB, far below what one binding may hold (128 MB). A larger world has more
/// buffers, so growing never copies.
pub(crate) const PAGE: u32 = 1 << 16;
/// The missing mesh files asked for in one picture.
const ASKED: usize = 16;
/// The kept objects each picture looks at though nothing says they changed ([`Resting::look_round`]).
const LOOKED_AT: usize = 4;
/// Pictures and cards this near are kept ready though they are out of view, m, so turning round shows them at once.
const FACES_READY: f64 = 16.0;

/// scene.wgsl's `Instance`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, PartialEq)]
pub(crate) struct Instance {
    /// The model matrix's three columns, and in their fourth numbers its translation: from the region's middle, or from
    /// the anchor for a loose one.
    pub model: [[f32; 4]; 3],
    pub color: [f32; 4],
    pub emissive_rough: [f32; 4],
    pub params: [f32; 4],
}

impl Instance {
    /// At `pose` and `size`, relative to `from`, white and matt.
    pub fn at(from: Pos, pose: &WorldPose, size: [f32; 3]) -> Instance {
        let r = DMat3::from_quat(pose.rot.normalize());
        let t = offset_vec(pose.pos - from);
        let column = |v: DVec3, k: f32, t: f64| {
            let c = v * f64::from(k);
            [c.x as f32, c.y as f32, c.z as f32, t as f32]
        };
        Instance {
            model: [column(r.x_axis, size[0], t.x), column(r.y_axis, size[1], t.y), column(r.z_axis, size[2], t.z)],
            color: [1.0; 4],
            emissive_rough: [0.0, 0.0, 0.0, 1.0],
            params: [0.0; 4],
        }
    }

    /// With `it`'s look, as see-through as `alpha`.
    pub fn looking(self, it: &DrawItem, alpha: f32) -> Instance {
        let a = &it.appearance;
        Instance {
            color: [a.base_color[0], a.base_color[1], a.base_color[2], alpha],
            emissive_rough: [a.emissive[0], a.emissive[1], a.emissive[2], a.roughness],
            params: [a.metalness, 0.0, 0.0, 0.0],
            ..self
        }
    }
}

/// How an item is drawn: its mesh, the size the mesh is drawn at, and how far it then reaches from the item's place.
pub(crate) struct Fitted {
    pub mesh: MeshKey,
    pub size: [f32; 3],
    pub reach: f64,
    /// The mesh file it waits for, while a stand-in is drawn.
    pub missing: Option<BlobRef>,
}

/// One draw: a mesh, the page its records are in, and its part of the picture's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Draw {
    pub mesh: MeshKey,
    pub page: usize,
    pub list: Range<u32>,
}

/// An entry of a picture's list, a vertex attribute (scene.wgsl): the record, and its region's offset.
pub(crate) type Listed = [u32; 2];

/// What a picture draws of the kept world.
pub(crate) struct Picked {
    /// Goes behind the loose records' own entries.
    pub list: Vec<Listed>,
    /// Each listed region's middle, from the anchor. The first is the loose records': nothing.
    pub offsets: Vec<[f32; 4]>,
    pub view: Vec<Draw>,
    pub shadow: Vec<Draw>,
    /// In view or near.
    pub faces: Vec<FaceItem>,
}

impl Default for Picked {
    fn default() -> Picked {
        Picked { list: Vec::new(), offsets: vec![[0.0; 4]], view: Vec::new(), shadow: Vec::new(), faces: Vec::new() }
    }
}

/// The key light's shadow box, round the anchor and turned to the light.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShadowBox {
    pub anchor: Pos,
    /// Unit vectors: across, up, and along the light.
    pub axes: [DVec3; 3],
    /// How far it reaches along each, both ways.
    pub half: [f64; 3],
}

impl ShadowBox {
    fn touches(&self, middle: Pos, half: f64) -> bool {
        let c = offset_vec(middle - self.anchor);
        // A hair wider, for the shader's f32. An endless `half` touches.
        let apart = |a: &DVec3, h: f64| a.dot(c).abs() > h * 1.001 + half * a.abs().element_sum();
        !self.axes.iter().zip(self.half).any(|(a, h)| apart(a, h))
    }
}

/// Where an object's parts are.
#[derive(Default)]
struct Place {
    /// Region, mesh and record.
    item: Option<(usize, MeshKey, u32)>,
    missing: Option<BlobRef>,
    /// The light's region; `None` within for one that reaches everywhere.
    light: Option<Option<usize>>,
    /// The regions of its faces, in order.
    faces: Vec<usize>,
}

/// The things drawn in one region. By id within a mesh, so of two surfaces in the same place the same one always shows.
#[derive(Default)]
struct Things {
    items: Vec<(MeshKey, Vec<(ObjectId, u32)>)>,
    faces: Vec<(ObjectId, FaceItem)>,
}

impl Things {
    fn is_empty(&self) -> bool {
        self.items.is_empty() && self.faces.is_empty()
    }
}

/// The kept world as the renderer holds it: where every object is, and what has to be written.
#[derive(Default)]
pub(crate) struct Resting {
    /// The kept world it was brought up to.
    last: IdMap<KeptObject>,
    places: HashMap<ObjectId, Place>,
    things: Regions<Things>,
    lights: Regions<Vec<(ObjectId, LightItem)>>,
    /// Lights without an end to their reach: every view looks at each.
    everywhere: BTreeMap<ObjectId, LightItem>,
    /// Records given back, the lowest first, and how many were ever given out.
    free: BinaryHeap<Reverse<u32>>,
    records: u32,
    writes: Vec<(u32, Instance)>,
    /// How many kept objects draw each mesh.
    uses: BTreeMap<MeshKey, u32>,
    waiting: BTreeMap<BlobRef, BTreeSet<ObjectId>>,
    /// The missing file asked for last.
    asked: Option<BlobRef>,
    /// How far the rolling check has gone round, and the records it writes again.
    looked: usize,
    again: Vec<(u32, Instance)>,
    /// How often that check found something wrong; several objects in one picture are once.
    misses: u32,
}

/// By their print too: a NaN isn't equal to itself.
fn alike<T: PartialEq + std::fmt::Debug>(a: &T, b: &T) -> bool {
    a == b || format!("{a:?}") == format!("{b:?}")
}

impl Resting {
    /// Whether the rolling check found something wrong a second time: every picture makes everything anew from there on,
    /// until the world is empty.
    pub fn off(&self) -> bool {
        self.misses > 1
    }

    /// Bring everything up to `now`. `fit` says how an item is drawn. This costs what differs from the last time.
    pub fn follow(&mut self, now: &IdMap<KeptObject>, fit: &mut dyn FnMut(&DrawItem) -> Fitted) {
        if self.off() {
            *self = Resting { misses: self.misses, ..Resting::default() };
        }
        let last = std::mem::replace(&mut self.last, now.clone());
        now.diff(&last, |id, object, _| self.put(id, object, fit));
        if self.last.is_empty() {
            *self = Resting::default();
        }
    }

    /// Draw the objects whose mesh file has come as themselves. `has`: whether a file is there.
    pub fn arrivals(&mut self, mut has: impl FnMut(&BlobRef) -> bool, fit: &mut dyn FnMut(&DrawItem) -> Fitted) {
        use std::ops::Bound::{Excluded, Unbounded};
        for _ in 0..self.waiting.len().min(ASKED) {
            let next = self.asked.and_then(|a| self.waiting.range((Excluded(a), Unbounded)).next());
            let Some((&blob, _)) = next.or_else(|| self.waiting.iter().next()) else { return };
            self.asked = Some(blob);
            if has(&blob) {
                for id in self.waiting.remove(&blob).into_iter().flatten() {
                    let object = self.last.get(&id).cloned();
                    self.put(id, object.as_ref(), fit);
                }
            }
        }
    }

    /// Look at another few objects, so that all come round, in every build of the game: is each listed where it is, and
    /// drawn as it is? Their records are written again, since what is on the card can't be read back cheaply. If one is
    /// wrong, or there is one too many, everything is made anew from the kept world, the only thing here that goes over
    /// all of it; after a second time every picture does that ([`Resting::off`]), and there is nothing left to check.
    /// Returns how many were wrong: each is a bug.
    pub fn look_round(&mut self, fit: &mut dyn FnMut(&DrawItem) -> Fitted) -> u32 {
        if self.off() {
            return 0;
        }
        let last = self.last.clone();
        let at = self.looked;
        self.looked = at.wrapping_add(LOOKED_AT);
        let mut wrong = u32::from(self.places.len() != last.len());
        for k in 0..LOOKED_AT.min(last.len()) {
            let Some((id, object)) = last.nth(at.wrapping_add(k) % last.len()) else { break };
            match self.record_of(*id, object, fit) {
                Some(record) => self.again.extend(record),
                None => wrong += 1,
            }
        }
        if wrong > 0 {
            *self = Resting { looked: self.looked, misses: self.misses + 1, ..Resting::default() };
            self.follow(&last, fit);
        }
        wrong
    }

    /// `object`'s record, if it has one, or `None` if something of it isn't held as it is.
    fn record_of(
        &self,
        id: ObjectId,
        object: &KeptObject,
        fit: &mut dyn FnMut(&DrawItem) -> Fitted,
    ) -> Option<Option<(u32, Instance)>> {
        let place = self.places.get(&id)?;
        let light = match (&object.light, place.light) {
            (None, None) => true,
            (Some(l), Some(None)) => self.everywhere.get(&id).is_some_and(|o| alike(o, l)),
            (Some(l), Some(Some(region))) => {
                let lights = self.lights.get(region)?;
                let (middle, reach) = crate::lights::reach_of(l)?;
                self.lights.region(region) == region_of(middle, reach)
                    && lights.iter().any(|(o, held)| *o == id && alike(held, l))
            }
            _ => false,
        };
        let faces = object.faces.len() == place.faces.len()
            && object.faces.iter().zip(&place.faces).all(|(f, region)| {
                let held = self.things.get(*region).map_or(&[][..], |t| &t.faces);
                let own = &held[held.partition_point(|(o, _)| *o < id)..];
                own.iter().take_while(|(o, _)| *o == id).any(|(_, held)| alike(held, f))
            });
        if !light || !faces {
            return None;
        }
        match (&object.item, place.item) {
            (None, None) => Some(None),
            (Some(it), Some((region, mesh, record))) => {
                let items = &self.things.get(region)?.items;
                let ids = &items[items.binary_search_by_key(&mesh, |(m, _)| *m).ok()?].1;
                let listed = ids[ids.binary_search_by_key(&id, |(o, _)| *o).ok()?].1 == record;
                if place.missing.is_some() {
                    // Its file may have come without being asked for yet: `arrivals` makes it anew then.
                    return listed.then_some(None);
                }
                let d = fit(it);
                let right = listed && d.mesh == mesh && self.things.region(region) == region_of(it.pose.pos, d.reach);
                let at = Instance::at(self.things.middle(region), &it.pose, d.size);
                right.then(|| Some((record, at.looking(it, 1.0))))
            }
            _ => None,
        }
    }

    /// Whether a kept object draws this mesh.
    pub fn draws(&self, mesh: &MeshKey) -> bool {
        self.uses.contains_key(mesh)
    }

    /// The records to write since the last call, in order, none twice.
    fn written(&mut self) -> Vec<(u32, Instance)> {
        let mut w = std::mem::take(&mut self.writes);
        // The latest of each first.
        w.reverse();
        w.sort_by_key(|(k, _)| *k);
        w.dedup_by_key(|(k, _)| *k);
        w
    }

    /// The pages the records need.
    fn pages(&self) -> usize {
        self.records.div_ceil(PAGE) as usize
    }

    fn put(&mut self, id: ObjectId, object: Option<&KeptObject>, fit: &mut dyn FnMut(&DrawItem) -> Fitted) {
        let mut old = self.places.remove(&id).unwrap_or_default();
        let mut new = Place::default();
        if let Some(blob) = old.missing.take()
            && let Some(ids) = self.waiting.get_mut(&blob)
        {
            ids.remove(&id);
            if ids.is_empty() {
                self.waiting.remove(&blob);
            }
        }
        if let Some(it) = object.and_then(|o| o.item.as_ref()) {
            let d = fit(it);
            let (region, _) = self.things.put(region_of(it.pose.pos, d.reach), d.reach);
            let record = match old.item {
                Some((r, mesh, record)) if (r, mesh) == (region, d.mesh) => {
                    old.item = None;
                    record
                }
                _ => self.put_in(id, region, d.mesh),
            };
            let at = Instance::at(self.things.middle(region), &it.pose, d.size);
            self.writes.push((record, at.looking(it, 1.0)));
            new.item = Some((region, d.mesh, record));
            new.missing = d.missing;
            if let Some(blob) = d.missing {
                self.waiting.entry(blob).or_default().insert(id);
            }
        }
        for f in object.map_or(&[][..], |o| &o.faces) {
            let reach = f64::from(f.size[0]).hypot(f64::from(f.size[1])) / 2.0;
            let (region, things) = self.things.put(region_of(f.pose.pos, reach), reach);
            // Behind the same object's old ones, which are taken out below, the first first.
            things.faces.insert(things.faces.partition_point(|(o, _)| *o <= id), (id, f.clone()));
            new.faces.push(region);
        }
        // Before the new light goes in: both are found by the id alone.
        match old.light.take() {
            None => {}
            Some(None) => {
                self.everywhere.remove(&id);
            }
            Some(Some(region)) => {
                let lights = self.lights.get_mut(region).expect("the light is in it");
                lights.retain(|(o, _)| *o != id);
                if lights.is_empty() {
                    self.lights.emptied(region);
                }
            }
        }
        if let Some(l) = object.and_then(|o| o.light) {
            new.light = Some(match crate::lights::reach_of(&l) {
                None => {
                    self.everywhere.insert(id, l);
                    None
                }
                Some((middle, reach)) => {
                    let (region, lights) = self.lights.put(region_of(middle, reach), reach);
                    lights.push((id, l));
                    Some(region)
                }
            });
        }
        self.take_out(id, old);
        if object.is_some() {
            self.places.insert(id, new);
        }
    }

    /// Give `id` a record, listed in `region`.
    fn put_in(&mut self, id: ObjectId, region: usize, mesh: MeshKey) -> u32 {
        let record = match self.free.pop() {
            Some(Reverse(k)) => k,
            None => {
                self.records += 1;
                self.records - 1
            }
        };
        let items = &mut self.things.get_mut(region).expect("just put").items;
        let k = items.binary_search_by_key(&mesh, |(m, _)| *m).unwrap_or_else(|k| {
            items.insert(k, (mesh, Vec::new()));
            k
        });
        let ids = &mut items[k].1;
        ids.insert(ids.partition_point(|(o, _)| *o < id), (id, record));
        *self.uses.entry(mesh).or_default() += 1;
        record
    }

    /// Take out the item and the faces `old` says `id` had.
    fn take_out(&mut self, id: ObjectId, old: Place) {
        if let Some((region, mesh, record)) = old.item {
            self.free.push(Reverse(record));
            let items = &mut self.things.get_mut(region).expect("the item is in it").items;
            let k = items.binary_search_by_key(&mesh, |(m, _)| *m).expect("the item's mesh");
            let ids = &mut items[k].1;
            // One changed from one mesh to another is in two lists, never twice in one.
            ids.remove(ids.binary_search_by_key(&id, |(o, _)| *o).expect("the item"));
            if ids.is_empty() {
                items.remove(k);
            }
            let uses = self.uses.get_mut(&mesh).expect("the item draws it");
            *uses -= 1;
            if *uses == 0 {
                self.uses.remove(&mesh);
            }
            self.tidy(region);
        }
        for region in old.faces {
            let faces = &mut self.things.get_mut(region).expect("the face is in it").faces;
            faces.remove(faces.partition_point(|(o, _)| *o < id));
            self.tidy(region);
        }
    }

    fn tidy(&mut self, region: usize) {
        if self.things.get(region).is_some_and(Things::is_empty) {
            self.things.emptied(region);
        }
    }

    /// The kept lights that may reach one of `views`, and those that reach everywhere, by id.
    pub fn lights_for(&self, views: &[ViewVolume]) -> Vec<LightItem> {
        let mut found: Vec<(ObjectId, LightItem)> = self.everywhere.iter().map(|(id, l)| (*id, *l)).collect();
        self.lights.search(
            |m, h| views.iter().any(|v| v.touches_cube(m, h)),
            |i, _, _| found.extend_from_slice(self.lights.get(i).expect("found")),
        );
        found.sort_by_key(|(id, _)| *id);
        found.into_iter().map(|(_, l)| l).collect()
    }

    /// What pictures of `views` draw, relative to `anchor`, with the shadow of what is in `shadow`.
    pub fn pick(&self, views: &[ViewVolume], anchor: Pos, shadow: Option<&ShadowBox>) -> Picked {
        let seen = |m, h| views.iter().any(|v| v.touches_cube(m, h));
        let shades = |m, h| shadow.is_some_and(|s| s.touches(m, h));
        let near = |m: Pos, h: f64| offset_vec(m - anchor).abs().max_element() <= FACES_READY + h;
        let mut regions = Vec::new();
        self.things.search(
            |m, h| seen(m, h) || shades(m, h) || near(m, h),
            |i, m, h| regions.push((self.things.region(i), i, [seen(m, h), shades(m, h)], near(m, h))),
        );
        // Always in the same order, as within a region.
        regions.sort_unstable_by_key(|r| r.0);
        let mut picked = Picked::default();
        let mut lists: [BTreeMap<(MeshKey, u32), Vec<Listed>>; 2] = Default::default();
        for (_, i, listed, near) in regions {
            let things = self.things.get(i).expect("found");
            if listed[0] || near {
                picked.faces.extend(things.faces.iter().map(|(_, f)| f.clone()));
            }
            if things.items.is_empty() || listed == [false; 2] {
                continue;
            }
            let o = offset_vec(self.things.middle(i) - anchor);
            let at = picked.offsets.len() as u32;
            picked.offsets.push([o.x as f32, o.y as f32, o.z as f32, 0.0]);
            for (list, _) in lists.iter_mut().zip(listed).filter(|(_, listed)| *listed) {
                for (mesh, ids) in &things.items {
                    // Neighbours are mostly in one page.
                    for run in ids.chunk_by(|a, b| a.1 / PAGE == b.1 / PAGE) {
                        let list = list.entry((*mesh, run[0].1 / PAGE)).or_default();
                        list.extend(run.iter().map(|(_, k)| [k % PAGE, at]));
                    }
                }
            }
        }
        let [view, shadow] = lists;
        for (lists, draws) in [(view, &mut picked.view), (shadow, &mut picked.shadow)] {
            for ((mesh, page), list) in lists {
                let from = picked.list.len() as u32;
                picked.list.extend(list);
                draws.push(Draw { mesh, page: page as usize, list: from..picked.list.len() as u32 });
            }
        }
        picked
    }
}

/// The records and lists on the card, and bind group 0 for each page of records: the view's uniforms, the regions'
/// offsets, and the page.
pub(crate) struct InstanceGpu {
    pub bgl: wgpu::BindGroupLayout,
    /// One view's uniforms, in bytes.
    view: wgpu::BufferSize,
    loose: Room,
    lists: Room,
    offsets: Room,
    pages: Vec<wgpu::Buffer>,
    /// The loose records' first, then the pages'. Empty while a buffer in them is new.
    binds: Vec<wgpu::BindGroup>,
}

/// A buffer written anew for each picture, made larger when one needs more.
struct Room {
    label: &'static str,
    usage: wgpu::BufferUsages,
    buffer: wgpu::Buffer,
}

impl Room {
    fn new(device: &wgpu::Device, label: &'static str, usage: wgpu::BufferUsages, size: u64) -> Room {
        Room { label, usage, buffer: buffer(device, label, usage, size) }
    }

    /// Whether the buffer is a new one.
    fn write(&mut self, ctx: &crate::gpu::GpuContext, bytes: &[u8]) -> bool {
        let new = bytes.len() as u64 > self.buffer.size();
        if new {
            self.buffer = buffer(&ctx.device, self.label, self.usage, (bytes.len() as u64).next_power_of_two());
        }
        if !bytes.is_empty() {
            ctx.queue.write_buffer(&self.buffer, 0, bytes);
        }
        new
    }
}

fn buffer(device: &wgpu::Device, label: &str, usage: wgpu::BufferUsages, size: u64) -> wgpu::Buffer {
    let usage = usage | wgpu::BufferUsages::COPY_DST;
    device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false })
}

const RECORD: u64 = std::mem::size_of::<Instance>() as u64;

impl InstanceGpu {
    /// `view`: the size of one view's uniforms.
    pub fn new(device: &wgpu::Device, view: wgpu::BufferSize) -> InstanceGpu {
        let entry = |binding, visibility, ty, has_dynamic_offset, size| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset, min_binding_size: size },
            count: None,
        };
        let read = wgpu::BufferBindingType::Storage { read_only: true };
        let (vertex, both) = (wgpu::ShaderStages::VERTEX, wgpu::ShaderStages::VERTEX_FRAGMENT);
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("view and instances"),
            entries: &[
                entry(0, both, wgpu::BufferBindingType::Uniform, true, Some(view)),
                entry(1, vertex, read, false, wgpu::BufferSize::new(16)),
                entry(2, vertex, read, false, wgpu::BufferSize::new(RECORD)),
            ],
        });
        use wgpu::BufferUsages as U;
        InstanceGpu {
            bgl,
            view,
            loose: Room::new(device, "loose instances", U::STORAGE, 1024 * RECORD),
            lists: Room::new(device, "instance lists", U::VERTEX, 4096 * std::mem::size_of::<Listed>() as u64),
            offsets: Room::new(device, "region offsets", U::STORAGE, 256 * 16),
            pages: Vec::new(),
            binds: Vec::new(),
        }
    }

    /// The views' uniforms are in another buffer now.
    pub fn unbind(&mut self) {
        self.binds.clear();
    }

    /// Write a picture's loose records and its list: those records in order, then `picked`'s entries. Then the kept
    /// records that changed, and return how many, without those the rolling check writes again. `picked`'s draws count
    /// from the end of the loose ones: they are moved to where they are in the whole list.
    pub fn write(
        &mut self,
        ctx: &crate::gpu::GpuContext,
        loose: &[Instance],
        picked: &mut Picked,
        resting: &mut Resting,
    ) -> u32 {
        let n = loose.len() as u32;
        let list: Vec<Listed> = (0..n).map(|k| [k, 0]).chain(picked.list.iter().copied()).collect();
        for d in picked.view.iter_mut().chain(&mut picked.shadow) {
            d.list = d.list.start + n..d.list.end + n;
        }
        self.lists.write(ctx, bytemuck::cast_slice(&list));
        let mut new = self.loose.write(ctx, bytemuck::cast_slice(loose));
        new |= self.offsets.write(ctx, bytemuck::cast_slice(&picked.offsets));
        while self.pages.len() < resting.pages() {
            let size = u64::from(PAGE) * RECORD;
            self.pages.push(buffer(&ctx.device, "kept instances", wgpu::BufferUsages::STORAGE, size));
            new = true;
        }
        if resting.pages() == 0 && !self.pages.is_empty() {
            self.pages.clear();
            new = true;
        }
        if new {
            self.binds.clear();
        }
        let written = resting.written();
        // What the rolling check writes again is as it is now, so it may come after the changes.
        let again = std::mem::take(&mut resting.again);
        let runs = written.chunk_by(|a, b| a.0 + 1 == b.0 && b.0 % PAGE != 0);
        for run in runs.chain(again.chunks(1)) {
            let records: Vec<Instance> = run.iter().map(|(_, i)| *i).collect();
            let page = &self.pages[(run[0].0 / PAGE) as usize];
            ctx.queue.write_buffer(page, u64::from(run[0].0 % PAGE) * RECORD, bytemuck::cast_slice(&records));
        }
        written.len() as u32
    }

    /// Make the bind groups that are missing, with this buffer of the views' uniforms. Before anything is drawn.
    pub fn bind(&mut self, device: &wgpu::Device, globals: &wgpu::Buffer) {
        if !self.binds.is_empty() {
            return;
        }
        let part = |buffer, size| wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer, offset: 0, size });
        self.binds = std::iter::once(&self.loose.buffer)
            .chain(&self.pages)
            .map(|records| {
                let entries = [part(globals, Some(self.view)), part(&self.offsets.buffer, None), part(records, None)];
                let mut binding = 0;
                let entries = entries.map(|resource| {
                    binding += 1;
                    wgpu::BindGroupEntry { binding: binding - 1, resource }
                });
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("view and instances"),
                    layout: &self.bgl,
                    entries: &entries,
                })
            })
            .collect();
    }

    /// Bind group 0 with the loose records.
    pub fn loose(&self) -> &wgpu::BindGroup {
        &self.binds[0]
    }

    /// Bind group 0 with a page of kept records.
    pub fn page(&self, page: usize) -> &wgpu::BindGroup {
        &self.binds[1 + page]
    }

    /// The picture's list, the instances' vertex buffer.
    pub fn list(&self) -> wgpu::BufferSlice<'_> {
        self.lists.buffer.slice(..)
    }
}

/// How a list is read: an entry per instance.
pub(crate) const LIST_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: std::mem::size_of::<Listed>() as u64,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &wgpu::vertex_attr_array![2 => Uint32x2],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{Camera, DepthRange, Fov};
    use crate::lights::testing::{Rng, at};
    use crate::scene::DEFAULT_APPEARANCE;
    use pe_seams::{Light, LightKind, Shape};

    fn id(n: usize) -> ObjectId {
        ObjectId::from_u128(n as u128 * 0x9e37_79b9_7f4a_7c15 + 1)
    }

    fn ball(n: usize, p: DVec3, radius: f32) -> KeptObject {
        let pose = WorldPose { pos: at(p), rot: glam::DQuat::IDENTITY };
        let item = DrawItem {
            id: id(n),
            pose,
            scale: [1.0; 3],
            shape: Shape::Sphere { radius },
            appearance: DEFAULT_APPEARANCE,
            radius,
            outline: None,
            ghost: None,
        };
        KeptObject { item: Some(item), ..Default::default() }
    }

    /// Spheres as they are, and as boxes those whose radius is over 1.
    fn fit(it: &DrawItem) -> Fitted {
        let Shape::Sphere { radius: r } = it.shape else { panic!("only balls here") };
        let mesh = if r > 1.0 { MeshKey::Box } else { MeshKey::Sphere };
        Fitted { mesh, size: [r; 3], reach: f64::from(r) * 3f64.sqrt(), missing: None }
    }

    fn looking(from: DVec3, yaw: f64) -> Camera {
        let pose = WorldPose { pos: at(from), rot: glam::DQuat::from_rotation_y(yaw) };
        Camera::placed(pose, Fov::symmetric(1.0, 1.5), DepthRange::DESKTOP)
    }

    /// The card's kept records, as the writes leave them.
    #[derive(Default)]
    struct Card(BTreeMap<u32, Instance>);

    impl Card {
        fn take(&mut self, r: &mut Resting) -> usize {
            let w = r.written();
            let n = w.len();
            self.0.extend(w);
            n
        }

        /// Where the draws put things, and how large: from the anchor, metres.
        fn places(&self, p: &Picked, draws: &[Draw]) -> Vec<([f32; 3], f32)> {
            let mut out = Vec::new();
            for d in draws {
                for [k, region] in &p.list[d.list.start as usize..d.list.end as usize] {
                    let m = self.0[&(k + d.page as u32 * PAGE)].model;
                    let o = p.offsets[*region as usize];
                    out.push((std::array::from_fn(|a| m[a][3] + o[a]), m[0][0]));
                }
            }
            out
        }
    }

    fn close(a: &([f32; 3], f32), b: &([f32; 3], f32)) -> bool {
        a.1 == b.1 && (0..3).all(|k| (a.0[k] - b.0[k]).abs() <= 1e-4 + b.0[k].abs() * 1e-6)
    }

    /// After any edits, a picture draws every object in view where it is and as large as it is, once, and its shadow
    /// everything in the light's box. What was taken out is gone, and leaves nothing behind.
    #[test]
    fn a_picture_draws_what_the_world_holds_after_any_edits() {
        let mut rng = Rng(3);
        let mut world = IdMap::<KeptObject>::default();
        let (mut r, mut card) = (Resting::default(), Card::default());
        let mut compared = 0;
        for round in 0..60 {
            for _ in 0..40 {
                let n = (rng.f() * 300.0) as usize;
                if rng.f() < 0.25 {
                    world.remove(&id(n));
                } else {
                    let spread = if rng.f() < 0.5 { 30.0 } else { 2_000.0 };
                    let radius = 10f64.powf(rng.within(-2.0, 1.5)) as f32;
                    world.insert(id(n), ball(n, rng.point(spread), radius));
                }
            }
            r.follow(&world, &mut fit);
            card.take(&mut r);
            let cam = looking(rng.point(40.0), rng.within(0.0, 6.0));
            let (anchor, views) = (cam.pose.pos, [cam.volume()]);
            let along = rng.point(1.0).normalize();
            let across = along.cross(DVec3::Y).normalize();
            let light = ShadowBox { anchor, axes: [across, across.cross(along), along], half: [20.0, 20.0, 40.0] };
            let p = r.pick(&views, anchor, Some(&light));
            let (seen, shades) = (card.places(&p, &p.view), card.places(&p, &p.shadow));
            for (_, o) in &world {
                let it = o.item.as_ref().unwrap();
                let d = fit(it);
                let rel = offset_vec(it.pose.pos - anchor);
                let here = (rel.as_vec3().to_array(), d.size[0]);
                let times = |all: &[([f32; 3], f32)]| all.iter().filter(|a| close(a, &here)).count();
                if views[0].touches_sphere(it.pose.pos, d.reach) {
                    assert_eq!(times(&seen), 1, "round {round}: {here:?} in view");
                    compared += 1;
                }
                let r = d.reach;
                if (0..3).all(|a| light.axes[a].dot(rel).abs() <= light.half[a] + r) {
                    assert_eq!(times(&shades), 1, "round {round}: {here:?} in the light's box");
                    compared += 1;
                }
            }
            for a in seen.iter().chain(&shades) {
                let real = world.iter().any(|(_, o)| {
                    let it = o.item.as_ref().unwrap();
                    let rel = offset_vec(it.pose.pos - anchor).as_vec3().to_array();
                    close(a, &(rel, fit(it).size[0]))
                });
                assert!(real, "round {round}: {a:?} isn't in the world");
            }
        }
        assert!(compared > 1_000, "{compared}");
        for n in 0..300 {
            world.remove(&id(n));
        }
        // One stays, so the tables are emptied by hand and not all at once.
        world.insert(id(999), ball(999, DVec3::ZERO, 0.1));
        r.follow(&world, &mut fit);
        assert_eq!((r.places.len(), r.uses.len()), (1, 1));
        let (region, _) = r.things.put(region_of(at(DVec3::ZERO), 0.1 * 3f64.sqrt()), 0.0);
        assert_eq!(r.things.get(region).unwrap().items.len(), 1);
        world.remove(&id(999));
        r.follow(&world, &mut fit);
        assert_eq!(r.things.count() + r.records as usize, 0);
    }

    /// Isolation Invariance: with a hundred times as many objects lying elsewhere, one that moves in view costs the
    /// same writes and the same list, and a resting world costs no write at all.
    #[test]
    fn what_rests_elsewhere_costs_nothing() {
        let cost = |elsewhere: usize| {
            let mut world: IdMap<KeptObject> = (0..50)
                .map(|n| (id(n), ball(n, DVec3::new(n as f64 * 0.3 - 7.0, 0.0, -20.0), 0.1)))
                .chain((0..elsewhere).map(|k| {
                    let p = DVec3::new((k % 100) as f64, 0.0, 30_000.0 + (k / 100) as f64);
                    (id(1_000 + k), ball(1_000 + k, p, 0.1))
                }))
                .collect();
            let (mut r, mut card) = (Resting::default(), Card::default());
            r.follow(&world, &mut fit);
            assert_eq!(card.take(&mut r), 50 + elsewhere);
            let mut costs = Vec::new();
            for step in 0..3 {
                if step > 0 {
                    world.insert(id(7), ball(7, DVec3::new(0.0, step as f64, -20.0), 0.1));
                }
                r.follow(&world, &mut fit);
                let cam = looking(DVec3::new(0.0, step as f64, 0.0), 0.0);
                let p = r.pick(&[cam.volume()], cam.pose.pos, None);
                costs.push((card.take(&mut r), p.list.len(), p.offsets.len(), p.view.len()));
            }
            costs
        };
        let few = cost(100);
        assert_eq!(few, cost(10_000));
        assert_eq!((few[0].0, few[1].0, few[0].1), (0, 1, 50));
    }

    /// Something of the store or the card went wrong, and nothing says so: the rolling check comes round to it within a
    /// quarter as many pictures as there are objects, counts it, and all is as it should be again. It finds nothing in
    /// a world that is right.
    #[test]
    fn what_went_wrong_is_found_by_looking_round() {
        let lamp = |n: usize, range: f32| {
            let light = Light { kind: LightKind::Point, color: [1.0; 3], intensity: 1.0, range };
            let pose = WorldPose { pos: at(DVec3::new(0.0, 0.0, -10.0)), rot: glam::DQuat::IDENTITY };
            KeptObject { light: Some(LightItem { id: id(n), pose, light }), ..Default::default() }
        };
        let world: IdMap<KeptObject> = (0..100)
            .map(|n| (id(n), ball(n, DVec3::new(0.0, n as f64 * 0.01, -20.0), 0.1)))
            .chain([(id(200), lamp(200, 3.0)), (id(201), lamp(201, 0.0))])
            .collect();
        let cam = looking(DVec3::ZERO, 0.0);
        let round = |r: &mut Resting, card: &mut Card| {
            r.follow(&world, &mut fit);
            let wrong = r.look_round(&mut fit);
            card.take(r);
            card.0.extend(std::mem::take(&mut r.again));
            wrong
        };
        let shown = |r: &Resting, card: &Card| {
            let p = r.pick(&[cam.volume()], cam.pose.pos, None);
            let mut all: Vec<String> = card.places(&p, &p.view).iter().map(|a| format!("{a:?}")).collect();
            all.sort();
            (all, r.lights_for(&[cam.volume()]).len())
        };
        let (mut r, mut card) = (Resting::default(), Card::default());
        for _ in 0..60 {
            assert_eq!(round(&mut r, &mut card), 0);
        }
        let right = shown(&r, &card);
        assert_eq!((right.0.len(), right.1), (100, 2));
        type Spoil = fn(&mut Resting, &mut Card);
        let spoils: [(&str, u32, Spoil); 6] = [
            ("a record on the card", 0, |r, card| {
                let k = r.places[&id(7)].item.unwrap().2;
                card.0.get_mut(&k).unwrap().model[1][3] += 1.0;
            }),
            ("an object that isn't listed", 1, |r, _| {
                let region = r.places[&id(7)].item.unwrap().0;
                r.things.get_mut(region).unwrap().items[0].1.retain(|(o, _)| *o != id(7));
            }),
            ("an object nobody knows", 1, |r, _| {
                r.places.remove(&id(7));
            }),
            ("one that is gone", 1, |r, _| {
                r.places.insert(id(300), Place::default());
            }),
            ("a lamp", 1, |r, _| {
                let region = r.places[&id(200)].light.unwrap().unwrap();
                r.lights.get_mut(region).unwrap().clear();
            }),
            ("a lamp without an end", 1, |r, _| r.everywhere.clear()),
        ];
        for (what, count, spoil) in spoils {
            r.misses = 0;
            spoil(&mut r, &mut card);
            let found: u32 = (0..26).map(|_| round(&mut r, &mut card)).sum();
            // A missing place is seen by the count at once, and by the object itself if its turn is in that picture.
            assert!(found == count || what == "an object nobody knows" && found == 2, "{what}: {found}");
            assert_eq!(shown(&r, &card), right, "{what}");
        }
        // The lamp was the first. After a second, each picture makes all anew: whatever goes wrong is right in the next.
        assert!(!r.off());
        r.places.remove(&id(7));
        assert!(round(&mut r, &mut card) > 0 && r.off());
        for _ in 0..3 {
            r.places.remove(&id(7));
            r.everywhere.clear();
            card.0.clear();
            assert_eq!(round(&mut r, &mut card), 0);
            assert_eq!(shown(&r, &card), right);
        }
        r.follow(&IdMap::default(), &mut fit);
        assert!(!r.off(), "another world starts anew");
    }

    /// Things in one place are always listed in the same order, whatever comes and goes around them and wherever the
    /// head is: two equal faces never swap which one shows.
    #[test]
    fn the_order_never_changes() {
        let mut world: IdMap<KeptObject> =
            (0..200).map(|n| (id(n), ball(n, DVec3::new(0.0, 0.0, -9.0), 0.5))).collect();
        let mut r = Resting::default();
        let mut rng = Rng(5);
        let order = |r: &Resting, cam: Camera| {
            let p = r.pick(&[cam.volume()], cam.pose.pos, None);
            let records: Vec<u32> = p.list.iter().map(|[k, _]| *k).collect();
            let of = |n: usize| {
                let record = r.places[&id(n)].item.unwrap().2;
                records.iter().position(|k| *k == record).unwrap()
            };
            (0..20).map(|k| of(k * 10) < of(k * 10 + 1)).collect::<Vec<_>>()
        };
        r.follow(&world, &mut fit);
        let first = order(&r, looking(DVec3::ZERO, 0.0));
        for _ in 0..50 {
            for _ in 0..30 {
                let n = (rng.f() * 200.0) as usize;
                if n % 10 > 1 {
                    let p = DVec3::new(0.0, 0.0, if rng.f() < 0.5 { -9.0 } else { 300.0 });
                    world.insert(id(n), ball(n, p, 0.5));
                }
            }
            r.follow(&world, &mut fit);
            let from = DVec3::new(rng.within(-1.0, 1.0), rng.within(-1.0, 1.0), 0.0);
            assert_eq!(order(&r, looking(from, rng.within(-0.1, 0.1))), first);
        }
    }

    /// A light is found where it reaches the view, one without an end always, and none twice.
    #[test]
    fn the_lights_that_reach_a_view_are_found() {
        let lamp = |n: usize, p: DVec3, range: f32| {
            let light = Light { kind: LightKind::Point, color: [1.0; 3], intensity: 1.0, range };
            let pose = WorldPose { pos: at(p), rot: glam::DQuat::IDENTITY };
            KeptObject { light: Some(LightItem { id: id(n), pose, light }), ..Default::default() }
        };
        let mut world = IdMap::<KeptObject>::default();
        world.insert(id(1), lamp(1, DVec3::new(0.0, 0.0, -10.0), 3.0));
        world.insert(id(2), lamp(2, DVec3::new(0.0, 0.0, 100.0), 3.0));
        world.insert(id(3), lamp(3, DVec3::new(0.0, 0.0, 100.0), 0.0));
        let mut r = Resting::default();
        let ids = |r: &Resting| {
            let found = r.lights_for(&[looking(DVec3::ZERO, 0.0).volume()]);
            let mut ids: Vec<ObjectId> = found.iter().map(|l| l.id).collect();
            ids.sort();
            ids
        };
        let some = |ns: &[usize]| {
            let mut ids: Vec<ObjectId> = ns.iter().map(|n| id(*n)).collect();
            ids.sort();
            ids
        };
        r.follow(&world, &mut fit);
        assert_eq!(ids(&r), some(&[1, 3]));
        // Moved in, moved out, given an end, and gone.
        world.insert(id(2), lamp(2, DVec3::new(1.0, 0.0, -10.0), 3.0));
        world.insert(id(1), lamp(1, DVec3::new(0.0, 0.0, 200.0), 3.0));
        world.insert(id(3), lamp(3, DVec3::new(0.0, 0.0, 100.0), 5.0));
        r.follow(&world, &mut fit);
        assert_eq!(ids(&r), some(&[2]));
        world.remove(&id(2));
        r.follow(&world, &mut fit);
        assert_eq!(ids(&r), some(&[]));
    }
}
