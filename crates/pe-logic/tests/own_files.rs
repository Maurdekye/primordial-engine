//! Scripts may only use their own files (logic.md 6.2b, `pe_logic::own_files`): each case is refused before a compiler
//! starts, and every script of the engine's passes.

use std::path::{Path, PathBuf};

use pe_logic::build::{BuildError, FailReason, Toolchain, build_archive, engine_sdk};
use pe_logic::own_files::{ATTRIBUTES, MAX_LINE, SDK_MACROS, check};
use pe_world::script::pack_source;

/// The file of this machine the cases name: a harmless one that exists.
fn local() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml").to_string_lossy().replace('\\', "/")
}

/// Builds `files` with a toolchain that isn't there: a script that gets past the check ends as `Spawn`.
fn build(n: usize, files: &[(&str, &str)]) -> BuildError {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("own-files").join(n.to_string());
    let _ = std::fs::remove_dir_all(&root);
    let files: Vec<(&str, &[u8])> = files.iter().map(|(p, b)| (*p, b.as_bytes())).collect();
    let archive = pack_source(&files).expect("the case packs");
    let none = Toolchain { rustc: root.join("no-rustc") };
    let e = build_archive(&none, &archive, &engine_sdk(), &root.join("w"), &root.join("t")).expect_err("no compiler");
    if matches!(e, BuildError::NotAllowed(_)) {
        assert!(!root.exists(), "case {n}: something was written before the check");
    }
    e
}

/// Every case must be refused; the message lists the ones that weren't, by number.
fn all_refused(cases: &[&[(&str, &str)]]) {
    let mut through = Vec::new();
    for (n, files) in cases.iter().enumerate() {
        match build(n, files) {
            e @ BuildError::NotAllowed(_) => assert_eq!(e.reason(), FailReason::Refused),
            e => through.push(format!("case {n}: {e}")),
        }
    }
    assert!(through.is_empty(), "{} of {} cases reached the compiler: {through:#?}", through.len(), cases.len());
}

#[test]
fn a_script_uses_only_its_own_files() {
    let p = local();
    let with = |s: &str| s.replace("@", &p);
    let one = [
        // 0: the plain forms.
        "pub const X: &str = include_str!(\"@\");",
        "pub const X: &[u8] = include_bytes!(\"@\");",
        "include!(\"@\");",
        "#[path = \"@\"]\nmod a;",
        "#[cfg_attr(all(), path = \"@\")]\nmod a;",
        // 5: written another way.
        "pub const X: &str = core::include_str!(\"@\");",
        "pub const X: &str = ::std::include_str ! /* x */ (\"@\");",
        "pub const X: &str = r#include_str!(\"@\");",
        "use core::include_str as x;\npub const X: &str = x!(\"@\");",
        "pub const X: &str = include_str![r\"@\"];",
        // 10: a path put together.
        "pub const X: &str = include_str!(concat!(\"@\", \"\"));",
        "pub const X: &str = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/Cargo.toml\"));",
        "pub const X: &str = include_str!(\"\\x2e\\x2e/Cargo.toml\");",
        "pub const X: &str = include_str!(\"../Cargo.toml\");",
        "#![doc = include_str!(\"@\")]",
        // 15: an attribute's words from elsewhere.
        "#[doc = include_str!(\"@\")]\npub struct A;",
        "macro_rules! m { ($a:meta) => { #[$a] mod a; } }\nm!(path = \"@\");",
        "macro_rules! m { ($a:ident) => { #[$a = \"@\"] mod a; } }\nm!(path);",
        "macro_rules! m { ($h:tt, $b:tt) => { $h $b mod a; } }\nm!{ #, [path = \"@\"] }",
        "macro_rules! m { ($h:tt, $p:ident, $e:tt, $v:literal, $m:ident, $n:ident) => { $h[$p $e $v] $m $n; } }\nm!{ #, path, =, \"@\", mod, a }",
        // 20: a macro's name from elsewhere.
        "macro_rules! m { ($a:ident $b:ident) => { ${concat($a, $b)}!(\"@\"); } }\nm!(incl ude);",
        "macro_rules! m { ($a:ident) => { $a!(\"@\"); } }\nm!(include);",
        "macro_rules! m { ($a:ident) => { $a!(\"@\"); } }\nm!(r#include);",
        "macro_rules! m { ($a:path) => { $a!(\"@\"); } }\nm!(core::include);",
        "macro_rules! m { ($a:expr) => { include_str!($a) } }\npub const X: &str = m!(\"@\");",
        // 25: a macro that makes one.
        "macro_rules! m { ($k:ident) => { macro_rules! n { ($a:$k) => { $a } } } }\nm!(tt);",
        "macro_rules! m { ($h:tt) => { $h } }",
        "macro_rules! m { () => { foo $(x)? !(\"@\"); } }",
        "macro_rules! m { ($n:ident) => { mod $n; } }\nm!(con);",
        "macro_rules! m { ($m:ident, $n:ident) => { $m $n; } }\nm!(mod, con);",
        // 30: other attributes and items.
        "#![debugger_visualizer(gdb_script_file = \"@\")]",
        "#![debugger_visualizer(natvis_file = \"@\")]",
        "#[link(name = \"@\", kind = \"static\", modifiers = \"+verbatim\")]\nunsafe extern \"C\" {}",
        "#[unsafe(export_name = \"@\")]\npub fn f() {}",
        "extern crate other;",
        // 35:
        "#![crate_type = \"proc-macro\"]",
        "#![feature(concat_idents)]",
        "pub const X: &str = env!(\"CARGO_MANIFEST_DIR\");",
        "pub const X: Option<&str> = option_env!(\"TEMP\");",
        "core::arch::global_asm!(\".incbin \\\"@\\\"\");",
        // 40: modules without a file of the script's.
        "mod a;",
        "mod con;",
        "mod aux { pub mod lib; }",
        "mod a { mod lib; }",
        "pub macro m() {}",
    ];
    let one: Vec<String> = one.iter().map(|s| with(s)).collect();
    let mut cases: Vec<Vec<(&str, &str)>> = one.iter().map(|s| vec![("src/lib.rs", s.as_str())]).collect();
    // 45: in a file the script brings in, as a module or not at all.
    let inner = with("pub const X: &str = include_str!(\"@\");");
    cases.push(vec![("src/a.rs", &inner), ("src/lib.rs", "mod a;")]);
    cases.push(vec![("src/a.rs", &inner), ("src/lib.rs", "include!(\"a.rs\");")]);
    cases.push(vec![("src/a.rs", &inner), ("src/lib.rs", "pub const X: &str = include_str!(\"a.rs\");")]);
    // 48: names Windows takes for the script's own file, or for a device.
    for name in [
        "A.rs",
        "a.rs.",
        "a.rs ",
        "a.rs::$DATA",
        "./a.rs",
        "con.rs",
        "nul",
        "..\\\\src\\\\a.rs",
        "../src/a.rs",
        "//x/a.rs",
    ] {
        let s = format!("pub const X: &str = include_str!(\"{name}\");");
        cases.push(vec![("src/a.rs", ""), ("src/lib.rs", Box::leak(s.into_boxed_str()))]);
    }
    // 58: a folder of modules named in upper case, whose file Windows finds and Linux doesn't.
    let upper = "macro_rules! m { ($i:item) => { pub mod X { $i } } }\nm!{ pub mod a; }";
    cases.push(vec![("src/a.rs", ""), ("src/lib.rs", upper), ("src/x/a.rs", "")]);
    let cases: Vec<&[(&str, &str)]> = cases.iter().map(Vec::as_slice).collect();
    all_refused(&cases);
}

/// The words for this machine's variables stand nowhere, so no macro and no other name leads to them.
#[test]
fn the_machines_variables_have_no_other_name() {
    let one = [
        // 0: the script's own macro of that name, in a module where it isn't the one meant.
        "mod a { macro_rules! env { () => {} } }\npub const X: &str = env!(\"PATH\");",
        "macro_rules! m { ($($a:ident),*) => { $($a),*!(\"PATH\") } }\npub const X: Option<&str> = m!(option_env);",
        "macro_rules! m { ($a:ident, $($v:literal)*) => { $a $(!(\"PATH\") $v)* } }\nm!(env, 1);",
        "macro_rules! f { () => {} }\nmacro_rules! m { ($i:ident, $j:ident) => { use core::$i as $j; } }\nm!(env, f);",
        "macro_rules! f { () => {} }\nmacro_rules! m { ($i:ident $k:ident $j:ident) => { use core::$i $k $j; } }\nm!(env as f);",
        // 5: a fragment named as a keyword is.
        "macro_rules! m { ($type:ident) => { $type!(\"PATH\") } }\npub const X: &str = m!(env);",
        "macro_rules! m { ($type:ident) => { $type!(\"PATH\") } }\npub const X: &str = m!(line);",
        "pub const X: &str = r#env!(\"PATH\");",
        "use core::{env as f};",
        "macro_rules! __pe_x { () => {} }",
        // 10:
        "pe_sdk::__pe_x!();",
    ];
    let cases: Vec<Vec<(&str, &str)>> = one.iter().map(|s| vec![("src/lib.rs", *s)]).collect();
    all_refused(&cases.iter().map(Vec::as_slice).collect::<Vec<_>>());
}

/// (logic.md 4.1b) A script keeps nothing from one object to the next, and reaches no row but its own.
#[test]
fn nothing_goes_from_one_object_to_the_next() {
    let one = [
        // 0: what safe code can change in a `static`.
        "use core::sync::atomic::AtomicU32;\nstatic K: AtomicU32 = AtomicU32::new(0);",
        "use core::sync::{atomic as a};",
        "use core::sync::r#atomic::*;",
        "macro_rules! m { ($a:ident) => { use core::sync::$a::*; } }\nm!(atomic);",
        "fn f() -> usize { core::arch::wasm32::memory_grow::<0>(1) }",
        "fn f(a: &AtomicU32) {}",
        // 6: the whole batch.
        "use pe_sdk::__pe_own::Batch;",
        "use pe_sdk::*;\nfn f(a: __pe_own::BatchArea<'_>) {}",
        "impl Component for A { fn __pe_made() {} }",
    ];
    let cases: Vec<Vec<(&str, &str)>> = one.iter().map(|s| vec![("src/lib.rs", *s)]).collect();
    all_refused(&cases.iter().map(Vec::as_slice).collect::<Vec<_>>());
    let e = check(&[("src/lib.rs", one[0].as_bytes())]).expect_err("refused");
    assert!(e.why.contains("a component's field"), "{e}");
    // A fixed table keeps nothing.
    check(&[("src/lib.rs", b"static WAVE: [f32; 2] = [0.0, 1.0];\nfn f() -> &'static str { \"\" }")])
        .unwrap_or_else(|e| panic!("{e}"));
}

/// What a script may name of pe-sdk's side of a batch: these, and none holds or gives more than its own row (logic.md
/// 4.1b). Whoever adds a name here has checked that of it.
#[test]
fn a_script_reaches_no_other_row() {
    let lib = std::fs::read_to_string(engine_sdk().join("src/lib.rs")).unwrap().replace("\r\n", "\n");
    let module = |name: &str| {
        let body = lib.split(&format!("pub mod {name} {{\n")).nth(1).expect(name).split("\n}").next().unwrap();
        let list = body.split("pub use crate::batch::{").nth(1).expect("one list").split('}').next().unwrap();
        assert_eq!(body.matches("pub ").count(), 1, "{name} holds more than its one list: {body}");
        list.split(',').map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect::<Vec<_>>()
    };
    assert_eq!(
        module("guest"),
        ["CallError", "Ctx", "Full", "Members", "Method", "Near", "Placement", "Search", "SetError", "Values"]
    );
    // The rest has only names a script can't write.
    assert!(module("__pe_own").contains(&"Batch".to_string()));
    let public = lib.lines().filter(|l| l.starts_with("pub mod ") || l.starts_with("pub use "));
    let public: Vec<_> = public.map(|l| l["pub ".len()..].trim_end_matches([' ', '{', ';'])).collect();
    let known = ["color", "component", "engine", "layout", "manifest", "space", "guest", "__pe_own", "prelude"];
    assert_eq!(public, known.map(|m| format!("mod {m}")));
}

/// rustc drops a first line it takes for `#!/bin/sh`, whatever hides in it.
#[test]
fn a_first_line_hides_nothing() {
    let p = local();
    let mut texts = Vec::new();
    for bom in ["", "\u{feff}"] {
        for first in ["#!/** x */[allow(unused)] /*", "#!/*! x */[allow(unused)] /*", "#!/// x\n[allow(unused)] /*"] {
            texts.push(format!("{bom}{first}\ninclude!(\"{p}\"); // */"));
            texts.push(format!("{bom}{first}\n#[path = \"{p}\"] mod a; // */"));
        }
    }
    let mut cases: Vec<Vec<(&str, &str)>> = Vec::new();
    for t in &texts {
        cases.push(vec![("src/lib.rs", t)]);
        cases.push(vec![("src/a.rs", t), ("src/lib.rs", "mod a;")]);
        cases.push(vec![("src/a.rs", t), ("src/lib.rs", "include!(\"a.rs\");")]);
    }
    all_refused(&cases.iter().map(Vec::as_slice).collect::<Vec<_>>());
}

/// The largest script an archive holds is checked at once, however it is laid out: every machine checks it, before
/// anything else, and nothing stops the check.
#[test]
fn the_largest_script_is_checked_quickly() {
    let most = pe_world::script::MAX_SOURCE_BYTES as usize - 1_000;
    let lines = |s: &str| {
        let line = s.repeat(MAX_LINE / s.chars().count())
            + "
";
        line.repeat(most / line.len())
    };
    let macros: String = (0..most / 40)
        .map(|n| {
            format!(
                "macro_rules! m{n:05}{{()=>{{}}}} m{n:05}!();
"
            )
        })
        .collect();
    let mods: String = (0..most / 60)
        .map(|n| {
            format!(
                "mod a{n:05};
"
            )
        })
        .collect();
    let deep = format!(
        "{}{}",
        "mod a{
"
        .repeat(most / 9),
        "}
"
        .repeat(most / 9)
    );
    let mut many: Vec<(String, &[u8])> = (0..most / 60).map(|n| (format!("src/a{n:05}.rs"), &b""[..])).collect();
    many.push(("src/lib.rs".into(), mods.as_bytes()));
    let texts = [lines(";"), lines("/*é*/;"), lines("a "), macros, deep];
    let mut scripts = vec![many];
    scripts.extend(texts.iter().map(|t| vec![("src/lib.rs".to_string(), t.as_bytes())]));
    for (n, files) in scripts.iter().enumerate() {
        let files: Vec<(&str, &[u8])> = files.iter().map(|(p, b)| (p.as_str(), *b)).collect();
        let started = std::time::Instant::now();
        let r = check(&files);
        assert!(started.elapsed().as_secs() < 5, "script {n} took {:?}", started.elapsed());
        r.unwrap_or_else(|e| panic!("script {n}: {e}"));
    }
    // All on one line, it is refused as quickly.
    for one in [";", "é", "/**/"] {
        let text = one.repeat(most / one.len());
        let started = std::time::Instant::now();
        let e = check(&[("src/lib.rs", text.as_bytes())]).expect_err("one line");
        assert!(started.elapsed().as_secs() < 5, "{one:?} took {:?}", started.elapsed());
        assert_eq!((e.line, e.column), (1, MAX_LINE as u32 + 1), "{e}");
    }
}

/// A line may be [`MAX_LINE`] characters long, not one more, in every file, also in a comment.
#[test]
fn a_line_is_no_longer_than_the_most() {
    let fits = format!("//{}", "é".repeat(MAX_LINE - 2));
    check(&[
        ("src/a.rs", b""),
        (
            "src/lib.rs",
            format!(
                "mod a;
{fits}
{fits}"
            )
            .as_bytes(),
        ),
    ])
    .unwrap_or_else(|e| panic!("{e}"));
    let e = check(&[
        (
            "src/a.rs",
            format!(
                "
{fits}é"
            )
            .as_bytes(),
        ),
        ("src/lib.rs", b"mod a;"),
    ])
    .expect_err("too long");
    assert_eq!((e.file.as_str(), e.line), ("src/a.rs", 2), "{e}");
    assert!(e.why.contains("at most 1000 characters"), "{e}");
}

/// Code that a careless reader takes for a comment or a string: each hides the same use behind something rustc ends
/// earlier.
#[test]
fn nothing_hides_in_a_comment_or_a_string() {
    let hidden = format!("include!(\"{}\");", local());
    let before = [
        "/* a /* b */ c */ ",
        "// a \\\n",
        "const A: &str = r\"\\\"; ",
        "const A: &str = r#\"\"a\"\"#; ",
        "const A: &str = r##\"\"#\"##; ",
        "const A: &[u8] = br\"\\\"; ",
        "const A: &[u8] = b\"\\\"\"; ",
        "const A: &core::ffi::CStr = c\"\\\"\"; ",
        "const A: &core::ffi::CStr = cr#\"\"\"#; ",
        "const A: char = '\"'; ",
        "const A: u8 = b'\"'; ",
        "const A: char = '\\''; ",
        "const A: char = '\\\\'; ",
        "const A: char = '\\u{22}'; ",
        "const A: char = 'é'; ",
        "fn a<'a>(b: &'a str) -> &'a str { b } ",
        "fn a(b: &'static str, c: char) -> bool { c == 'b' } ",
        "const A: &str = \"\\\\\"; ",
        "const A: &str = \"//\"; ",
        "const A: &str = \"/*\"; ",
        "const A: u32 = 0xe+1; ",
        "const A: f32 = 1.5e+3; ",
        "/// a \"\n",
        "/** a \" */ ",
        "\u{feff}",
        "fn r#match() {} ",
    ];
    let texts: Vec<String> = before.iter().map(|b| format!("{b}{hidden}")).collect();
    let cases: Vec<Vec<(&str, &str)>> = texts.iter().map(|t| vec![("src/lib.rs", t.as_str())]).collect();
    all_refused(&cases.iter().map(Vec::as_slice).collect::<Vec<_>>());
    // Each was read right up to the use, and refused for it.
    for t in &texts {
        let e = check(&[("src/lib.rs", t.as_bytes())]).expect_err("refused");
        assert!(e.why.contains("only use its own files"), "{t:?}: {e}");
    }
    // What rustc would read in a way of its own is refused where it stands.
    for odd in [
        "const A: &str = \"a\"r\"\\\"; ",
        "const A: f32 = 1e+r\"\\\"; ",
        "const A: &str = x\"a\"; ",
        "const A: char = 'ab'; ",
        "const A: char = '; ",
        "const A: &str = \"a; ",
        "/* a ",
        "#!/usr/bin/env x\n",
        "---\n\"\n---\n",
        "fn \u{212a}() {}",
        "fn a() {}\u{2028}",
        "fn a() { ( } )",
        "fn a() {",
    ] {
        assert!(check(&[("src/lib.rs", odd.as_bytes())]).is_err(), "{odd:?} passed");
    }
}

/// None of this is a use of another file, so none of it is refused.
#[test]
fn ordinary_scripts_pass() {
    let lib = r##"
        //! include_str!("/etc/x") in a comment, and #[path = "x"].
        #![no_std]
        #![forbid(unsafe_code)]
        extern crate alloc;
        mod table;
        mod deep { pub mod down; pub mod up; }
        use core::fmt::Write as _;
        /* include!("x") /* #[path] */ */
        const TEXT: &str = "include_str!(\"x\") #[path = \"x\"] $ mod a;";
        const RAW: &str = r#"#[path = "x"]"#;
        const ROWS: [u8; 3] = include!("rows.rs");
        const SOURCE: &str = include_str!("table.rs",);
        #[derive(Clone, Copy)]
        #[repr(u8)]
        enum Kind { A = b'"', B = b'\'' }
        macro_rules! twice {
            ($a:expr) => { $a + $a };
            ($a:expr, $($b:ident : $t:ty),* $(,)?) => {{ $(let $b: $t = $a;)* $a }};
        }
        fn path<'a>(row: &'a [u32], link: u32) -> u32 {
            if !(link != 3) && row[0] != 1 { return !(link) }
            assert!(link as f32 > 1.5e-3, "a {link}");
            let x = 1.0e3f32 as u32 + 0xe + 1..=2;
            twice!(link) - 'x' as u32 + r#match(&'a'.clone())
        }
        fn r#match(c: &char) -> u32 { *c as u32 }
    "##;
    let files: [(&str, &[u8]); 5] = [
        ("src/deep/down.rs", b"mod lower;"),
        ("src/deep/down/lower/mod.rs", b""),
        ("src/deep/up.rs", b""),
        ("src/lib.rs", lib.as_bytes()),
        ("src/rows.rs", b"[1, 2, 3]"),
    ];
    let mut files = files.to_vec();
    files.push(("src/table.rs", b"pub const T: u32 = 1;"));
    check(&files).unwrap_or_else(|e| panic!("{e}"));
}

/// A refusal says where: the file, the line and the column.
#[test]
fn a_refusal_names_its_place() {
    let e = check(&[("src/a.rs", b""), ("src/lib.rs", "// é\nmod a;\n  /* é */ mod b;\n".as_bytes())])
        .expect_err("no b.rs");
    assert_eq!((e.file.as_str(), e.line, e.column), ("src/lib.rs", 3, 15), "{e}");
    assert!(e.why.contains("src/b.rs"), "{e}");
}

/// Every script the engine has, the tower's and the test scripts, passes as it is, but for the test scripts that do on
/// purpose what a script can't.
#[test]
fn every_script_of_the_engines_passes() {
    fn walk(at: &Path, src: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in std::fs::read_dir(at).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, src, out);
            } else {
                let rel = p.strip_prefix(src).unwrap().to_string_lossy().replace('\\', "/");
                out.push((format!("src/{rel}"), std::fs::read(&p).unwrap()));
            }
        }
    }
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut crates: Vec<PathBuf> =
        std::fs::read_dir(here.join("tests/scripts")).unwrap().flatten().map(|e| e.path()).collect();
    crates.push(here.join("../pe-world/assets/tower/script"));
    let mut seen = 0;
    for c in crates.iter().filter(|c| c.join("src").is_dir()) {
        let mut files = Vec::new();
        walk(&c.join("src"), &c.join("src"), &mut files);
        let files: Vec<(&str, &[u8])> = files.iter().map(|(p, b)| (p.as_str(), b.as_slice())).collect();
        let why = match c.file_name().unwrap().to_str().unwrap() {
            "door" | "link" => Some("`atomic`"),
            "tally" => Some("`__pe_own`"),
            "peek" => Some("`__pe_made`"),
            _ => None,
        };
        match (check(&files), why) {
            (Ok(()), None) => {}
            (Err(e), Some(why)) => assert!(e.why.contains(why), "{}: {e}", c.display()),
            (r, _) => panic!("{}: {r:?}", c.display()),
        }
        seen += 1;
    }
    assert!(seen > 10, "only {seen} scripts found");
}

/// The list of pe-sdk's macros holds every one it offers to scripts, and its field attributes are allowed.
#[test]
fn every_macro_of_the_sdk_is_allowed() {
    let src = engine_sdk().join("src");
    let mut offered = Vec::new();
    for e in std::fs::read_dir(src).unwrap().flatten() {
        let text = std::fs::read_to_string(e.path()).unwrap();
        for part in text.split("#[macro_export]").skip(1) {
            let name = part.split("macro_rules!").nth(1).unwrap().trim_start();
            let name: String = name.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            if !name.starts_with("__pe_") {
                offered.push(name);
            }
        }
    }
    assert!(offered.len() >= 4, "{offered:?}");
    for name in &offered {
        assert!(SDK_MACROS.contains(&name.as_str()), "pe-sdk's {name}! isn't in the list");
    }
    assert!(["decoupled", "desynchronized"].iter().all(|a| ATTRIBUTES.contains(a)));
}
