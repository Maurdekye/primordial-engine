//! What a surface has beyond its colours (render.md 6.2): maps, cut-out and see-through parts, both sides, no light. The
//! shader is mapped.wgsl.
//!
//! - **A plain surface costs nothing here.** One that is solid, one-sided and lit, without maps, is drawn as before: only
//!   others have a [`Look`] and a row of [`Surface`].
//! - **What is drawn together** has the same look: the same maps, blending and sampling. The numbers a shader reads of a
//!   material are in its row, so changing one regroups nothing.
//! - **Until a map's image is on the card** (images.rs) the surface shows without it, as its numbers say. In a material
//!   that had another, that one stays until then, for [`STAYS`] at most.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hash;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytemuck::{Pod, Zeroable};
use pe_seams::{Blend, BlobRef, Custom, Material, MemberKey, ObjectId};

use crate::custom::{Customs, Known};
use crate::faces::{FaceSource, ImageKey, Read};
use crate::images::Images;
use crate::runs::Runs;

/// The maps of a material, in the order the shader binds them.
pub(crate) const MAPS: usize = 6;
/// The maps of a material, each file with how it is read.
pub(crate) type Files = [File; MAPS];
pub(crate) type File = Option<(BlobRef, Read)>;
/// [`Look::maps`]' normal map.
const NORMAL: usize = 1;
/// How long the image a map had stays while its new one isn't here.
const STAYS: Duration = Duration::from_secs(2);
/// The frames a look is kept after it was last drawn, as a mesh blob's. A row is soon made again.
const KEEP_FRAMES: u64 = 900;
const KEEP_ROWS: u64 = 8;
/// How many of each are looked at in a frame, to forget the unused, and more for each new one: a script that changes a
/// value in every step makes a row each time.
const LOOKED_AT: usize = 16;
const MORE_FOR_EACH: usize = 2;

/// What is drawn together, besides the mesh.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Look {
    pub blend: Blend,
    pub both_sides: bool,
    sharp: bool,
    clamp: bool,
    pub maps: Files,
    /// What stands in for an image that isn't here, of the maps or of the shader's: the one it had, if it was changed.
    /// Empty if nothing does. Things that have the same images now but came by them otherwise are drawn apart, until they
    /// are dressed again.
    pub before: Vec<File>,
    /// Who made the material, if it has maps or a shader: they may be hidden.
    pub by: Option<MemberKey>,
    /// A player's shader, in place of the maps.
    pub custom: Option<CustomLook>,
}

/// What things drawn together with a player's shader have in common.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CustomLook {
    pub shader: pe_seams::Hash,
    pub images: Arc<[Option<BlobRef>]>,
    /// How many words its inputs have here. One that differs from the shader's isn't drawn.
    words: usize,
}

/// What a row holds: a [`Surface`]'s bits (a NaN isn't equal to itself, and there is none), and a player's
/// shader with its inputs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Row {
    surface: [u32; (ROW / 4) as usize],
    words: Option<(pe_seams::Hash, Arc<[u32]>)>,
}

/// mapped.wgsl's `Surface`: what the shader reads of a material, besides the values each instance has.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Surface {
    tile: [f32; 2],
    offset: [f32; 2],
    normal_strength: f32,
    occlusion_strength: f32,
    cutoff: f32,
    flags: u32,
}

const ROW: u64 = std::mem::size_of::<Surface>() as u64;
/// [`Surface::flags`].
const GREEN_DOWN: u32 = 1;
const UNLIT: u32 = 2;
/// Of a player's shader alone: it has less to spend, since several can lie one behind the other.
const LAYERED: u32 = 4;

impl Surface {
    const PLAIN: Surface = Surface {
        tile: [1.0; 2],
        offset: [0.0; 2],
        normal_strength: 1.0,
        occlusion_strength: 1.0,
        cutoff: 0.5,
        flags: 0,
    };

    fn of(m: &Material, clamped: bool) -> Surface {
        // Anyone writes these, and nothing refuses one out of range.
        let or = |v: f32, plain: f32| if v.is_finite() { v } else { plain };
        let on = |b: bool, flag: u32| if b { flag } else { 0 };
        Surface {
            tile: m.tile.map(|v| or(v, 1.0)),
            // A picture that repeats looks the same a whole width on, and small numbers are more exact.
            offset: m.offset.map(|v| or(v, 0.0)).map(|v| if clamped { v } else { v.rem_euclid(1.0) }),
            normal_strength: or(m.normal_strength, 1.0),
            occlusion_strength: or(m.occlusion_strength, 1.0).clamp(0.0, 1.0),
            // What is wholly clear is never there, nor is its shadow.
            cutoff: or(m.cutoff, 0.5).clamp(1e-3, 1.0),
            flags: on(m.green_down, GREEN_DOWN) | on(m.unlit, UNLIT),
        }
    }
}

/// What a mesh's vertices have for a material to use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Has {
    /// Texture coordinates. Without them no map is drawn.
    pub uv: bool,
    /// Colours, which multiply the material's.
    pub colours: bool,
}

/// How a surface is dressed: its look, and its row. Zeros are plain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Dress {
    pub look: u32,
    pub row: u32,
}

/// Whether `m` is drawn as its colours alone, whatever the mesh.
pub(crate) fn is_plain(m: &Material) -> bool {
    let own = m.custom.is_some() || maps_of(m).iter().any(Option::is_some);
    m.blend == Blend::Solid && !m.both_sides && !m.unlit && !own
}

/// The maps `m` is drawn with: none beside a player's shader.
pub(crate) fn maps_of(m: &Material) -> Files {
    if m.custom.is_some() {
        return [None; MAPS];
    }
    let s = &m.maps;
    // Only a cut-out or see-through surface's colour has an alpha that counts.
    let color = if m.blend == Blend::Solid { Read::Opaque } else { Read::Colour };
    let files = [s.color, s.normal, s.roughness, s.metalness, s.occlusion, s.emissive];
    let read = [color, Read::Normal, Read::Values, Read::Values, Read::Values, Read::Opaque];
    std::array::from_fn(|k| files[k].map(|f| (f, read[k])))
}

fn whole<'a>(images: &'a Images, file: &(BlobRef, Read)) -> Option<&'a crate::images::Texture> {
    images.get(&ImageKey::File(file.0, file.1))
}

/// A material as it was last dressed, by the object it is on: so that a new image takes the old one's place without
/// nothing in between.
struct Dressed {
    /// The player's shader whose images these are, if it has one.
    shader: Option<pe_seams::Hash>,
    maps: Vec<File>,
    before: Vec<File>,
    /// When the first of `before` began to stand in.
    since: Instant,
    look: u32,
}

impl Dressed {
    /// Dresses it with `maps`. What it shows stays where an image isn't here yet.
    fn change(&mut self, maps: &[File], now: Instant, here: impl Fn(&(BlobRef, Read)) -> bool) {
        if now.saturating_duration_since(self.since) >= STAYS {
            // They stood in for long enough: one that never comes doesn't keep the next change from having its own.
            self.before.fill(None);
        }
        for (map, before) in self.maps.iter().zip(&mut self.before) {
            *before = before.filter(|_| !map.as_ref().is_some_and(&here));
        }
        // Changed again before the last one came, it doesn't stay the longer for it.
        if self.before.iter().all(Option::is_none) {
            self.since = now;
        }
        for k in (0..maps.len()).filter(|&k| maps[k] != self.maps[k]) {
            let shown = self.maps[k].filter(&here).or(self.before[k]);
            self.before[k] = shown.filter(|_| maps[k].as_ref().is_some_and(|m| !here(m)));
        }
        self.maps = maps.to_vec();
    }
}

/// Things known by a small number while anything draws them. 0 is none of them.
struct Numbered<K> {
    of: HashMap<K, u32>,
    /// Each with the frame it was last asked for.
    all: BTreeMap<u32, (K, u64)>,
    free: Vec<u32>,
    looked: u32,
    /// New since the last look round.
    fresh: usize,
}

impl<K> Default for Numbered<K> {
    fn default() -> Self {
        Numbered { of: HashMap::new(), all: BTreeMap::new(), free: Vec::new(), looked: 0, fresh: 0 }
    }
}

impl<K: Clone + Eq + Hash> Numbered<K> {
    /// Its number, and whether it is new.
    fn number(&mut self, k: K, now: u64) -> (u32, bool) {
        if let Some(&n) = self.of.get(&k) {
            self.all.get_mut(&n).expect("numbered").1 = now;
            return (n, false);
        }
        // Without a gap: every number up to `all.len() + free.len()` is in one of the two.
        let n = self.free.pop().unwrap_or(self.all.len() as u32 + 1);
        self.of.insert(k.clone(), n);
        self.all.insert(n, (k, now));
        self.fresh += 1;
        (n, true)
    }

    /// Look at the next few, going round, and forget those neither `drawn` by the kept world nor asked for in the last
    /// `keep` frames.
    fn unused(&mut self, (now, keep): (u64, u64), drawn: impl Fn(u32) -> bool) -> Vec<u32> {
        use std::ops::Bound::{Excluded, Unbounded};
        let mut gone = Vec::new();
        let many = LOOKED_AT + MORE_FOR_EACH * std::mem::take(&mut self.fresh);
        for _ in 0..self.all.len().min(many) {
            let next = self.all.range((Excluded(self.looked), Unbounded)).next().or_else(|| self.all.iter().next());
            let Some((&n, &(_, at))) = next else { break };
            self.looked = n;
            if drawn(n) {
                self.all.get_mut(&n).expect("just seen").1 = now;
            } else if now - at > keep {
                let (k, _) = self.all.remove(&n).expect("just seen");
                self.of.remove(&k);
                self.free.push(n);
                gone.push(n);
            }
        }
        gone
    }
}

/// A look's group of bindings, and what it was made of: its images, and the buffers.
struct Bound {
    group: wgpu::BindGroup,
    of: Vec<u64>,
    buffers: u64,
}

/// The inputs of players' shaders on the card.
struct Words {
    buffer: wgpu::Buffer,
    runs: Runs,
    /// The rows whose shader isn't here yet, and that shader: they have no run before it is known that they fit it.
    waiting: HashMap<pe_seams::Hash, BTreeSet<u32>>,
    waits_for: HashMap<u32, pe_seams::Hash>,
}

impl Words {
    fn new(device: &wgpu::Device) -> Words {
        let limits = device.limits();
        let runs = Runs::new(limits.max_buffer_size.min(limits.max_storage_buffer_binding_size));
        let buffer = words_buffer(device, runs.bytes());
        Words { buffer, runs, waiting: HashMap::new(), waits_for: HashMap::new() }
    }

    fn wait(&mut self, row: u32, shader: pe_seams::Hash) {
        self.waiting.entry(shader).or_default().insert(row);
        self.waits_for.insert(row, shader);
    }

    fn give_back(&mut self, row: u32) {
        self.runs.give_back(row);
        if let Some(shader) = self.waits_for.remove(&row)
            && let Some(rows) = self.waiting.get_mut(&shader)
        {
            rows.remove(&row);
            if rows.is_empty() {
                self.waiting.remove(&shader);
            }
        }
    }
}

/// Which of `shaders`, those in the picture, have come while rows are `waiting` for them, by what is `known` of each: how
/// many inputs it has. Nothing else is asked after, however many wait in the rest of the world.
fn come<'a>(
    waiting: &HashMap<pe_seams::Hash, BTreeSet<u32>>,
    shaders: impl Iterator<Item = &'a pe_seams::Hash>,
    known: impl Fn(&pe_seams::Hash) -> Option<usize>,
) -> Vec<(pe_seams::Hash, usize)> {
    shaders.filter(|s| waiting.contains_key(s)).filter_map(|s| Some((*s, known(s)?))).collect()
}

fn words_buffer(device: &wgpu::Device, bytes: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("shader inputs"),
        size: bytes,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// The materials' side of the renderer.
pub(crate) struct Materials {
    pub(crate) bgl: wgpu::BindGroupLayout,
    looks: Numbered<Look>,
    /// How often at least a look's images repeat across a thing that has it.
    repeats: HashMap<u32, f32>,
    /// Since when at the latest a look's [`Look::before`] stands in.
    since: HashMap<u32, Instant>,
    dressed: BTreeMap<ObjectId, Dressed>,
    dressed_looked: Option<ObjectId>,
    rows: Numbered<Row>,
    to_write: Vec<u32>,
    buffer: wgpu::Buffer,
    words: Words,
    /// Differs for every buffer made.
    buffers: u64,
    /// Smooth or sharp, repeated or clamped.
    samplers: [[wgpu::Sampler; 2]; 2],
    /// White, and a normal map's "straight up": what stands in for a map that isn't there.
    white: wgpu::TextureView,
    straight: wgpu::TextureView,
    bound: HashMap<u32, Bound>,
    /// The bindings of a look with a player's shader that isn't drawn: no maps. With the [`Materials::buffers`] they are of.
    blank: Option<(u64, wgpu::BindGroup)>,
    /// The player's shader of each look that has one, and how many looks have it.
    shader_of: HashMap<u32, pe_seams::Hash>,
    looks_of: HashMap<pe_seams::Hash, u32>,
}

fn pixel(device: &wgpu::Device, label: &str) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn rows_buffer(device: &wgpu::Device, rows: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("surfaces"),
        size: rows * ROW,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

impl Materials {
    pub fn new(ctx: &crate::gpu::GpuContext) -> Materials {
        let device = &ctx.device;
        let map = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let mut entries = vec![wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(ROW),
            },
            count: None,
        }];
        entries.extend((1..=MAPS as u32).map(map));
        entries.push(wgpu::BindGroupLayoutEntry {
            binding: MAPS as u32 + 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        });
        let bgl = device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("material"), entries: &entries });
        let sampler = |sharp: bool, clamp: bool| {
            let to = if clamp { wgpu::AddressMode::ClampToEdge } else { wgpu::AddressMode::Repeat };
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("material"),
                address_mode_u: to,
                address_mode_v: to,
                mag_filter: if sharp { wgpu::FilterMode::Nearest } else { wgpu::FilterMode::Linear },
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                // Or a floor blurs a few metres away. Only with every filter smooth.
                anisotropy_clamp: if sharp { 1 } else { 8 },
                ..Default::default()
            })
        };
        let (white, straight) = (pixel(device, "no map"), pixel(device, "no normal map"));
        for (t, px) in [(&white, [255u8; 4]), (&straight, [128, 128, 255, 255])] {
            let one = wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 };
            let row = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None };
            ctx.queue.write_texture(t.as_image_copy(), &px, row, one);
        }
        let buffer = rows_buffer(device, 64);
        ctx.queue.write_buffer(&buffer, 0, bytemuck::bytes_of(&Surface::PLAIN));
        Materials {
            bgl,
            looks: Numbered::default(),
            repeats: HashMap::new(),
            since: HashMap::new(),
            dressed: BTreeMap::new(),
            dressed_looked: None,
            rows: Numbered::default(),
            to_write: Vec::new(),
            buffer,
            words: Words::new(device),
            shader_of: HashMap::new(),
            looks_of: HashMap::new(),
            blank: None,
            buffers: 0,
            samplers: [false, true].map(|s| [false, true].map(|c| sampler(s, c))),
            white: white.create_view(&Default::default()),
            straight: straight.create_view(&Default::default()),
            bound: HashMap::new(),
        }
    }

    /// How a surface of `m` is dressed on a mesh with these. `images`: those that are here.
    pub fn dress(&mut self, m: Option<&Material>, has: Has, images: &Images, customs: &Customs, now: u64) -> Dress {
        let Some(m) = m.or(has.colours.then_some(&Material::PLAIN)) else { return Dress::default() };
        if let Some(c) = &m.custom {
            return self.dress_custom(m, c, images, customs, now);
        }
        let maps = if has.uv { maps_of(m) } else { [None; MAPS] };
        let mapped = maps.iter().any(Option::is_some);
        if has.uv
            && !mapped
            && let Some(source) = &m.source
        {
            self.dressed.remove(source);
        }
        if m.blend == Blend::Solid && !m.both_sides && !m.unlit && !mapped && !has.colours {
            return Dress::default();
        }
        let source = m.source.filter(|_| mapped);
        let before = source.map_or(vec![], |s| self.change(s, None, &maps, images));
        let look = Look {
            blend: m.blend,
            both_sides: m.both_sides,
            // They say nothing without a map, and what is alike is drawn together.
            sharp: m.sharp && mapped,
            clamp: m.clamp && mapped,
            maps,
            before,
            by: m.by.filter(|_| mapped),
            custom: None,
        };
        let surface = Surface::of(m, look.clamp);
        let row = Row { surface: bytemuck::cast(surface), words: None };
        let look = self.number_look(look, source, now);
        if mapped {
            let times = surface.tile[0].abs().min(surface.tile[1].abs()).max(1.0);
            self.repeats.entry(look).and_modify(|t| *t = t.min(times)).or_insert(times);
        }
        let (row, new) = self.rows.number(row, now);
        if new {
            self.to_write.push(row);
        }
        Dress { look, row }
    }

    /// The object `source` is dressed with `maps`, of the player's `shader` if it has one: what stands in for them.
    fn change(
        &mut self,
        source: ObjectId,
        shader: Option<pe_seams::Hash>,
        maps: &[File],
        images: &Images,
    ) -> Vec<File> {
        let now = Instant::now();
        let new = || Dressed { shader, maps: maps.to_vec(), before: vec![None; maps.len()], since: now, look: 0 };
        let d = self.dressed.entry(source).or_insert_with(new);
        if (d.shader, d.maps.len()) != (shader, maps.len()) {
            *d = new();
        }
        d.change(maps, now, |f| whole(images, f).is_some());
        if d.before.iter().any(Option::is_some) { d.before.clone() } else { vec![] }
    }

    /// The number of `look`, which the object `source` was just [changed](Materials::change) to.
    fn number_look(&mut self, look: Look, source: Option<ObjectId>, now: u64) -> u32 {
        let stands_in = !look.before.is_empty();
        let shader = look.custom.as_ref().map(|c| c.shader);
        let (look, new) = self.looks.number(look, now);
        if let Some(shader) = shader.filter(|_| new) {
            self.shader_of.insert(look, shader);
            *self.looks_of.entry(shader).or_default() += 1;
        }
        if let Some(d) = source.and_then(|s| self.dressed.get_mut(&s)) {
            d.look = look;
            if stands_in {
                self.since.entry(look).and_modify(|s| *s = d.since.max(*s)).or_insert(d.since);
            }
        }
        look
    }

    /// How a surface of `m` is dressed that has a player's shader.
    fn dress_custom(&mut self, m: &Material, c: &Custom, images: &Images, customs: &Customs, now: u64) -> Dress {
        let custom = CustomLook { shader: c.shader, images: c.images.clone(), words: c.words.len() };
        // How its images are read is known once the shader is here, and before that nothing of them shows.
        let reads = custom.known(customs).map(|k| &k.shader.images[..]);
        let read = |k: usize| reads.map_or(Read::Colour, |r| r[k]);
        let maps: Vec<File> = c.images.iter().enumerate().map(|(k, f)| f.map(|f| (f, read(k)))).collect();
        let source = m.source.filter(|_| !maps.is_empty());
        if source.is_none()
            && let Some(source) = &m.source
        {
            self.dressed.remove(source);
        }
        if let Some(d) = source.and_then(|s| self.dressed.get_mut(&s)).filter(|d| d.shader == Some(c.shader)) {
            for (k, map) in d.maps.iter_mut().enumerate().take(maps.len()) {
                *map = map.map(|(file, _)| (file, read(k)));
            }
        }
        let before = source.map_or(vec![], |s| self.change(s, Some(c.shader), &maps, images));
        let look = Look {
            blend: m.blend,
            both_sides: m.both_sides,
            sharp: false,
            clamp: false,
            maps: [None; MAPS],
            before,
            by: m.by,
            custom: Some(custom),
        };
        let Surface { cutoff, mut flags, .. } = Surface::of(m, false);
        if m.blend != Blend::Solid {
            flags |= LAYERED;
        }
        let surface =
            Surface { tile: [0.0; 2], normal_strength: 0.0, occlusion_strength: 0.0, cutoff, flags, ..Surface::PLAIN };
        let row = Row { surface: bytemuck::cast(surface), words: Some((c.shader, c.words.clone())) };
        let (row, new) = self.rows.number(row, now);
        if new {
            self.words.wait(row, c.shader);
            self.to_write.push(row);
        }
        Dress { look: self.number_look(look, source, now), row }
    }

    pub fn look(&self, look: u32) -> Option<&Look> {
        Some(&self.looks.all.get(&look)?.0)
    }

    /// How a look is blended: a plain surface is solid.
    pub fn blend(&self, look: u32) -> Blend {
        self.look(look).map_or(Blend::Solid, |l| l.blend)
    }

    /// Forget what nothing draws, a few looked at in each frame. `looks` and `rows`: whether the kept world draws one.
    pub fn forget_unused(
        &mut self,
        now: u64,
        customs: &mut Customs,
        looks: impl Fn(u32) -> bool,
        rows: impl Fn(u32) -> bool,
    ) {
        let gone = self.looks.unused((now, KEEP_FRAMES), looks);
        for look in &gone {
            self.bound.remove(look);
            self.repeats.remove(look);
            self.since.remove(look);
            let Some(shader) = self.shader_of.remove(look) else { continue };
            let left = self.looks_of.get_mut(&shader).expect("counted with it");
            *left -= 1;
            if *left == 0 {
                self.looks_of.remove(&shader);
                customs.forget(&shader);
            }
        }
        for row in self.rows.unused((now, KEEP_ROWS), rows) {
            self.words.give_back(row);
        }
        for _ in 0..self.dressed.len().min(LOOKED_AT) {
            use std::ops::Bound::{Excluded, Unbounded};
            let from = self.dressed_looked.map_or(Unbounded, Excluded);
            let next = self.dressed.range((from, Unbounded)).next().or_else(|| self.dressed.iter().next());
            let Some((&source, d)) = next else { break };
            self.dressed_looked = Some(source);
            if !self.looks.all.contains_key(&d.look) {
                self.dressed.remove(&source);
            }
        }
    }

    /// Make what the looks in this picture need: the new rows, and the groups of bindings with the `images` that are whole.
    /// Once per picture, before anything is drawn.
    pub fn prepare(
        &mut self,
        ctx: &crate::gpu::GpuContext,
        images: &Images,
        source: Option<&dyn FaceSource>,
        customs: &Customs,
        looks: &BTreeSet<u32>,
    ) {
        // Row 0 is there from the start.
        let rows = self.rows.all.len() as u64 + self.rows.free.len() as u64 + 1;
        if rows * ROW > self.buffer.size() {
            self.buffer = rows_buffer(&ctx.device, rows.next_power_of_two());
            self.buffers += 1;
            ctx.queue.write_buffer(&self.buffer, 0, bytemuck::bytes_of(&Surface::PLAIN));
            self.to_write = self.rows.all.keys().copied().collect();
        }
        // One whose number of inputs isn't the shader's shows its plain values.
        let known = |s: &pe_seams::Hash| Some(customs.get(s)?.shader.words as usize);
        let shaders = looks.iter().filter_map(|n| self.shader_of.get(n));
        for (shader, words) in come(&self.words.waiting, shaders, known) {
            for row in self.words.waiting.remove(&shader).unwrap_or_default() {
                self.words.waits_for.remove(&row);
                let own = self.rows.all.get(&row).and_then(|(r, _)| r.words.as_ref());
                if own.is_some_and(|(_, w)| w.len() == words) {
                    self.words.runs.take(row, words as u32);
                    self.to_write.push(row);
                }
            }
        }
        if self.words.runs.lay_out() {
            if self.words.runs.bytes() > self.words.buffer.size() {
                self.words.buffer = words_buffer(&ctx.device, self.words.runs.bytes());
                self.buffers += 1;
            }
            self.to_write.extend(self.words.runs.rows());
        }
        for row in std::mem::take(&mut self.to_write) {
            let Some((Row { surface, words }, _)) = self.rows.all.get(&row) else { continue };
            let mut surface = *surface;
            if let (Some((_, words)), Some((first, own))) = (words, self.words.runs.of(row)) {
                // custom.wgsl's `Surface`.
                surface[0] = first;
                if own && !words.is_empty() {
                    ctx.queue.write_buffer(&self.words.buffer, u64::from(first) * 4, bytemuck::cast_slice(words));
                }
            }
            ctx.queue.write_buffer(&self.buffer, u64::from(row) * ROW, bytemuck::bytes_of(&surface));
        }
        if self.blank.as_ref().is_none_or(|(of, _)| *of != self.buffers)
            && looks.iter().any(|n| self.shader_of.contains_key(n))
        {
            self.blank = Some((self.buffers, self.bind_group(&ctx.device, [false; 2], &[None; MAPS])));
        }
        for n in looks {
            let Some((look, _)) = self.looks.all.get(n) else { continue };
            let on = shows(look, source);
            let custom = look.custom.as_ref().map(|c| c.known(customs).filter(|_| !hidden(look, source)));
            if let Some(None) = custom {
                // Its shader isn't here, or its maker is hidden: the plain values.
                self.bound.remove(n);
                continue;
            }
            let known = custom.flatten();
            let stays = self.since.get(n).is_some_and(|s| s.elapsed() < STAYS);
            let shown = |(file, before): (File, Option<&(BlobRef, Read)>)| {
                let file = file.filter(|_| on)?;
                whole(images, &file).or_else(|| whole(images, before?))
            };
            let textures = || {
                let before = look.before.iter().map(|f| f.as_ref().filter(|_| stays)).chain(std::iter::repeat(None));
                files(look, known).zip(before).map(shown)
            };
            let stamps = || textures().map(|t| t.map_or(0, |t| t.stamp));
            // The same as in the last picture, mostly.
            let bound = self.bound.get(n).filter(|b| b.buffers == self.buffers);
            if bound.is_some_and(|b| b.of.iter().copied().eq(stamps())) {
                continue;
            }
            let views: Vec<_> = textures().map(|t| t.map(|t| &t.view)).collect();
            let group = match known {
                Some(known) => self.custom_group(&ctx.device, known, &customs.samplers, &views),
                None => self.bind_group(&ctx.device, [look.sharp, look.clamp], &views),
            };
            let of = stamps().collect();
            self.bound.insert(*n, Bound { group, of, buffers: self.buffers });
        }
    }

    /// Say which images are drawn: those of each look, and how long the things that have it are on the screen, pixels.
    pub fn want(
        &self,
        images: &mut Images,
        source: Option<&dyn FaceSource>,
        customs: &Customs,
        looks: &BTreeMap<u32, f64>,
    ) {
        for (n, px) in looks {
            let Some(look) = self.look(*n).filter(|l| shows(l, source)) else { continue };
            let once = *px as f32 / self.repeats.get(n).copied().unwrap_or(1.0);
            let known = look.custom.as_ref().and_then(|c| c.known(customs));
            for (file, read) in files(look, known).flatten() {
                images.want(&ImageKey::File(file, read), once);
            }
        }
    }

    fn bind_group(
        &self,
        device: &wgpu::Device,
        [sharp, clamp]: [bool; 2],
        views: &[Option<&wgpu::TextureView>],
    ) -> wgpu::BindGroup {
        let views: [&wgpu::TextureView; MAPS] =
            std::array::from_fn(|k| views[k].unwrap_or(if k == NORMAL { &self.straight } else { &self.white }));
        let mut entries = vec![wgpu::BindGroupEntry { binding: 0, resource: self.buffer.as_entire_binding() }];
        entries.extend(
            views
                .iter()
                .zip(1..)
                .map(|(v, binding)| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(v) }),
        );
        let sampler = &self.samplers[usize::from(sharp)][usize::from(clamp)];
        entries
            .push(wgpu::BindGroupEntry { binding: MAPS as u32 + 1, resource: wgpu::BindingResource::Sampler(sampler) });
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("material"),
            layout: &self.bgl,
            entries: &entries,
        })
    }

    /// The bindings of a player's shader, in pe-shader's order (custom.rs).
    fn custom_group(
        &self,
        device: &wgpu::Device,
        known: &Known,
        samplers: &[wgpu::Sampler; 4],
        views: &[Option<&wgpu::TextureView>],
    ) -> wgpu::BindGroup {
        let missing = |read: &Read| if *read == Read::Normal { &self.straight } else { &self.white };
        let views = views.iter().zip(&known.shader.images).map(|(v, read)| v.unwrap_or_else(|| missing(read)));
        let all: Vec<wgpu::BindGroupEntry<'_>> =
            [self.buffer.as_entire_binding(), self.words.buffer.as_entire_binding()]
                .into_iter()
                .chain(views.map(wgpu::BindingResource::TextureView))
                .chain(samplers.iter().map(wgpu::BindingResource::Sampler))
                .zip(0..)
                .map(|(resource, binding)| wgpu::BindGroupEntry { binding, resource })
                .collect();
        let label = Some("player's shader");
        device.create_bind_group(&wgpu::BindGroupDescriptor { label, layout: &known.bgl, entries: &all })
    }

    /// What `look` is drawn with, once [`Materials::prepare`] had it.
    pub fn bind(&self, look: u32) -> Option<&wgpu::BindGroup> {
        Some(&self.bound.get(&look)?.group)
    }

    /// The player's shader of look `n` and who made the material, unless they are hidden: then it isn't even asked for.
    pub fn shader(&self, n: u32, source: Option<&dyn FaceSource>) -> Option<(&pe_seams::Hash, Option<MemberKey>)> {
        let look = self.look(n).filter(|l| !hidden(l, source))?;
        Some((&look.custom.as_ref()?.shader, look.by))
    }

    /// What a look with a player's shader is drawn with where its shader isn't: its plain values.
    pub fn blank(&self) -> Option<&wgpu::BindGroup> {
        self.blank.as_ref().map(|(_, group)| group)
    }
}

impl CustomLook {
    /// Its shader, if it is here and has the inputs this look gives it.
    pub fn known<'a>(&self, customs: &'a Customs) -> Option<&'a Known> {
        let fits = |k: &&Known| (k.shader.words as usize, k.shader.images.len()) == (self.words, self.images.len());
        customs.get(&self.shader).filter(fits)
    }
}

/// The images of a look, in the order of its bindings. `known`: its shader, if it has one.
fn files<'a>(look: &'a Look, known: Option<&'a Known>) -> impl Iterator<Item = File> + 'a {
    let maps = look.maps.iter().filter(move |_| look.custom.is_none()).copied();
    let own = look.custom.iter().zip(known).flat_map(|(c, k)| c.images.iter().zip(&k.shader.images));
    maps.chain(own.map(|(file, read)| Some(((*file)?, *read))))
}

/// Whether the player hides who made a look: nothing of theirs is drawn but the values.
fn hidden(look: &Look, source: Option<&dyn FaceSource>) -> bool {
    source.is_some_and(|s| look.by.is_some_and(|by| s.hides(&by)))
}

/// Whether a look's images are drawn.
fn shows(look: &Look, source: Option<&dyn FaceSource>) -> bool {
    source.is_some() && !hidden(look, source)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A script that gives a hundred things another value in every frame makes as many rows; those no longer drawn go as
    /// fast, and their numbers are used again.
    #[test]
    fn rows_that_nothing_draws_any_more_are_used_again() {
        let mut rows = Numbered::<u32>::default();
        let mut in_use = 0;
        for now in 1..2_000u64 {
            for k in 0..100 {
                let (n, new) = rows.number(now as u32 * 1_000 + k, now);
                assert!(new && n > 0);
                in_use = in_use.max(n);
            }
            assert_eq!(rows.all.len(), rows.of.len(), "two have the same number");
            rows.unused((now, KEEP_ROWS), |_| false);
        }
        assert!(in_use < 3_000, "{in_use} rows");
        // One that the kept world draws stays, and is the same one.
        let (n, _) = rows.number(5, 2_000);
        for now in 2_000..9_000 {
            rows.unused((now, KEEP_ROWS), |k| k == n);
        }
        assert_eq!((rows.all.len(), rows.number(5, 9_000)), (1, (n, false)));
    }

    /// The image a map had stays until the new one is here, however often it is changed meanwhile, and from the first of
    /// those changes on.
    #[test]
    fn what_a_map_had_stays_until_the_next_is_here() {
        let file = |k: u8| Some((BlobRef(pe_seams::Hash([k; 32])), Read::Opaque));
        let maps = |a: u8, b: u8| [file(a), None, None, None, None, file(b)];
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let here = |all: &'static [u8]| move |f: &(BlobRef, Read)| all.contains(&f.0.0.0[0]);
        let mut d = Dressed { shader: None, maps: maps(1, 9).into(), before: vec![None; MAPS], since: start, look: 0 };
        d.change(&maps(2, 9), at(5), here(&[1, 9]));
        assert_eq!((d.before[0], d.before[5], d.since), (file(1), None, at(5)));
        d.change(&maps(3, 9), at(6), here(&[1, 9]));
        assert_eq!((d.before[0], d.since), (file(1), at(5)), "what is seen is still the first");
        d.change(&maps(3, 9), at(7), here(&[1, 3, 9]));
        assert_eq!(d.before, [None; MAPS], "it is here");
        d.change(&maps(4, 9), at(8), here(&[3, 9]));
        assert_eq!((d.before[0], d.since), (file(3), at(8)));
        d.change(&[None, None, None, None, None, file(9)], at(9), here(&[3, 9]));
        assert_eq!(d.before[0], None, "taken away, nothing stands in for it");
        d.change(&maps(9, 9), at(9), here(&[3, 9]));
        assert_eq!(d.before[0], None, "nor for one that is here at once");
        // The last map's next image never comes. Long after that the first one's has its two seconds even so.
        d.change(&maps(9, 5), at(10), here(&[3, 9]));
        assert_eq!((d.before[5], d.since), (file(9), at(10)));
        d.change(&maps(4, 5), at(20), here(&[3, 9]));
        assert_eq!((d.before[0], d.before[5], d.since), (file(9), None, at(20)));
    }

    /// Thousands of resting things wait for shaders that nobody has looked at: a picture asks after those it has.
    #[test]
    fn a_picture_asks_after_its_own_shaders_only() {
        let id = |k: u16| pe_seams::Hash(std::array::from_fn(|i| if i < 2 { k.to_le_bytes()[i] } else { 0 }));
        let waiting: HashMap<_, _> = (0..4_000).map(|k| (id(k), BTreeSet::from([u32::from(k)]))).collect();
        let asked = std::cell::Cell::new(0);
        let known = |s: &pe_seams::Hash| {
            asked.set(asked.get() + 1);
            (*s != id(7)).then_some(5)
        };
        // Two that wait, one of which isn't here yet, and one that nothing waits for.
        let picture = [id(3), id(7), id(9_000)];
        assert_eq!(come(&waiting, picture.iter(), known), [(id(3), 5)]);
        assert_eq!(asked.get(), 2);
    }

    /// A number out of range or not a number at all is drawn as something: anyone writes these.
    #[test]
    fn a_surface_takes_any_number() {
        let bad = Material {
            tile: [f32::NAN, f32::INFINITY],
            offset: [1e9, -0.25],
            normal_strength: f32::NAN,
            occlusion_strength: 7.0,
            cutoff: -3.0,
            ..Material::PLAIN
        };
        let s = Surface::of(&bad, false);
        assert_eq!((s.tile, s.normal_strength, s.occlusion_strength, s.cutoff), ([1.0; 2], 1.0, 1.0, 1e-3));
        assert!((0.0..1.0).contains(&s.offset[0]) && s.offset[1] == 0.75);
        assert_eq!(Surface::of(&bad, true).offset[1], -0.25, "one that doesn't repeat isn't moved a whole width");
    }
}
