//! Edited shader files swapped into the running game (render.md 6.1), in a development build: the feature
//! `shader-reload`, which no shipped build may turn on (scripts/feature_policy.txt).
//!
//! 1. [`watch`] starts a thread that reads the shader files ten times a second. Once a changed file has read the
//!    same twice, so an editor is done writing it, the thread checks the text ([`check`]) and offers it.
//! 2. Each renderer looks for a newer offer as it starts a frame ([`Follower::step`]). It makes the new pipelines on a
//!    thread of its own, so no frame waits for a compile, and swaps them in between two frames.
//! 3. A mistake, found by the check or by the device, leaves the shaders that were drawing. Either way the player's
//!    machine is told ([`Report`]).
//!
//! What Rust and a shader share can't be reloaded: a binding whose type or layout changed is refused by name. Numbers
//! written in both (such as `GRID_SLICES`) can't be told apart from others: change those with a rebuild. Nor can a
//! shader that never ends be caught: the driver resets the graphics card.
//!
//! Only the picture changes; nothing here reaches the simulation.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wgpu::naga;

use crate::shaders::{Layouts, Shaders, Sources, Variant, caught};

/// Where the shader files of this build are.
pub const SOURCE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src");

/// How often the files are read.
const POLL: Duration = Duration::from_millis(100);

/// What became of a change to the shader files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    /// The frames from now on draw with it, this long after it was first seen.
    Swapped { after: Duration },
    /// It has a mistake, and the shaders from before go on drawing. The first line says where and what.
    Refused { error: String },
}

struct State {
    /// The newest text that passed [`check`], and its number: 0 is the text this build was compiled with.
    offered: (u64, Arc<Sources>),
    /// When its change was first seen.
    since: Instant,
    /// The files have a mistake now: whatever a renderer still makes is of an older text.
    refused: bool,
    /// The newest text a renderer drew with.
    drawn: (u64, Arc<Sources>),
    /// The last report, and the offer it was about: two renderers say the same thing once.
    said: Option<(u64, Option<String>)>,
}

/// Where the watching thread offers shader text and the renderers take it.
pub struct Hub {
    state: Mutex<State>,
    say: Box<dyn Fn(Report) + Send + Sync>,
}

impl Hub {
    pub fn new(say: impl Fn(Report) + Send + Sync + 'static) -> Arc<Hub> {
        let built = Arc::new(Sources::default());
        let state =
            State { offered: (0, built.clone()), since: Instant::now(), refused: false, drawn: (0, built), said: None };
        Arc::new(Hub { state: Mutex::new(state), say: Box::new(say) })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Check `source`, first seen at `since`, and offer it to the renderers, or say what is wrong with it.
    pub fn offer(&self, source: Sources, since: Instant) {
        match check(&source) {
            Ok(()) => {
                let mut s = self.state();
                s.offered = (s.offered.0 + 1, Arc::new(source));
                (s.since, s.refused) = (since, false);
            }
            Err(error) => {
                self.state().refused = true;
                (self.say)(Report::Refused { error });
            }
        }
    }

    /// The newest offer, if it is newer than number `seen`.
    fn newer(&self, seen: u64) -> Option<(u64, Arc<Sources>)> {
        let s = self.state();
        (s.offered.0 > seen).then(|| s.offered.clone())
    }

    /// A renderer took offer `number`, or couldn't. Said once for each outcome of the newest offer, unless the files have
    /// changed since and have a mistake: what was said about that stands.
    fn outcome(&self, number: u64, source: &Arc<Sources>, error: Option<String>) {
        let report = {
            let mut s = self.state();
            if error.is_none() && number > s.drawn.0 {
                s.drawn = (number, source.clone());
            }
            let said = Some((number, error.clone()));
            if number < s.offered.0 || s.refused || s.said == said {
                return;
            }
            s.said = said;
            match error {
                None => Report::Swapped { after: s.since.elapsed() },
                Some(error) => Report::Refused { error },
            }
        };
        (self.say)(report);
    }
}

static HUB: OnceLock<Arc<Hub>> = OnceLock::new();

/// The hub of [`watch`], if this process watches its shader files.
pub(crate) fn watched() -> Option<Arc<Hub>> {
    HUB.get().cloned()
}

/// Watch the shader files in `dir` ([`SOURCE_DIR`]) for the rest of the process, for every renderer made from now on.
/// `say` is called from the watching thread and from the threads that draw. An error if a file can't be read, or if
/// this process watches already.
pub fn watch(dir: &Path, say: impl Fn(Report) + Send + Sync + 'static) -> Result<(), String> {
    let mut files = Files::new(dir);
    files.read().map_err(|(path, e)| format!("{}: {e}", path.display()))?;
    let hub = Hub::new(say);
    HUB.set(hub.clone()).map_err(|_| "the shader files are watched already".to_string())?;
    let run = move || {
        loop {
            files.look(&hub);
            std::thread::sleep(POLL);
        }
    };
    std::thread::Builder::new().name("shader files".into()).spawn(run).map_err(|e| e.to_string())?;
    Ok(())
}

/// The files on disk, as the watching thread follows them.
struct Files {
    dir: PathBuf,
    /// The text last offered or refused.
    known: Sources,
    /// A text that differs from it, read once so far, and when.
    fresh: Option<(Sources, Instant)>,
}

impl Files {
    fn new(dir: &Path) -> Files {
        Files { dir: dir.into(), known: Sources::default(), fresh: None }
    }

    fn read(&self) -> Result<Sources, (PathBuf, std::io::Error)> {
        let file = |name: &str| {
            let path = self.dir.join(name);
            std::fs::read_to_string(&path).map(Cow::Owned).map_err(|e| (path, e))
        };
        Ok(Sources {
            lit: file("lit.wgsl")?,
            scene: file("scene.wgsl")?,
            mapped: file("mapped.wgsl")?,
            custom: file("custom.wgsl")?,
            skin: file("skin.wgsl")?,
            backdrop: file("backdrop.wgsl")?,
            depth_copy: file("depth_copy.wgsl")?,
        })
    }

    /// Read the files, and offer them to `hub` if they changed and read the same as the last time. A file that can't
    /// be read is one an editor is replacing: the next look finds it.
    fn look(&mut self, hub: &Hub) {
        let Ok(now) = self.read() else { return };
        if now == self.known {
            self.fresh = None;
            return;
        }
        match self.fresh.take() {
            Some((before, since)) if before == now => {
                self.known = now.clone();
                hub.offer(now, since);
            }
            Some((_, since)) => self.fresh = Some((now, since)),
            None => self.fresh = Some((now, Instant::now())),
        }
    }
}

/// A renderer's side: which offer it draws with, and the one it is making.
pub(crate) struct Follower {
    hub: Option<Arc<Hub>>,
    /// The number of the last offer it took or refused.
    seen: u64,
    making: Option<Making>,
}

struct Making {
    number: u64,
    source: Arc<Sources>,
    thread: JoinHandle<Result<Shaders, String>>,
}

impl Follower {
    /// A follower of `hub`, and the text its renderer starts with: the newest one known to draw.
    pub fn new(hub: Option<Arc<Hub>>) -> (Follower, Arc<Sources>) {
        let (seen, source) = hub.as_ref().map(|h| h.state().drawn.clone()).unwrap_or_default();
        (Follower { hub, seen, making: None }, source)
    }

    /// Between two frames: start on a newer offer, and swap in the one that is ready. `shaders` stay as they are if
    /// making the new ones failed.
    pub fn step(&mut self, device: &wgpu::Device, layouts: &Layouts, shaders: &mut Shaders) {
        let Some(hub) = &self.hub else { return };
        if let Some(m) = self.making.take_if(|m| m.thread.is_finished()) {
            let made =
                m.thread.join().unwrap_or_else(|_| Err("making the pipelines panicked (see the console)".into()));
            let error = match made {
                Ok(new) => {
                    *shaders = new;
                    None
                }
                Err(e) => Some(e),
            };
            hub.outcome(m.number, &m.source, error);
        }
        if self.making.is_some() {
            return;
        }
        let Some((number, source)) = hub.newer(self.seen) else { return };
        self.seen = number;
        let (device, layouts, old, text) = (device.clone(), layouts.clone(), shaders.clone(), source.clone());
        let make = move || {
            let _compiling = crate::gpu::creation_lock();
            caught(&device, || old.rebuilt(&device, &layouts, text))
        };
        match std::thread::Builder::new().name("shader reload".into()).spawn(make) {
            Ok(thread) => self.making = Some(Making { number, source, thread }),
            Err(e) => hub.outcome(number, &source, Some(e.to_string())),
        }
    }
}

impl Drop for Follower {
    /// The thread holds the device, which must not outlive the renderer (in VR the device is the headset's).
    fn drop(&mut self) {
        if let Some(m) = self.making.take() {
            let _ = m.thread.join();
        }
    }
}

/// What a player's text brings to custom.wgsl, as pe-shader writes it out, for checking the engine's half without one.
const PLAYERS: &str = "\
struct u_Pixel { place: vec3<f32>, uv: vec2<f32>, normal: vec3<f32>, right: vec3<f32>, up: vec3<f32>, color: vec4<f32>,
    toward_eye: vec3<f32>, eye_distance: f32, at: vec2<f32>, time: f32 }
struct u_Surface { color: vec3<f32>, alpha: f32, normal: vec3<f32>, roughness: f32, metalness: f32, occlusion: f32,
    glow: vec3<f32> }
struct u_Vertex { place: vec3<f32>, uv: vec2<f32>, normal: vec3<f32>, color: vec4<f32>, time: f32 }
struct u_Lamp { toward: vec3<f32>, color: vec3<f32> }
var<private> u_pe_left: u32;
fn u_pe_load(first: u32) {}
fn u_surface(p: u_Pixel) -> u_Surface { return u_Surface(p.color.rgb, 1.0, p.normal, 1.0, 0.0, 1.0, p.color.rgb); }
fn u_moved(v: u_Vertex) -> vec3<f32> { return v.place; }
fn u_light(p: u_Pixel, s: u_Surface, l: u_Lamp) -> vec3<f32> { return l.color; }";

/// Whether `source` is valid WGSL, in every variant the renderer draws with, and shares with Rust what the built-in
/// text does. An error's first line is `file:line:column: what`, and the line itself follows.
pub fn check(source: &Sources) -> Result<(), String> {
    use naga::valid::Capabilities;
    let built = Sources::default();
    let (text, light) = (PLAYERS.to_string(), Some(1));
    let players =
        crate::custom::own(&crate::custom::CustomShader { text, words: 0, images: vec![], light, moves: true });
    for v in Variant::ALL {
        let caps = if v.multiview { Capabilities::MULTIVIEW } else { Capabilities::empty() };
        let lit = ("lit.wgsl", &*source.lit);
        let scene_file = ("scene.wgsl", &*source.scene);
        let mapped = Checked::new(source.mapped_source(v), vec![lit, scene_file, ("mapped.wgsl", &source.mapped)]);
        let scene = Checked::new(source.scene_source(v), vec![lit, scene_file]);
        scene.against(&built.scene_source(v), caps)?;
        mapped.against(&built.mapped_source(v), caps)?;
        let custom = ("custom.wgsl", &*source.custom);
        let files =
            vec![lit, scene_file, ("a player's shader", &players), custom, ("mapped.wgsl, SHARED", source.shared())];
        let custom = Checked::new(source.custom_source(&players, v), files);
        custom.against(&built.custom_source(&players, v), caps)?;
        let skin = Checked::new(source.skin_source(v.multiview), vec![lit, ("skin.wgsl", &source.skin)]);
        skin.against(&built.skin_source(v.multiview), caps)?;
    }
    let blur = Checked::new(source.backdrop.to_string(), vec![("backdrop.wgsl", &source.backdrop)]);
    blur.against(&built.backdrop, Capabilities::empty())?;
    let depth = Checked::new(source.depth_copy.to_string(), vec![("depth_copy.wgsl", &source.depth_copy)]);
    depth.against(&built.depth_copy, Capabilities::empty())
}

/// A shader's whole text, and the files it was put together from, by name, with a line break between two.
struct Checked<'a> {
    text: String,
    files: Vec<(&'a str, &'a str)>,
}

impl<'a> Checked<'a> {
    fn new(text: String, files: Vec<(&'a str, &'a str)>) -> Checked<'a> {
        Checked { text, files }
    }

    /// `what` is wrong at `span`: the file, the line and the column, then the line as the file has it.
    fn at(&self, span: Option<naga::Span>, what: &str) -> String {
        let Some(loc) = span.filter(|s| s.is_defined()).map(|s| s.location(&self.text)) else {
            return format!("{}: {what}", self.files.last().map_or("", |f| f.0));
        };
        let mut line = loc.line_number as usize;
        let (mut name, mut text) = ("", "");
        for f in &self.files {
            (name, text) = *f;
            let lines = text.matches('\n').count() + 1;
            if line <= lines {
                break;
            }
            line -= lines;
        }
        let shown = text.lines().nth(line - 1).unwrap_or_default().trim();
        format!("{name}:{line}:{}: {what}\n    {shown}", loc.line_position)
    }

    /// Valid under `caps`, and no binding differs from those of `built`, the text this build was compiled with.
    fn against(&self, built: &str, caps: naga::valid::Capabilities) -> Result<(), String> {
        let module = naga::front::wgsl::parse_str(&self.text)
            .map_err(|e| self.at(e.labels().next().map(|(span, _)| span), e.message()))?;
        let caps = naga::valid::Capabilities::default() | caps;
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), caps).validate(&module).map_err(|e| {
            let mut what = e.as_inner().to_string();
            let mut cause = std::error::Error::source(e.as_inner());
            while let Some(c) = cause {
                what.push_str(&format!(": {c}"));
                cause = c.source();
            }
            // The last span is the innermost: the expression, where the first is the whole function.
            self.at(e.spans().last().map(|(span, _)| *span), &what)
        })?;
        let built = naga::front::wgsl::parse_str(built).map_err(|e| format!("the built-in shader: {e}"))?;
        let built = bindings(&built);
        for (at, layout, name, span) in bindings(&module) {
            // Two entry points may use one place for two things: a picture and an overlay do.
            let mut there = built.iter().filter(|b| b.0 == at).map(|b| b.1 == layout);
            let what = match there.next() {
                None => "is a binding the game's Rust code doesn't have",
                Some(same) if same || there.any(|same| same) => continue,
                Some(_) => "isn't what the game's Rust code binds there",
            };
            let (group, binding) = at;
            let what = format!("`{name}` (group {group}, binding {binding}) {what}: rebuild to change it");
            return Err(self.at(Some(span), &what));
        }
        Ok(())
    }
}

/// Every binding of `module`: its group and number, what it is in memory, its name and where it is declared. A shader may leave one out; the
/// pipeline layouts name them all.
fn bindings(module: &naga::Module) -> Vec<((u32, u32), String, String, naga::Span)> {
    let vars = module.global_variables.iter();
    vars.filter_map(|(h, v)| {
        let at = v.binding.as_ref()?;
        let layout = format!("{:?} {}", v.space, layout(module, v.ty));
        let name = v.name.clone().unwrap_or_default();
        Some(((at.group, at.binding), layout, name, module.global_variables.get_span(h)))
    })
    .collect()
}

/// A type's layout in memory, without its names: two types read the same bytes alike if theirs are equal.
fn layout(module: &naga::Module, ty: naga::Handle<naga::Type>) -> String {
    match &module.types[ty].inner {
        naga::TypeInner::Struct { members, span } => {
            let members: Vec<String> =
                members.iter().map(|m| format!("{}: {}", m.offset, layout(module, m.ty))).collect();
            format!("{{{}}} of {span}", members.join(", "))
        }
        naga::TypeInner::Array { base, size, stride } => {
            format!("[{}; {size:?}] every {stride}", layout(module, *base))
        }
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use glam::{DQuat, Vec3};
    use pe_seams::{Appearance, ObjectId, Offset, Pos, Shape};

    use super::*;
    use crate::camera::{Camera, DepthRange, Fov};
    use crate::gpu::AdapterChoice;
    use crate::pose::WorldPose;
    use crate::scene::{DEFAULT_APPEARANCE, DrawItem, RenderSettings, Scene, StereoTarget};
    use crate::testing::TestRenderer;

    /// The built-in text with `from` replaced by `to` in one file.
    fn edited(file: &str, from: &str, to: &str) -> Sources {
        let mut s = Sources::default();
        let text = match file {
            "lit.wgsl" => &mut s.lit,
            "scene.wgsl" => &mut s.scene,
            "mapped.wgsl" => &mut s.mapped,
            "custom.wgsl" => &mut s.custom,
            "skin.wgsl" => &mut s.skin,
            "backdrop.wgsl" => &mut s.backdrop,
            _ => &mut s.depth_copy,
        };
        assert_eq!(text.matches(from).count(), 1, "{file} has `{from}` once");
        *text = text.replace(from, to).into();
        s
    }

    /// Every lit surface is plain green.
    fn green() -> Sources {
        edited("lit.wgsl", "    return c + emissive;\n", "    return c * 0.0 + vec3<f32>(0.0, 9.0, 0.0);\n")
    }

    /// Valid WGSL, but without an entry point the scene's pipelines name: only making them finds it.
    fn without_an_entry_point() -> Sources {
        edited("scene.wgsl", "fn fs_main(", "fn fs_maim(")
    }

    fn line_of(text: &str, what: &str) -> usize {
        text.lines().position(|l| l.contains(what)).unwrap() + 1
    }

    #[test]
    fn the_built_in_text_passes_and_a_mistake_is_named_by_its_file_and_line() {
        assert_eq!(check(&Sources::default()), Ok(()));
        assert_eq!(check(&green()), Ok(()));
        let built = Sources::default();
        // A missing semicolon in the second file of two, a wrong type in the first, and one in each of the others.
        let bad = [
            ("scene.wgsl", "    o.metal = i.params.x;", "    o.metal = i.params.x", 2),
            ("lit.wgsl", "    return lit / 9.0;", "    return vec2<f32>(lit);", 0),
            ("mapped.wgsl", "    p.base = i.color * c;", "    p.base = i.colour * c;", 0),
            ("custom.wgsl", "    p.metal = numbers.z;", "    p.metal = numbers.q;", 0),
            ("skin.wgsl", "    shadow_skip = i.skip;", "    shadow_skip = i.skips;", 0),
            ("backdrop.wgsl", "    let d = s.texel;", "    let d = s.texels;", 0),
            ("depth_copy.wgsl", "    var d = 0.0;", "    var d = nothing;", 0),
        ];
        for (file, from, to, later) in bad {
            let text = match file {
                "lit.wgsl" => &built.lit,
                "scene.wgsl" => &built.scene,
                "mapped.wgsl" => &built.mapped,
                "custom.wgsl" => &built.custom,
                "skin.wgsl" => &built.skin,
                "backdrop.wgsl" => &built.backdrop,
                _ => &built.depth_copy,
            };
            let line = line_of(text, from.trim());
            let error = check(&edited(file, from, to)).unwrap_err();
            println!("{error}\n");
            // A missing semicolon is noticed at the next word, here two lines on, past a mark.
            let at = format!("{file}:{}:", line + later);
            assert!(error.starts_with(&at), "expected {at} in: {error}");
            assert_eq!(error.lines().count(), 2, "and the line itself: {error}");
        }
    }

    /// The stand-in for a player's text has the types and functions that pe-shader writes out.
    #[test]
    fn the_stand_in_is_what_a_player_s_text_brings() {
        let text = "fn surface(p: Pixel) -> Surface { return surface_default(p); }
            fn moved(v: Vertex) -> vec3<f32> { return v.place; }
            fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32> { return l.color; }";
        let written = pe_shader::finish(text).unwrap_or_else(|e| panic!("{e}")).text;
        let parsed =
            |text: &str| naga::front::wgsl::parse_str(text).unwrap_or_else(|e| panic!("{}", e.emit_to_string(text)));
        let (stand_in, written) = (parsed(PLAYERS), parsed(&written));
        let types = |m: &naga::Module, name: &str| {
            let found = m.types.iter().find(|(_, t)| t.name.as_deref() == Some(name));
            layout(m, found.unwrap_or_else(|| panic!("no {name}")).0)
        };
        for name in ["u_Pixel", "u_Surface", "u_Vertex", "u_Lamp"] {
            assert_eq!(types(&stand_in, name), types(&written, name), "{name}");
        }
        for name in ["u_pe_load", "u_surface", "u_moved", "u_light"] {
            for m in [&stand_in, &written] {
                assert!(m.functions.iter().any(|(_, f)| f.name.as_deref() == Some(name)), "{name}");
            }
        }
    }

    /// What Rust binds can't change in a running game, or the first draw would panic. The names may.
    #[test]
    fn a_changed_binding_is_refused_by_name() {
        let rebuild = |s: &Sources| check(s).unwrap_err();
        let fog = "    fog: vec4<f32>,";
        let e = rebuild(&edited("lit.wgsl", fog, "    more: vec4<f32>,\n    fog: vec4<f32>,"));
        assert!(e.starts_with("lit.wgsl:") && e.contains("`g` (group 0, binding 0)") && e.contains("rebuild"), "{e}");
        let bound = "@group(2) @binding(2) var ov_smp: sampler;";
        let e = rebuild(&edited(
            "scene.wgsl",
            bound,
            &format!("{bound}\n@group(2) @binding(3) var more: texture_2d<f32>;"),
        ));
        let line = line_of(&Sources::default().scene, bound) + 1;
        assert!(e.starts_with(&format!("scene.wgsl:{line}:")) && e.contains("doesn't have"), "{e}");
        let renamed = Sources { lit: Sources::default().lit.replace("many_lights", "all_lights").into(), ..green() };
        assert_eq!(check(&renamed), Ok(()), "a new name is no change");
    }

    /// Reports, as they come.
    fn hub() -> (Arc<Hub>, Arc<Mutex<Vec<Report>>>) {
        let said = Arc::new(Mutex::new(Vec::new()));
        let to = said.clone();
        (Hub::new(move |r| to.lock().unwrap().push(r)), said)
    }

    /// A mistake saved while the text before it is still being made: that one is drawn, but the report that the files are
    /// wrong isn't followed by one that all is well. Once they are right again, that is said.
    #[test]
    fn a_mistake_isn_t_followed_by_the_good_news_of_an_older_text() {
        let (hub, said) = hub();
        hub.offer(green(), Instant::now());
        let (first, source) = hub.newer(0).unwrap();
        hub.offer(edited("lit.wgsl", "return c + emissive;", "return c + emissives;"), Instant::now());
        hub.outcome(first, &source, None);
        assert_eq!(hub.state().drawn.0, first);
        assert!(matches!(said.lock().unwrap()[..], [Report::Refused { .. }]), "{said:?}");
        hub.offer(green(), Instant::now());
        let (again, source) = hub.newer(first).unwrap();
        hub.outcome(again, &source, None);
        assert!(matches!(said.lock().unwrap()[..], [_, Report::Swapped { .. }]), "{said:?}");
    }

    /// A saved file is offered once it reads the same twice, a broken one is refused once and never offered, and the
    /// file set right again is offered.
    #[test]
    fn a_saved_file_is_offered_and_a_broken_one_is_refused() {
        let dir = std::env::temp_dir().join(format!("pe-reload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |s: &Sources| {
            let files = [
                ("lit", &s.lit),
                ("scene", &s.scene),
                ("mapped", &s.mapped),
                ("custom", &s.custom),
                ("skin", &s.skin),
                ("backdrop", &s.backdrop),
                ("depth_copy", &s.depth_copy),
            ];
            for (name, text) in files {
                std::fs::write(dir.join(format!("{name}.wgsl")), text.as_bytes()).unwrap();
            }
        };
        let (hub, said) = hub();
        let mut files = Files::new(&dir);
        files.look(&hub);
        assert!(hub.newer(0).is_none(), "no files yet");
        write(&Sources::default());
        files.look(&hub);
        files.look(&hub);
        assert!(hub.newer(0).is_none(), "the text of this build is no news");
        write(&green());
        files.look(&hub);
        assert!(hub.newer(0).is_none(), "read once: its editor may still be writing it");
        files.look(&hub);
        let (number, offer) = hub.newer(0).expect("read twice");
        assert_eq!((number, &*offer), (1, &green()));
        // Broken: said once, however often it is read.
        write(&edited("skin.wgsl", "    shadow_skip = i.skip;", "    shadow_skip = i.skips;"));
        (0..4).for_each(|_| files.look(&hub));
        assert!(hub.newer(1).is_none(), "a broken file is never offered");
        {
            let said = said.lock().unwrap();
            assert!(matches!(&said[..], [Report::Refused { error }] if error.starts_with("skin.wgsl:")), "{said:?}");
        }
        write(&Sources::default());
        (0..2).for_each(|_| files.look(&hub));
        assert_eq!(hub.newer(1).map(|(n, s)| (n, (*s).clone())), Some((2, Sources::default())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn camera(x: f64) -> Camera {
        let fov = Fov { left: -0.7, right: 0.7, up: 0.7, down: -0.7 };
        let pos = Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).unwrap();
        Camera::placed(WorldPose { pos, rot: DQuat::IDENTITY }, fov, DepthRange::VR)
    }

    /// A red ball that fills the middle of every picture here.
    fn scene() -> Scene {
        let mut s = Scene::default();
        s.items.push(DrawItem {
            id: ObjectId::from_u128(1),
            pose: WorldPose { pos: Pos::ORIGIN.checked_add(Offset([0.0, 0.0, -2.0])).unwrap(), rot: DQuat::IDENTITY },
            scale: [1.0; 3],
            shape: Shape::Sphere { radius: 0.8 },
            appearance: Appearance { base_color: [0.8, 0.1, 0.1, 1.0], ..DEFAULT_APPEARANCE },
            radius: 0.8,
            material: None,
            outline: None,
            ghost: None,
            shadows: true,
        });
        s
    }

    const SIZE: [u32; 2] = [64, 64];

    /// The middle pixel of a drawn frame.
    fn middle(r: &mut TestRenderer) -> Vec3 {
        let image = r.capture(&scene(), camera(0.0), SIZE).unwrap();
        let image = image.wait(&r.context().device, Duration::from_secs(60)).unwrap();
        let at = ((SIZE[1] / 2 * SIZE[0] + SIZE[0] / 2) * 4) as usize;
        Vec3::from_array([0, 1, 2].map(|k| image.rgba[at + k] as f32))
    }

    fn is_green(p: Vec3) -> bool {
        p.y > 200.0 && p.y > 2.0 * p.x
    }

    /// Draw until there are `n` reports: a frame never waits for a compile, so it takes a few.
    fn draw_until(r: &mut TestRenderer, said: &Mutex<Vec<Report>>, n: usize) -> Report {
        let deadline = Instant::now() + Duration::from_secs(120);
        while said.lock().unwrap().len() < n {
            assert!(Instant::now() < deadline, "no report after 120 s: {:?}", said.lock().unwrap());
            middle(r);
            std::thread::sleep(Duration::from_millis(5));
        }
        said.lock().unwrap()[n - 1].clone()
    }

    /// The software adapter, or the real card with PE_RENDER_TEST_HARDWARE=1 (stereo.rs), which alone draws both eyes in
    /// one pass.
    #[track_caller]
    fn renderer() -> Option<TestRenderer> {
        let hardware = std::env::var_os("PE_RENDER_TEST_HARDWARE").is_some_and(|v| v == "1");
        let choice = if hardware { AdapterChoice::Any } else { AdapterChoice::SoftwareOnly };
        TestRenderer::new(choice, RenderSettings::default())
    }

    #[test]
    fn an_edit_shows_and_a_mistake_only_the_device_finds_leaves_the_last_picture() {
        let Some(mut r) = renderer() else { return };
        let (hub, said) = hub();
        r.follow_hub(hub.clone());
        let before = middle(&mut r);
        assert!(before.x > before.y, "the ball is red: {before}");

        hub.offer(green(), Instant::now());
        assert!(matches!(draw_until(&mut r, &said, 1), Report::Swapped { .. }), "{said:?}");
        let after = middle(&mut r);
        assert!(is_green(after), "{after}");

        hub.offer(without_an_entry_point(), Instant::now());
        let Report::Refused { error } = draw_until(&mut r, &said, 2) else { panic!("{said:?}") };
        assert!(error.contains("fs_main"), "it says what is missing: {error}");
        assert_eq!(middle(&mut r), after, "the last working shaders draw on");

        hub.offer(Sources::default(), Instant::now());
        assert!(matches!(draw_until(&mut r, &said, 3), Report::Swapped { .. }), "{said:?}");
        assert_eq!(middle(&mut r), before, "and the first picture is back");

        // A renderer made later starts with what is known to draw, never with an offer that failed.
        hub.offer(green(), Instant::now());
        draw_until(&mut r, &said, 4);
        hub.offer(without_an_entry_point(), Instant::now());
        draw_until(&mut r, &said, 5);
        assert_eq!(*Follower::new(Some(hub)).1, green());
    }

    /// Both eyes, with the headset's depth: every pipeline a frame has used is made again before the swap, and an edit
    /// of one file leaves the others' pipelines alone.
    #[test]
    fn an_edit_shows_in_both_eyes() {
        let Some(mut r) = renderer() else { return };
        let texture = |r: &TestRenderer, format, usage| {
            r.context().device.create_texture(&wgpu::TextureDescriptor {
                label: Some("test swapchain image"),
                size: wgpu::Extent3d { width: SIZE[0], height: SIZE[1], depth_or_array_layers: 2 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | usage,
                view_formats: &[],
            })
        };
        let color = texture(&r, wgpu::TextureFormat::Rgba8UnormSrgb, wgpu::TextureUsages::COPY_SRC);
        let depth = texture(&r, wgpu::TextureFormat::Depth32Float, wgpu::TextureUsages::empty());
        let draw = |r: &mut TestRenderer| {
            let target = StereoTarget { color: &color, depth: Some(&depth), extent: SIZE };
            r.render_stereo(&scene(), [camera(-0.03), camera(0.03)], &target);
        };
        let eye = |r: &TestRenderer, layer: u32| -> Vec3 {
            let ctx = r.context();
            let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 256,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut enc = ctx.device.create_command_encoder(&Default::default());
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &color,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: SIZE[0] / 2, y: SIZE[1] / 2, z: layer },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: Some(1),
                    },
                },
                wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            );
            ctx.queue.submit([enc.finish()]);
            buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
            let wait = wgpu::PollType::Wait { submission_index: None, timeout: Some(Duration::from_secs(60)) };
            ctx.device.poll(wait).expect("poll");
            let bytes = buffer.slice(..).get_mapped_range().expect("mapped");
            Vec3::from_array([0, 1, 2].map(|k| bytes[k] as f32))
        };
        let (hub, said) = hub();
        r.follow_hub(hub.clone());
        draw(&mut r);
        assert!((0..2).all(|e| !is_green(eye(&r, e))), "red to start with");
        println!("one pass for both eyes: {}", r.shaders().scene.keys().any(|t| t.multiview));
        let made = |r: &TestRenderer| (r.shaders().scene.len(), r.shaders().skin.len(), r.shaders().depth.len());
        assert_eq!(made(&r), (1, 1, 1));
        let resolve = r.shaders().depth.values().next().unwrap().clone();

        hub.offer(green(), Instant::now());
        let deadline = Instant::now() + Duration::from_secs(120);
        while said.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "no report after 120 s");
            draw(&mut r);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(said.lock().unwrap()[0], Report::Swapped { .. }), "{said:?}");
        assert_eq!(made(&r), (1, 1, 1), "made before the swap, not by the frame after it");
        assert_eq!(*r.shaders().depth.values().next().unwrap(), resolve, "lit.wgsl isn't in the depth resolve");
        draw(&mut r);
        assert!((0..2).all(|e| is_green(eye(&r, e))), "{:?}", [eye(&r, 0), eye(&r, 1)]);
    }
}
