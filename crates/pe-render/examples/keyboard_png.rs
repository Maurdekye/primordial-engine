//! The in-game keyboard as it is drawn, seen square on, to a PNG:
//! `cargo run -p pe-render --example keyboard_png -- <out.png> [language]`. Its images are the engine's own; the
//! background is a plain dark one.

use glam::DQuat;
use pe_render::keyboard::layout::{Key, Language};
use pe_render::keyboard::{Keyboard, Shown, Touch};
use pe_render::pose::{WorldPose, offset_vec};
use pe_seams::{HostTime, Offset, Pos};

fn main() {
    let mut args = std::env::args().skip(1);
    let out = args.next().expect("the PNG to write");
    let language = args.next().and_then(|c| Language::from_code(&c)).unwrap_or_default();
    let pose = WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY };
    let mut k = Keyboard::new(pose, 1.0, language);
    k.show(Shown { name: "Find".into(), text: "lan".into(), caret: 3 });
    let from = Pos::ORIGIN.checked_add(Offset([0.0, 0.0, 1.0])).expect("in range");
    let touch = |pointer, to: Pos, pressed, click| Touch {
        pointer,
        origin: from,
        dir: offset_vec(to - from).normalize(),
        pressed,
        click,
    };
    let (e, enter) = (k.key_point(Key::Char('e')), k.key_point(Key::Enter).expect("Enter"));
    let hand = touch(1, enter, false, false);
    // What the drawing thread makes itself, frame by frame: at opening, and while a held letter offers its accents.
    let t = std::time::Instant::now();
    pe_render::keyboard::make_ready(language);
    println!("three boards, made ahead: {:.2} ms", t.elapsed().as_secs_f64() * 1e3);
    let frame = |k: &mut Keyboard| {
        let t = std::time::Instant::now();
        k.overlays();
        t.elapsed().as_secs_f64() * 1e3
    };
    k.step(HostTime(0), &[hand]);
    println!("opening: {:.2} ms", frame(&mut k));
    if let Some(e) = e {
        k.step(HostTime(0), &[touch(0, e, true, true), hand]);
        k.show(Shown { name: "Find".into(), text: "lane".into(), caret: 4 });
        k.step(HostTime::from_millis(600), &[touch(0, e, true, false), hand]);
    } else {
        k.step(HostTime(0), &[hand]);
    }
    let (w, h, px) = (1600usize, 800usize, 2100.0);
    let after: Vec<String> = (0..12).map(|_| format!("{:.2}", frame(&mut k))).collect();
    println!("the frames after: {} ms", after.join(", "));
    let mut image = vec![[0.05f32, 0.09, 0.15]; w * h];
    for o in k.overlays() {
        let at = offset_vec(o.pose.pos - Pos::ORIGIN);
        for (i, p) in image.iter_mut().enumerate() {
            let x = ((i % w) as f64 - w as f64 / 2.0) / px - at.x;
            let y = (h as f64 / 2.0 - (i / w) as f64) / px - at.y;
            let (u, v) = (x / f64::from(o.size[0]) + 0.5, 0.5 - y / f64::from(o.size[1]));
            if (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v) {
                let (tx, ty) = ((u * f64::from(o.image.width)) as usize, (v * f64::from(o.image.height)) as usize);
                let t = &o.image.rgba[(ty * o.image.width as usize + tx) * 4..][..4];
                let a = f32::from(t[3]) / 255.0;
                for (c, t) in p.iter_mut().zip(t) {
                    *c = *c * (1.0 - a) + f32::from(*t) / 255.0 * a;
                }
            }
        }
    }
    let rgb: Vec<u8> = image.iter().flatten().map(|c| (c * 255.0).round() as u8).collect();
    let file = std::fs::File::create(&out).expect("the PNG's file");
    let mut e = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().and_then(|mut w| w.write_image_data(&rgb)).expect("the PNG");
    println!("{out}");
}
