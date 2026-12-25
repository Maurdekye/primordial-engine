//! The player's own values where they are drawn and heard (docs/spec/logic.md 7.5): of the engine's
//! `Standard` (a material's, which every object that uses it then shows), `Light` and `Sound` fields and of a player's
//! shader's inputs that are per-player, what this player has in the domain shown. The simulation hands over the tables at each step it publishes;
//! the values are the ones a local script or the player's hand edit set, looked
//! at again for each display frame and walked only when one changed.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use pe_render::own_looks::{OwnInput, OwnLook, OwnLooks};
use pe_replica::local_values::{Field, SharedValues, lock};
use pe_seams::{Hash, MemberKey, ObjectId};
use pe_sim::{Component, ComponentId, FieldKind, Registry};
use pe_world::WorldSnapshot;
use pe_world::components::{Light, Sound, Standard};
use pe_world::per_player::Tables;
use pe_world::script::{AssetId, IdleScript, Kind};

/// The scripts and shaders of a world without a running version ([`pe_world::WorldSnapshot::idle_shared`]).
type Idle = Arc<BTreeMap<AssetId, IdleScript>>;

struct Shown {
    values: SharedValues,
    tables: Arc<Tables>,
    /// The world's shaders, and where each of their inputs is among a material's words.
    idle: Idle,
    inputs: Arc<Inputs>,
    /// This player's published values of these components: what they have where no local value is, as after joining
    /// again.
    published: Vec<(Field, Vec<u8>)>,
    /// What these make, and [`pe_replica::local_values::LocalValues::changes`] when it was made.
    made: Option<(u64, Made)>,
}

#[derive(Clone, Debug, Default)]
struct Made {
    looks: Arc<OwnLooks>,
    sounds: Arc<OwnSounds>,
}

/// A sound source's own values: `None` leaves the shared one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OwnSound {
    pub gain: Option<f32>,
    pub radius: Option<f32>,
    pub seed: Option<u32>,
}

pub type OwnSounds = BTreeMap<ObjectId, OwnSound>;

impl OwnSound {
    /// The source as this player hears it.
    pub fn of(&self, shared: pe_seams::Sound) -> pe_seams::Sound {
        pe_seams::Sound {
            gain: self.gain.unwrap_or(shared.gain),
            radius: self.radius.unwrap_or(shared.radius),
            seed: self.seed.unwrap_or(shared.seed),
            ..shared
        }
    }
}

/// The present session's. One for the process, as the renderer outlives sessions and shows one domain at a time.
static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);

/// A number input of a player's shader.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Input {
    /// The shader's version.
    shader: Hash,
    /// Its first word, and how many it has.
    first: u32,
    many: u32,
    kind: FieldKind,
}

type Inputs = BTreeMap<(ComponentId, u16), Input>;

/// The inputs of all shaders in `idle`. This runs when one was committed or taken out, not at a step.
fn inputs(idle: &BTreeMap<AssetId, IdleScript>, registry: &Registry) -> Inputs {
    let shaders = idle.values().filter(|i| i.kind == Kind::Shader);
    let described = shaders.filter_map(|i| Some((i.v(), registry.get(*i.components.first()?)?)));
    described
        .flat_map(|(shader, desc)| {
            pe_world::shader::numbers(desc).map(move |(at, first, many)| {
                ((desc.id(), at), Input { shader, first, many, kind: desc.fields()[usize::from(at)].kind })
            })
        })
        .collect()
}

fn seen(at: &Field, inputs: &Inputs) -> bool {
    [Standard::ID, Light::ID, Sound::ID].contains(&at.component) || inputs.contains_key(&(at.component, at.field))
}

fn published(me: MemberKey, tables: &Tables, inputs: &Inputs) -> Vec<(Field, Vec<u8>)> {
    (tables.feed.iter())
        .filter(|(k, _)| k.member == me)
        .map(|(k, v)| (Field { object: k.object, component: k.component, field: k.field }, v))
        .filter(|(at, _)| seen(at, inputs))
        .map(|(at, v)| (at, v.value.clone()))
        .collect()
}

/// `world` is the domain shown at its newest step, and `values` are `me`'s there.
pub fn show(me: MemberKey, values: &SharedValues, world: &WorldSnapshot) {
    let (tables, idle) = (world.per_player_shared(), world.idle_shared());
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    // An `Arc` kept here is copied before the world changes it, so the same one means nothing changed.
    let before = shown.as_ref().filter(|s| Arc::ptr_eq(&s.idle, idle));
    if before.is_some_and(|s| Arc::ptr_eq(&s.tables, tables) && Arc::ptr_eq(&s.values, values)) {
        return;
    }
    let inputs = before.map_or_else(|| Arc::new(inputs(idle, world.registry())), |s| s.inputs.clone());
    let (values, tables, idle) = (values.clone(), tables.clone(), idle.clone());
    let published = published(me, &tables, &inputs);
    *shown = Some(Shown { values, tables, idle, inputs, published, made: None });
}

/// The simulation `values` belong to ends: nothing of theirs is drawn or heard any more. Another's stay.
pub fn hide(values: &SharedValues) {
    SHOWN.lock().unwrap_or_else(|e| e.into_inner()).take_if(|s| Arc::ptr_eq(&s.values, values));
}

impl Shown {
    /// The player's values now, in one walk, or none if nothing changed since the last: the published ones, then the
    /// local ones over them. A value whose field is no longer per-player isn't theirs any more.
    fn made(&mut self) -> Made {
        let values = lock(&self.values);
        let changes = values.changes();
        if let Some((_, made)) = self.made.as_ref().filter(|(at, _)| *at == changes) {
            return made.clone();
        }
        let (mut looks, mut sounds) = (OwnLooks::new(), OwnSounds::new());
        let local = values.iter();
        for (at, v) in self.published.iter().map(|(at, v)| (at, v.as_slice())).chain(local) {
            if !seen(at, &self.inputs) || self.tables.mode_of(at.object, at.component, at.field).is_none() {
                continue;
            }
            if let Some(i) = self.inputs.get(&(at.component, at.field)) {
                let words = pe_world::shader::words(i.kind, v);
                if words.len() == i.many as usize {
                    let look = looks.entry(at.object).or_default();
                    look.inputs.push(OwnInput { shader: i.shader, first: i.first, words });
                }
            } else if at.component == Sound::ID {
                put_sound(sounds.entry(at.object).or_default(), at, v);
            } else {
                put(looks.entry(at.object).or_default(), at, v);
            }
        }
        let made = Made { looks: Arc::new(looks), sounds: Arc::new(sounds) };
        self.made = Some((changes, made.clone()));
        made
    }
}

fn made() -> Made {
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    shown.as_mut().map(Shown::made).unwrap_or_default()
}

fn floats<const N: usize>(v: &[u8]) -> Option<[f32; N]> {
    let (words, rest) = v.as_chunks::<4>();
    let words: &[[u8; 4]; N] = words.try_into().ok().filter(|_| rest.is_empty())?;
    Some(words.map(f32::from_le_bytes))
}

/// The field's name, from a table made once: this runs for every value at each change.
fn name_of(at: &Field) -> Option<&'static str> {
    static NAMES: OnceLock<BTreeMap<(ComponentId, u16), String>> = OnceLock::new();
    fn of<T: Component>() -> impl Iterator<Item = ((ComponentId, u16), String)> {
        T::fields().into_iter().enumerate().map(|(i, f)| ((T::ID, i as u16), f.name))
    }
    let names = NAMES.get_or_init(|| of::<Standard>().chain(of::<Light>()).chain(of::<Sound>()).collect());
    names.get(&(at.component, at.field)).map(String::as_str)
}

fn put(look: &mut OwnLook, at: &Field, v: &[u8]) {
    let one = || floats::<1>(v).map(|[x]| x);
    match (at.component, name_of(at)) {
        (Standard::ID, Some("color")) => look.base_color = floats(v),
        (Standard::ID, Some("emissive")) => look.emissive = floats(v),
        (Standard::ID, Some("roughness")) => look.roughness = one(),
        (Standard::ID, Some("metalness")) => look.metalness = one(),
        (Light::ID, Some("color")) => look.light_color = floats(v),
        (Light::ID, Some("intensity")) => look.light_intensity = one(),
        (Light::ID, Some("range")) => look.light_range = one(),
        _ => {}
    }
}

fn put_sound(sound: &mut OwnSound, at: &Field, v: &[u8]) {
    match (name_of(at), <[u8; 4]>::try_from(v)) {
        (Some("gain"), Ok(b)) => sound.gain = Some(f32::from_le_bytes(b)),
        (Some("radius"), Ok(b)) => sound.radius = Some(f32::from_le_bytes(b)),
        (Some("seed"), Ok(b)) => sound.seed = Some(u32::from_le_bytes(b)),
        _ => {}
    }
}

/// What the renderer asks once per display frame ([`pe_render::present::Presenter::set_own_looks`]).
pub fn looks() -> Arc<OwnLooks> {
    made().looks
}

/// This player's own values of the sound sources, for the mixer: asked once per display frame.
pub fn sounds() -> Arc<OwnSounds> {
    made().sounds
}

/// What is drawn and heard of `values`, if they are the ones shown: a test's own, whatever else runs in the process.
#[cfg(test)]
pub(crate) fn shown_of(values: &SharedValues) -> Option<(Arc<OwnLooks>, Arc<OwnSounds>)> {
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let made = shown.as_mut().filter(|s| Arc::ptr_eq(&s.values, values))?.made();
    Some((made.looks, made.sounds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_world::per_player::{FeedKey, FeedValue, Mode, ModeKey, ModeRow, Selector};

    fn at<T: Component>(object: u128, name: &str) -> Field {
        let field = T::fields().iter().position(|f| f.name == name).expect("a field") as u16;
        Field { object: ObjectId::from_u128(object), component: T::ID, field }
    }

    fn bytes(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    /// A material's own values are found under the material's object, for everything that uses it.
    #[test]
    fn a_material_s_values_are_a_look_of_its_object() {
        let mut look = OwnLook::default();
        for (name, v) in [
            ("color", vec![1.0, 0.0, 0.0, 1.0]),
            ("emissive", vec![0.5; 3]),
            ("roughness", vec![0.1]),
            ("metalness", vec![1.0]),
        ] {
            put(&mut look, &at::<Standard>(1, name), &bytes(&v));
        }
        put(&mut look, &at::<Standard>(1, "cutoff"), &bytes(&[0.9]));
        let want = OwnLook {
            base_color: Some([1.0, 0.0, 0.0, 1.0]),
            emissive: Some([0.5; 3]),
            roughness: Some(0.1),
            metalness: Some(1.0),
            ..OwnLook::default()
        };
        assert_eq!(look, want);
        assert!(seen(&at::<Standard>(1, "color"), &Inputs::new()));
    }

    /// An own value of a shader's input goes to its words, counted as the view counts them: the numbers in the author's
    /// order without the images. One of another kind or size than the input's is ignored.
    #[test]
    fn a_shader_s_inputs_are_words_of_its_material() {
        use pe_world::script::Author;
        use pe_world::shader::{ImageShape, ImageUse, Input as Listed, Inputs as List, Shader, What};
        let me = MemberKey([1; 32]);
        let input = |name: &str, what| Listed { name: name.into(), what, about: String::new() };
        let list = vec![
            input("on", What::Bool { default: vec![true, false] }),
            input("skin", What::Image { read: ImageUse::Color, shape: ImageShape::Flat }),
            input("wave", What::F32 { default: vec![0.5, 2.0], color: false, range: None }),
            input("steps", What::I32 { default: vec![-1], range: None }),
        ];
        let block = Shader { helpers: 1, inputs: List::new("W", "", list).unwrap(), text: "x".into() };
        let mut w = pe_world::World::new(1, pe_world::BlobStore::default());
        let source = w.blobs().put(&block.pack());
        let v = Hash(source.hash);
        let desc = block.component(&[7; 32], &v);
        w.add_idle_script([7; 32], source, Kind::Shader, std::slice::from_ref(&desc), &[], None, Author::LOGIC)
            .expect("a shader");
        let all = inputs(w.idle_scripts(), w.store().registry());
        let field = |name: &str| {
            let field = desc.fields().iter().position(|f| f.name == name).expect("a field") as u16;
            Field { object: ObjectId::from_u128(1), component: desc.id(), field }
        };
        let words = |name: &str| all.get(&(desc.id(), field(name).field)).map(|i| (i.shader, i.first, i.many));
        assert_eq!(
            ["on", "skin", "wave", "steps"].map(words),
            [Some((v, 0, 2)), None, Some((v, 2, 2)), Some((v, 4, 1))]
        );

        let mut t = Tables::default();
        for name in ["on", "skin", "wave", "steps"] {
            let key = ModeKey { component: desc.id(), field: field(name).field, object: Some(field(name).object) };
            t.modes.insert(key, ModeRow { mode: Mode::Desynchronized, selector: Selector::Latest });
        }
        let key =
            FeedKey { object: ObjectId::from_u128(1), component: desc.id(), field: field("wave").field, member: me };
        t.feed.insert(key, FeedValue { value: bytes(&[3.0, 4.0]), frame: pe_seams::Frame(1), index: 0 });
        let values = SharedValues::default();
        lock(&values).set(field("on"), &[0, 1]);
        lock(&values).set(field("steps"), &[1, 2]);
        lock(&values).set(field("skin"), &[9; 40]);
        let inputs = Arc::new(all);
        let published = published(me, &t, &inputs);
        let mut s = Shown { values, published, tables: Arc::new(t), idle: Idle::default(), inputs, made: None };
        let input = |first, words: &[u32]| OwnInput { shader: v, first, words: words.into() };
        let inputs = vec![input(2, &[3f32.to_bits(), 4f32.to_bits()]), input(0, &[0, 1])];
        let look = OwnLook { inputs, ..OwnLook::default() };
        assert_eq!(*s.made().looks, OwnLooks::from([(ObjectId::from_u128(1), look)]));
    }

    /// What this player set is drawn and heard, over what they last published, over the shared value; another player's
    /// published value never is; and a value left from when its field was per-player is ignored.
    #[test]
    fn the_player_s_own_values_are_drawn_over_their_published_ones() {
        let (me, them) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (color, range, bright) = (at::<Light>(1, "color"), at::<Light>(1, "range"), at::<Light>(1, "intensity"));
        let (base, rough, gain) = (at::<Standard>(2, "color"), at::<Standard>(2, "roughness"), at::<Sound>(3, "gain"));
        let mut t = Tables::default();
        for (f, mode) in [
            (color, Mode::Decoupled),
            (range, Mode::Decoupled),
            (base, Mode::Desynchronized),
            (bright, Mode::Decoupled),
            (gain, Mode::Desynchronized),
        ] {
            let key = ModeKey { component: f.component, field: f.field, object: Some(f.object) };
            t.modes.insert(key, ModeRow { mode, selector: Selector::Latest });
        }
        for (f, member, v) in [
            (color, me, vec![0.1, 0.2, 0.3]),
            (range, me, vec![4.0]),
            (range, them, vec![9.0]),
            (bright, them, vec![7.0]),
        ] {
            let key = FeedKey { object: f.object, component: f.component, field: f.field, member };
            t.feed.insert(key, FeedValue { value: bytes(&v), frame: pe_seams::Frame(1), index: 0 });
        }
        let values = SharedValues::default();
        for (f, v) in
            [(color, vec![1.0, 0.0, 0.0]), (base, vec![0.0, 1.0, 0.0, 1.0]), (rough, vec![0.9]), (gain, vec![0.0])]
        {
            lock(&values).set(f, &bytes(&v));
        }
        let (idle, inputs) = (Idle::default(), Arc::new(Inputs::new()));
        let mut s =
            Shown { values, published: published(me, &t, &inputs), tables: Arc::new(t), idle, inputs, made: None };
        let Made { looks, sounds } = s.made();
        let light = OwnLook { light_color: Some([1.0, 0.0, 0.0]), light_range: Some(4.0), ..OwnLook::default() };
        let look = OwnLook { base_color: Some([0.0, 1.0, 0.0, 1.0]), ..OwnLook::default() };
        assert_eq!(*looks, OwnLooks::from([(ObjectId::from_u128(1), light), (ObjectId::from_u128(2), look)]));
        let generator = pe_seams::SoundGenerator::DawnV8 { layers: [1.0; 3] };
        let shared = pe_seams::Sound { generator, spatial: false, seed: 5, gain: 1.0, radius: 3.0 };
        let muted = OwnSound { gain: Some(0.0), ..OwnSound::default() };
        assert_eq!(*sounds, OwnSounds::from([(ObjectId::from_u128(3), muted)]));
        assert_eq!(muted.of(shared.clone()), pe_seams::Sound { gain: 0.0, ..shared });
        // The same value again changes nothing, so nothing is walked; another is seen at the next frame.
        lock(&s.values).set(gain, &bytes(&[0.0]));
        assert!(Arc::ptr_eq(&s.made().looks, &looks) && Arc::ptr_eq(&s.made().sounds, &sounds));
        lock(&s.values).set(gain, &bytes(&[2.0]));
        assert_eq!(s.made().sounds[&ObjectId::from_u128(3)].gain, Some(2.0));
    }
}
