//! Shaders that players wrote, drawn (render.md 6.2). pe-shader reads and checks a player's text in the trial program;
//! here comes what it wrote out. The engine's half of the shader is custom.wgsl, with the shared part of mapped.wgsl.
//!
//! - **The pipelines are made on a thread,** for one shader at a time and only those that a picture needs. Until they
//!   are there, and where they can't be made, a thing shows its material's plain values.
//! - **A solid surface has two:** the first draws only its depth. All of those come before the second ones, so that of
//!   many surfaces behind each other a pixel works out the nearest and no other, whatever order they are in.
//! - **wgpu's checks stay on** for this text: reads past the end of a list, and loops that a driver could take for
//!   endless.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use pe_seams::{Blend, Hash, MemberKey};

use crate::faces::Read;
use crate::materials::Look;
use crate::runs::MOST_WORDS;
use crate::shaders::{Sources, Target, Variant};
use crate::watch::Watch;

/// Where the renderer gets players' shaders.
pub trait CustomSource: Send + Sync {
    /// The shader, once it has passed its checks here. Asked for in every picture until it is there. `by`: who made a
    /// material that has it.
    fn shader(&self, id: &Hash, by: Option<MemberKey>) -> Option<Arc<CustomShader>>;

    /// Its pipelines couldn't be made, and `why` is the compiler's word for it, or it makes pictures too slow. It isn't
    /// tried again.
    fn failed(&self, _id: &Hash, _why: &str) {}

    /// The player wants none of them drawn. Asked in every picture, and it counts from that one.
    fn off(&self) -> bool {
        false
    }

    /// Those it gave up on, by [`CustomSource::failed`] too, that are to be asked for anew. Asked in every picture; each is
    /// said once.
    fn again(&self) -> Vec<Hash> {
        Vec::new()
    }

    /// One is being tried on the card right now: how long a picture takes says nothing of those in it.
    fn trying(&self) -> bool {
        false
    }

    /// The device that drew them is lost (render.md 4.1), and the last pictures had `drawn`: one of them may have done it.
    /// Said before a new renderer has this source.
    fn lost(&self, _drawn: &[Hash]) {}

    /// The card that will draw them, said once when a renderer gets this source, before anything is asked for.
    fn card(&self, _card: &wgpu::AdapterInfo) {}
}

/// A player's shader as pe-shader's `finish` writes it out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomShader {
    pub text: String,
    /// The 32-bit words of its inputs.
    pub words: u32,
    /// How each of its images is read.
    pub images: Vec<Read>,
    /// The price of its own `light` for one lamp, if it has one.
    pub light: Option<u32>,
    pub moves: bool,
}

/// What a pixel may spend on loops and lamps, in pe-shader's prices [I].
const BUDGET: u32 = 100_000;
/// The same for one layer of a surface that shows what is behind it, through holes or through itself [I]: each one behind
/// another pays anew, and holes are looked for in the shadow map too.
const LAYER_BUDGET: u32 = 10_000;
/// The same for a corner [I]: a mesh has as many as it has, however small it looks, for each eye and for the shadow.
const CORNER_BUDGET: u32 = 5_000;
/// The textures a pixel reads that aren't the player's: the key light's shadow map.
const OTHER_TEXTURES: usize = 1;
/// The stack of the thread that reads a player's finished text. naga follows its nesting by calling itself, and a stack that
/// runs over ends the game. Enough for whatever isn't `pe_shader::tangled` (tests/custom.rs). Only what is used takes memory.
const STACK: usize = 64 << 20;
/// How many pictures back a shader may have lost the device: so many can be under way on the card.
const UNDER_WAY: usize = 4;
/// How far a shader may move a corner, metres.
pub(crate) const MOVES_MOST: f32 = 0.1;

/// One pipeline of a shader. What has two sides is drawn by one that culls nothing, or if it is see-through by two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Part {
    /// Where a solid surface is. [`Part::Solid`] has that same depth to the last bit (`@invariant`), and passes where
    /// nothing is nearer. An offset between the two leaves holes: a card adds it before it works out the depth of each
    /// pixel, and where a surface slopes it gets lost in rounding (WARP: 16 of the smallest steps weren't enough).
    Depth {
        both_sides: bool,
    },
    Solid {
        both_sides: bool,
    },
    Cutout {
        both_sides: bool,
    },
    Front,
    Back,
    /// Into the key light's shadow map.
    Shadow {
        holes: bool,
        /// Of a thing that fades.
        fades: bool,
    },
}

impl Part {
    /// What draws a look, in order, besides its shadow.
    pub fn of(look: &Look) -> &'static [Part] {
        match (look.blend, look.both_sides) {
            (Blend::Solid, false) => &[Part::Depth { both_sides: false }, Part::Solid { both_sides: false }],
            (Blend::Solid, true) => &[Part::Depth { both_sides: true }, Part::Solid { both_sides: true }],
            (Blend::Cutout, false) => &[Part::Cutout { both_sides: false }],
            (Blend::Cutout, true) => &[Part::Cutout { both_sides: true }],
            (Blend::Blended, false) => &[Part::Front],
            (Blend::Blended, true) => &[Part::Back, Part::Front],
        }
    }

    /// What draws the shadow of a look whose shader `moves` or not. `None`: the scene's own does.
    pub fn shadow(look: &Look, moves: bool, fades: bool) -> Option<Part> {
        let holes = look.blend == Blend::Cutout;
        (holes || moves && look.blend == Blend::Solid).then_some(Part::Shadow { holes, fades })
    }
}

/// A pipeline of a shader: its part, and what it draws into, or nothing for a shadow.
pub(crate) type Key = (Option<Target>, Part);

/// Whether it is for things that fade.
fn fades((target, part): &Key) -> bool {
    target.is_some_and(|t| t.fades) || matches!(part, Part::Shadow { fades: true, .. })
}

/// A shader that something in the world has.
pub(crate) struct Known {
    pub shader: Arc<CustomShader>,
    /// The bindings of a look that has it.
    pub bgl: wgpu::BindGroupLayout,
    /// The scene's layout, and the shadow map's.
    layouts: [wgpu::PipelineLayout; 2],
    pipelines: HashMap<Key, wgpu::RenderPipeline>,
    failed: bool,
    /// Only what draws its things as they fade: then they are there or gone at once.
    failed_fading: bool,
}

struct Making {
    id: Hash,
    source: Arc<Sources>,
    fades: bool,
    thread: std::thread::JoinHandle<Result<Vec<(Key, wgpu::RenderPipeline)>, String>>,
}

/// The bind group layouts that a shader's come after: the globals, and the lights.
pub(crate) struct Groups {
    pub globals: wgpu::BindGroupLayout,
    pub lights: wgpu::BindGroupLayout,
}

/// The shaders of players that are in use.
pub(crate) struct Customs {
    /// For its loss.
    ctx: crate::gpu::GpuContext,
    /// Those that the last pictures were drawn with, the newest last.
    drawn: VecDeque<BTreeSet<Hash>>,
    groups: Groups,
    pub source: Option<Arc<dyn CustomSource>>,
    /// None is drawn in this picture ([`CustomSource::off`]). What is known of them stays.
    off: bool,
    known: HashMap<Hash, Known>,
    /// Those that this card has no room for.
    refused: HashSet<Hash>,
    /// The engine's text that the pipelines were made with.
    with: Option<Arc<Sources>>,
    making: Option<Making>,
    /// Which of them are too slow to be drawn.
    pub watch: Watch,
    /// For tests: a picture counts as if it had taken a millisecond, and this many more for each player's shader in it.
    pub pretend: Option<f64>,
    /// How the four samplers of pe-shader's helpers read: smooth or sharp, repeated or clamped.
    pub samplers: [wgpu::Sampler; 4],
}

impl Customs {
    pub fn new(ctx: &crate::gpu::GpuContext, groups: Groups) -> Customs {
        let device = &ctx.device;
        use wgpu::AddressMode::{ClampToEdge, Repeat};
        let sampler = |sharp: bool, to| {
            let filter = if sharp { wgpu::FilterMode::Nearest } else { wgpu::FilterMode::Linear };
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("player's shader"),
                address_mode_u: to,
                address_mode_v: to,
                address_mode_w: to,
                mag_filter: filter,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                anisotropy_clamp: if sharp { 1 } else { 8 },
                ..Default::default()
            })
        };
        let samplers =
            [sampler(false, Repeat), sampler(false, ClampToEdge), sampler(true, Repeat), sampler(true, ClampToEdge)];
        Customs {
            ctx: ctx.clone(),
            drawn: VecDeque::new(),
            groups,
            source: None,
            off: false,
            known: HashMap::new(),
            refused: HashSet::new(),
            with: None,
            making: None,
            watch: Watch::default(),
            pretend: None,
            samplers,
        }
    }

    pub fn get(&self, id: &Hash) -> Option<&Known> {
        self.known.get(id).filter(|k| !k.failed && !self.off)
    }

    /// The pipeline that draws `part` of it into `t`, once it is made, unless it is held back for being slow.
    pub fn pipeline(&self, id: &Hash, t: Option<Target>, part: Part) -> Option<&wgpu::RenderPipeline> {
        self.get(id).filter(|_| self.watch.draws(id))?.pipelines.get(&(t, part))
    }

    /// The pipelines that draw `look` into `t`, in their order, once its shader has them all.
    pub fn draws(&self, look: &Look, t: Target) -> Option<Vec<&wgpu::RenderPipeline>> {
        let shader = &look.custom.as_ref()?.shader;
        Part::of(look).iter().map(|part| self.pipeline(shader, Some(t), *part)).collect()
    }

    /// Before a picture is prepared: ask for the shaders of its looks that aren't here yet.
    pub fn ask<'a>(&mut self, device: &wgpu::Device, wanted: impl Iterator<Item = (&'a Hash, Option<MemberKey>)>) {
        let Some(source) = self.source.clone() else { return };
        self.off = source.off();
        if self.off {
            return;
        }
        source.again().iter().for_each(|id| self.forget(id));
        for (id, by) in wanted {
            if self.known.contains_key(id) || self.refused.contains(id) {
                continue;
            }
            match source.shader(id, by).map(|shader| Known::new(device, &self.groups, shader)) {
                None => {}
                Some(Ok(known)) => {
                    self.known.insert(*id, known);
                }
                // It says nothing of the shader.
                Some(Err(_)) if self.ctx.lost().is_some() => {}
                Some(Err(why)) => {
                    self.refused.insert(*id);
                    source.failed(id, &why);
                }
            }
        }
    }

    /// Between two frames: take what is done, and start on the first shader that lacks a pipeline the picture wants. Nothing
    /// once the device is lost: what wasn't made then wasn't refused, and may be what lost it (`drop`).
    pub fn step(&mut self, device: &wgpu::Device, source: &Arc<Sources>, wanted: &[(Hash, Key)]) {
        // The engine's half was edited (reload.rs).
        if !self.with.as_ref().is_some_and(|w| Arc::ptr_eq(w, source)) {
            self.with = Some(source.clone());
            for k in self.known.values_mut() {
                k.pipelines.clear();
                (k.failed, k.failed_fading) = (false, false);
            }
        }
        // In this order: a compile that loses the device has marked it lost before it ends.
        if let Some(m) = self.making.take_if(|m| m.thread.is_finished() && self.ctx.lost().is_none()) {
            let made = m.thread.join().unwrap_or_else(|_| Err("its compiler failed on it".into()));
            if let Some(k) = self.known.get_mut(&m.id).filter(|_| Arc::ptr_eq(&m.source, source)) {
                match made {
                    Ok(made) => k.pipelines.extend(made),
                    Err(_) if m.fades => k.failed_fading = true,
                    Err(why) => {
                        k.failed = true;
                        if let Some(source) = &self.source {
                            source.failed(&m.id, &why);
                        }
                    }
                }
            }
        }
        if self.making.is_some() || self.ctx.lost().is_some() {
            return;
        }
        let lacks = |(id, key): &&(Hash, Key)| {
            self.get(id).is_some_and(|k| !k.pipelines.contains_key(key) && !(k.failed_fading && fades(key)))
        };
        let Some(&(id, first)) = wanted.iter().find(lacks) else { return };
        // Those for things that fade apart, so that nothing else waits for them.
        let fading = fades(&first);
        let these = wanted.iter().filter(|w| w.0 == id && fades(&w.1) == fading);
        let keys: Vec<Key> = these.filter(lacks).map(|w| w.1).collect();
        let k = &self.known[&id];
        let (shader, layouts, device, text) = (k.shader.clone(), k.layouts.clone(), device.clone(), source.clone());
        let make = move || {
            let _compiling = crate::gpu::creation_lock();
            crate::shaders::caught(&device, || {
                crate::shaders::custom_pipelines(&device, &layouts, &text, &shader, &keys)
            })
        };
        match std::thread::Builder::new().name("pe-render player's shader".into()).stack_size(STACK).spawn(make) {
            Ok(thread) => self.making = Some(Making { id, source: source.clone(), fades: fading, thread }),
            Err(_) => self.known.get_mut(&id).expect("just seen").failed = true,
        }
    }

    /// The next picture has things with the shaders `here`, and an earlier one took `ms` on the graphics card, if that is
    /// known: the one that makes pictures too slow is drawn no more, and the source is told.
    pub fn timed(&mut self, here: &BTreeSet<Hash>, ms: Option<f64>) {
        let ms = ms.filter(|_| !self.source.as_ref().is_some_and(|s| s.trying()));
        let in_the_last = self.drawn.back().map_or(0, BTreeSet::len) as f64;
        let ms = ms.map(|ms| self.pretend.map_or(ms, |each| 1.0 + each * in_the_last));
        if let Some((id, cost)) = self.watch.picture(here, ms.map(|ms| ms as f32))
            && let Some(source) = &self.source
        {
            source.failed(&id, &format!("it is too slow here: it took {cost:.0} ms of each picture"));
        }
    }

    /// The next picture, a capture too, has things with the shaders `here`: those of them that it draws may lose the device.
    /// After [`Customs::timed`], which may let one back in.
    /// Only one of the game's own pictures, a `timed` one, makes room for itself: any number of captures may come in between.
    pub fn drew(&mut self, here: &BTreeSet<Hash>, timed: bool) {
        let drawn = |id: &&Hash| self.watch.draws(id) && self.get(id).is_some_and(|k| !k.pipelines.is_empty());
        let drawn: BTreeSet<Hash> = here.iter().filter(drawn).copied().collect();
        match self.drawn.back_mut().filter(|_| !timed) {
            Some(last) => last.extend(drawn),
            None => self.drawn.push_back(drawn),
        }
        if self.drawn.len() > UNDER_WAY {
            self.drawn.pop_front();
        }
    }

    pub fn busy(&self) -> bool {
        self.making.is_some()
    }

    /// No look has it any more.
    pub fn forget(&mut self, id: &Hash) {
        self.known.remove(id);
        self.refused.remove(id);
        self.watch.forget(id);
    }
}

impl Drop for Customs {
    /// The thread holds the device, which must not outlive the renderer (in VR the device is the headset's). With the
    /// device lost, the source hears which shaders were drawn last.
    fn drop(&mut self) {
        let making = self.making.take().map(|m| {
            let _ = m.thread.join();
            m.id
        });
        if self.ctx.lost().is_some()
            && let Some(source) = &self.source
        {
            // The driver may have failed over one that it was compiling, too.
            let drawn: BTreeSet<Hash> = self.drawn.iter().flatten().copied().chain(making).collect();
            source.lost(&Vec::from_iter(drawn));
        }
    }
}

impl Known {
    /// Or why this card can't draw it.
    fn new(device: &wgpu::Device, groups: &Groups, shader: Arc<CustomShader>) -> Result<Known, String> {
        let room = (device.limits().max_sampled_textures_per_shader_stage as usize).saturating_sub(OTHER_TEXTURES);
        if shader.images.len() > room {
            return Err(format!("it has {} images, and this graphics card reads {room} at once", shader.images.len()));
        }
        if shader.words > MOST_WORDS {
            return Err(format!("its inputs take {} KiB, and 64 is the most", shader.words.div_ceil(256)));
        }
        crate::shaders::caught(device, || Known::laid_out(device, groups, shader))
    }

    fn laid_out(device: &wgpu::Device, groups: &Groups, shader: Arc<CustomShader>) -> Known {
        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let rows = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: both,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        // pe-shader's order: the renderer's rows, those of the inputs, the images, the samplers.
        let mut entries = vec![rows(0), rows(1)];
        let images = shader.images.len() as u32;
        entries.extend((2..2 + images).map(|binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: both,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }));
        entries.extend((2 + images..6 + images).map(|binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: both,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        }));
        let label = Some("player's shader");
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label, entries: &entries });
        let layouts = [Some(&groups.lights), None].map(|lights| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label,
                bind_group_layouts: &[Some(&groups.globals), lights, Some(&bgl)],
                immediate_size: 0,
            })
        });
        Known { shader, bgl, layouts, pipelines: HashMap::new(), failed: false, failed_fading: false }
    }
}

/// The whole shader: the engine's halves with the player's text between them.
pub(crate) fn source(engine: &Sources, shader: &CustomShader, v: Variant) -> String {
    engine.custom_source(&own(shader), v)
}

/// What a shader brings to it: the player's text, and what custom.wgsl reads of the shader.
pub(crate) fn own(shader: &CustomShader) -> String {
    let (moves, light) = (if shader.moves { MOVES_MOST } else { 0.0 }, shader.light);
    let mut own = format!(
        "{}\nconst BUDGET: u32 = {BUDGET}u;\nconst LAYER_BUDGET: u32 = {LAYER_BUDGET}u;\n\
         const CORNER_BUDGET: u32 = {CORNER_BUDGET}u;\n\
         const MOVES_MOST: f32 = {moves:?};\nconst OWN_LIGHT: bool = {};\n\
         const LIGHT_PRICE: u32 = {}u;\n",
        shader.text,
        light.is_some(),
        light.unwrap_or(0),
    );
    if !shader.moves {
        own.push_str("fn u_moved(v: u_Vertex) -> vec3<f32> { return v.place; }\n");
    }
    if light.is_none() {
        own.push_str("fn u_light(p: u_Pixel, s: u_Surface, l: u_Lamp) -> vec3<f32> { return l.color; }\n");
    }
    own
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The engine's halves and a player's text are one valid shader, for one view and for both eyes, whatever functions
    /// the player wrote.
    #[test]
    fn the_whole_shader_is_valid() {
        use wgpu::naga::{front::wgsl::parse_str, valid};
        let least = "fn surface(p: Pixel) -> Surface { return surface_default(p); }";
        let more = "struct Inputs { a: vec3<f32>, b: bool }
            const DEFAULTS = Inputs(vec3<f32>(1.0), true);
            var t: texture_2d<f32>;
            fn surface(p: Pixel) -> Surface {
                var s = surface_default(p);
                s.color = inputs.a * textureSample(t, smooth_repeat, p.uv).rgb;
                loop { if inputs.b { break; } }
                return s;
            }
            fn moved(v: Vertex) -> vec3<f32> { return v.place * 2.0; }
            fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32> { return l.color; }";
        for text in [least, more] {
            let f = pe_shader::finish(text).unwrap_or_else(|e| panic!("{e}"));
            let images = vec![Read::Colour; f.images as usize];
            let shader = CustomShader { text: f.text, words: f.words, images, light: f.light, moves: f.moves };
            for v in Variant::ALL {
                let whole = source(&Sources::default(), &shader, v);
                let m = parse_str(&whole).unwrap_or_else(|e| panic!("{}", e.emit_to_string(&whole)));
                let caps = if v.multiview { valid::Capabilities::MULTIVIEW } else { valid::Capabilities::empty() };
                let checked = valid::Validator::new(valid::ValidationFlags::all(), caps).validate(&m);
                checked.unwrap_or_else(|e| panic!("{}", e.emit_to_string(&whole)));
                let points = ["vs_mapped", "fs_mapped", "fs_cutout", "fs_cutout_one", "fs_blended", "vs_cutout_shadow"];
                for name in points.iter().chain(&["fs_cutout_shadow", "fs_fading_solid_shadow", "fs_depth"]) {
                    assert!(m.entry_points.iter().any(|p| p.name == *name), "{name}");
                }
            }
        }
    }
}
