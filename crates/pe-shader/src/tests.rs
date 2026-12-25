use super::*;
use pe_world::shader::Inputs;

const WATER: &str = "//! Water that moves.
struct Wave {
    /// [0, 2] Metres.
    height: f32,
    way: vec2<f32>,
}
struct Inputs {
    /// [color] Of the deep parts.
    deep: vec4<f32>,
    wave: Wave,
    /// Whether it has foam.
    foam: bool,
    turned: mat2x2<f32>,
    steps: array<i32, 3>,
    many: u32,
}
const HIGH = 0.4;
const DEFAULTS = Inputs(vec4<f32>(0.0, 0.1, 0.2, 1.0), Wave(HIGH, vec2<f32>(1.0)), true, mat2x2<f32>(1.0, 2.0, 3.0, 4.0),
    array<i32, 3>(1, -2, 3), 7u);

/// [normal] The ripples.
var waves: texture_2d<f32>;
var deep_map: texture_2d<f32>;

fn surface(p: Pixel) -> Surface {
    var s = surface_default(p);
    let at = p.uv + inputs.wave.way * p.time;
    s.color = inputs.deep.rgb * textureSample(deep_map, smooth_repeat, at).rgb;
    s.normal = bent(p, textureSample(waves, smooth_repeat, inputs.turned * at).xyz);
    for (var k = 0u; k < inputs.many; k++) {
        s.glow += vec3<f32>(noise(p.place * f32(k))) * f32(inputs.steps[k % 3u]);
    }
    if inputs.foam {
        s.roughness = 1.0;
    }
    return s;
}

fn moved(v: Vertex) -> vec3<f32> {
    return v.place + v.normal * layered_noise(v.place) * inputs.wave.height;
}

fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32> {
    return s.color * l.color * step(0.5, dot(s.normal, l.toward));
}
";

/// The least a shader can be.
const LEAST: &str = "fn surface(p: Pixel) -> Surface { return surface_default(p); }\n";

/// `LEAST` with something put into `surface`, and something outside of it.
fn with(within: &str, outside: &str) -> String {
    format!("{outside}\nfn surface(p: Pixel) -> Surface {{ {within} return surface_default(p); }}\n")
}

#[track_caller]
fn refused(text: &str, why: &str) -> Fault {
    let fault = finish(text).expect_err(why);
    assert!(fault.what.contains(why), "expected `{why}` in: {fault}");
    fault
}

/// The finished text in a shader of the renderer's: valid, with the renderer's own names beside it.
fn compiled(f: &Finished) -> Module {
    let call = if f.words > 0 { "u_pe_load(0u);" } else { "" };
    // Names an author is likely to choose too, and the renderer has.
    let own = "struct Globals { a: vec4<f32> };\n@group(0) @binding(0) var<uniform> g: Globals;\n\
               fn brdf(x: f32) -> f32 { return x; }\nfn noise(x: f32) -> f32 { return x; }\nconst DEFAULTS = 3;\n";
    let main = format!(
        "@fragment fn fs(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {{
            u_pe_left = 100000u;
            {call}
            let v = vec3<f32>(at.xy, 0.0);
            let s = u_surface(u_Pixel(v, at.xy, v, v, v, vec4<f32>(1.0), v, 1.0, at.xy, g.a.x));
            return vec4<f32>(s.color * brdf(noise(1.0)), s.alpha);
        }}"
    );
    let text = format!("{own}{}{main}", f.text);
    let m = naga::front::wgsl::parse_str(&text).unwrap_or_else(|e| panic!("{}\n{text}", e.emit_to_string(&text)));
    let mut v = Validator::new(ValidationFlags::all(), Capabilities::empty());
    v.validate(&m).unwrap_or_else(|e| panic!("{e:?}\n{text}"));
    m
}

#[test]
fn a_shader_gives_its_inputs_and_a_text_for_the_renderer() {
    let f = finish(WATER).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        (&f.about[..], f.words, f.images, f.moves, f.light.is_some()),
        ("Water that moves.", 4 + 3 + 1 + 4 + 3 + 1, 2, true, true)
    );
    let f32s = |default: &[f32], color, range| What::F32 { default: default.into(), color, range };
    let input = |name: &str, what, about: &str| Input { name: name.into(), what, about: about.into() };
    let image = |read| What::Image { read, shape: ImageShape::Flat };
    let want = [
        input("deep", f32s(&[0.0, 0.1, 0.2, 1.0], true, None), "Of the deep parts."),
        input("wave.height", f32s(&[0.4], false, Some([0.0, 2.0])), "Metres."),
        input("wave.way", f32s(&[1.0, 1.0], false, None), ""),
        input("foam", What::Bool { default: vec![true] }, "Whether it has foam."),
        input("turned", f32s(&[1.0, 2.0, 3.0, 4.0], false, None), ""),
        input("steps", What::I32 { default: vec![1, -2, 3], range: None }, ""),
        input("many", What::U32 { default: vec![7], range: None }, ""),
        input("waves", image(ImageUse::Normal), "The ripples."),
        input("deep_map", image(ImageUse::Color), ""),
    ];
    assert_eq!(f.inputs, want);
    Inputs::new("Water", &f.about, f.inputs.clone()).expect("a commit takes them");
    compiled(&f);
    // The words of a row in order, each read once.
    for k in 0..f.words {
        assert_eq!(f.text.matches(&format!("+ {k}u)]")).count(), 1, "word {k} in\n{}", f.text);
    }
    assert!((50..5_000).contains(&f.price), "{}", f.price);
}

#[test]
fn the_least_shader_has_no_inputs() {
    let f = finish(LEAST).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!((f.inputs.len(), f.words, f.images, f.moves, f.light.is_some()), (0, 0, 0, false, false));
    compiled(&f);
}

/// An author's names may be the renderer's, WGSL's own words with a sign, or end in a number.
#[test]
fn an_author_s_names_are_never_the_renderer_s() {
    let outside = "struct Globals { a: f32 };\nvar<private> g: Globals;\nconst PI = 3.0;\n\
                   fn brdf(x: f32) -> f32 { return x * PI; }\nfn wave2(x: f32) -> f32 { return brdf(x) + g.a; }";
    compiled(&finish(&with("let x = wave2(2.0);", outside)).unwrap_or_else(|e| panic!("{e}")));
}

/// naga takes `surface_` and `surface` for one name, and gives it to whichever comes first. What the renderer calls is what
/// was checked all the same, whatever else is called alike, inside of functions too.
#[test]
fn nothing_takes_the_place_of_what_the_renderer_calls() {
    let outside = "struct Pixel_ { a: f32 };\nstruct _Surface { a: f32 };\nvar<private> _pe_left: u32;\n\
                   fn _pe_load(first: u32) { _pe_left = first; }\n\
                   fn surface_(p: Pixel) -> Surface { var s = surface_default(p); s.alpha = 0.123; return s; }\n\
                   fn moved_(v: Vertex) -> vec3<f32> { return v.place * 0.123; }\n\
                   fn moved(v: Vertex) -> vec3<f32> { return v.place * 0.5; }\n\
                   fn u_surface(u_pe_left: u32) -> u32 { var u_pe_load = u_pe_left; let u_moved = u_pe_load; return u_moved; }";
    let within = "let k = u_surface(3u); loop { if u_surface(4u) > k { break; } }";
    let f = finish(&with(within, outside)).unwrap_or_else(|e| panic!("{e}"));
    let m = compiled(&f);
    // Of what has this name, the number that is only in the wrong one.
    let has = |name: &str| {
        let (_, f) = m.functions.iter().find(|(_, f)| f.name.as_deref() == Some(name)).expect(name);
        f.expressions.iter().any(|(_, e)| *e == Expression::Literal(Literal::F32(0.123)))
    };
    assert!(!has("u_surface") && !has("u_moved"), "{}", f.text);
    assert!(f.text.contains("var<private> u_pe_left: u32;"), "{}", f.text);
    // The loop pays out of the engine's.
    assert_eq!(f.text.matches("u_pe_left = ").count(), 1, "{}", f.text);
    // The same as the mistake it would have hidden.
    let reads = "fn moved_(v: Vertex) -> vec3<f32> { return dpdx(v.place); }";
    finish(&with("", reads)).expect("nobody calls it for a corner");

    let right = "var<private> u_pe_left: u32;\nstruct u_Pixel {\nfn u_pe_load(first: u32) {\nfn u_surface(p: u_Pixel)";
    assert_eq!(misnamed(right, false, false), None);
    assert_eq!(misnamed(right, true, false), Some("moved"), "it isn't there");
    for (from, to, name) in [
        ("fn u_surface(", "fn u_surface(x: f32) {}\nfn u_surface_1(", "surface"),
        ("struct u_Pixel ", "struct u_Pixel {}\nstruct u_Pixel_1 ", "Pixel"),
        ("> u_pe_left:", "> u_pe_left_1:", "pe_left"),
    ] {
        assert_eq!(misnamed(&right.replace(from, to), false, false), Some(name));
    }
}

/// Constants made of each other double with every line, and naga copies one for each use of it in a function. Both are
/// refused before that happens.
#[test]
fn constants_have_a_limit_before_they_are_copied() {
    let doubled = |n: usize| {
        let mut text = String::from("const A0 = array<f32, 2>(1.0, 2.0);\n");
        for k in 1..=n {
            text.push_str(&format!("const A{k} = array(A{0}, A{0});\n", k - 1));
        }
        text
    };
    finish(&with("let x = A3[1][0][1][0];", &doubled(3))).expect("16 numbers");
    let fault = refused(&with("", &doubled(20)), "constants take more than 16 KiB");
    assert_eq!(fault.line, 12, "the first that is too much: {fault}");
    refused(&with(&format!("let x = A20{};", "[0]".repeat(21)), &doubled(20)), "constants take more than 16 KiB");
    let large = "const MANY = array<f32, 2000>();\n";
    finish(&with("let x = MANY[3];", large)).expect("a number of it, known beforehand");
    refused(&with("let x = MANY[u32(p.time)];", large), "more than 4 KiB");
    let uses = |n: usize, of: &str| (0..n).map(|k| format!("let x{k} = {of};")).collect::<String>();
    let one = format!("A9{}", "[0]".repeat(10));
    finish(&with(&uses(20, &one), &doubled(9))).expect("a thousand numbers, twenty times");
    refused(&with(&uses(600, &one), &doubled(9)), "used too often");
    // Arrays of one array each: hardly any bytes, but naga copies every layer.
    let mut layers = String::from("const W0 = array<f32, 1>(1.0);\n");
    for k in 1..=1_000 {
        layers.push_str(&format!("const W{k} = array(W{});\n", k - 1));
    }
    layers.push_str("const D0 = array(W1000, W1000);\n");
    for k in 1..=7 {
        layers.push_str(&format!("const D{k} = array(D{0}, D{0});\n", k - 1));
    }
    refused(&with(&uses(5, "D7[0]"), &layers), "used too often");
    // One of a function's own isn't copied, but would be written out again and again.
    let mut within = String::from("const B0 = array<f32, 2>(1.0, 2.0);");
    for k in 1..=20 {
        within.push_str(&format!(" const B{k} = array(B{0}, B{0});", k - 1));
    }
    refused(&with(&format!("{within} let x = B20[u32(p.time)][0];"), ""), "more than 4 KiB");
}

/// What the renderer never calls isn't in the finished text, which the game reads again, and that has a limit of its own.
#[test]
fn the_finished_text_stays_small() {
    // A constant of a function's own is written out for each use. A function like this costs some 18,000.
    let mut own = String::from("const B0 = array<f32, 2>(1.0, 2.0);");
    for k in 1..=8 {
        own.push_str(&format!(" const B{k} = array(B{0}, B{0});", k - 1));
    }
    let ty = (0..8).fold("array<f32, 2>".to_string(), |t, _| format!("array<{t}, 2>"));
    let body = format!("{own} var a: {ty}; {}", "a = B8;".repeat(140));
    let many: String = (0..40).map(|k| format!("fn unused{k}() {{ {body} }}\n")).collect();
    let f = finish(&with("", &many)).unwrap_or_else(|e| panic!("{e}"));
    assert!(f.text.len() < 8_000, "{} bytes", f.text.len());
    compiled(&f);
    // Nor what only an unused one calls, but whatever `light` calls is there.
    let some = "fn a() -> f32 { return 0.123; } fn b() -> f32 { return a(); } fn c() -> f32 { return 0.456; }
        fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32> { return l.color * c(); }";
    let f = finish(&with("", some)).unwrap_or_else(|e| panic!("{e}"));
    assert!(!f.text.contains("0.123") && f.text.contains("0.456"), "{}", f.text);
    // Long names of types make a text long that costs nothing.
    let nested = |n: usize| {
        let mut text = String::from("alias T0 = f32;\n");
        (1..=n).for_each(|k| text.push_str(&format!("alias T{k} = array<T{}, 1>;\n", k - 1)));
        text
    };
    let vars: String = (0..300).map(|k| format!("var a{k}: T60;")).collect();
    let fns: String = (0..10).map(|k| format!("fn f{k}() {{ {vars} }}\n")).collect();
    let calls: String = (0..10).map(|k| format!("f{k}();")).collect();
    refused(&with(&calls, &format!("{}{fns}", nested(60))), "too long once it is written out");
    refused(&with("var a: T70;", &nested(70)), "nested too deep");
}

/// A pixel's memory is the sum of what is in each other, with the inputs.
#[test]
fn memory_adds_up_along_the_calls() {
    let own = |k: usize| format!("fn f{k}(x: f32) -> f32 {{ var a: array<f32, 190>; a[u32(x)] = x; return a[3]");
    let chain = |n: usize| {
        let mut fns = format!("{}; }}\n", own(0));
        for k in 1..n {
            fns.push_str(&format!("{} + f{}(x); }}\n", own(k), k - 1));
        }
        fns
    };
    finish(&with("let x = f3(1.0);", &chain(4))).expect("760 bytes in each of four");
    let fault = refused(&with("let x = f7(1.0);", &chain(8)), "more than 4 KiB");
    assert_eq!(fault.line, 6, "the first with too much in it: {fault}");
    // One after the other they use the same.
    finish(&with(&format!("let x = {};", vec!["f0(1.0)"; 20].join(" + ")), &chain(1))).expect("one at a time");
    refused(&with("let x = f3(1.0);", &format!("var<private> b: array<f32, 300>;\n{}", chain(4))), "more than 4 KiB");
    // Many values are as much as a large variable, if all of them are still to be used.
    let copies = |from: usize, to: usize| (from..to).map(|k| format!("let b{k} = a;")).collect::<String>();
    let sum = |from: usize, to: usize| (from..to).map(|k| format!("x += b{k}[1];")).collect::<String>();
    let a = "var a: array<f32, 200>; var x = 0.0;";
    refused(&with(&format!("{a} {} {}", copies(0, 6), sum(0, 6)), ""), "more than 4 KiB");
    let in_turn: String = (0..6).map(|k| copies(k, k + 1) + &sum(k, k + 1)).collect();
    finish(&with(&format!("{a} {in_turn}"), "")).expect("one after the other");
    let turned = |n: usize| {
        let all: String = (0..n).map(|k| format!("let m{k} = m * (p.time + {k}.0);")).collect();
        let sum: String = (0..n).map(|k| format!("m += m{k};")).collect();
        with(&format!("var m = mat4x4<f32>(); {all} {sum}"), "")
    };
    finish(&turned(30)).expect("thirty matrices");
    refused(&turned(100), "more than 4 KiB");
    // What a loop uses it needs in its next turn too, so it is there beside what comes later in the loop.
    let turn = format!("{} {} {}", sum(0, 2), copies(2, 5), sum(2, 5));
    finish(&with(&format!("{a} {} {turn}", copies(0, 2)), "")).expect("three at once beside the variable");
    refused(&with(&format!("{a} {} loop {{ {turn} }}", copies(0, 2)), ""), "more than 4 KiB");
    let inputs = |n: usize| {
        let members: String = (0..n).map(|k| format!("a{k}: array<vec4<f32>, 16>, ")).collect();
        let values = vec!["array<vec4<f32>, 16>()"; n].join(", ");
        with("", &format!("struct Inputs {{ {members} }}\nconst DEFAULTS = Inputs({values});"))
    };
    finish(&inputs(13)).expect("832 numbers");
    refused(&inputs(17), "the inputs take more than 4 KiB");
}

/// Every loop asks for its price first, however it is written, and the price of a turn is what is in it.
#[test]
fn every_loop_pays_for_its_turns() {
    let loops = [
        "loop { x += 1.0; }",
        "while true { x += 1.0; }",
        "for (var i = 0; i < 1000000000; i++) { x += 1.0; }",
        "loop { x += 1.0; continuing { x *= 2.0; break if x > 9.0; } }",
        "switch 1 { default: { loop { x += 1.0; } } }",
        "if x > 0.0 { loop { if x > 5.0 { continue; } x += 1.0; } }",
    ];
    for l in loops {
        let f = finish(&with(&format!("var x = 1.0; {l}"), "")).unwrap_or_else(|e| panic!("{l}: {e}"));
        compiled(&f);
        assert_eq!(f.text.matches("u_pe_left = ").count(), 1, "{l} in\n{}", f.text);
        // It leaves the loop before it does anything in it.
        let after = f.text.split("loop {").nth(1).expect("a loop");
        let (stop, work) = (after.find("break;").unwrap(), after.find("+ 1.0").unwrap_or(usize::MAX));
        assert!(stop < work && after[..stop].contains(" < "), "{l} in\n{}", f.text);
    }
    let turn = |within: &str| {
        let f = finish(&with(&format!("var x = 1.0; loop {{ {within} }}"), "")).unwrap_or_else(|e| panic!("{e}"));
        f.price
    };
    let one = turn("x += 1.0;");
    assert!(turn("x += 1.0; x += 1.0; x += 1.0;") > one && turn("x = sin(x);") > one);
    let reads = "x += textureSampleLevel(t, smooth_repeat, p.uv, 0.0).x;";
    let f = |n: usize| {
        let text = with(&format!("var x = 1.0; loop {{ {} }}", reads.repeat(n)), "var t: texture_2d<f32>;");
        finish(&text).unwrap_or_else(|e| panic!("{e}")).price
    };
    assert!(f(10) - f(1) >= 9 * 300, "{} and {}", f(1), f(10));
    // One that is told how the image lies may be eight.
    let along = "x += textureSampleGrad(t, smooth_repeat, p.uv, p.uv, p.uv).x;";
    let along = finish(&with(&format!("var x = 1.0; loop {{ {along} }}"), "var t: texture_2d<f32>;"));
    assert!(along.unwrap_or_else(|e| panic!("{e}")).price >= 8 * 300);
    // A card has no instruction for dividing whole numbers.
    assert!(turn("x += f32(u32(x) / 7u);") - turn("x += f32(u32(x) * 7u);") >= 25);
    assert!(turn("x += f32((vec4<i32>(i32(x)) % 7).x);") - turn("x += f32((vec4<i32>(i32(x)) * 7).x);") >= 100);
    assert!(turn("x = x / 7.0;") < turn("x += f32(u32(x) / 7u);") - 20, "but it has one for others");
    // A loop within a loop: both pay, and the outer one for a turn of the inner.
    let f = finish(&with("var x = 1.0; loop { loop { x += 1.0; } }", "")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(f.text.matches("u_pe_left = ").count(), 2, "{}", f.text);
    assert!(f.price > one);
}

#[test]
fn a_text_that_costs_too_much_is_refused() {
    // Doubled fifteen times over by functions that call each other twice.
    let mut fns = String::from("fn f0(x: f32) -> f32 { return sin(x); }\n");
    for k in 1..=14 {
        fns.push_str(&format!("fn f{k}(x: f32) -> f32 {{ return f{0}(x) + f{0}(x * 2.0); }}\n", k - 1));
    }
    refused(&with("let x = f14(1.0);", &fns), "it costs");
    // What is done for each corner, and for each lamp, may cost less.
    let noises = |n: usize, at: &str| vec![format!("layered_noise({at})"); n].join(" + ");
    let moved = |n| format!("fn moved(v: Vertex) -> vec3<f32> {{ return v.place * ({}); }}", noises(n, "v.place"));
    let light = |n| {
        format!(
            "fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32> {{ return l.color * ({}); }}",
            noises(n, "p.place")
        )
    };
    let price = finish(&with(&format!("let x = {};", noises(1, "p.place")), "")).expect("one noise").price;
    let (few, many) = (4_000 / price as usize, 5_000 / price as usize + 1);
    finish(&with("", &format!("{}\n{}", moved(few), light(few)))).expect("a few are fine");
    refused(&with("", &moved(many)), "for a corner and may cost 5000");
    let fault = refused(&with("", &format!("\n{}", light(many))), "for a lamp and may cost 5000");
    assert_eq!(fault.line, 2, "{fault}");
    let sum = vec!["textureSample(t, smooth_repeat, p.uv).x"; 60].join(" + ");
    finish(&with(&format!("let x = {sum};"), "var t: texture_2d<f32>;")).expect("sixty reads are fine");
}

/// A large array costs what copying it costs, however it is copied: else a loop could copy 16 KiB for the price of a number.
#[test]
fn a_copy_costs_what_it_copies() {
    const MANY: u32 = 150;
    let price = |within: &str| {
        let outside = format!(
            "alias Many = array<f32, {MANY}>;
            struct Two {{ many: Many, one: f32 }}
            const NONE = Many();
            fn two() -> Two {{ var t: Two; return t; }}
            fn first(a: Many) -> f32 {{ return a[0]; }}
            fn filled() -> Many {{ var a: Many; return a; }}
            fn one(k: u32) -> f32 {{ var a: Many; return a[k]; }}"
        );
        let f =
            finish(&with(&format!("var a: Many; var b: Many; var m = mat4x4<f32>(); var x = 1.0; {within}"), &outside));
        f.unwrap_or_else(|e| panic!("{within}: {e}")).price
    };
    let nothing = price("loop { x += 1.0; }");
    let copies = [
        "b = a;",
        "a = Many();",
        "x += first(a);",
        "x += first(NONE);",
        "a = filled();",
        "x += one(3u);",
        "x += NONE[u32(x)];",
    ];
    for copy in copies {
        let more = price(&format!("loop {{ {copy} }}")) - nothing;
        assert!(more >= MANY / 4 - 10, "{copy}: {more} more");
    }
    let part = price("loop { a = two().many; }") - price("loop { let t = two(); }");
    assert!(part >= 2 * (MANY / 4) - 10, "the part itself, and storing it: {part}");
    assert!(price("loop { x += a[u32(x)]; }") - nothing < 10, "one number of a variable");
    assert!(price("loop { m = m * m; }") - nothing >= 32, "sixteen products of vectors");
}

/// Nested expressions, sums without a bracket, blocks and calls: a fault each, and never the end of the program.
#[test]
fn nesting_has_a_limit() {
    // Of a variable: what is made of numbers alone is worked out while it is read, and is no longer nested.
    let deep = |n: usize| format!("var y = 1.0; let x = {}y{};", "(y + ".repeat(n), ")".repeat(n));
    finish(&with(&deep(40), "")).expect("forty deep");
    refused(&with(&deep(100), ""), "nested too deep");
    refused(&with(&deep(20_000), ""), "nested too deep");
    let sum = |n: usize| format!("var y = 1.0; let x = {};", vec!["y"; n].join(" + "));
    finish(&with(&sum(50), "")).expect("fifty terms");
    refused(&with(&sum(10_000), ""), "nested too deep");
    refused(&with(&sum(30_000), ""), "too long");
    let signs = |of: &str| format!("var y = 1.0; let x = {}{of};", "- ".repeat(19_000));
    refused(&with(&signs("y"), ""), "nested too deep");
    finish(&with(&signs("1.0"), "")).expect("one number, once it is worked out");
    let blocks = |n: usize| format!("{}{}", "if p.time > 0.0 { ".repeat(n), "}".repeat(n));
    finish(&with(&blocks(20), "")).expect("twenty blocks");
    refused(&with(&blocks(90), ""), "nested too deep");
    let mut fns = String::from("fn f0(x: f32) -> f32 { return x; }\n");
    for k in 1..=20 {
        fns.push_str(&format!("fn f{k}(x: f32) -> f32 {{ return f{}(x); }}\n", k - 1));
    }
    refused(&with("let x = f20(1.0);", &fns), "more than 16 deep");
    refused(&with("let x = f(1.0);", "fn f(x: f32) -> f32 { return f(x); }"), "");
}

/// What a material's shader can't have, each with words that help.
#[test]
fn what_can_t_be_used_is_refused_with_its_reason() {
    refused("fn other() {}", "there is no `fn surface(p: Pixel) -> Surface`");
    refused("fn surface(p: Pixel) -> vec4<f32> { return vec4<f32>(1.0); }", "`surface` has to be");
    refused(&with("", "@fragment fn fs() {}"), "entry point");
    refused(&with("", "override x = 1.0;"), "override");
    refused(&with("", "var<storage, read_write> x: array<f32>;"), "buffers");
    refused(&with("", "@group(0) @binding(0) var<uniform> x: vec4<f32>;"), "leave out");
    refused(&with("", "@group(0) @binding(0) var x: texture_2d<f32>;"), "leave out");
    refused(&with("", "var<workgroup> x: f32;"), "buffers");
    refused(&with("", "var x: sampler;"), "one of the engine's");
    refused(&with("", "var x: texture_2d<u32>;"), "texture_2d<f32>");
    refused(&with("", "var x: texture_storage_2d<rgba8unorm, write>;"), "texture_2d<f32>");
    refused(&with("", "/// [colour]\nvar x: texture_2d<f32>;"), "mark");
    refused(&with("discard;", ""), "alpha of 0");
    refused(&with("var x: array<f32, 5000>;", ""), "4 KiB");
    refused(&with("", "var<private> x: array<f32, 5000>;"), "4 KiB");
    refused(&with("", "var<private> x: array<f32, 2000000000>;"), "");
    refused(&with("var x: array<vec4<f32>, 2000000000>;", ""), "");
    refused(&with("let x = pe_left;", ""), "the engine's");
    // Nor a name of the author's own, even one that nothing uses.
    refused(&with("", "const pe_x = 1.0;"), "the engine's");
    for end in ["\r", "\u{b}", "\u{c}"] {
        refused(&with(&format!("// A comment that ends here:{end} pe_left = 9u;"), ""), "the engine's");
    }
    // The rest of what ends a comment is refused itself.
    for end in ["\u{85}", "\u{2028}", "\u{2029}"] {
        refused(&with(&format!("// A comment that ends here:{end} pe_left = 9u;"), ""), "invisible");
    }
    for blank in ["\u{85}", "\u{200e}", "\u{200f}", "\u{2028}", "\u{2029}"] {
        refused(&with(&format!("let x = 1u;{blank}pe_left = 9u;"), ""), "invisible");
    }
    refused(&with("", "/* no end"), "no end");
    refused(&with("", "\0"), "zero byte");
    refused(&" ".repeat(scan::MAX_SOURCE + 1), "256 KiB");
    // Not a word about a name in a comment.
    finish(&with("", "// pe_left ((((\n/* pe_ /* { */ ( */")).expect("comments are free");
}

#[test]
fn an_image_is_read_plainly_only_where_all_pixels_come_by() {
    let t = "var t: texture_2d<f32>;";
    let read = "let x = textureSample(t, smooth_repeat, p.uv);";
    finish(&with(&format!("if p.time > 1.0 {{ {read} }}"), t)).expect("in an `if` it is only a wrong colour");
    refused(&with(&format!("loop {{ {read} }}"), t), "in a loop");
    let helper = format!("{t}\nfn read(p: Pixel) -> vec4<f32> {{ return textureSample(t, smooth_repeat, p.uv); }}");
    refused(&with("loop { let x = read(p); }", &helper), "in a loop");
    refused(&with("loop { let x = dpdx(p.uv); }", ""), "in a loop");
    let level = "let x = textureSampleLevel(t, smooth_repeat, p.uv, 0.0);";
    finish(&with(&format!("loop {{ {level} }}"), t)).expect("with its level it works anywhere");
    let moved = "fn moved(v: Vertex) -> vec3<f32> { return textureSample(t, smooth_repeat, v.uv).xyz; }";
    refused(&with("", &format!("{t}\n{moved}")), "corners");
    let light =
        "fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32> { return textureSample(t, smooth_repeat, p.uv).xyz; }";
    refused(&with("", &format!("{t}\n{light}")), "one lamp after another");
}

#[test]
fn inputs_that_can_t_be_are_refused() {
    let inputs = |members: &str, defaults: &str| {
        with("", &format!("struct Inputs {{ {members} }}\nconst DEFAULTS = Inputs({defaults});"))
    };
    finish(&inputs("a: f32,", "1.0")).expect("one number");
    refused(&with("", "struct Inputs { a: f32 }"), "DEFAULTS");
    refused(&with("", "struct Inputs { a: f32 }\nconst DEFAULTS = 1.0;"), "DEFAULTS");
    refused(&inputs("größe: f32,", "1.0"), "`größe`: a name is");
    refused(&inputs("a: array<f32, 65>,", "array<f32, 65>()"), "at most 64");
    refused(&inputs("/// [color]\n a: f32,", "1.0"), "3 or 4");
    refused(&inputs("/// [0, x]\n a: f32,", "1.0"), "two numbers");
    refused(&inputs("/// [0, 1]\n a: bool,", "true"), "no range");
    refused(&inputs("/// [big]\n a: f32,", "1.0"), "the mark [big]");
    // Worked out by naga, not by the author.
    let f = finish(&inputs("a: vec3<f32>, b: f32,", "vec3<f32>(2.0) * 0.5, 1.0 + 2.0")).expect("worked out");
    let numbers: Vec<_> = f.inputs.iter().map(|i| i.what.clone()).collect();
    let f32s = |d: &[f32]| What::F32 { default: d.into(), color: false, range: None };
    assert_eq!(numbers, [f32s(&[1.0; 3]), f32s(&[3.0])]);
    // A long comment is cut between two letters.
    let f = finish(&inputs(&format!("/// {}\n a: f32,", "é".repeat(150)), "1.0")).expect("a long comment");
    assert_eq!(f.inputs[0].about, "é".repeat(100));
}

/// Even where the first look at the text misses it, no function of the author's can touch the budget.
#[test]
fn the_budget_is_out_of_reach_in_the_parsed_program_too() {
    for within in ["pe_left = 9u;", "let x = pe_left;", "let q = &pe_left; *q = 9u;", "pe_load(3u);"] {
        let text = with(&format!("other(); {within}"), "fn other() {}");
        let scanned = scan::Scanned::default();
        let whole = format!("{text}\n{HELPERS}\nfn pe_load(first: u32) {{}}\n");
        let r = Reading { text: &text, scanned, module: parse(&whole, &text).unwrap(), inputs: None };
        let fault = r.check_functions().expect_err(within);
        assert!(fault.what.contains("the engine's"), "{within}: {fault}");
    }
}

/// A fault is where the author wrote it, whatever is put after their text.
#[test]
fn a_fault_says_where() {
    let at = |f: Fault| (f.line, f.column);
    assert_eq!(at(refused("\n  fn surface(p: Pixel) -> Surface { return 1.0; }", "")).0, 2);
    assert_eq!(at(refused("// one\n// two\nlet x = 1;\n", "")).0, 3);
    let text = with("\n\n    let x = nothing;", "");
    assert_eq!(at(refused(&text, "nothing")), (4, 13));
    let text = with("", "\nvar<workgroup> x: f32;");
    assert_eq!(at(refused(&text, "buffers")).0, 2);
}

/// A comment is on the member after it, whichever of the others have one, in either way to write it.
#[test]
fn a_comment_belongs_to_the_member_after_it() {
    let text = "struct Inner { x: f32, /** Of y. */ y: f32, }
        struct Inputs {
            a: array<f32, 2>, // Not one for the inspector.
            /// [0, 1] Of b,
            /// on two lines: yes.
            b: f32,
            c: Inner,
            /// Of d.
            @align(16) d: vec3<f32>,
        }
        const DEFAULTS = Inputs(array<f32, 2>(), 0.5, Inner(), vec3<f32>());
        /// Not a member's.
        const OTHER = 1;";
    let f = finish(&with("", text)).unwrap_or_else(|e| panic!("{e}"));
    let abouts: Vec<_> = f.inputs.iter().map(|i| (&i.name[..], &i.about[..])).collect();
    let want = [("a", ""), ("b", "Of b, on two lines: yes."), ("c.x", ""), ("c.y", "Of y."), ("d", "Of d.")];
    assert_eq!(abouts, want);
}

/// The same text gives the same bytes: a machine remembers a shader's trial by them.
#[test]
fn the_same_text_gives_the_same_bytes() {
    let once = finish(WATER).unwrap_or_else(|e| panic!("{e}"));
    for _ in 0..3 {
        assert_eq!(finish(WATER).as_ref(), Ok(&once));
    }
}

/// The guide's example is a shader, the limits it names are these, and it shows the helpers without the engine's side.
#[test]
fn the_guide_says_what_is_so() {
    let guide = guide();
    let example = guide
        .split(
            "```wgsl
",
        )
        .nth(1)
        .and_then(|t| t.split("```").next())
        .expect("an example");
    let f = finish(example).unwrap_or_else(|e| panic!("{e}"));
    let names: Vec<_> = f.inputs.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["deep", "speed", "foam", "ripples"]);
    let digits = |n: u32| {
        let text = n.to_string();
        if n < 1_000 { text } else { format!("{},{}", &text[..text.len() - 3], &text[text.len() - 3..]) }
    };
    let numbers = u32::try_from(MOST_NUMBERS).unwrap();
    for (what, n) in [("run through once, at most ", MOST_ONCE), ("arrays of up to ", numbers)] {
        assert!(guide.contains(&format!("{what}{}", digits(n))), "{what}{n}");
    }
    assert!(guide.contains("fn layered_noise(") && guide.contains("struct Lamp {"));
    assert!(!guide.contains("pe_left") && HELPERS.contains(ENGINES_SIDE));
    assert!(guide.len() < 9_000, "{}: an agent reads all of it", guide.len());
}
