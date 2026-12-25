//! What the game makes of `pe-shader-read`'s answer: a shader, or nothing. It takes no word for anything (apart.rs).

use pe_world::shader::{ImageShape, ImageUse, Input, Inputs, MAX_ABOUT, MAX_INPUTS, MAX_NAME, What};

use crate::apart::{MOST_WHY, VERSION};
use crate::scan::tangled;
use crate::{Fault, Finished, MOST_LAMP, MOST_MEMORY, MOST_NUMBERS, MOST_ONCE, MOST_WRITTEN, misnamed};

/// An answer that is being read. `None` anywhere: it isn't one.
pub(crate) struct Answer<'a>(&'a [u8]);

impl<'a> Answer<'a> {
    /// All of an answer, checked.
    pub(crate) fn check(all: &'a [u8]) -> Option<Result<Finished, Fault>> {
        let mut a = Answer(all);
        if a.number()? != VERSION {
            return None;
        }
        let done = match a.number()? {
            0 => Err(Fault { line: a.number()?, column: a.number()?, what: a.text(MOST_WHY)? }),
            1 => Ok(a.finished()?),
            _ => return None,
        };
        a.0.is_empty().then_some(done)
    }

    fn number(&mut self) -> Option<u32> {
        let (n, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(u32::from_le_bytes(*n))
    }

    /// A number of things, `most` at most.
    fn count(&mut self, most: usize) -> Option<usize> {
        self.number().map(|n| n as usize).filter(|n| *n <= most)
    }

    fn yes(&mut self) -> Option<bool> {
        self.count(1).map(|n| n == 1)
    }

    fn text(&mut self, most: usize) -> Option<String> {
        let n = self.count(most)?;
        let (text, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        std::str::from_utf8(text).ok().map(str::to_string)
    }

    fn numbers(&mut self) -> Option<(Vec<u32>, Option<[u32; 2]>)> {
        let n = self.count(MOST_NUMBERS)?;
        let all = (0..n).map(|_| self.number()).collect::<Option<_>>()?;
        Some((all, if self.yes()? { Some([self.number()?, self.number()?]) } else { None }))
    }

    fn input(&mut self) -> Option<Input> {
        let (name, about) = (self.text(MAX_NAME)?, self.text(MAX_ABOUT)?);
        let what = match self.number()? {
            sort @ (0 | 1) => {
                let (all, range) = self.numbers()?;
                let default = all.into_iter().map(f32::from_bits).collect();
                What::F32 { default, color: sort == 1, range: range.map(|r| r.map(f32::from_bits)) }
            }
            2 => {
                let (all, range) = self.numbers()?;
                let default = all.into_iter().map(u32::cast_signed).collect();
                What::I32 { default, range: range.map(|r| r.map(u32::cast_signed)) }
            }
            3 => {
                let (default, range) = self.numbers()?;
                What::U32 { default, range }
            }
            4 => What::Bool { default: self.numbers()?.0.into_iter().map(|n| n != 0).collect() },
            5 => {
                let read = [ImageUse::Color, ImageUse::Data, ImageUse::Normal][self.count(2)?];
                let shapes = [ImageShape::Flat, ImageShape::Layers, ImageShape::Cube, ImageShape::Solid];
                What::Image { read, shape: shapes[self.count(3)?] }
            }
            _ => return None,
        };
        Some(Input { name, what, about })
    }

    fn finished(&mut self) -> Option<Finished> {
        let about = self.text(MAX_ABOUT)?;
        let n = self.count(MAX_INPUTS)?;
        let inputs = (0..n).map(|_| self.input()).collect::<Option<Vec<_>>>()?;
        let (words, images, price, moves) = (self.number()?, self.number()?, self.number()?, self.yes()?);
        let light = (self.yes()?, self.number()?);
        let light = light.0.then_some(light.1);
        let text = self.text(MOST_WRITTEN)?;
        // The images come last, and the numbers and images are as many as the list says.
        let is_image = |i: &Input| matches!(i.what, What::Image { .. });
        let first = inputs.iter().position(is_image).unwrap_or(n);
        let numbers = |i: &Input| match &i.what {
            What::F32 { default, .. } => default.len(),
            What::I32 { default, .. } => default.len(),
            What::U32 { default, .. } => default.len(),
            What::Bool { default } => default.len(),
            What::Image { .. } => 0,
        };
        let right = inputs[first..].iter().all(is_image)
            && images as usize == n - first
            && words as usize == inputs.iter().map(numbers).sum::<usize>()
            && words <= MOST_MEMORY / 4
            && price <= MOST_ONCE
            && light.is_none_or(|l| l <= MOST_LAMP)
            && !tangled(&text)
            && misnamed(&text, moves, light.is_some()).is_none()
            // The renderer adds an empty one of each that isn't there.
            && (moves || !text.contains("fn u_moved("))
            && (light.is_some() || !text.contains("fn u_light("))
            && Inputs::new("Shader", &about, inputs.clone()).is_ok();
        right.then_some(Finished { about, inputs, words, images, price, moves, light, text })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apart::{answer, serve};
    use crate::finish;
    use crate::scan::MAX_SOURCE;

    const TEXT: &str = "//! All sorts.
struct Inputs {
    /// [color] Its colour.
    c: vec3<f32>,
    /// [0, 2] How much.
    a: f32,
    /// [-3, 3] Steps.
    i: array<i32, 2>,
    u: u32,
    b: bool,
}
const DEFAULTS = Inputs(vec3<f32>(0.1, 0.2, 0.3), 1.5, array<i32, 2>(-1, 2), 7u, true);
/// [normal] Ripples.
var n: texture_2d<f32>;
var t: texture_2d<f32>;
fn surface(p: Pixel) -> Surface {
    var s = surface_default(p);
    s.color = inputs.c * inputs.a * textureSample(t, smooth_repeat, p.uv).rgb;
    s.normal = bent(p, textureSample(n, smooth_repeat, p.uv).xyz);
    for (var k = 0; k < inputs.i[1]; k++) { s.glow += vec3<f32>(f32(inputs.u)); }
    if inputs.b { s.roughness = 1.0; }
    return s;
}
fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32> { return s.color * l.color; }
";

    fn there_and_back(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        serve(text.as_bytes(), &mut out).unwrap();
        let n = u32::from_le_bytes(out[..4].try_into().unwrap()) as usize;
        assert_eq!(n, out.len() - 4, "its length comes first");
        out.split_off(4)
    }

    /// What comes back is what `finish` made, and a fault too.
    #[test]
    fn an_answer_says_what_was_finished() {
        let done = finish(TEXT).unwrap();
        assert_eq!((done.inputs.len(), done.images, done.words), (7, 2, 8), "all sorts are there");
        assert_eq!(Answer::check(&there_and_back(TEXT)), Some(Ok(done)));
        let wrong = TEXT.replace("smooth_repeat, p.uv).rgb", "smooth_repeat, p.no).rgb");
        assert_eq!(Answer::check(&there_and_back(&wrong)), Some(Err(finish(&wrong).unwrap_err())));
        let long = " ".repeat(MAX_SOURCE + 9);
        assert!(matches!(Answer::check(&there_and_back(&long)), Some(Err(f)) if f.what.contains("256 KiB")));
    }

    /// An answer that was cut, made longer or changed anywhere is refused or is another right one, and never more than that.
    #[test]
    fn a_wrong_answer_does_no_harm() {
        let right = there_and_back(TEXT);
        for n in 0..right.len() {
            assert_eq!(Answer::check(&right[..n]), None, "cut after {n}");
        }
        assert_eq!(Answer::check(&[&right[..], &[0]].concat()), None, "longer");
        // Up to where the text starts; within it a letter may well be another.
        let start = right.windows(3).position(|w| w == b"fn ".as_slice() || w == b"str".as_slice()).unwrap();
        for i in 0..start {
            for by in [1, 0x7f, 0xff] {
                let mut other = right.clone();
                other[i] ^= by;
                if let Some(Ok(f)) = Answer::check(&other) {
                    assert!(f.words <= MOST_MEMORY / 4 && f.inputs.len() == 7 && f.images == 2, "byte {i}: {f:?}");
                }
            }
        }
    }

    /// What the program would never say, each refused for that alone.
    #[test]
    fn what_naga_never_writes_is_refused() {
        let right = finish(TEXT).unwrap();
        let taken = |change: &dyn Fn(&mut Finished)| {
            let mut f = right.clone();
            change(&mut f);
            Answer::check(&answer(&Ok(f))).is_some()
        };
        let end = |more: &str| format!("{}\n{more}\n", right.text);
        assert!(taken(&|_| {}), "as it is");
        assert!(taken(&|f| f.text = end("const a = ((1 + 2) + 3);")), "some more text");
        assert!(!taken(&|f| f.words += 1), "more numbers than the list");
        assert!(!taken(&|f| f.images -= 1), "fewer images than the list");
        assert!(!taken(&|f| f.inputs.rotate_right(1)), "an image first");
        let between = |f: &mut Finished| {
            f.inputs.swap(4, 5);
            f.images += 1;
        };
        assert!(!taken(&between), "a number between the images, counted as one");
        assert!(!taken(&|f| f.inputs[0].name = "a b".into()), "a name that isn't one");
        assert!(!taken(&|f| f.price = MOST_ONCE + 1), "too dear");
        assert!(!taken(&|f| f.light = Some(MOST_LAMP + 1)), "its light too dear");
        assert!(!taken(&|f| f.light = None), "a light nobody is told of");
        assert!(!taken(&|f| f.text = end("fn u_moved(v: u_Vertex) -> vec3<f32> { return v.place; }")), "nor a move");
        assert!(!taken(&|f| f.text = end("fn u_surface_(p: u_Pixel) {}")), "a second surface");
        assert!(!taken(&|f| f.text = end(&format!("const a = 1{};", " + 1".repeat(600)))), "a long sum");
        assert!(!taken(&|f| f.text = end(&format!("const a = 1{};", " + 1/*,*/".repeat(600)))), "with comments");
        assert!(!taken(&|f| f.text = end(&format!("const a = {}1;", "-(".repeat(300)))), "brackets");
        assert!(!taken(&|f| f.text = end("}")), "one that closes nothing");
        let chain = |n: usize| end(&format!("fn a(x: f32) {{ if x > 1 {{ }}{} }}", " else if x > 1 { }".repeat(n)));
        assert!(taken(&|f| f.text = chain(100)), "some more ifs");
        assert!(!taken(&|f| f.text = chain(300)), "each within the one before");
        assert!(!taken(&|f| f.text = " ".repeat(MOST_WRITTEN + 1)), "too long");
    }

    /// The deepest text that `finish` takes comes out as one the game reads.
    #[test]
    fn the_deepest_text_is_not_tangled() {
        let mut taken = 0;
        for n in 1..80 {
            let sum = format!("{}p.uv.x{}", "sin(1.0 + -".repeat(n), ")".repeat(n));
            let blocks = format!("{}s.alpha = {sum};{}", "if p.uv.x > 0.0 { ".repeat(n), " }".repeat(n));
            for within in [format!("s.alpha = {sum};"), blocks] {
                let text =
                    format!("fn surface(p: Pixel) -> Surface {{ var s = surface_default(p); {within} return s; }}");
                if let Ok(f) = finish(&text) {
                    assert!(!tangled(&f.text), "{n} deep");
                    taken = taken.max(n);
                }
            }
        }
        assert!(taken > 15, "{taken}");
    }
}
