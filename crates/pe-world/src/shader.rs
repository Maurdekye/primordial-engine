//! A player's shader as the world has it (world-model.md 7.9c): its text, and the list of what it takes.
//!
//! The program that reads the author's text makes a list of [`Input`]s from it. [`Inputs::new`] checks the list as data and
//! lays it out as one component, so that every machine has the same fields and defaults, one that can't compile the shader
//! too. A [`Shader`] is that list and the text, in one block of bytes, which its commit carries and a save keeps, as a
//! script's source. Its hash is the shader's version. The component's id follows from the asset and that hash, so two
//! players can start from the same text ([`of_asset`]).
//!
//! [`Shader::read`] is **consensus code**, like [`crate::source::check_source`]: what it accepts decides which commits
//! apply. It says nothing about whether the text compiles, where machines may differ.

use pe_core::Hash;
use pe_core::commit::Hasher;
use pe_sim::{ColorSpace, ComponentDesc, ComponentId, FieldDesc, FieldKind, LinkType};

use crate::script::AssetId;

/// The most images one shader takes.
pub const MAX_IMAGES: usize = 48;
/// The most inputs, images included.
pub const MAX_INPUTS: usize = 1024;
/// The longest name of an input, and of a shader, in bytes.
pub const MAX_NAME: usize = 64;
/// The longest comment on an input, and on a shader, in bytes. The commit's writer cuts longer ones.
pub const MAX_ABOUT: usize = 200;

/// The block's first bytes, its format's version.
pub const SHADER_MAGIC: &[u8] = b"pe.shd.v0";

/// What an input holds. A vector, a matrix or an array is a number with a count.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// `count` numbers. With `color`, 3 or 4 of them are a linear colour. `range` is for whoever shows the field, and
    /// refuses no value.
    F32 {
        default: Vec<f32>,
        color: bool,
        range: Option<[f32; 2]>,
    },
    I32 {
        default: Vec<i32>,
        range: Option<[i32; 2]>,
    },
    U32 {
        default: Vec<u32>,
        range: Option<[u32; 2]>,
    },
    Bool {
        default: Vec<bool>,
    },
    /// An image, which has no default: empty is what the shader draws without one.
    Image {
        read: ImageUse,
        shape: ImageShape,
    },
}

/// How an image's numbers are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageUse {
    /// As colours: sRGB to linear.
    Color,
    /// As they are.
    Data,
    /// As a normal map.
    Normal,
}

/// What an image is. Only [`ImageShape::Flat`] is accepted: no file holds the others yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageShape {
    Flat,
    Layers,
    Cube,
    Solid,
}

/// One input, in the author's order.
#[derive(Clone, Debug, PartialEq)]
pub struct Input {
    /// Its name in the text; a struct's member is `wave.height`.
    pub name: String,
    pub what: What,
    /// The author's comment on it, for whoever shows the field; empty without one.
    pub about: String,
}

/// Why a list of inputs is refused, naming the input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadInput {
    pub input: String,
    pub why: String,
}

/// A checked list and its layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Inputs {
    /// The author's comment on the shader; empty without one.
    about: String,
    list: Vec<Input>,
    /// Under id 0: a commit gives it the id its source makes.
    desc: ComponentDesc,
}

/// Whether `name` is one a field may have: identifiers, joined by single dots.
fn is_name(name: &str) -> bool {
    let word = |w: &str| {
        w.starts_with(|c: char| c.is_ascii_alphabetic()) && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    name.len() <= MAX_NAME && name.split('.').all(word)
}

impl What {
    fn field(&self) -> (FieldKind, usize, Vec<u8>) {
        match self {
            What::F32 { default, .. } => {
                (FieldKind::F32, default.len(), default.iter().flat_map(|x| x.to_le_bytes()).collect())
            }
            What::I32 { default, .. } => {
                (FieldKind::I32, default.len(), default.iter().flat_map(|x| x.to_le_bytes()).collect())
            }
            What::U32 { default, .. } => {
                (FieldKind::U32, default.len(), default.iter().flat_map(|x| x.to_le_bytes()).collect())
            }
            What::Bool { default } => (FieldKind::Bool, default.len(), default.iter().map(|&x| u8::from(x)).collect()),
            What::Image { .. } => (FieldKind::BlobRef, 1, vec![0; FieldKind::BlobRef.size() as usize]),
        }
    }

    fn range_ok(&self) -> bool {
        match self {
            What::F32 { range: Some([a, b]), .. } => a.is_finite() && b.is_finite() && a < b,
            What::I32 { range: Some([a, b]), .. } => a < b,
            What::U32 { range: Some([a, b]), .. } => a < b,
            _ => true,
        }
    }
}

impl Inputs {
    /// Checks `list` and lays it out in its own order, with padding fields (`_1`, `_2`, ...) where the next needs them.
    /// `shader` is the shader's name, and its component's; `about` is the author's comment on it.
    pub fn new(shader: &str, about: &str, list: Vec<Input>) -> Result<Inputs, BadInput> {
        let bad = |input: &str, why: String| Err(BadInput { input: input.into(), why });
        if !is_name(shader) || shader.contains('.') {
            return bad(shader, "a shader's name is letters, digits and _, and starts with a letter".into());
        }
        let long = || format!("its comment is longer than {MAX_ABOUT} bytes");
        if about.len() > MAX_ABOUT {
            return bad(shader, long());
        }
        if list.len() > MAX_INPUTS {
            return bad(shader, format!("more than {MAX_INPUTS} inputs"));
        }
        if list.iter().filter(|i| matches!(i.what, What::Image { .. })).count() > MAX_IMAGES {
            return bad(shader, format!("more than {MAX_IMAGES} images"));
        }
        let mut names = std::collections::BTreeSet::new();
        let (mut fields, mut row, mut align, mut pads) = (Vec::new(), Vec::new(), 1, 0);
        let mut pad = |fields: &mut Vec<FieldDesc>, row: &mut Vec<u8>, to: usize| {
            let gap = row.len().next_multiple_of(to) - row.len();
            if gap > 0 {
                pads += 1;
                fields.push(FieldDesc::new(&format!("_{pads}"), FieldKind::U8, row.len(), gap as u32));
                row.resize(row.len() + gap, 0);
            }
        };
        for i in &list {
            if !is_name(&i.name) {
                return bad(
                    &i.name,
                    format!("a name is at most {MAX_NAME} letters, digits and _, and starts with a letter"),
                );
            }
            if !names.insert(&i.name[..]) {
                return bad(&i.name, "there are two of this name".into());
            }
            if i.about.len() > MAX_ABOUT {
                return bad(&i.name, long());
            }
            if let What::Image { shape, .. } = i.what
                && shape != ImageShape::Flat
            {
                return bad(&i.name, "only flat images can be used so far, not layered, cube or 3D ones".into());
            }
            if !i.what.range_ok() {
                return bad(&i.name, "its range isn't from a smaller number to a larger one".into());
            }
            let (kind, count, bytes) = i.what.field();
            if row.len() + bytes.len() > pe_sim::registry::MAX_ROW as usize {
                return bad(&i.name, "the inputs take more than 64 KiB".into());
            }
            pad(&mut fields, &mut row, kind.align() as usize);
            align = align.max(kind.align() as usize);
            let f = FieldDesc::new(&i.name, kind, row.len(), count as u32);
            fields.push(match i.what {
                What::F32 { color: true, .. } => f.with_color(ColorSpace::LinearSrgb),
                What::Image { .. } => f.with_link(LinkType::Texture2D),
                _ => f,
            });
            row.extend(bytes);
        }
        pad(&mut fields, &mut row, align);
        let desc = ComponentDesc::new(ComponentId(0), shader, fields).and_then(|d| d.with_default(&row));
        match desc {
            Ok(desc) => Ok(Inputs { about: about.into(), list, desc }),
            Err(e) => bad(shader, e.to_string()),
        }
    }

    /// The author's comment on the shader.
    pub fn about(&self) -> &str {
        &self.about
    }

    /// The inputs, in the author's order.
    pub fn list(&self) -> &[Input] {
        &self.list
    }

    /// The component's fields and default row, under id 0.
    pub fn desc(&self) -> &ComponentDesc {
        &self.desc
    }
}

/// A shader's text and what it takes: what a commit carries.
#[derive(Clone, Debug, PartialEq)]
pub struct Shader {
    /// The version of the authors' helpers the text was written for.
    pub helpers: u32,
    pub inputs: Inputs,
    /// The author's text as it was typed.
    pub text: String,
}

fn lp(w: &mut Vec<u8>, b: &[u8]) {
    w.extend_from_slice(&(b.len() as u32).to_le_bytes());
    w.extend_from_slice(b);
}

fn range_bytes(w: &mut Vec<u8>, color: bool, range: Option<[[u8; 4]; 2]>) {
    w.push(u8::from(color) | u8::from(range.is_some()) << 1);
    range.iter().flatten().for_each(|b| w.extend_from_slice(b));
}

impl Shader {
    /// The block: [`SHADER_MAGIC`], `helpers`, the shader's name and comment, how many inputs, each input, then the text.
    /// Every length and number is little-endian, a length `u32`. An input is its name, its comment, a byte for its kind
    /// (0 `f32`, 1 `i32`, 2 `u32`, 3 `bool`, 4 an image) and then:
    /// - a number: a byte (1 a colour, 2 with a range), the range, how many, and the defaults, a `bool` as one byte;
    /// - an image: how it's read and what it is, a byte each.
    pub fn pack(&self) -> Vec<u8> {
        let mut w = SHADER_MAGIC.to_vec();
        w.extend_from_slice(&self.helpers.to_le_bytes());
        lp(&mut w, self.inputs.desc.name().as_bytes());
        lp(&mut w, self.inputs.about.as_bytes());
        w.extend_from_slice(&(self.inputs.list.len() as u32).to_le_bytes());
        for i in &self.inputs.list {
            lp(&mut w, i.name.as_bytes());
            lp(&mut w, i.about.as_bytes());
            match &i.what {
                What::F32 { color, range, .. } => {
                    w.push(0);
                    range_bytes(&mut w, *color, range.map(|r| r.map(f32::to_le_bytes)));
                }
                What::I32 { range, .. } => {
                    w.push(1);
                    range_bytes(&mut w, false, range.map(|r| r.map(i32::to_le_bytes)));
                }
                What::U32 { range, .. } => {
                    w.push(2);
                    range_bytes(&mut w, false, range.map(|r| r.map(u32::to_le_bytes)));
                }
                What::Bool { .. } => {
                    w.push(3);
                    range_bytes(&mut w, false, None);
                }
                What::Image { read, shape } => {
                    w.extend_from_slice(&[4, *read as u8, *shape as u8]);
                    continue;
                }
            }
            let (_, count, bytes) = i.what.field();
            w.extend_from_slice(&(count as u32).to_le_bytes());
            w.extend_from_slice(&bytes);
        }
        lp(&mut w, self.text.as_bytes());
        w
    }

    /// Reads a block, or says what is wrong with it. Exactly what [`Shader::pack`] writes of a list [`Inputs::new`] takes,
    /// with a text of at least one character and none that is zero.
    pub fn read(block: &[u8]) -> Result<Shader, String> {
        const BROKEN: &str = "it isn't a shader";
        if block.len() > crate::source::MAX_SOURCE_BYTES as usize {
            return Err(format!("it is larger than {} KiB", crate::source::MAX_SOURCE_BYTES >> 10));
        }
        let mut r = Rd(block);
        let (helpers, name, about, list, text) = r.shader().ok_or(BROKEN)?;
        if !r.0.is_empty() {
            return Err(BROKEN.into());
        }
        if text.is_empty() || text.contains('\0') {
            return Err("its text is empty, or has a character that is zero".into());
        }
        let inputs = Inputs::new(name, about, list).map_err(|b| format!("{:?}: {}", b.input, b.why))?;
        Ok(Shader { helpers, inputs, text: text.into() })
    }

    /// The component of shader `asset` at version `v`, with its id: what each object that uses the shader has its inputs in.
    pub fn component(&self, asset: &AssetId, v: &Hash) -> ComponentDesc {
        let d = &self.inputs.desc;
        let made = crate::script::script_component_id(&of_asset(asset, v), d.name(), d.fields().to_vec())
            .and_then(|id| ComponentDesc::new(id, d.name(), d.fields().to_vec()).ok())
            .and_then(|new| new.with_default(&d.new_row()).ok());
        made.expect("the same layout, checked when the list was")
    }
}

/// What the component's id of shader `asset` at version `v` is made from, where a script's is made from its version alone:
/// scripts of one source are one script, but many shaders may begin as the same sample.
pub(crate) fn of_asset(asset: &AssetId, v: &Hash) -> Hash {
    let mut h = Hasher::new("pe.shader");
    h.write_hash(&Hash(*asset)).write_hash(v);
    h.finish()
}

/// The numbers of a shader's component `desc` as the renderer gets them, a 32-bit word each: for each of its fields that
/// holds numbers, its place in the component, its first word, and how many it has. The images aren't among them.
pub fn numbers(desc: &ComponentDesc) -> impl Iterator<Item = (u16, u32, u32)> {
    let fields = (0..).zip(desc.fields());
    let held = fields.filter(|(_, f)| f.kind != FieldKind::BlobRef && !f.name.starts_with('_'));
    held.scan(0, |next, (at, f)| {
        let (first, many) = (*next, f.count);
        *next += many;
        Some((at, first, many))
    })
}

/// The words of a field's bytes, as [`numbers`] counts them.
pub fn words(kind: FieldKind, bytes: &[u8]) -> Vec<u32> {
    match kind {
        FieldKind::Bool => bytes.iter().map(|&b| u32::from(b)).collect(),
        // f32, i32 and u32: a shader's list has nothing else ([`What`]).
        _ => bytes.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect(),
    }
}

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

    fn u32(&mut self) -> Option<u32> {
        self.arr().map(u32::from_le_bytes)
    }

    fn text(&mut self) -> Option<&'a str> {
        let n = self.u32()? as usize;
        std::str::from_utf8(self.take(n)?).ok()
    }

    /// As many of these as the count before them says, `N` bytes each: never more than there are bytes left.
    fn list<const N: usize, T>(&mut self, of: impl Fn([u8; N]) -> Option<T>) -> Option<Vec<T>> {
        let n = (self.u32()? as usize).checked_mul(N)?;
        self.take(n)?.as_chunks::<N>().0.iter().map(|b| of(*b)).collect()
    }

    /// Whether it is a colour, and the range.
    fn range<T>(&mut self, of: impl Fn([u8; 4]) -> T) -> Option<(bool, Option<[T; 2]>)> {
        let flags = self.arr::<1>()?[0];
        if flags > 3 {
            return None;
        }
        let range = if flags & 2 != 0 { Some([of(self.arr()?), of(self.arr()?)]) } else { None };
        Some((flags & 1 != 0, range))
    }

    fn what(&mut self) -> Option<What> {
        Some(match self.arr::<1>()?[0] {
            0 => {
                let (color, range) = self.range(f32::from_le_bytes)?;
                What::F32 { color, range, default: self.list(|b| Some(f32::from_le_bytes(b)))? }
            }
            1 => {
                let (false, range) = self.range(i32::from_le_bytes)? else { return None };
                What::I32 { range, default: self.list(|b| Some(i32::from_le_bytes(b)))? }
            }
            2 => {
                let (false, range) = self.range(u32::from_le_bytes)? else { return None };
                What::U32 { range, default: self.list(|b| Some(u32::from_le_bytes(b)))? }
            }
            3 => {
                let (false, None) = self.range(|_| ())? else { return None };
                What::Bool { default: self.list(|[b]: [u8; 1]| (b < 2).then_some(b == 1))? }
            }
            4 => {
                let [read, shape]: [u8; 2] = self.arr()?;
                let reads = [ImageUse::Color, ImageUse::Data, ImageUse::Normal];
                let shapes = [ImageShape::Flat, ImageShape::Layers, ImageShape::Cube, ImageShape::Solid];
                What::Image { read: *reads.get(usize::from(read))?, shape: *shapes.get(usize::from(shape))? }
            }
            _ => return None,
        })
    }

    #[allow(clippy::type_complexity)]
    fn shader(&mut self) -> Option<(u32, &'a str, &'a str, Vec<Input>, &'a str)> {
        if self.take(SHADER_MAGIC.len())? != SHADER_MAGIC {
            return None;
        }
        let (helpers, name, about, n) = (self.u32()?, self.text()?, self.text()?, self.u32()? as usize);
        if n > MAX_INPUTS {
            return None;
        }
        let mut list = Vec::with_capacity(n);
        for _ in 0..n {
            list.push(Input { name: self.text()?.into(), about: self.text()?.into(), what: self.what()? });
        }
        Some((helpers, name, about, list, self.text()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One of each kind goes through its bytes and back, and nothing else reads as it: no bytes that end early or go on,
    /// and whatever still reads with one bit changed is another shader with a form of its own.
    #[test]
    fn a_block_has_one_form() {
        let deep = What::F32 { default: vec![0.0, 0.5, 1.0], color: true, range: None };
        let list = vec![
            Input { name: "deep".into(), what: deep, about: "Of the deep parts.".into() },
            input("speed", What::F32 { default: vec![0.4], color: false, range: Some([0.0, 5.0]) }),
            input("steps", What::I32 { default: vec![-3, 4], range: Some([-9, 9]) }),
            input("seed", What::U32 { default: vec![7], range: None }),
            input("foam", What::Bool { default: vec![true, false, true] }),
            input("waves", image(ImageUse::Normal)),
        ];
        let inputs = Inputs::new("Water", "It moves.", list).unwrap();
        let s = Shader { helpers: 1, inputs, text: "fn surface() {}".into() };
        let block = s.pack();
        assert_eq!(Shader::read(&block), Ok(s.clone()));
        for n in 0..block.len() {
            assert!(Shader::read(&block[..n]).is_err(), "{n} bytes of it");
        }
        assert!(Shader::read(&[&block[..], &[0]].concat()).is_err());
        for at in 0..block.len() * 8 {
            let mut b = block.clone();
            b[at / 8] ^= 1 << (at % 8);
            if let Ok(other) = Shader::read(&b) {
                assert_eq!(other.pack(), b, "bit {at}");
            }
        }
        // The id follows from the asset and the version, and the fields and defaults are the list's.
        let of = |asset, v| s.component(&[asset; 32], &Hash([v; 32]));
        let (a, b, c) = (of(1, 1), of(1, 2), of(2, 1));
        assert!(a.id() != b.id() && a.id() != c.id() && a.id().0 >= crate::script::SCRIPT_ID_FLOOR);
        assert_eq!((a.fields(), a.default_row()), (s.inputs.desc().fields(), s.inputs.desc().default_row()));
    }

    #[test]
    fn a_block_that_asks_for_more_than_it_has_is_refused() {
        let of = |text: &str, list| {
            Shader { helpers: 1, inputs: Inputs::new("W", "", list).unwrap(), text: text.into() }.pack()
        };
        for text in ["", "a\0b"] {
            assert!(Shader::read(&of(text, vec![])).unwrap_err().contains("text"));
        }
        let long = "a".repeat(crate::source::MAX_SOURCE_BYTES as usize);
        assert!(Shader::read(&of(&long, vec![])).unwrap_err().contains("KiB"));
        // The count of the inputs, then of the first one's numbers.
        let good = of("x", vec![input("a", f32s(&[1.0]))]);
        let count = SHADER_MAGIC.len() + 4 + 5 + 4;
        for at in [count, count + 4 + 5 + 4 + 2] {
            assert_eq!(good[at..at + 4], 1u32.to_le_bytes(), "a count at {at}");
            for n in [2, 1 << 20, u32::MAX] {
                let mut b = good.clone();
                b[at..at + 4].copy_from_slice(&n.to_le_bytes());
                assert!(Shader::read(&b).is_err());
            }
        }
    }

    fn input(name: &str, what: What) -> Input {
        Input { name: name.into(), what, about: String::new() }
    }

    fn image(read: ImageUse) -> What {
        What::Image { read, shape: ImageShape::Flat }
    }

    fn f32s(default: &[f32]) -> What {
        What::F32 { default: default.into(), color: false, range: None }
    }

    /// Every kind in the author's order, with the gaps filled: the defaults sit where their fields are, an image's is
    /// empty, and the description goes through its bytes and back.
    #[test]
    fn inputs_become_one_component_with_their_defaults() {
        let deep = What::F32 { default: vec![0.0, 0.1, 0.2, 1.0], color: true, range: None };
        let speed = What::F32 { default: vec![0.4], color: false, range: Some([0.0, 5.0]) };
        let list = vec![
            input("deep", deep),
            input("foam", What::Bool { default: vec![true] }),
            input("wave.height", speed),
            input("waves", image(ImageUse::Normal)),
            input("steps", What::I32 { default: vec![-3], range: None }),
        ];
        let i = Inputs::new("Water", "It moves.", list.clone()).unwrap();
        let named: Vec<(&str, u32)> = i.desc().fields().iter().map(|f| (&f.name[..], f.offset)).collect();
        assert_eq!(
            named,
            [("deep", 0), ("foam", 16), ("_1", 17), ("wave.height", 20), ("waves", 24), ("steps", 64), ("_2", 68)]
        );
        let row = i.desc().default_row().unwrap();
        assert_eq!((row.len(), row[16], &row[20..24]), (72, 1, &0.4f32.to_le_bytes()[..]));
        assert_eq!((&row[24..64], &row[64..68]), (&[0; 40][..], &(-3i32).to_le_bytes()[..]));
        assert_eq!((i.list(), i.about()), (&list[..], "It moves."));
        let bytes = crate::tree::desc_bytes(i.desc());
        assert_eq!(crate::import::decode_desc(ComponentId(0), &bytes).as_ref(), Some(i.desc()));
        assert!(crate::import::decode_desc(ComponentId(0), &bytes[..bytes.len() - 1]).is_none());
        assert_eq!(Inputs::new("Plain", "", vec![]).unwrap().desc().size(), 0, "a shader may take nothing");
    }

    #[test]
    fn a_bad_list_is_refused_with_the_input_named() {
        let bad = |list: Vec<Input>| Inputs::new("Water", "", list).unwrap_err().input;
        for name in ["", "_a", "1a", "a..b", "a b", "a.", &"a".repeat(65)] {
            assert_eq!(bad(vec![input(name, f32s(&[0.0]))]), name);
        }
        assert_eq!(bad(vec![input("a", f32s(&[0.0])), input("a", f32s(&[1.0]))]), "a");
        assert_eq!(bad(vec![input("r", What::I32 { default: vec![1], range: Some([2, 2]) })]), "r");
        assert_eq!(bad(vec![input("big", f32s(&vec![0.0; 16_385]))]), "big");
        let long = Input { about: "a".repeat(201), ..input("long", f32s(&[0.0])) };
        assert_eq!(bad(vec![long]), "long");
        for shape in [ImageShape::Layers, ImageShape::Cube, ImageShape::Solid] {
            assert_eq!(bad(vec![input("sky", What::Image { read: ImageUse::Color, shape })]), "sky");
        }
        let images = (0..49).map(|k| input(&format!("i{k}"), image(ImageUse::Data))).collect();
        let whole = [
            vec![input("a", f32s(&[f32::NAN]))],
            vec![input("a", f32s(&[]))],
            vec![input("a", What::F32 { default: vec![0.0; 2], color: true, range: None })],
            images,
        ];
        for list in whole {
            assert_eq!(bad(list), "Water");
        }
        assert!(Inputs::new("wa.ter", "", vec![]).is_err() && Inputs::new("W", &"a".repeat(201), vec![]).is_err());
    }
}
