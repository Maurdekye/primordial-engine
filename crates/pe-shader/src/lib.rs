//! Players' own shaders (@ticket:primordial-engine/custom-shader-materials-players-write-a-shader-a): an author's text read,
//! checked, and written out again for the renderer. Display only: nothing here reaches the simulation.
//!
//! - **What an author writes** is WGSL: a `struct Inputs` with its `const DEFAULTS`, images as `var name: texture_2d<f32>;`,
//!   `fn surface(p: Pixel) -> Surface`, and if they like `fn moved(v: Vertex) -> vec3<f32>` and
//!   `fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32>`. What they can use besides is in helpers.wgsl.
//! - **Marks** are at the start of a comment on an input: `/// [color] Of the deep parts.`, `/// [0, 5] Metres a second.`,
//!   `/// [normal]` or `/// [data]` for an image. A comment that starts with `//!` is the shader's own.
//! - **What comes out** ([`Finished`]) is the list of inputs for the commit, and the same shader as naga writes it: the
//!   images bound, every loop paying for its turns (budget.rs), and every name made anew. What the renderer calls is
//!   `u_surface` and its kin ([`CALLED`]); all else of the author's and the helpers' has a number of its own, `u_f3_wave`,
//!   so nothing they name can be one of those or one of the renderer's.
//!
//! **[`finish`] belongs in a program of its own with a limit on its memory and one on its time, never in the game's.** naga
//! works out constants while it reads, before anything here can look at them, and running out of memory ends the program.
//! Two texts that are known to get there: `const X = -array<f32, 4294967295>();` takes 16 GB, and with
//! `const A1 = array(A0, A0);` and so on to `A28`, `const B = -A28;` works out 2^28 numbers one by one. That program is
//! `pe-shader-read` ([`apart`]), and tests/apart.rs has it read both. What it hands to the game, [`Finished::text`], is at most 1 MiB.

#[cfg(any(test, feature = "host"))]
mod answer;
pub mod apart;
mod budget;
mod depth;
mod scan;

use std::collections::BTreeMap;

use naga::valid::{Capabilities, ValidationFlags, Validator};
use naga::{
    AddressSpace, ArraySize, Expression, Function, GlobalVariable, Handle, ImageClass, ImageDimension, Literal, Module,
    ResourceBinding, ScalarKind, Span, Type, TypeInner,
};
use pe_world::shader::{ImageShape, ImageUse, Input, Inputs, MAX_ABOUT, What};

pub use crate::scan::tangled;
use crate::scan::{Scanned, fault_at, scan, without_bodies};

const HELPERS: &str = include_str!("helpers.wgsl");
/// The version of the helpers above.
pub const HELPERS_VERSION: u32 = 1;

const GUIDE: &str = include_str!("guide.md");
/// Where the part of the helpers begins that isn't the authors'.
const ENGINES_SIDE: &str = "// The engine's side.";

/// How a shader is written, for whoever has only this text to go by (an agent): the rules, an example, and what a text can
/// use, as this build has them.
pub fn guide() -> String {
    let theirs = HELPERS.split_once(ENGINES_SIDE).map_or(HELPERS, |(theirs, _)| theirs);
    format!(
        "{GUIDE}
```wgsl
{}
```
",
        theirs.trim_end()
    )
}

/// How deep a text may be nested, expressions and blocks each.
const MOST_DEEP: u32 = 64;
/// How deep a call may lead.
const MOST_CALLS: u32 = 16;
/// The most the text may cost when it is run through once, in budget.rs's prices [I, to be measured].
pub const MOST_ONCE: u32 = 20_000;
/// The most `moved` may cost for a corner, and `light` for a lamp [I]. A mesh has as many corners as it has, however small
/// it looks; and of what a see-through surface may spend, two lamps can be answered at least.
pub const MOST_MOVED: u32 = 5_000;
pub const MOST_LAMP: u32 = 5_000;
/// The most memory a pixel's variables take, bytes [I]: the inputs, those outside of functions, and those of functions that
/// are in each other. A card sets it aside for tens of thousands of pixels at once.
const MOST_MEMORY: u32 = 4 << 10;
/// The longest finished text, bytes: the game reads it again.
const MOST_WRITTEN: usize = 1 << 20;
/// The most all constants take together, bytes, and how many expressions naga may make of them, all uses together: it copies
/// a constant for each.
const MOST_CONSTANTS: u32 = 16 << 10;
const MOST_COPIED: u32 = 1 << 20;
/// The most numbers one input has, for now: more belong in a buffer that isn't read whole for every pixel.
const MOST_NUMBERS: usize = 64;
/// The bind group of a material. In it are the renderer's own rows, those of the inputs, the images, and the four samplers.
pub const GROUP: u32 = 2;
pub const ROWS: u32 = 1;
pub const FIRST_IMAGE: u32 = 2;
/// The stack for naga, which follows the text's nesting by calling itself.
const STACK: usize = 256 << 20;

/// What the renderer calls, which are the only ones with a name it can know: functions, types and variables.
const CALLED: [&[&str]; 3] =
    [&["surface", "moved", "light", "pe_load"], &["Pixel", "Surface", "Vertex", "Lamp"], &["pe_left"]];

/// Why a text can't be used: where in it, from 1, and what to change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    pub line: u32,
    pub column: u32,
    pub what: String,
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.what)
    }
}

/// A shader that passed. **Every machine makes its own from the author's text;** one from another player is never taken,
/// since nothing in it shows whether its loops pay.
#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    /// The author's comment on it.
    pub about: String,
    /// Its inputs in the author's order, then its images.
    pub inputs: Vec<Input>,
    /// How many 32-bit words a material's row has: each number of the inputs is one, in their order. `u_pe_load(first)`
    /// reads the row that starts at that word.
    pub words: u32,
    pub images: u32,
    /// What running it through once costs, each loop taking one turn.
    pub price: u32,
    /// Whether it has a `moved` of its own.
    pub moves: bool,
    /// The price of its own `light` for one lamp, if it has one.
    pub light: Option<u32>,
    /// What goes with the renderer's own text: `u_surface` and its kin.
    pub text: String,
}

/// Reads and checks an author's text. Only for a program with limits on its memory and its time: see the top.
pub fn finish(text: &str) -> Result<Finished, Fault> {
    let own = text.to_string();
    let run = move || Reading::new(&own)?.finish();
    let started = std::thread::Builder::new().name("shader text".into()).stack_size(STACK).spawn(run);
    let nowhere = |what: &str| Err(Fault { line: 1, column: 1, what: what.into() });
    match started.map(|t| t.join()) {
        Ok(Ok(done)) => done,
        Ok(Err(_)) => nowhere("the shader's compiler failed on it"),
        Err(e) => nowhere(&format!("there is no memory to read it with ({e})")),
    }
}

/// A leaf of `Inputs`: so many numbers of one kind.
struct Leaf {
    name: String,
    kind: ScalarKind,
    count: usize,
    /// The comment on it, or on the member it is within.
    comment: String,
    span: Span,
}

struct Reading<'a> {
    text: &'a str,
    scanned: Scanned<'a>,
    module: Module,
    /// The struct of inputs, if there is one.
    inputs: Option<Handle<Type>>,
}

impl<'a> Reading<'a> {
    fn new(text: &'a str) -> Result<Reading<'a>, Fault> {
        let scanned = scan(text)?;
        let has_inputs = scanned.inputs;
        // First without what is in the functions: there a constant is copied for each use, however large it is.
        let outline = format!("{}\n{HELPERS}", without_bodies(text, &scanned.bodies));
        check_constants(&parse(&outline, text)?, text, &scanned)?;
        // The author's text first: its lines are its own then. WGSL doesn't mind the order.
        let mut whole = format!("{text}\n{HELPERS}");
        if has_inputs {
            whole.push_str("var<private> inputs: Inputs;\n");
        }
        let mut r = Reading { text, scanned, module: parse(&whole, text)?, inputs: None };
        if has_inputs {
            r.inputs = r.author_type("Inputs");
        }
        // The function that reads a row names the author's types, so it can only be written now.
        whole.push_str(&r.loader()?);
        r.module = parse(&whole, text)?;
        r.inputs = r.inputs.and_then(|_| r.author_type("Inputs"));
        Ok(r)
    }

    /// `what` is wrong at `span`.
    fn fault(&self, span: Span, what: &str) -> Fault {
        span_fault(self.text, span, what)
    }

    /// Whether something stands in the author's own text.
    fn own(&self, span: Span) -> bool {
        span.to_range().is_some_and(|r| r.end <= self.text.len())
    }

    fn author_type(&self, name: &str) -> Option<Handle<Type>> {
        let found = |(h, t): &(Handle<Type>, &Type)| {
            t.name.as_deref() == Some(name) && self.own(self.module.types.get_span(*h))
        };
        self.module.types.iter().find(found).map(|(h, _)| h)
    }

    fn finish(mut self) -> Result<Finished, Fault> {
        self.check_outside()?;
        let images = self.bind_images()?;
        let info = self.validate("the text isn't valid")?;
        self.check_functions()?;
        self.check_memory(&info)?;
        let moves = self.has_function("moved", &["Vertex"], "vec3<f32>")?;
        let lights = self.has_function("light", &["Pixel", "Surface", "Lamp"], "vec3<f32>")?;
        if !self.has_function("surface", &["Pixel"], "Surface")? {
            let what = "there is no `fn surface(p: Pixel) -> Surface`, which says what the material looks like";
            return Err(fault_at(self.text, 0, what));
        }
        self.check_neighbours()?;
        let (mut inputs, words) = self.inputs()?;
        inputs.extend(images.iter().cloned());
        let about = cut(&self.module.doc_comments.as_ref().map(|d| plain(&d.module)).unwrap_or_default());
        // What a commit wouldn't take, such as a name with other letters than ASCII's, is said here already.
        Inputs::new("Shader", &about, inputs.clone()).map_err(|e| {
            fault_at(self.text, self.text.find(&e.input).unwrap_or(0), &format!("`{}`: {}", e.input, e.why))
        })?;
        self.leave_out_unused();
        let (price, light) = self.charge(&info)?;
        self.rename();
        let info = self.validate("the changed text isn't valid")?;
        let text = naga::back::wgsl::write_string(&self.module, &info, naga::back::wgsl::WriterFlags::empty())
            .map_err(|e| fault_at(self.text, 0, &format!("it can't be written out ({e})")))?;
        if text.len() > MOST_WRITTEN {
            return Err(fault_at(self.text, 0, "it is too long once it is written out: more than 1 MiB"));
        }
        if let Some(name) = misnamed(&text, moves, lights) {
            return Err(fault_at(self.text, 0, &format!("it can't be written out: something else is called `{name}`")));
        }
        let images = images.len() as u32;
        let light = light.filter(|_| lights);
        Ok(Finished { about, inputs, words, images, price, moves, light, text })
    }

    fn validate(&self, what: &str) -> Result<naga::valid::ModuleInfo, Fault> {
        let checked = Validator::new(ValidationFlags::all(), Capabilities::empty()).validate(&self.module);
        checked.map_err(|e| {
            let mut why = format!("{what}: {}", e.as_inner());
            let mut cause = std::error::Error::source(e.as_inner());
            while let Some(c) = cause {
                why.push_str(&format!(": {c}"));
                cause = c.source();
            }
            // The last is the innermost: the expression, where the first is the whole function.
            self.fault(e.spans().last().map_or(Span::UNDEFINED, |(span, _)| *span), &why)
        })
    }

    /// What stands outside of functions: images, constants and private variables, and nothing else.
    fn check_outside(&self) -> Result<(), Fault> {
        let m = &self.module;
        if let Some(e) = m.entry_points.first() {
            let what = format!("`{}` is an entry point: write `fn surface`, and the engine calls it", e.name);
            return Err(fault_at(self.text, self.text.find(&e.name).unwrap_or(0), &what));
        }
        if let Some((h, _)) = m.overrides.iter().next() {
            return Err(self.fault(m.overrides.get_span(h), "`override` can't be used: make it an input"));
        }
        let mut memory = 0u32;
        for (h, v) in m.global_variables.iter() {
            let span = m.global_variables.get_span(h);
            let own = self.own(span);
            if v.space == AddressSpace::Private {
                memory = memory.saturating_add(size_of(m, &m.types[v.ty].inner));
                if memory > MOST_MEMORY {
                    let (span, what) = match own {
                        true => {
                            (span, "the inputs and the variables outside of functions take more than 4 KiB together")
                        }
                        false => (m.types.get_span(v.ty), "the inputs take more than 4 KiB together"),
                    };
                    return Err(self.fault(span, what));
                }
            }
            if !own {
                continue;
            }
            if v.binding.is_some() {
                return Err(self.fault(span, "the engine gives images their places: leave out `@group` and `@binding`"));
            }
            match v.space {
                AddressSpace::Handle | AddressSpace::Private => {}
                _ => {
                    let what = "a material's shader has no buffers of its own: put the values into `struct Inputs`";
                    return Err(self.fault(span, what));
                }
            }
        }
        match depth::deepest(m, MOST_DEEP) {
            Some(span) => Err(self.fault(span, "this is nested too deep: give parts of it a name with `let`")),
            None => Ok(()),
        }
    }

    /// Finds the images and gives everything that needs a place one: the row of inputs, the images, the samplers.
    fn bind_images(&mut self) -> Result<Vec<Input>, Fault> {
        let m = &self.module;
        let (mut images, mut places, mut samplers) = (Vec::new(), Vec::new(), Vec::new());
        for (h, v) in m.global_variables.iter().filter(|(_, v)| v.space == AddressSpace::Handle) {
            let span = m.global_variables.get_span(h);
            let flat = "images are `texture_2d<f32>`";
            match m.types[v.ty].inner {
                TypeInner::Image {
                    dim,
                    arrayed,
                    class: ImageClass::Sampled { kind: ScalarKind::Float, multi: false },
                } => {
                    let shape = match (dim, arrayed) {
                        (ImageDimension::D2, false) => ImageShape::Flat,
                        (ImageDimension::D2, true) => ImageShape::Layers,
                        (ImageDimension::Cube, false) => ImageShape::Cube,
                        (ImageDimension::D3, _) => ImageShape::Solid,
                        _ => return Err(self.fault(span, flat)),
                    };
                    let comment = m.doc_comments.as_ref().and_then(|d| d.global_variables.get(&h));
                    let (marks, about) = marked(&comment.map(|c| plain(c)).unwrap_or_default());
                    let read = match marks.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                        [] | ["color"] => ImageUse::Color,
                        ["normal"] => ImageUse::Normal,
                        ["data"] => ImageUse::Data,
                        _ => return Err(self.fault(span, "an image's mark is [color], [normal] or [data]")),
                    };
                    let name = v.name.clone().unwrap_or_default();
                    images.push(Input { name, what: What::Image { read, shape }, about: cut(&about) });
                    places.push(h);
                }
                TypeInner::Sampler { .. } if !self.own(span) => samplers.push(h),
                TypeInner::Sampler { .. } => {
                    let what = "use one of the engine's: smooth_repeat, smooth_clamp, sharp_repeat or sharp_clamp";
                    return Err(self.fault(span, what));
                }
                _ => return Err(self.fault(span, flat)),
            }
        }
        places.extend(samplers);
        for (h, binding) in places.into_iter().zip(FIRST_IMAGE..) {
            self.module.global_variables.get_mut(h).binding = Some(ResourceBinding { group: GROUP, binding });
        }
        Ok(images)
    }

    /// Each function by itself, and how deep they call each other.
    fn check_functions(&self) -> Result<(), Fault> {
        let m = &self.module;
        let mut calls: Vec<u32> = Vec::new();
        for (h, f) in m.functions.iter() {
            if let Some((span, what)) = budget::unusable(f) {
                return Err(self.fault(span, what));
            }
            // The first look refuses these names, but what counts is the program that naga made of the text.
            if self.own(m.functions.get_span(h))
                && let Some(span) = self.engine_s(f)
            {
                return Err(self.fault(span, "names that start with pe_ are the engine's"));
            }
            // A function only calls ones before it in the list: naga has checked that.
            let within = budget::called(f).into_iter().map(|c| calls[c.index()] + 1).max().unwrap_or(0);
            if within > MOST_CALLS {
                return Err(self.fault(m.functions.get_span(h), "functions call each other more than 16 deep here"));
            }
            calls.push(within);
        }
        Ok(())
    }

    /// How much a pixel has to remember at once: the variables, and the values that are still to be used.
    fn check_memory(&self, info: &naga::valid::ModuleInfo) -> Result<(), Fault> {
        let m = &self.module;
        let outside = m.global_variables.iter().filter(|(_, v)| v.space == AddressSpace::Private);
        let outside = outside.map(|(_, v)| size_of(m, &m.types[v.ty].inner)).fold(0, u32::saturating_add);
        // Of each function with those it calls, of which only one at a time is at work.
        let mut held: Vec<u32> = Vec::new();
        for (h, f) in m.functions.iter() {
            let variables = f.local_variables.iter().map(|(_, v)| size_of(m, &m.types[v.ty].inner));
            let bytes = f.expressions.iter().map(|(e, _)| size_of(m, info[h][e].ty.inner_with(&m.types)));
            let values = budget::kept(f, bytes.collect());
            let within = budget::called(f).into_iter().map(|c| held[c.index()]).max().unwrap_or(0);
            let all = variables.chain([values]).fold(within, u32::saturating_add);
            let span = m.functions.get_span(h);
            if self.own(span) && all.saturating_add(outside) > MOST_MEMORY {
                let what = "the variables and values here take more than 4 KiB, with those of the functions it calls, \
                            those outside of functions and the inputs";
                return Err(self.fault(span, what));
            }
            held.push(all);
        }
        Ok(())
    }

    /// Where `f` uses something of the engine's own: what is left of the budget, or the rows of inputs.
    fn engine_s(&self, f: &Function) -> Option<Span> {
        let m = &self.module;
        let is = |name: &Option<String>| name.as_ref().is_some_and(|n| n.starts_with("pe_"));
        let variable = |e: &Expression| matches!(e, Expression::GlobalVariable(v) if is(&m.global_variables[*v].name));
        let used = f.expressions.iter().find(|(_, e)| variable(e)).map(|(h, _)| f.expressions.get_span(h));
        let called = budget::called(f).into_iter().any(|c| is(&m.functions[c].name));
        used.or(called.then_some(Span::UNDEFINED))
    }

    /// Whether the author has a function of this name; a fault if it takes or gives something else.
    fn has_function(&self, name: &str, takes: &[&str], gives: &str) -> Result<bool, Fault> {
        let m = &self.module;
        let found = m.functions.iter().find(|(_, f)| f.name.as_deref() == Some(name));
        let Some((h, f)) = found else { return Ok(false) };
        let vec3 = TypeInner::Vector { size: naga::VectorSize::Tri, scalar: naga::Scalar::F32 };
        let is = |ty: Handle<Type>, want: &str| {
            let t = &m.types[ty];
            t.name.as_deref() == Some(want) || want == "vec3<f32>" && t.inner == vec3
        };
        let right = f.arguments.len() == takes.len()
            && f.arguments.iter().zip(takes).all(|(a, want)| is(a.ty, want))
            && f.result.as_ref().is_some_and(|r| is(r.ty, gives));
        if right {
            return Ok(true);
        }
        Err(self.fault(m.functions.get_span(h), &format!("`{name}` has to be `fn({}) -> {gives}`", takes.join(", "))))
    }

    /// A plain image read and a derivative only work where neighbouring pixels all come by: not in a loop, and not where
    /// there are no pixels yet.
    fn check_neighbours(&self) -> Result<(), Fault> {
        let mut any = Vec::new();
        for (_, f) in self.module.functions.iter() {
            let (found, looped) = budget::neighbours(f, &any);
            if let Some(span) = looped {
                let what = "a plain image read or a derivative has no meaning in a loop: use textureSampleGrad or \
                            textureSampleLevel, or work it out before the loop";
                return Err(self.fault(span, what));
            }
            if let Some(span) = found.filter(|_| f.name.as_deref() == Some("moved")) {
                let what = "`moved` works on corners, not on pixels: use textureSampleLevel";
                return Err(self.fault(span, what));
            }
            if let Some(span) = found.filter(|_| f.name.as_deref() == Some("light")) {
                let what = "`light` is called for one lamp after another, so a plain image read or a derivative has no \
                            meaning in it: use textureSampleLevel, or read the image in `surface`";
                return Err(self.fault(span, what));
            }
            any.push(found);
        }
        Ok(())
    }

    /// The numbers of `Inputs`, in order.
    fn leaves(&self) -> Result<Vec<Leaf>, Fault> {
        let mut out = Vec::new();
        if let Some(h) = self.inputs {
            self.leaves_of(h, "", "", self.module.types.get_span(h), &mut out)?;
        }
        Ok(out)
    }

    fn leaves_of(
        &self,
        ty: Handle<Type>,
        name: &str,
        comment: &str,
        at: Span,
        out: &mut Vec<Leaf>,
    ) -> Result<(), Fault> {
        let m = &self.module;
        if let TypeInner::Struct { members, .. } = &m.types[ty].inner {
            for member in members {
                let own = member.name.as_deref().unwrap_or_default();
                let full = if name.is_empty() { own.to_string() } else { format!("{name}.{own}") };
                let docs = self.scanned.comments.get(&(m.types[ty].name.as_deref().unwrap_or_default(), own));
                let comment = docs.map_or_else(|| comment.to_string(), |c| plain(c));
                self.leaves_of(member.ty, &full, &comment, at, out)?;
            }
            return Ok(());
        }
        let Some((kind, count)) = numbers(m, ty) else {
            let what = format!("`{name}` can't be an input: 32-bit numbers, bool, vectors, matrices and arrays can");
            return Err(self.fault(at, &what));
        };
        if count > MOST_NUMBERS {
            let what = format!("`{name}` has {count} numbers: at most {MOST_NUMBERS} for now");
            return Err(self.fault(at, &what));
        }
        out.push(Leaf { name: name.into(), kind, count, comment: comment.into(), span: at });
        Ok(())
    }

    /// The inputs with their defaults, and how many numbers they have together.
    fn inputs(&self) -> Result<(Vec<Input>, u32), Fault> {
        let m = &self.module;
        let leaves = self.leaves()?;
        let defaults = m.constants.iter().find(|(_, c)| c.name.as_deref() == Some("DEFAULTS"));
        let values = match (self.inputs, defaults) {
            (None, _) => Vec::new(),
            (Some(ty), Some((h, c))) if c.ty == ty => {
                let what = "`DEFAULTS` has to be written out in numbers";
                self.values(c.init, 0).ok_or_else(|| self.fault(m.constants.get_span(h), what))?
            }
            (Some(ty), _) => {
                let what = "there is no `const DEFAULTS = Inputs(...)` beside `Inputs`";
                return Err(self.fault(m.types.get_span(ty), what));
            }
        };
        let words: usize = leaves.iter().map(|l| l.count).sum();
        if words != values.len() {
            return Err(fault_at(self.text, 0, "`DEFAULTS` doesn't have a value for every input"));
        }
        let mut rest = values.as_slice();
        let inputs = leaves.iter().map(|l| {
            let (own, after) = rest.split_at(l.count);
            rest = after;
            self.input(l, own)
        });
        Ok((inputs.collect::<Result<_, _>>()?, words as u32))
    }

    fn input(&self, l: &Leaf, values: &[Literal]) -> Result<Input, Fault> {
        let wrong = |what: &str| self.fault(l.span, &format!("`{}` {what}", l.name));
        let (marks, about) = marked(&l.comment);
        let (mut color, mut range) = (false, None);
        for mark in &marks {
            match mark.split(',').map(str::trim).collect::<Vec<_>>().as_slice() {
                ["color"] => color = true,
                [a, b] => range = Some([a.to_string(), b.to_string()]),
                _ => return Err(wrong(&format!("has the mark [{mark}]: it can be [color] or a range such as [0, 5]"))),
            }
        }
        if color && (l.kind != ScalarKind::Float || !(3..=4).contains(&l.count)) {
            return Err(wrong("is marked as a colour, which has 3 or 4 f32"));
        }
        /// The ends of a range as this kind of number.
        fn ends<T: std::str::FromStr>(range: &Option<[String; 2]>) -> Result<Option<[T; 2]>, ()> {
            let Some([a, b]) = range else { return Ok(None) };
            Ok(Some([a.parse().map_err(drop)?, b.parse().map_err(drop)?]))
        }
        let not = |()| wrong("has a range that isn't two numbers of its kind");
        let what = match l.kind {
            ScalarKind::Float => {
                let default = values.iter().map(|v| if let Literal::F32(x) = v { *x } else { 0.0 }).collect();
                What::F32 { default, color, range: ends(&range).map_err(not)? }
            }
            ScalarKind::Sint => {
                let default = values.iter().map(|v| if let Literal::I32(x) = v { *x } else { 0 }).collect();
                What::I32 { default, range: ends(&range).map_err(not)? }
            }
            ScalarKind::Uint => {
                let default = values.iter().map(|v| if let Literal::U32(x) = v { *x } else { 0 }).collect();
                What::U32 { default, range: ends(&range).map_err(not)? }
            }
            _ if range.is_some() => return Err(wrong("is a yes or no, which has no range")),
            _ => What::Bool { default: values.iter().map(|v| *v == Literal::Bool(true)).collect() },
        };
        Ok(Input { name: l.name.clone(), what, about: cut(&about) })
    }

    /// The numbers a constant expression stands for, or `None` if it isn't worked out.
    fn values(&self, e: Handle<Expression>, deep: u32) -> Option<Vec<Literal>> {
        let m = &self.module;
        // Constants name each other; the depth limit holds within one of them only.
        if deep > 4 * MOST_DEEP {
            return None;
        }
        Some(match &m.global_expressions[e] {
            Expression::Literal(l) => vec![*l],
            Expression::Constant(c) => self.values(m.constants[*c].init, deep + 1)?,
            Expression::ZeroValue(ty) => self.zeros(*ty)?,
            Expression::Compose { components, .. } => {
                let parts = components.iter().map(|c| self.values(*c, deep + 1)).collect::<Option<Vec<_>>>()?;
                parts.concat()
            }
            Expression::Splat { size, value } => self.values(*value, deep + 1)?.repeat(*size as usize),
            _ => return None,
        })
    }

    fn zeros(&self, ty: Handle<Type>) -> Option<Vec<Literal>> {
        if let TypeInner::Struct { members, .. } = &self.module.types[ty].inner {
            let parts = members.iter().map(|m| self.zeros(m.ty)).collect::<Option<Vec<_>>>()?;
            return Some(parts.concat());
        }
        let (kind, count) = numbers(&self.module, ty).filter(|(_, n)| *n <= MOST_NUMBERS)?;
        let zero = match kind {
            ScalarKind::Float => Literal::F32(0.0),
            ScalarKind::Sint => Literal::I32(0),
            ScalarKind::Uint => Literal::U32(0),
            _ => Literal::Bool(false),
        };
        Some(vec![zero; count])
    }

    /// The text of the function that reads a material's row into `inputs`.
    fn loader(&self) -> Result<String, Fault> {
        let Some(ty) = self.inputs else { return Ok("fn pe_load(first: u32) {}\n".into()) };
        // First, so a type that can't be an input is refused before it is written out.
        self.leaves()?;
        let read = self.read_of(ty, &mut 0);
        let rows = format!("@group({GROUP}) @binding({ROWS}) var<storage, read> pe_rows: array<u32>;\n");
        Ok(format!("{rows}fn pe_load(first: u32) {{\n    inputs = {read};\n}}\n"))
    }

    /// An expression that reads a value of type `ty` from the row, `words` in.
    fn read_of(&self, ty: Handle<Type>, words: &mut u32) -> String {
        let m = &self.module;
        let many = |n: u32, of: Handle<Type>, words: &mut u32| {
            (0..n).map(|_| self.read_of(of, words)).collect::<Vec<_>>().join(", ")
        };
        match &m.types[ty].inner {
            TypeInner::Scalar(s) => one(s.kind, words),
            TypeInner::Vector { size, scalar } => {
                let parts: Vec<String> = (0..*size as u32).map(|_| one(scalar.kind, words)).collect();
                format!("vec{}<{}>({})", *size as u32, scalar_name(scalar.kind), parts.join(", "))
            }
            TypeInner::Matrix { columns, rows, scalar } => {
                let (c, r) = (*columns as u32, *rows as u32);
                let parts: Vec<String> = (0..c * r).map(|_| one(scalar.kind, words)).collect();
                format!("mat{c}x{r}<f32>({})", parts.join(", "))
            }
            TypeInner::Array { base, size: ArraySize::Constant(n), .. } => {
                format!("array({})", many(n.get(), *base, words))
            }
            TypeInner::Struct { members, .. } => {
                let parts: Vec<String> = members.iter().map(|x| self.read_of(x.ty, words)).collect();
                format!("{}({})", m.types[ty].name.as_deref().unwrap_or_default(), parts.join(", "))
            }
            _ => String::new(),
        }
    }

    /// Empties every function that nothing the renderer calls leads to. What is left is in some price, so the finished text
    /// can't be much longer than what it may cost.
    fn leave_out_unused(&mut self) {
        let functions = &mut self.module.functions;
        let mut used = vec![false; functions.len()];
        // A function only calls ones before it.
        for (h, f) in functions.iter().rev() {
            used[h.index()] |= f.name.as_deref().is_some_and(|n| CALLED[0].contains(&n));
            if used[h.index()] {
                budget::called(f).into_iter().for_each(|c| used[c.index()] = true);
            }
        }
        for (h, f) in functions.iter_mut().filter(|(h, _)| !used[h.index()]) {
            *f = Function { name: Some(h.index().to_string()), ..Default::default() };
        }
    }

    /// Puts the budget into every loop, and returns what running the text through once costs, and `light` for a lamp.
    fn charge(&mut self, info: &naga::valid::ModuleInfo) -> Result<(u32, Option<u32>), Fault> {
        let m = &self.module;
        let sizes = |(h, f): (Handle<Function>, &Function)| {
            let size = |e: Handle<Expression>| size_of(m, info[h][e].ty.inner_with(&m.types)) / 4;
            let own = f.local_variables.iter().map(|(_, v)| size_of(m, &m.types[v.ty].inner) / 16);
            let whole = |e: Handle<Expression>| {
                let scalar = info[h][e].ty.inner_with(&m.types).scalar();
                scalar.is_some_and(|s| matches!(s.kind, ScalarKind::Sint | ScalarKind::Uint))
            };
            budget::Sizes {
                numbers: f.expressions.iter().map(|(e, _)| size(e)).collect(),
                whole: f.expressions.iter().map(|(e, _)| whole(e)).collect(),
                own: own.fold(0, u32::saturating_add),
            }
        };
        let sizes: Vec<budget::Sizes> = m.functions.iter().map(sizes).collect();
        let named = |(_, v): &(Handle<GlobalVariable>, &GlobalVariable)| v.name.as_deref() == Some("pe_left");
        let (left, _) = self.module.global_variables.iter().find(named).expect("in helpers.wgsl");
        let mut prices: Vec<u32> = Vec::new();
        let mut of = BTreeMap::new();
        for ((_, f), sizes) in self.module.functions.iter_mut().zip(&sizes) {
            let price = budget::charge(f, left, &prices, sizes);
            prices.push(price);
            of.insert(f.name.clone().unwrap_or_default(), price);
        }
        let dear = self.module.functions.iter().zip(&prices).find(|(_, price)| **price > MOST_ONCE);
        if let Some(((h, _), price)) = dear {
            let what = format!(
                "it costs {price} with what it calls and may cost {MOST_ONCE}: use fewer image reads or simpler noise"
            );
            return Err(self.fault(self.module.functions.get_span(h), &what));
        }
        let price = CALLED[0].iter().filter_map(|n| of.get(*n)).max().copied().unwrap_or(0);
        for (name, most, each) in [("moved", MOST_MOVED, "a corner"), ("light", MOST_LAMP, "a lamp")] {
            let Some(price) = of.get(name).filter(|p| **p > most) else { continue };
            let what = format!("`{name}` costs {price} for {each} and may cost {most}: do less in it");
            let at = self.text.find(&format!("fn {name}")).unwrap_or(0);
            return Err(fault_at(self.text, at, &what));
        }
        Ok((price, of.get("light").copied()))
    }

    /// Names everything anew, inside of functions too: naga takes some names for the same (`surface` and `surface_`), and
    /// whichever it writes first gets the name.
    fn rename(&mut self) {
        // The number comes before the name, so no end of a name makes two of them one.
        let new = |called: &[&str], sort: char, k: usize, name: &mut Option<String>| {
            if let Some(n) = name {
                *n = if called.contains(&n.as_str()) { format!("u_{n}") } else { format!("u_{sort}{k}_{n}") };
            }
        };
        let [functions, types, variables] = CALLED;
        let m = &mut self.module;
        // naga's own types, such as `modf`'s result, keep theirs.
        let named = |t: &Type| t.name.as_ref().is_some_and(|n| !n.starts_with("__"));
        let theirs: Vec<Handle<Type>> = m.types.iter().filter(|(_, t)| named(t)).map(|(h, _)| h).collect();
        for h in theirs {
            let mut t = m.types[h].clone();
            new(types, 't', h.index(), &mut t.name);
            m.types.replace(h, t);
        }
        m.constants.iter_mut().for_each(|(h, c)| new(&[], 'c', h.index(), &mut c.name));
        m.global_variables.iter_mut().for_each(|(h, v)| new(variables, 'g', h.index(), &mut v.name));
        for (h, f) in m.functions.iter_mut() {
            new(functions, 'f', h.index(), &mut f.name);
            f.arguments.iter_mut().enumerate().for_each(|(k, a)| new(&[], 'a', k, &mut a.name));
            f.local_variables.iter_mut().for_each(|(h, v)| new(&[], 'v', h.index(), &mut v.name));
            f.named_expressions.iter_mut().for_each(|(h, n)| *n = format!("u_l{}_{n}", h.index()));
        }
    }
}

/// One of the names the renderer calls that isn't once in the finished text, or that something else had before: naga puts a
/// number after the later one then.
fn misnamed(text: &str, moves: bool, lights: bool) -> Option<&'static str> {
    let is_there = |name: &str| (name != "moved" || moves) && (name != "light" || lights);
    let once = |start: &str, name: &str, end: char| {
        text.matches(&format!("{start} u_{name}{end}")).count() == 1 && !text.contains(&format!("{start} u_{name}_"))
    };
    let [functions, types, variables] = CALLED;
    let wrong = |start: &'static str, end: char| move |name: &&&str| is_there(name) && !once(start, name, end);
    // A type that the text doesn't use needn't be there.
    let mut types = types.iter().filter(|name| text.contains(&format!("struct u_{name}")));
    (functions.iter().find(wrong("fn", '(')))
        .or(types.find(wrong("struct", ' ')))
        .or(variables.iter().find(wrong("var<private>", ':')))
        .copied()
}

/// Whether the constants, without anything in a function, are small enough to go on.
fn check_constants(m: &Module, text: &str, scanned: &Scanned<'_>) -> Result<(), Fault> {
    let (mut bytes, mut copied) = (0u32, 0u32);
    let weights = depth::weights(&m.global_expressions);
    for (h, c) in m.constants.iter() {
        let span = m.constants.get_span(h);
        bytes = bytes.saturating_add(size_of(m, &m.types[c.ty].inner));
        if bytes > MOST_CONSTANTS {
            return Err(span_fault(text, span, "the constants take more than 16 KiB together: use an image"));
        }
        let uses = c.name.as_deref().and_then(|n| scanned.words.get(n)).copied().unwrap_or(0);
        copied = copied.saturating_add(uses.saturating_mul(weights[c.init.index()]));
        if copied > MOST_COPIED {
            let what = "the large constants are used too often: put this one into a `var` where it is used";
            return Err(span_fault(text, span, what));
        }
    }
    Ok(())
}

/// A type's bytes, or the most there are if it has more: naga's own `size` ends the program then.
fn size_of(m: &Module, inner: &TypeInner) -> u32 {
    inner.try_size(m.to_ctx()).unwrap_or(u32::MAX)
}

fn scalar_name(kind: ScalarKind) -> &'static str {
    match kind {
        ScalarKind::Float => "f32",
        ScalarKind::Sint => "i32",
        ScalarKind::Uint => "u32",
        _ => "bool",
    }
}

/// Reads one number of the row.
fn one(kind: ScalarKind, words: &mut u32) -> String {
    let word = format!("pe_rows[first + {words}u]");
    *words += 1;
    match kind {
        ScalarKind::Bool => format!("{word} != 0u"),
        ScalarKind::Uint => word,
        kind => format!("bitcast<{}>({word})", scalar_name(kind)),
    }
}

fn parse(whole: &str, text: &str) -> Result<Module, Fault> {
    let options = naga::front::wgsl::Options { parse_doc_comments: true, capabilities: Capabilities::empty() };
    naga::front::wgsl::Frontend::new_with_options(options).parse(whole).map_err(|e| {
        // Not every place it names is known, and some are in the helpers.
        let own = |s: &Span| s.to_range().is_some_and(|r| r.start < text.len());
        span_fault(text, e.labels().map(|(s, _)| s).find(own).unwrap_or_default(), e.message())
    })
}

fn span_fault(text: &str, span: Span, what: &str) -> Fault {
    // In the helpers, through something of the author's, where isn't known.
    fault_at(text, span.to_range().filter(|r| r.start < text.len()).map_or(0, |r| r.start), what)
}

/// The kind of number a type is made of and how many of them, if it can be an input and isn't a struct.
fn numbers(m: &Module, ty: Handle<Type>) -> Option<(ScalarKind, usize)> {
    let usable = |s: &naga::Scalar| match s.kind {
        ScalarKind::Float | ScalarKind::Sint | ScalarKind::Uint => s.width == 4,
        kind => kind == ScalarKind::Bool,
    };
    match &m.types[ty].inner {
        TypeInner::Scalar(s) => usable(s).then_some((s.kind, 1)),
        TypeInner::Vector { size, scalar } => usable(scalar).then_some((scalar.kind, *size as usize)),
        TypeInner::Matrix { columns, rows, scalar } => {
            usable(scalar).then_some((scalar.kind, *columns as usize * *rows as usize))
        }
        TypeInner::Array { base, size: ArraySize::Constant(n), .. } => {
            let (kind, count) = numbers(m, *base)?;
            Some((kind, count.checked_mul(n.get() as usize)?))
        }
        _ => None,
    }
}

/// A comment's words, without its signs.
fn plain(lines: &[String]) -> String {
    let words = |l: &String| {
        let l = l.trim();
        let long = l.strip_prefix("/**").or_else(|| l.strip_prefix("/*!"));
        long.map_or(l, |l| l.trim_end_matches("*/")).trim_start_matches(['/', '!']).trim().to_string()
    };
    lines.iter().map(words).collect::<Vec<_>>().join(" ").trim().to_string()
}

/// The marks at the start of a comment, `[color]` say, and the rest of it.
fn marked(comment: &str) -> (Vec<String>, String) {
    let (mut marks, mut rest) = (Vec::new(), comment.trim());
    while let Some((mark, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
        marks.push(mark.trim().to_string());
        rest = after.trim_start();
    }
    (marks, rest.to_string())
}

/// As much of a comment as a commit takes.
fn cut(about: &str) -> String {
    let mut end = about.len().min(MAX_ABOUT);
    while !about.is_char_boundary(end) {
        end -= 1;
    }
    about[..end].to_string()
}

#[cfg(test)]
mod tests;
