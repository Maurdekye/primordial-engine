//! render.md 14, tests 1-3: the display layer (pure CPU), effects, and rates (D8) in a fake clock.

use std::sync::Arc;
use std::time::Duration;

use glam::{DQuat, DVec3};
use pe_render::camera::{Camera, DepthRange, Fov, ViewVolume};
use pe_render::display::{
    Controls, DisplayCounters, DisplayFrame, DisplayLayer, DisplaySettings, FrameInput, OwnHands,
};
use pe_render::drawn_time::DrawnTime;
use pe_render::effects::{EffectCommand, EffectGate, EffectSettings};
use pe_render::kept::SceneKeeper;
use pe_render::own_looks::{OwnLook, OwnLooks};
use pe_render::placements::{Placement, Placements, Space};
use pe_render::pose::{WorldPose, offset_vec};
use pe_render::present::Presenter;
use pe_render::scene::{DrawItem, Environment, Scene};
use pe_render::{DisplayHand, HandJoint, HandJoints, LocalPresentation};
use pe_seams::{
    BlobRef, DomainId, Drawn, Effect, EffectCause, EffectKey, EffectKind, Face, Frame, FrameView, Hand, Hash, Holder,
    HostTime, Light, LightKind, Material, MemberKey, ObjectClass, ObjectId, Offset, Pos, RigPose, RigTransform, Shape,
    Shows, ViewCounters, ViewFlags, ViewObject,
};

const NS: i64 = 1_000_000_000;

fn at(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).unwrap()
}

/// A small grey ball with a material of its own.
fn own_look(id: u128) -> Drawn {
    let material = Material { source: Some(ObjectId::from_u128(id)), ..Material::PLAIN };
    Drawn { material: Arc::new(material), ..Drawn::plain(Shape::Sphere { radius: 0.05 }, 0.05) }
}

fn ball(id: u128, p: Pos, v: [f32; 3]) -> ViewObject {
    ViewObject {
        id: ObjectId::from_u128(id),
        class: ObjectClass::World,
        pos: p,
        rotation: [0.0, 0.0, 0.0, 1.0],
        scale: [1.0; 3],
        linear_velocity: v,
        angular_velocity: [0.0; 3],
        shape: Some(Shape::Sphere { radius: 0.05 }),
        light: None,
        sound: None,
        drawn: Some(own_look(id)),
        face: None,
        file: None,
        radius: 0.05,
        hand_of: None,
        body_of: None,
        held_by: None,
        grip: None,
        fingers: None,
        flags: ViewFlags::default(),
        version: None,
    }
}

fn view(frame: u64, sim_time: HostTime, objects: Vec<ViewObject>) -> Arc<FrameView> {
    Arc::new(FrameView {
        frame: Frame(frame),
        domain: DomainId(0),
        sim_time,
        final_frame: None,
        health: pe_seams::Health::Agreed,
        local_rig: RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
        objects: objects.into(),
        effects: vec![],
        retracted: vec![],
        counters: ViewCounters::default(),
        changes: vec![],
        activations: Vec::new(),
        activations_retracted: Vec::new(),
        hits: Vec::new(),
        hits_from: None,
        unlisted_corrections: None,
        heads: Vec::new(),
        places: None,
    })
}

/// The frame's host time at `hz`, rounded to the nanosecond as a clock would give it.
fn frame_time(f: u64, hz: u32) -> HostTime {
    HostTime(((f as i128 * NS as i128) / hz as i128) as i64)
}

/// One camera at the origin looking down −Z.
fn volumes() -> Vec<ViewVolume> {
    vec![
        Camera::placed(
            WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY },
            Fov::symmetric(1.2, 1.6),
            DepthRange::DESKTOP,
        )
        .volume(),
    ]
}

fn dist(a: Pos, b: Pos) -> f64 {
    offset_vec(a - b).length()
}

/// `s` with every in-view correction above `E_cue` cued, however shallow its rollback: the rule before 2026-11-26,
/// for the tests of the cue's mechanics (D3's depth rule has its own test).
fn all_cued(s: DisplaySettings) -> DisplaySettings {
    DisplaySettings { cue_min_rollback: Duration::ZERO, ..s }
}

fn extrapolating() -> DisplaySettings {
    DisplaySettings { drawn_time: DrawnTime::Extrapolate { l_max: Duration::from_millis(80) }, ..Default::default() }
}

/// A display frame with every object of its view in it, those at rest too.
fn frame_of(layer: &mut DisplayLayer, input: FrameInput<'_>) -> DisplayFrame {
    let view = input.view.clone();
    let mut frame = layer.frame(input);
    frame.objects = frame.all(&view);
    frame
}

/// Drive a display at `display_hz` against a simulation at `sim_hz`: views are published 2 ms after their frame's
/// time, less `ahead` when the simulation runs that far ahead of the clock (B, app.md 3); each display frame is
/// rendered at its start and shown `lead` later. `world(f, t)` builds frame `f`'s objects.
struct Run {
    sim_hz: u32,
    display_hz: u32,
    lead: Duration,
    ahead: Duration,
}

impl Run {
    fn drive(
        &self,
        layer: &mut DisplayLayer,
        seconds: f64,
        world: &dyn Fn(u64, HostTime) -> Vec<ViewObject>,
        mut each: impl FnMut(HostTime, &pe_render::display::DisplayFrame),
    ) {
        let vols = volumes();
        let publish = 2_000_000;
        let mut published: Option<(u64, Arc<FrameView>)> = None;
        let frames = (seconds * self.display_hz as f64) as u64;
        for k in 10..frames {
            let render_at = HostTime((k as i128 * NS as i128 / self.display_hz as i128) as i64);
            // The newest frame whose view is published by now.
            let mut f = published.as_ref().map(|(f, _)| *f).unwrap_or(0);
            while frame_time(f + 1, self.sim_hz).0 + publish <= render_at.plus(self.ahead).0 {
                f += 1;
            }
            if published.as_ref().is_none_or(|(pf, _)| *pf != f) {
                let t = frame_time(f, self.sim_hz);
                published = Some((f, view(f, t, world(f, t))));
            }
            let v = published.as_ref().unwrap().1.clone();
            let local = LocalPresentation { display_time: render_at.plus(self.lead), hands: [None, None] };
            let out = frame_of(
                layer,
                FrameInput { view: &v, display_time: local.display_time, volumes: &vols, local: &local },
            );
            each(local.display_time, &out);
        }
    }
}

// ---- test 3: rates (D8) ------------------------------------------------------------------------------------------

/// Steady motion keeps a zero offset across every frame-view arrival, at every rate pair, under all three rules, and
/// the drawn pose's step is bounded by velocity × display period (review M3; render.md 14 test 3).
#[test]
fn steady_motion_never_hitches_at_any_rate_pair() {
    let v = [1.5f32, 0.0, -0.75];
    let w = [0.0f32, 2.0, 0.0];
    let speed = offset_vec(Offset([1.5, 0.0, -0.75])).length();
    let world = move |_f: u64, t: HostTime| {
        let s = t.0 as f64 / NS as f64;
        let mut o = ball(1, at(-2.0 + 1.5 * s, 0.0, -5.0 - 0.75 * s), v);
        o.angular_velocity = w;
        let q = DQuat::from_rotation_y(2.0 * s);
        o.rotation = [q.x as f32, q.y as f32, q.z as f32, q.w as f32];
        vec![o]
    };
    for rule in [
        DrawnTime::Extrapolate { l_max: Duration::from_millis(80) },
        DrawnTime::InterpolateLate { d_render: Duration::from_millis(70) },
        DrawnTime::present(60),
        DrawnTime::shown(Duration::ZERO, 60),
    ] {
        // The supported simulation range is 30-120 Hz (SimRate, @engine-architect): both ends, the default, and
        // two rates between.
        for sim_hz in [30, 60, 75, 90, 120] {
            // Present: two frames at this rate, and the caller passes its now as the display time (no lead). Shown: the
            // predicted display time, 46 ms on, with the simulation that lead plus two periods ahead (B, app.md 3).
            let period = Duration::from_nanos(1_000_000_000 / u64::from(sim_hz));
            let (rule, lead, ahead) = match rule {
                DrawnTime::Present { .. } => (DrawnTime::present(sim_hz), Duration::ZERO, Duration::ZERO),
                DrawnTime::Shown { .. } => {
                    let lead = Duration::from_millis(46);
                    (DrawnTime::shown(Duration::ZERO, sim_hz), lead, lead + 2 * period)
                }
                _ => (rule, Duration::from_millis(30), Duration::ZERO),
            };
            for display_hz in [72, 90, 120, 165] {
                let run = Run { sim_hz, display_hz, lead, ahead };
                let mut layer = DisplayLayer::new(DisplaySettings { drawn_time: rule, ..Default::default() });
                let mut last: Option<Pos> = None;
                let mut worst_step = 0.0f64;
                run.drive(&mut layer, 2.0, &world, |t, out| {
                    let o = &out.objects[0];
                    assert!(dist(o.pose.pos, o.target.pos) < 1e-9, "{rule:?} {sim_hz}/{display_hz}: offset");
                    assert!(o.cue.is_none());
                    if t.0 < NS / 4 {
                        return; // warm-up: (b) needs a history before t_draw has views on both sides
                    }
                    if let Some(p) = last {
                        worst_step = worst_step.max(dist(o.pose.pos, p));
                    }
                    last = Some(o.pose.pos);
                });
                let c = layer.counters();
                assert_eq!(
                    (c.corrections, c.extrapolation_misses, c.cues),
                    (0, 0, 0),
                    "{rule:?} {sim_hz}/{display_hz}"
                );
                // Shown with the simulation far enough ahead: every frame between two views, never guessed past them.
                assert_eq!(c.drawn_past_newest, 0, "{rule:?} {sim_hz}/{display_hz}");
                let bound = speed / display_hz as f64 + 1e-6;
                assert!(worst_step <= bound, "{rule:?} {sim_hz}/{display_hz}: step {worst_step} > {bound}");
                assert!(c.views_taken > 0);
            }
        }
    }
}

/// Present's cap adds the measured display period (render.md 7): the median of the last 15 intervals, clamped to
/// 240-40 Hz, and the clamp's top before the first interval, so neither a first frame nor a long hitch inflates it
/// (@coordinator-opus).
#[test]
fn the_measured_display_period_ignores_a_hitch_and_is_clamped() {
    let v = view(1, HostTime(0), vec![ball(1, at(0.0, 0.0, -5.0), [0.0; 3])]);
    let vols = volumes();
    let mut layer = DisplayLayer::new(DisplaySettings { drawn_time: DrawnTime::present(60), ..Default::default() });
    let frame = |layer: &mut DisplayLayer, t: i64| {
        let local = LocalPresentation { display_time: HostTime(t), hands: [None, None] };
        frame_of(layer, FrameInput { view: &v, display_time: local.display_time, volumes: &vols, local: &local });
    };
    let top = Duration::from_nanos((NS / 40) as u64);
    assert_eq!(layer.display_period(), top, "before any frame: the clamp's top");
    frame(&mut layer, 0);
    assert_eq!(layer.display_period(), top, "nothing measured after one frame");
    // One interval of a whole second: clamped to 40 Hz.
    frame(&mut layer, NS);
    assert_eq!(layer.display_period(), top);
    // 90 Hz frames with 500 ms hitches among them (7 of the last 15 intervals at most): the median stays at the
    // display's period.
    let p = NS / 90;
    let mut t = NS;
    for k in 0..20 {
        t += if k % 3 == 0 { NS / 2 } else { p };
        frame(&mut layer, t);
    }
    assert_eq!(layer.display_period(), Duration::from_nanos(p as u64));
    // A faster display than 240 Hz is clamped to it.
    for _ in 0..15 {
        t += 1_000_000;
        frame(&mut layer, t);
    }
    assert_eq!(layer.display_period(), Duration::from_nanos((NS / 240) as u64));
}

/// Gravity under X8 (a): velocity-only extrapolation misses every tick by about g × tick × span. Those misses blend
/// and count, but none reaches `E_cue`, so a falling ball never shows a cue.
#[test]
fn a_falling_ball_misses_by_less_than_a_hands_width() {
    let world = |_f: u64, t: HostTime| {
        let s = t.0 as f64 / NS as f64;
        let mut o = ball(1, at(0.0, 10.0 - 4.905 * s * s, -5.0), [0.0, (-9.81 * s) as f32, 0.0]);
        o.radius = 0.05;
        vec![o]
    };
    let run = Run { sim_hz: 60, display_hz: 90, lead: Duration::from_millis(50), ahead: Duration::ZERO };
    let mut layer = DisplayLayer::new(extrapolating());
    let mut worst = 0.0f64;
    run.drive(&mut layer, 1.0, &world, |_, out| {
        let o = &out.objects[0];
        worst = worst.max(dist(o.pose.pos, o.target.pos));
        assert!(o.cue.is_none());
    });
    let c = layer.counters();
    assert!(c.extrapolation_misses > 0, "gravity is a miss under velocity extrapolation");
    assert!(c.extrapolation_error_max < 0.10 && c.cues == 0, "{c:?}");
    // Measured, for the record (render.md 13: extrapolation_error is reported apart).
    eprintln!(
        "falling ball, 60 Hz sim, 90 Hz display, 50 ms lead: miss max {:.4} m, drawn-target max {worst:.4} m",
        c.extrapolation_error_max
    );
}

// ---- test 1: the display layer ------------------------------------------------------------------------------------

/// Arrivals at 60 Hz on a 120 Hz display, with an object at rest; `jump(f)` gives frame f's displacement.
/// One display frame of a correction run: its time, the frame view's frame, the drawn and target positions, and
/// whether the cue is on.
type Row = (HostTime, u64, Pos, Pos, bool);

fn correction_run(settings: DisplaySettings, place: Pos, jumps: &[(u64, [f64; 3])]) -> (DisplayLayer, Vec<Row>) {
    correction_run_at(settings, place, jumps, |_| 0)
}

/// [`correction_run`], each corrected view of frame f saying its rollback went `depth(f)` frames deep
/// (`counters.deepest_rollback`, since the view before it).
fn correction_run_at(
    settings: DisplaySettings,
    place: Pos,
    jumps: &[(u64, [f64; 3])],
    depth: impl Fn(u64) -> u64,
) -> (DisplayLayer, Vec<Row>) {
    let mut layer = DisplayLayer::new(settings);
    let vols = volumes();
    let mut rows = Vec::new();
    let mut off = [0.0f64; 3];
    let mut cur: Option<Arc<FrameView>> = None;
    for k in 0..240u64 {
        let now = HostTime(k as i64 * NS / 120);
        let f = k / 2;
        if cur.as_ref().is_none_or(|v| v.frame.0 != f) {
            let mut corrected = false;
            for (jf, d) in jumps {
                if *jf == f {
                    for a in 0..3 {
                        off[a] += d[a];
                    }
                    corrected = true;
                }
            }
            let mut o = ball(1, place.checked_add(Offset(off)).unwrap(), [0.0; 3]);
            if corrected {
                o.flags = o.flags.with(ViewFlags::CORRECTED);
            }
            let mut v = view(f, frame_time(f, 60), vec![o]);
            if corrected {
                Arc::make_mut(&mut v).counters.deepest_rollback = depth(f);
            }
            cur = Some(v);
        }
        let v = cur.clone().unwrap();
        let local = LocalPresentation { display_time: now, hands: [None, None] };
        let out = frame_of(&mut layer, FrameInput { view: &v, display_time: now, volumes: &vols, local: &local });
        let o = &out.objects[0];
        rows.push((now, f, o.pose.pos, o.target.pos, o.cue.is_some()));
    }
    (layer, rows)
}

#[test]
fn a_correction_blends_to_the_target_within_t_blend_without_overshoot() {
    let place = at(0.0, 0.0, -4.0);
    let (layer, rows) = correction_run(extrapolating(), place, &[(30, [0.04, 0.0, 0.0])]);
    let i = rows.iter().position(|r| r.1 == 30).unwrap();
    // At the arrival the drawn pose has not moved.
    assert!(dist(rows[i].2, rows[i - 1].2) < 1e-12);
    // Monotone toward the target, never past it (the x axis carries the whole correction).
    let x = |p: Pos| offset_vec(p - Pos::ORIGIN).x;
    let mut prev = x(rows[i].2);
    for r in &rows[i..] {
        let xi = x(r.2);
        assert!(xi >= prev - 1e-12 && xi <= x(r.3) + 1e-12, "overshoot or reversal");
        prev = xi;
    }
    // Reaches the target within T_blend of the correction (100 ms = 12 frames at 120 Hz).
    assert!(dist(rows[i + 12].2, rows[i + 12].3) < 1e-12);
    assert!(dist(rows[i + 11].2, rows[i + 11].3) > 0.0);
    let c = layer.counters();
    assert_eq!((c.corrections, c.cues, c.cueless_large_corrections), (1, 0, 0));
}

#[test]
fn a_mid_blend_correction_never_jumps() {
    let place = at(0.0, 0.0, -4.0);
    let (_, rows) = correction_run(extrapolating(), place, &[(30, [0.04, 0.0, 0.0]), (32, [-0.03, 0.02, 0.0])]);
    let (_, alone) = correction_run(extrapolating(), place, &[(30, [0.04, 0.0, 0.0])]);
    let i = rows.iter().position(|r| r.1 == 32).unwrap();
    // At the second arrival the drawn pose is exactly where the first blend alone puts it.
    assert!(dist(rows[i].2, alone[i].2) < 1e-12, "the second arrival moved the drawn pose");
    assert!(dist(rows[i].2, rows[i].3) > 0.01, "mid-blend");
    let j = rows.iter().position(|r| r.1 == 30).unwrap();
    for w in rows[j..].windows(2) {
        // Continuous: no step larger than the blend can make in one display frame.
        assert!(dist(w[1].2, w[0].2) < 0.012, "step {}", dist(w[1].2, w[0].2));
    }
}

/// Review M1: with a rotational correction mid-blend, a second one about another axis leaves the drawn rotation
/// unchanged at its arrival, and the drawn rotation still reaches the target.
#[test]
fn a_mid_blend_rotational_correction_never_turns() {
    let run = |second: bool| {
        let mut layer = DisplayLayer::new(extrapolating());
        let vols = volumes();
        let mut out = Vec::new();
        let mut cur: Option<Arc<FrameView>> = None;
        for k in 0..120u64 {
            let now = HostTime(k as i64 * NS / 120);
            let f = k / 2;
            if cur.as_ref().is_none_or(|v| v.frame.0 != f) {
                let mut q = DQuat::IDENTITY;
                if f >= 30 {
                    q = DQuat::from_rotation_x(20f64.to_radians()) * q;
                }
                if second && f >= 32 {
                    q = DQuat::from_rotation_y(20f64.to_radians()) * q;
                }
                let mut o = ball(1, at(0.0, 0.0, -4.0), [0.0; 3]);
                o.radius = 0.3;
                o.rotation = [q.x as f32, q.y as f32, q.z as f32, q.w as f32];
                if f == 30 || (second && f == 32) {
                    o.flags = o.flags.with(ViewFlags::CORRECTED);
                }
                cur = Some(view(f, frame_time(f, 60), vec![o]));
            }
            let v = cur.clone().unwrap();
            let local = LocalPresentation { display_time: now, hands: [None, None] };
            let fr = frame_of(&mut layer, FrameInput { view: &v, display_time: now, volumes: &vols, local: &local });
            out.push((f, fr.objects[0].pose.rot, fr.objects[0].target.rot));
        }
        out
    };
    let (two, one) = (run(true), run(false));
    let i = two.iter().position(|r| r.0 == 32).unwrap();
    let turn = two[i].1.angle_between(one[i].1).to_degrees();
    assert!(turn < 1e-4, "the second arrival turned the drawn rotation by {turn} degrees");
    assert!(two[i].1.angle_between(two[i].2).to_degrees() > 5.0, "mid-blend");
    let last = two.last().unwrap();
    assert!(last.1.angle_between(last.2) < 1e-6, "reaches the target");
}

#[test]
fn every_in_view_correction_above_e_cue_has_a_cue() {
    // A deterministic spread of sizes, in and out of view.
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut expected = 0;
    let mut checked = 0;
    for case in 0..40 {
        let in_view = case % 2 == 0;
        let place = if in_view { at(0.0, 0.0, -4.0) } else { at(0.0, 0.0, 6.0) };
        let size = 0.002 + rnd() * 1.6;
        let d = [size * 0.6, size * 0.8, 0.0];
        let (layer, rows) = correction_run(all_cued(extrapolating()), place, &[(30, d)]);
        let c = layer.counters();
        let i = rows.iter().position(|r| r.1 == 30).unwrap();
        let large = in_view && size > 0.10;
        assert_eq!(rows[i].4, large, "case {case} size {size:.3} in_view {in_view}");
        assert_eq!(c.cueless_large_corrections, 0);
        if !in_view && size > 1.0 {
            assert_eq!(c.jumps_out_of_view, 1, "out of view above E_snap jumps");
            assert!(dist(rows[i].2, rows[i].3) < 1e-12);
        }
        if in_view {
            assert_eq!(c.snaps_in_view, 0);
        }
        expected += large as u32;
        checked += 1;
    }
    assert!(expected > 5 && checked == 40);
}

/// D3 since the user's ruling (2026-11-26): a 30 cm correction in view is cued only when its view's
/// rollback went deeper than `CUE_MIN_ROLLBACK` (0.5 s, 30 frames at 60 Hz). At 30 frames or fewer it blends to its
/// place as before, with no outline and no ghost, and counts as withheld, never as cueless.
#[test]
fn only_a_rollback_deeper_than_half_a_second_carries_the_cue() {
    assert_eq!(pe_render::display::CUE_MIN_ROLLBACK, Duration::from_millis(500));
    let place = at(0.0, 0.0, -4.0);
    for (depth, cued) in [(0, false), (12, false), (30, false), (31, true), (90, true)] {
        let (layer, rows) = correction_run_at(extrapolating(), place, &[(30, [0.3, 0.0, 0.0])], |_| depth);
        let c = layer.counters();
        assert_eq!(rows.iter().any(|r| r.4), cued, "depth {depth}: {c:?}");
        assert_eq!((c.corrections, c.cues, c.cues_withheld), (1, cued as u64, !cued as u64), "depth {depth}: {c:?}");
        assert_eq!((c.cueless_large_corrections, c.snaps_in_view), (0, 0), "depth {depth}: {c:?}");
        let last = rows.last().unwrap();
        assert!(dist(last.2, last.3) < 1e-9, "depth {depth}: it still blends to its place");
    }
    // Zero restores the old rule: every in-view correction above E_cue is cued, however shallow.
    let all = DisplaySettings { cue_min_rollback: Duration::ZERO, ..extrapolating() };
    let (layer, rows) = correction_run_at(all, place, &[(30, [0.3, 0.0, 0.0])], |_| 0);
    assert!(rows.iter().any(|r| r.4) && layer.counters().cues == 1);
}

/// After a deep rollback's view, later shallow corrections are uncued: a view's depth is its own (pe-replica resets
/// `deepest_rollback` at each view since @shader-reviewer's High on 66d1ccb0), so one deep rollback never turns the
/// cue back on for the rest of the run.
#[test]
fn a_deep_rollback_cues_its_own_view_only() {
    let place = at(0.0, 0.0, -4.0);
    let jumps = [(20, [0.3, 0.0, 0.0]), (50, [-0.3, 0.0, 0.0]), (80, [0.0, 0.3, 0.0])];
    let (layer, rows) = correction_run_at(extrapolating(), place, &jumps, |f| if f == 20 { 33 } else { 4 });
    let c = layer.counters();
    assert_eq!((c.corrections, c.cues, c.cues_withheld, c.cueless_large_corrections), (3, 1, 2, 0), "{c:?}");
    let cued: Vec<u64> = rows.iter().filter(|r| r.4).map(|r| r.1).collect();
    assert!(!cued.is_empty() && cued.iter().all(|&f| (20..50).contains(&f)), "cued at frames {cued:?}");
}

#[test]
fn the_controls_bite() {
    let place = at(0.0, 0.0, -4.0);
    let s = |controls| DisplaySettings { controls, ..all_cued(extrapolating()) };
    let (layer, _) =
        correction_run(s(Controls { blend: false, ..Controls::default() }), place, &[(30, [0.04, 0.0, 0.0])]);
    assert_eq!(layer.counters().snaps_in_view, 1, "blending off must show as snaps in view");
    let (layer, _) = correction_run(s(Controls { cue: false, ..Controls::default() }), place, &[(30, [0.3, 0.0, 0.0])]);
    assert_eq!(layer.counters().cueless_large_corrections, 1, "the cue off must count as cueless");
}

/// D4: the own hand and the held ball carry no offset, through a correction and a hold lost to a race; the control
/// that blends the own hand makes `own_error` non-zero.
#[test]
fn own_hands_and_held_objects_are_never_corrected() {
    for correct_own in [false, true] {
        let settings =
            DisplaySettings { controls: Controls { correct_own, ..Controls::default() }, ..all_cued(extrapolating()) };
        let mut layer = DisplayLayer::new(settings);
        let vols = volumes();
        let me = MemberKey([7; 32]);
        let hand_id = ObjectId::from_u128(10);
        let mut cues_on_ball = 0;
        let mut last_ball: Option<Pos> = None;
        for k in 0..120u64 {
            let now = HostTime(k as i64 * NS / 120);
            let f = k / 2;
            let t = frame_time(f, 60);
            // The simulated hand drifts (late-latching draws it elsewhere), and is corrected at frame 20.
            let hx = 0.2 + if f >= 20 { 0.15 } else { 0.0 };
            let mut hand = ball(10, at(hx, 0.1, -0.5), [0.0; 3]);
            hand.hand_of = Some((me, Hand::Right));
            hand.flags = ViewFlags::OWN_HAND.with(if f == 20 { ViewFlags::CORRECTED } else { ViewFlags::default() });
            let mut b = if f < 40 {
                let mut b = ball(1, at(hx, 0.1, -0.6), [0.0; 3]);
                b.held_by = Some(Holder { member: me, hand: hand_id });
                b.flags = ViewFlags::HELD_LOCAL;
                b
            } else {
                // Lost the race at frame 40: the winner has it 40 cm away.
                ball(1, at(hx + 0.4, 0.1, -0.6), [0.0; 3])
            };
            if f == 40 {
                b.flags = b.flags.with(ViewFlags::CORRECTED);
            }
            let mut v = Arc::unwrap_or_clone(view(f, t, vec![hand, b]));
            if f == 40 {
                v.effects.push(Effect {
                    key: EffectKey {
                        frame: Frame(40),
                        cause: EffectCause::Physics,
                        object: ObjectId::from_u128(1),
                        kind: EffectKind::GrabLost,
                        ordinal: 0,
                    },
                    at: at(0.0, 0.0, 0.0),
                    own: true,
                    resimulated: false,
                    trigger_arrived: None,
                    data: Default::default(),
                });
            }
            let v = Arc::new(v);
            let local = LocalPresentation {
                display_time: now,
                hands: [
                    None,
                    Some(DisplayHand {
                        pose: RigPose { position: [0.25, 0.1, -0.5], orientation: [0.0, 0.0, 0.0, 1.0] },
                        joints: None,
                        grip: None,
                    }),
                ],
            };
            let out = frame_of(&mut layer, FrameInput { view: &v, display_time: now, volumes: &vols, local: &local });
            let h = out.objects.iter().find(|o| o.id == hand_id).unwrap();
            let bo = out.objects.iter().find(|o| o.id == ObjectId::from_u128(1)).unwrap();
            if !correct_own {
                // The hand is drawn at the late-latched pose (an f32 rig pose, hence 1e-6).
                assert!(dist(h.pose.pos, at(0.25, 0.1, -0.5)) < 1e-6);
                if f < 40 {
                    // The held ball at the hand's drawn pose times the grip offset (10 cm in front of the hand).
                    assert!(dist(bo.pose.pos, at(0.25, 0.1, -0.6)) < 1e-6, "held ball at {:?}", bo.pose.pos);
                }
                if f == 40 && k % 2 == 0 {
                    // The hold ended: the ball leaves the hand from where it was drawn.
                    assert!(dist(bo.pose.pos, last_ball.unwrap()) < 1e-12);
                }
            }
            cues_on_ball += (f >= 40 && bo.cue.is_some()) as u32;
            last_ball = Some(bo.pose.pos);
        }
        let c = layer.counters();
        if correct_own {
            assert!(c.own_error > 0.1, "blending the own hand must show in own_error: {c:?}");
        } else {
            assert_eq!(c.own_error, 0.0, "{c:?}");
            assert_eq!(c.hold_ends, 1);
            assert_eq!(c.hand_offs, 0, "a lost grab is no hand-off: {c:?}");
            assert!(cues_on_ball > 0, "a lost grab carries its cue (D7)");
        }
    }
}

/// Step 0 of the release fix (@item:primordial-engine/letting-go-in-vr-the-ball-flies-at-once-with-no-g;
/// @coordinator-opus): a release in VR as the display layer shows it. The world is drawn under Present
/// (VR's default, the engine's present), and the own hand `lead` later, as pe-xr late-latches it. A hand at (0, 0.1)
/// swings away from the camera along −z, speeding up evenly over 0.15 s to `v` from 0.5 s, then steady. It holds a
/// ball 10 cm ahead of it, tightly, as a perfectly stiff hold would. The simulation (60 Hz, each view published 2 ms
/// after its frame's time) lets go 0.25 s into the swing, and the ball flies on at the hand's speed. The display runs
/// at 144 Hz. Prints, per lead and speed: the gap at the hold end, whether it was cued, the drawn ball's steps after
/// the release in units of the hand's step, how far it is drawn behind the hand's path, and the counters.
#[test]
#[ignore = "a measurement (step 0 of the release fix): prints, asserts nothing"]
fn measure_the_hand_off_at_a_release() {
    let me = MemberKey([7; 32]);
    let hand_id = ObjectId::from_u128(10);
    let (t0, speeding, t_open) = (0.5, 0.15, 0.75);
    for lead_ms in [0.0, 46.0] {
        for v in [3.5, 8.0, 12.0] {
            let a = v / speeding;
            // How far the hand has gone along −z at `t` seconds, and its speed.
            let travel = |t: f64| {
                let u = (t - t0).max(0.0);
                if u < speeding { 0.5 * a * u * u } else { 0.5 * a * speeding * speeding + v * (u - speeding) }
            };
            let speed = |t: f64| ((t - t0).max(0.0) * a).min(v);
            let hand_z = |t: f64| -0.5 - travel(t);
            let secs = |h: HostTime| h.0 as f64 / NS as f64;
            let world = |f: u64| {
                let t = secs(frame_time(f, 60));
                let mut hand = ball(10, at(0.0, 0.1, hand_z(t)), [0.0, 0.0, -speed(t) as f32]);
                hand.hand_of = Some((me, Hand::Right));
                hand.flags = ViewFlags::OWN_HAND;
                let held = t < t_open;
                let z = if held { hand_z(t) - 0.1 } else { hand_z(t_open) - 0.1 - v * (t - t_open) };
                let mut b = ball(1, at(0.0, 0.1, z), [0.0, 0.0, -(if held { speed(t) } else { v }) as f32]);
                if held {
                    b.held_by = Some(Holder { member: me, hand: hand_id });
                    b.flags = ViewFlags::HELD_LOCAL;
                }
                view(f, frame_time(f, 60), vec![hand, b])
            };
            let mut layer =
                DisplayLayer::new(DisplaySettings { drawn_time: DrawnTime::present(60), ..Default::default() });
            let vols = volumes();
            let mut published: Option<(u64, Arc<FrameView>)> = None;
            let mut last: Option<(f64, bool)> = None; // (drawn z, held) at the last display frame
            let (mut gap, mut cued, mut first_free) = (None, false, None::<f64>);
            let mut steps = Vec::new();
            let mut behind = Vec::new();
            for k in 0..(1.4 * 144.0) as u64 {
                let now = HostTime((k as i128 * NS as i128 / 144) as i64);
                let mut f = published.as_ref().map(|(f, _)| *f).unwrap_or(0);
                while frame_time(f + 1, 60).0 + 2_000_000 <= now.0 {
                    f += 1;
                }
                if published.as_ref().is_none_or(|(pf, _)| *pf != f) {
                    published = Some((f, world(f)));
                }
                let v_now = published.as_ref().unwrap().1.clone();
                let held = v_now.object(ObjectId::from_u128(1)).is_some_and(|o| o.held_by.is_some());
                let hz = hand_z(secs(now) + lead_ms / 1000.0) as f32;
                let local = LocalPresentation {
                    display_time: now,
                    hands: [
                        None,
                        Some(DisplayHand {
                            pose: RigPose { position: [0.0, 0.1, hz], orientation: [0.0, 0.0, 0.0, 1.0] },
                            joints: None,
                            grip: None,
                        }),
                    ],
                };
                let out =
                    frame_of(&mut layer, FrameInput { view: &v_now, display_time: now, volumes: &vols, local: &local });
                let bo = out.objects.iter().find(|o| o.id == ObjectId::from_u128(1)).expect("the ball is drawn");
                let z = (bo.pose.pos - Pos::ORIGIN).0[2];
                if let Some((lz, was_held)) = last {
                    if was_held && !held && gap.is_none() {
                        gap = Some(((bo.target.pos - Pos::ORIGIN).0[2] - lz).abs());
                        first_free = Some(secs(now));
                    }
                    if !held {
                        // The step along the swing (−z), in units of the hand's step at `v`.
                        steps.push((lz - z) / (v / 144.0));
                        let since = secs(now) - first_free.unwrap_or(secs(now));
                        // Where a ball that left the drawn hand at `v` would be: 10 cm ahead of the hand's path.
                        let path = hand_z(secs(now) + lead_ms / 1000.0) - 0.1;
                        behind.push((since, z - path));
                    }
                }
                cued |= !held && bo.cue.is_some();
                last = Some((z, held));
            }
            let shown: Vec<String> = steps.iter().take(48).step_by(3).map(|s| format!("{s:.2}")).collect();
            let at_ms = |ms: f64| {
                behind
                    .iter()
                    .find(|(t, _)| *t >= ms / 1000.0)
                    .map(|(_, d)| format!("{:.1}", d * 100.0))
                    .unwrap_or_default()
            };
            let c = layer.counters();
            println!(
                "lead {lead_ms} ms, v {v} m/s: hold-end gap {:.3} m, cued {cued}; steps after release (x hand step, \
                 every 3rd) [{}]; slowest {:.2}; behind the hand's path at +0/+50/+100/+200/+300 ms: {}/{}/{}/{}/{} cm; \
                 counters: hold_ends {}, corrections {}, cues {}, visible_error_max {:.3}",
                gap.unwrap_or(f64::NAN),
                shown.join(" "),
                steps.iter().cloned().fold(f64::INFINITY, f64::min),
                at_ms(0.0),
                at_ms(50.0),
                at_ms(100.0),
                at_ms(200.0),
                at_ms(300.0),
                c.hold_ends,
                c.corrections,
                c.cues,
                c.visible_error_max
            );
        }
    }
}

/// What one release in [`release_run`] did: the display's counters, whether the first free frame drew the ball at its
/// target (no blend), the slowest step after the release in units of the hand's step, and whether a cue showed.
struct Released {
    counters: pe_render::display::DisplayCounters,
    snapped: bool,
    slowest: f64,
    cued: bool,
}

/// [`measure_the_hand_off_at_a_release`]'s swing at `v`, with the hands drawn `lead_ms` after the world (Present). The
/// view that lets go marks the ball `RELEASED_LOCAL` if `released_local` (pe-app does, for its own `Release`), and
/// `CORRECTED` if `corrected`.
fn release_run(lead_ms: f64, v: f64, released_local: bool, corrected: bool) -> Released {
    let me = MemberKey([7; 32]);
    let (t0, speeding, t_open): (f64, f64, f64) = (0.5, 0.15, 0.75);
    let a = v / speeding;
    let travel = |t: f64| {
        let u = (t - t0).max(0.0);
        if u < speeding { 0.5 * a * u * u } else { 0.5 * a * speeding * speeding + v * (u - speeding) }
    };
    let speed = |t: f64| ((t - t0).max(0.0) * a).min(v);
    let hand_z = |t: f64| -0.5 - travel(t);
    let secs = |h: HostTime| h.0 as f64 / NS as f64;
    let open_frame = (t_open * 60.0).ceil() as u64;
    let world = |f: u64| {
        let t = secs(frame_time(f, 60));
        let mut hand = ball(10, at(0.0, 0.1, hand_z(t)), [0.0, 0.0, -speed(t) as f32]);
        hand.hand_of = Some((me, Hand::Right));
        hand.flags = ViewFlags::OWN_HAND;
        let held = t < t_open;
        let z = if held { hand_z(t) - 0.1 } else { hand_z(t_open) - 0.1 - v * (t - t_open) };
        let mut b = ball(1, at(0.0, 0.1, z), [0.0, 0.0, -(if held { speed(t) } else { v }) as f32]);
        if held {
            b.held_by = Some(Holder { member: me, hand: ObjectId::from_u128(10) });
            b.flags = ViewFlags::HELD_LOCAL;
        } else if f == open_frame {
            if released_local {
                b.flags = b.flags.with(ViewFlags::RELEASED_LOCAL);
            }
            if corrected {
                b.flags = b.flags.with(ViewFlags::CORRECTED);
            }
        }
        view(f, frame_time(f, 60), vec![hand, b])
    };
    let mut layer =
        DisplayLayer::new(DisplaySettings { drawn_time: DrawnTime::present(60), ..all_cued(Default::default()) });
    let vols = volumes();
    let mut published: Option<(u64, Arc<FrameView>)> = None;
    let (mut last, mut snapped, mut slowest, mut cued) = (None::<(f64, bool)>, None, f64::INFINITY, false);
    for k in 0..(1.4 * 144.0) as u64 {
        let now = HostTime((k as i128 * NS as i128 / 144) as i64);
        let mut f = published.as_ref().map(|(f, _)| *f).unwrap_or(0);
        while frame_time(f + 1, 60).0 + 2_000_000 <= now.0 {
            f += 1;
        }
        if published.as_ref().is_none_or(|(pf, _)| *pf != f) {
            published = Some((f, world(f)));
        }
        let v_now = published.as_ref().unwrap().1.clone();
        let held = v_now.object(ObjectId::from_u128(1)).is_some_and(|o| o.held_by.is_some());
        let hz = hand_z(secs(now) + lead_ms / 1000.0) as f32;
        let hand = DisplayHand {
            pose: RigPose { position: [0.0, 0.1, hz], orientation: [0.0, 0.0, 0.0, 1.0] },
            joints: None,
            grip: None,
        };
        let local = LocalPresentation { display_time: now, hands: [None, Some(hand)] };
        let out = frame_of(&mut layer, FrameInput { view: &v_now, display_time: now, volumes: &vols, local: &local });
        let bo = out.objects.iter().find(|o| o.id == ObjectId::from_u128(1)).expect("the ball is drawn");
        let z = (bo.pose.pos - Pos::ORIGIN).0[2];
        if let Some((lz, was_held)) = last
            && !held
        {
            if was_held && snapped.is_none() {
                snapped = Some(dist(bo.pose.pos, bo.target.pos) < 1e-9);
            } else {
                slowest = slowest.min((lz - z) / (v / 144.0));
            }
        }
        cued |= !held && bo.cue.is_some();
        last = Some((z, held));
    }
    Released { counters: layer.counters(), snapped: snapped.expect("released"), slowest, cued }
}

/// D4's hand-off (render.md 8; @item:primordial-engine/letting-go-in-vr-the-ball-flies-at-once-with-no-g): a hold the
/// player's own `Release` ended (`RELEASED_LOCAL`, not `CORRECTED`) is never a correction. The ball goes straight to
/// its simulated pose, with no blend and no cue, and leaves at full speed: no later step is slower than the hand's.
/// The gap is counted on its own: one clock (the hands drawn at the world's time) leaves none; VR's Present, with the
/// hands drawn 46 ms ahead, leaves the lead × the speed, the jump B removes. A release marked `CORRECTED` too (a replay
/// moved the ball as it let go) is a correction as before, cued above `E_cue`.
#[test]
fn an_own_release_is_a_hand_off_with_no_blend_and_no_cue() {
    for (lead_ms, v) in [(0.0, 3.5), (0.0, 8.0), (46.0, 3.5), (46.0, 8.0)] {
        let r = release_run(lead_ms, v, true, false);
        let c = &r.counters;
        assert_eq!(
            (c.hold_ends, c.hand_offs, c.corrections, c.cues),
            (1, 1, 0, 0),
            "lead {lead_ms} ms, {v} m/s: {c:?}"
        );
        assert!(r.snapped && !r.cued, "drawn at its target at once, with no cue: lead {lead_ms} ms, {v} m/s");
        assert!(
            r.slowest > 0.98,
            "never slower than the hand after the release: {} (lead {lead_ms} ms, {v} m/s)",
            r.slowest
        );
        let expected = v * lead_ms / 1000.0;
        assert!(
            (c.hand_off_gap_max - expected).abs() < 0.01,
            "the gap is the lead × the speed: {} m, expected {expected} m (lead {lead_ms} ms, {v} m/s)",
            c.hand_off_gap_max
        );
    }
    // Corrected as it let go: a correction, from where it was drawn, cued above E_cue (D3, D7).
    let r = release_run(46.0, 8.0, true, true);
    let c = &r.counters;
    assert_eq!((c.hold_ends, c.hand_offs, c.corrections, c.cues), (1, 0, 1, 1), "{c:?}");
    assert!(!r.snapped && r.cued);
    // Not the player's release (a lost race or a lapsed claim): as before.
    let r = release_run(46.0, 8.0, false, false);
    assert_eq!((r.counters.hand_offs, r.counters.corrections, r.counters.cues), (0, 1, 1), "{:?}", r.counters);
}

/// D4's break-away (render.md 8; @item:primordial-engine/tight-hold-for-light-objects-capped-by-a-per-pla): a held
/// object the simulation keeps more than `BREAK_AWAY` from its place in the hand and that touches something
/// (`HELD_AWAY` and `HELD_BLOCKED`: a ball held against a wall the hand has gone through) is drawn where it is
/// simulated, not at the drawn hand, still with no offset and no cue. Away but touching nothing (`HELD_AWAY` alone: it
/// lags its place, too heavy or too fast to follow), it stays at the drawn hand at its simulated offset from the
/// simulated hand (@item:primordial-engine/friend-test-11-27-feedback-held-object-arc-still). Back in its place it is
/// drawn at the hand again, a jump of the hand's lead.
#[test]
fn a_held_object_kept_from_its_place_is_drawn_where_it_is() {
    let me = MemberKey([7; 32]);
    let mut layer = DisplayLayer::new(DisplaySettings { drawn_time: DrawnTime::present(60), ..Default::default() });
    let vols = volumes();
    // The hand's body at z -0.5 holds the ball 10 cm on; the tracked hand is drawn 20 cm further on.
    let world = |f: u64, flags: ViewFlags| {
        let mut hand = ball(10, at(0.0, 0.1, -0.5), [0.0; 3]);
        hand.hand_of = Some((me, Hand::Right));
        hand.flags = ViewFlags::OWN_HAND;
        let mut b = ball(1, at(0.0, 0.1, -0.6), [0.0; 3]);
        b.held_by = Some(Holder { member: me, hand: ObjectId::from_u128(10) });
        b.flags = flags;
        view(f, frame_time(f, 60), vec![hand, b])
    };
    let drawn = DisplayHand {
        pose: RigPose { position: [0.0, 0.1, -0.7], orientation: [0.0, 0.0, 0.0, 1.0] },
        joints: None,
        grip: None,
    };
    let (held, away) = (ViewFlags::HELD_LOCAL, ViewFlags::HELD_LOCAL.with(ViewFlags::HELD_AWAY));
    let blocked = away.with(ViewFlags::HELD_BLOCKED);
    for (f, flags) in [(1, held), (2, held), (3, blocked), (4, blocked), (5, away), (6, held)] {
        let v = world(f, flags);
        let now = HostTime(frame_time(f, 60).0 + 2_000_000);
        let local = LocalPresentation { display_time: now, hands: [None, Some(drawn)] };
        let out = frame_of(&mut layer, FrameInput { view: &v, display_time: now, volumes: &vols, local: &local });
        let b = out.objects.iter().find(|o| o.id == ObjectId::from_u128(1)).expect("the ball is drawn");
        let z = (b.pose.pos - Pos::ORIGIN).0[2];
        if flags == blocked {
            assert!(dist(b.pose.pos, b.target.pos) < 1e-9, "frame {f}: blocked, drawn where simulated, at z {z}");
        } else {
            assert!((z + 0.8).abs() < 1e-6, "frame {f}: drawn at the hand at its simulated offset, at z {z}");
        }
        assert!(b.cue.is_none(), "frame {f}: no cue");
    }
    let c = layer.counters();
    assert_eq!((c.own_error, c.corrections, c.hold_ends), (0.0, 0, 0), "never corrected, never a hold end: {c:?}");
}

/// X8 (b): a correction blends too, from when the drawn time reaches the corrected view, instead of showing as one
/// simulation period of fast motion; in view above `E_cue` it carries the cue.
#[test]
fn under_interpolation_a_correction_blends_and_cues() {
    let settings = DisplaySettings {
        drawn_time: DrawnTime::InterpolateLate { d_render: Duration::from_millis(60) },
        ..all_cued(Default::default())
    };
    let mut layer = DisplayLayer::new(settings);
    let vols = volumes();
    let mut rows = Vec::new();
    let mut cur: Option<Arc<FrameView>> = None;
    for k in 0..240u64 {
        let now = HostTime(k as i64 * NS / 120);
        let f = k / 2;
        if cur.as_ref().is_none_or(|v| v.frame.0 != f) {
            let mut o = ball(1, at(if f >= 30 { 0.5 } else { 0.0 }, 0.0, -4.0), [0.0; 3]);
            if f == 30 {
                o.flags = o.flags.with(ViewFlags::CORRECTED);
            }
            cur = Some(view(f, frame_time(f, 60), vec![o]));
        }
        let v = cur.clone().unwrap();
        let local = LocalPresentation { display_time: now, hands: [None, None] };
        let out = frame_of(&mut layer, FrameInput { view: &v, display_time: now, volumes: &vols, local: &local });
        rows.push((out.objects[0].pose.pos, out.objects[0].cue.is_some()));
    }
    for w in rows.windows(2) {
        assert!(dist(w[1].0, w[0].0) < 0.1, "a 50 cm correction shown as a jump of {}", dist(w[1].0, w[0].0));
    }
    assert!(rows.iter().any(|r| r.1));
    let c = layer.counters();
    assert_eq!((c.corrections, c.cueless_large_corrections, c.extrapolation_misses), (1, 0, 0), "{c:?}");
    assert!(dist(rows.last().unwrap().0, at(0.5, 0.0, -4.0)) < 1e-12);
}

/// A switch of the drawn-time rule away from an interpolating one and back (pe-app's simulate-ahead switch;
/// @neon-reviewer's Medium on the switch): a correction still waiting for the drawn time when the rule leaves
/// interpolation is dropped with its stand-in pose. Kept, nothing would drain it until the rule came back, and then it
/// would extrapolate its old base over the whole time between: seconds of motion shown as one jump.
#[test]
fn a_rule_switch_drops_the_corrections_waiting_for_the_drawn_time() {
    let late = DrawnTime::InterpolateLate { d_render: Duration::from_millis(200) };
    let mut layer = DisplayLayer::new(DisplaySettings { drawn_time: late, ..all_cued(Default::default()) });
    let vols = volumes();
    // A ball moving at 1 m/s along x, corrected by 0.5 m at frame 30.
    let at_frame = |f: u64| {
        let x = f as f64 / 60.0 + if f >= 30 { 0.5 } else { 0.0 };
        let mut o = ball(1, at(x, 0.0, -4.0), [1.0, 0.0, 0.0]);
        if f == 30 {
            o.flags = o.flags.with(ViewFlags::CORRECTED);
        }
        view(f, frame_time(f, 60), vec![o])
    };
    let mut cur: Option<Arc<FrameView>> = None;
    let mut before_back = None;
    let mut drawn = Vec::new();
    for k in 0..720u64 {
        // The rule: interpolating, then Present from the display frame after the corrected view arrived (its
        // correction still waiting for the drawn time, 200 ms back), for 3 s, then interpolating again.
        if k == 61 {
            layer.set_drawn_time(DrawnTime::present(60));
        }
        if k == 420 {
            before_back = Some(layer.counters().corrections);
            layer.set_drawn_time(late);
        }
        let now = HostTime(k as i64 * NS / 120);
        let f = k / 2;
        if cur.as_ref().is_none_or(|v| v.frame.0 != f) {
            cur = Some(at_frame(f));
        }
        let v = cur.clone().unwrap();
        let local = LocalPresentation { display_time: now, hands: [None, None] };
        let out = frame_of(&mut layer, FrameInput { view: &v, display_time: now, volumes: &vols, local: &local });
        drawn.push((k, out.objects[0].pose.pos, out.objects[0].cue.is_some()));
    }
    // Back on the interpolating rule, nothing old is applied: no correction or cue from frame 30's, which the drawn
    // time passed long ago, and the ball moves on smoothly.
    let corrections = layer.counters().corrections;
    assert_eq!(Some(corrections), before_back, "a correction after switching back: {:?}", layer.counters());
    for w in drawn.windows(2).filter(|w| w[0].0 >= 420) {
        let step = dist(w[1].1, w[0].1);
        assert!(step < 0.1, "a jump of {step} m at display frame {} after switching back", w[1].0);
        assert!(!w[1].2, "a cue at display frame {} after switching back", w[1].0);
    }
}

// ---- test 2: effects --------------------------------------------------------------------------------------------

fn effect(frame: u64, own: bool, resimulated: bool, trigger_arrived: Option<HostTime>) -> Effect {
    Effect {
        key: EffectKey {
            frame: Frame(frame),
            cause: EffectCause::Physics,
            object: ObjectId::from_u128(1),
            kind: EffectKind::ContactBegin,
            ordinal: 0,
        },
        at: Pos::ORIGIN,
        own,
        resimulated,
        trigger_arrived,
        data: Default::default(),
    }
}

fn with_effects(frame: u64, effects: Vec<Effect>, retracted: Vec<EffectKey>) -> FrameView {
    let mut v = Arc::unwrap_or_clone(view(frame, frame_time(frame, 60), vec![]));
    v.effects = effects;
    v.retracted = retracted;
    v
}

fn plays(c: &[EffectCommand]) -> usize {
    c.iter().filter(|c| matches!(c, EffectCommand::Play(_))).count()
}

#[test]
fn a_replayed_key_fires_once_and_a_retracted_one_stops() {
    let mut g = EffectGate::new(EffectSettings::default());
    let e = effect(100, false, false, None);
    assert_eq!(plays(&g.take(&with_effects(100, vec![e.clone()], vec![]), 60, frame_time(100, 60))), 1);
    // A replay re-publishes the same key: not played again.
    let mut again = e.clone();
    again.resimulated = true;
    again.trigger_arrived = Some(frame_time(101, 60));
    assert_eq!(plays(&g.take(&with_effects(103, vec![again], vec![]), 60, frame_time(103, 60))), 0);
    let out = g.take(&with_effects(104, vec![], vec![e.key]), 60, frame_time(104, 60));
    assert_eq!(out, vec![EffectCommand::Stop(e.key)]);
    assert_eq!(g.counters().replays_suppressed, 1);
}

#[test]
fn freshness_plays_a_late_push_once_and_a_merge_never() {
    let mut g = EffectGate::new(EffectSettings::default());
    // A remote push arriving 0.6 s after its frame re-simulates a collision: it sounds once.
    let late = effect(200, false, true, Some(frame_time(200, 60).plus(Duration::from_millis(600))));
    assert_eq!(plays(&g.take(&with_effects(240, vec![late], vec![]), 60, frame_time(240, 60))), 1);
    // A cause arriving 1.2 s after the frame: past T_effect_lag.
    let stale = EffectKey { ordinal: 1, ..effect(300, false, true, None).key };
    let mut e = effect(300, false, true, Some(frame_time(300, 60).plus(Duration::from_millis(1200))));
    e.key = stale;
    assert_eq!(plays(&g.take(&with_effects(380, vec![e], vec![]), 60, frame_time(380, 60))), 0);
    // A 60 s merge: re-simulated effects with no newly arrived cause never play.
    let merge: Vec<Effect> = (0..50)
        .map(|i| {
            let mut e = effect(1000 + i, false, true, None);
            e.key.ordinal = 9;
            e
        })
        .collect();
    assert_eq!(plays(&g.take(&with_effects(4600, merge, vec![]), 60, frame_time(4600, 60))), 0);
    assert_eq!(g.counters().stale_dropped, 51);
}

#[test]
fn own_effects_play_at_once_and_others_wait_d_effect() {
    let mut g = EffectGate::new(EffectSettings { d_effect: Duration::from_millis(50), ..Default::default() });
    let mine = EffectKey { ordinal: 1, ..effect(10, true, false, None).key };
    let mut own = effect(10, true, false, None);
    own.key = mine;
    let other = effect(10, false, false, None);
    let now = frame_time(10, 60);
    assert_eq!(plays(&g.take(&with_effects(10, vec![own, other], vec![]), 60, now)), 1);
    assert_eq!(plays(&g.due(now.plus(Duration::from_millis(49)))), 0);
    assert_eq!(plays(&g.due(now.plus(Duration::from_millis(50)))), 1);
}

/// Under Shown the simulation runs ahead of the moment drawn (B, app.md 3): a sound or a haptic pulse, own or another
/// member's, waits until the drawn time reaches its frame, then plays once (@coordinator-opus). The
/// presenter passes the drawn time to the gate.
#[test]
fn an_effect_waits_for_the_drawn_time_to_reach_its_frame() {
    let mut g = EffectGate::new(EffectSettings::default());
    let mine = EffectKey { ordinal: 1, ..effect(10, true, false, None).key };
    let mut own = effect(10, true, false, None);
    own.key = mine;
    let other = effect(10, false, false, None);
    // The view of frame 10 arrives while the drawn time is still 4.5 frames before it.
    let frame = frame_time(10, 60);
    let early = HostTime(frame.0 - 75_000_000);
    assert_eq!(plays(&g.take(&with_effects(10, vec![own, other], vec![]), 60, early)), 0);
    assert_eq!(plays(&g.due(HostTime(frame.0 - 1))), 0, "not before the frame is drawn");
    assert_eq!(plays(&g.due(frame)), 2, "both at the frame that shows them");
    assert_eq!(plays(&g.due(frame.plus(Duration::from_millis(5)))), 0, "once");
}

/// Shown with the simulation not far enough ahead (a frame whose lead exceeds the simulation's): each object is moved
/// from the newest view by its velocity for at most `l_max`, never held, and the display layer counts the frame.
#[test]
fn under_shown_a_frame_past_the_newest_view_is_moved_on_and_counted() {
    let v = [1.5f32, 0.0, 0.0];
    let world = move |_f: u64, t: HostTime| vec![ball(1, at(-2.0 + 1.5 * (t.0 as f64 / NS as f64), 0.0, -5.0), v)];
    let rule = DrawnTime::shown(Duration::ZERO, 60);
    let mut layer = DisplayLayer::new(DisplaySettings { drawn_time: rule, ..Default::default() });
    // Shown 20 ms after render, the simulation only 10 ms ahead: every frame's drawn time is past the newest view.
    let run = Run { sim_hz: 60, display_hz: 90, lead: Duration::from_millis(20), ahead: Duration::from_millis(10) };
    let mut moved_on = 0;
    run.drive(&mut layer, 1.0, &world, |_, out| {
        let o = &out.objects[0];
        assert!(dist(o.pose.pos, o.target.pos) < 1e-9);
        if out.span > 0.0 {
            moved_on += 1;
            assert!(out.span <= 2.0 / 60.0 + 1e-9, "at most l_max: {}", out.span);
        }
    });
    let c = layer.counters();
    assert!(
        c.drawn_past_newest > 0 && c.drawn_past_newest == moved_on,
        "{} counted, {moved_on} moved on",
        c.drawn_past_newest
    );
    assert!(c.drawn_past_newest_max > 0.0 && c.drawn_past_newest_max < 0.05, "{}", c.drawn_past_newest_max);
    assert_eq!((c.corrections, c.cues), (0, 0));
}

/// After a gap (render.md 3): a ball that moved 2 m in the lost views blends from where it was drawn, never jumps,
/// carries the cue, and reaches its target; under both X8 rules.
#[test]
fn after_a_gap_every_object_blends_from_its_drawn_pose() {
    for drawn_time in [DrawnTime::default(), DrawnTime::InterpolateLate { d_render: Duration::from_millis(50) }] {
        let settings = DisplaySettings { drawn_time, ..all_cued(Default::default()) };
        let mut layer = DisplayLayer::new(settings);
        let vols = volumes();
        let local = |t: HostTime| LocalPresentation { display_time: t, hands: [None, None] };
        let a = at(0.0, 0.0, -3.0);
        let b = at(2.0, 0.0, -3.0);
        // Views at 60 Hz, displayed at 90 Hz, for 0.2 s at A.
        let mut last_drawn = None;
        let frame_at = |layer: &mut DisplayLayer, v: &Arc<FrameView>, t: HostTime| {
            let f = frame_of(layer, FrameInput { view: v, display_time: t, volumes: &vols, local: &local(t) });
            f.objects[0].clone()
        };
        let mut views = Vec::new();
        for i in 0..12u64 {
            views.push(view(i, frame_time(i, 60), vec![ball(1, a, [0.0; 3])]));
        }
        let mut t_ms = 0;
        for v in &views {
            for _ in 0..2 {
                t_ms += 11;
                let d = frame_at(&mut layer, v, HostTime(t_ms * 1_000_000 + 60_000_000));
                last_drawn = Some(d.pose.pos);
            }
        }
        // A 0.5 s stall, then a view of frame 42 with the ball at B; the views between are lost.
        layer.gap();
        let after = view(42, frame_time(42, 60), vec![ball(1, b, [0.0; 3])]);
        let mut prev = last_drawn.unwrap();
        let mut cued = false;
        for i in 0..30 {
            let t = HostTime((t_ms + 500 + i * 11) * 1_000_000 + 60_000_000);
            let mut next = view(42 + i as u64 / 2, frame_time(42 + i as u64 / 2, 60), vec![ball(1, b, [0.0; 3])]);
            if i == 0 {
                next = after.clone();
            }
            let d = frame_at(&mut layer, &next, t);
            let step = offset_vec(d.pose.pos - prev).length();
            assert!(step <= 0.10 || d.cue.is_some(), "{drawn_time:?} frame {i}: an uncued step of {step} m");
            cued |= d.cue.is_some();
            prev = d.pose.pos;
            if i == 0 {
                assert!(offset_vec(d.pose.pos - a).length() < 1e-9, "{drawn_time:?}: nothing moves at the gap");
            }
        }
        assert!(cued, "{drawn_time:?}: the 2 m correction carries the cue");
        assert!(offset_vec(prev - b).length() < 1e-6, "{drawn_time:?}: the ball reaches B");
        let c = layer.counters();
        assert_eq!((c.gaps, c.snaps_in_view, c.cueless_large_corrections), (1, 0, 0), "{drawn_time:?}: {c:?}");
    }
}

/// A gap whose batch holds many views (a stall, then 250 ms of views at once) and a ball that starts falling inside it:
/// the blend aims at the pose the frame draws, after the whole batch, so the ball never drops uncued (test 6 found
/// 54 cm under X8 (b) when the blend aimed at the batch's first view).
#[test]
fn a_gap_blends_to_the_pose_after_the_whole_batch() {
    for drawn_time in [DrawnTime::default(), DrawnTime::InterpolateLate { d_render: Duration::from_millis(50) }] {
        let mut layer = DisplayLayer::new(DisplaySettings { drawn_time, ..all_cued(Default::default()) });
        let vols = volumes();
        let local = |t: HostTime| LocalPresentation { display_time: t, hands: [None, None] };
        // At rest 3 m up and 6 m ahead (in view) until frame 30, then falling at 3.6 m/s (6 cm a frame at 60 Hz): the batch's
        // first view matches the last drawn pose, and its later views carry the fall.
        let fall = |f: u64| {
            let k = f.saturating_sub(30) as f64;
            let v = if f >= 30 { -3.6 } else { 0.0 };
            view(f, frame_time(f, 60), vec![ball(1, at(0.0, 3.0 - 0.06 * k, -6.0), [0.0, v, 0.0])])
        };
        let shown = |f: u64| HostTime(frame_time(f, 60).0 + 60_000_000);
        let mut prev = None;
        for f in 0..10 {
            let d = frame_of(
                &mut layer,
                FrameInput { view: &fall(f), display_time: shown(f), volumes: &vols, local: &local(shown(f)) },
            );
            prev = Some(d.objects[0].pose.pos);
        }
        // Frames 10..=27 are lost; 28..=42 arrive in one batch; the frame draws at frame 42's time.
        layer.gap();
        for f in 28..42 {
            layer.take(&fall(f), shown(42), &vols);
        }
        let mut prev = prev.unwrap();
        for (i, f) in (42..50).enumerate() {
            let t = HostTime(shown(42).0 + i as i64 * 11_000_000);
            let d =
                frame_of(&mut layer, FrameInput { view: &fall(f), display_time: t, volumes: &vols, local: &local(t) });
            let o = &d.objects[0];
            let step = dist(o.pose.pos, prev);
            assert!(step <= 0.10 || o.cue.is_some(), "{drawn_time:?} frame {f}: an uncued step of {step} m");
            prev = o.pose.pos;
        }
        assert_eq!(layer.counters().gaps, 1);
    }
}

/// Under X8 (b), a gap's batch that holds a re-published frame marked `CORRECTED` (a late push): the correction still
/// blends with its cue when the drawn time reaches it (test 6 found uncued jumps of up to 2 m when the flags inside a
/// gap's batch were ignored).
#[test]
fn under_interpolation_a_correction_inside_a_gaps_batch_still_blends() {
    let settings = DisplaySettings {
        drawn_time: DrawnTime::InterpolateLate { d_render: Duration::from_millis(50) },
        ..all_cued(Default::default())
    };
    let mut layer = DisplayLayer::new(settings);
    let vols = volumes();
    let local = |t: HostTime| LocalPresentation { display_time: t, hands: [None, None] };
    let (a, b) = (at(0.0, 0.0, -6.0), at(1.5, 0.9, -6.0));
    let still = |f: u64, p: Pos| view(f, frame_time(f, 60), vec![ball(1, p, [0.0; 3])]);
    let corrected = |f: u64, p: Pos| {
        let mut o = ball(1, p, [0.0; 3]);
        o.flags = ViewFlags::default().with(ViewFlags::CORRECTED);
        view(f, frame_time(f, 60), vec![o])
    };
    let shown = |f: u64| HostTime(frame_time(f, 60).0 + 60_000_000);
    let mut prev = None;
    for f in 0..10 {
        let d = frame_of(
            &mut layer,
            FrameInput { view: &still(f, a), display_time: shown(f), volumes: &vols, local: &local(shown(f)) },
        );
        prev = Some(d.objects[0].pose.pos);
    }
    // Frames 10..=27 lost; the batch: 28..=40 at A, 40 again at B (the push arrived late), 41 at B.
    layer.gap();
    for f in 28..=40 {
        layer.take(&still(f, a), shown(36), &vols);
    }
    layer.take(&corrected(40, b), shown(36), &vols);
    let last = still(41, b);
    let mut prev = prev.unwrap();
    let mut cued = false;
    for i in 0..40 {
        let t = HostTime(shown(36).0 + i * 11_000_000);
        let d = frame_of(&mut layer, FrameInput { view: &last, display_time: t, volumes: &vols, local: &local(t) });
        let o = &d.objects[0];
        let step = dist(o.pose.pos, prev);
        assert!(step <= 0.10 || o.cue.is_some(), "frame {i}: an uncued step of {step} m");
        cued |= o.cue.is_some();
        prev = o.pose.pos;
    }
    assert!(cued, "the late push is cued");
    assert!(dist(prev, b) < 1e-6, "the ball reaches B");
}

/// At a gap, an effect that was playing and final before it plays on; one not yet final, whose retraction may have
/// been in the lost views, stops (render.md D6 and 3; @coordinator-opus).
#[test]
fn a_gap_stops_only_effects_whose_retraction_may_be_lost() {
    use pe_render::effects::EffectGate;
    let mut gate = EffectGate::new(EffectSettings::default());
    let keyed = |frame: u64, ordinal: u32| {
        let mut e = effect(frame, true, false, None);
        e.key.ordinal = ordinal;
        e
    };
    // Frame 10's effect plays and goes final (final_frame 20); frame 24's plays, not yet final.
    let mut v = with_effects(10, vec![keyed(10, 0)], vec![]);
    v.final_frame = Some(Frame(5));
    assert_eq!(plays(&gate.take(&v, 60, frame_time(10, 60))), 1);
    let mut v = with_effects(24, vec![keyed(24, 1)], vec![]);
    v.final_frame = Some(Frame(20));
    assert_eq!(plays(&gate.take(&v, 60, frame_time(24, 60))), 1);
    // A gap; the newest view lists neither.
    let mut newest = with_effects(60, vec![], vec![]);
    newest.final_frame = Some(Frame(55));
    let stops: Vec<EffectKey> = gate
        .gap(&newest)
        .into_iter()
        .filter_map(|c| match c {
            EffectCommand::Stop(k) => Some(k),
            EffectCommand::Play(_) => None,
        })
        .collect();
    assert_eq!(stops, vec![keyed(24, 1).key], "only the effect that wasn't final before the gap stops");
    assert_eq!(gate.counters().gap_stops, 1);
}

/// A tracked own hand is drawn as its joints in place of its hand body's sphere; a controller keeps the sphere, and so
/// does a hand drawn where simulated (render.md 8, D4).
#[test]
fn a_tracked_own_hand_is_drawn_as_its_joints_and_a_controller_as_its_sphere() {
    let me = MemberKey([7; 32]);
    let mut left = ball(10, at(-0.2, 1.0, -0.4), [0.0; 3]);
    left.hand_of = Some((me, Hand::Left));
    left.flags = ViewFlags::OWN_HAND;
    let mut right = ball(11, at(0.2, 1.0, -0.4), [0.0; 3]);
    right.hand_of = Some((me, Hand::Right));
    right.flags = ViewFlags::OWN_HAND;
    let v = view(1, frame_time(1, 60), vec![left, right, ball(1, at(0.0, 1.0, -1.0), [0.0; 3])]);
    let mut joints = [HandJoint::default(); HandJoints::COUNT];
    for (i, j) in joints.iter_mut().enumerate() {
        *j = HandJoint { position: [-0.2, 1.0, -0.4 - 0.01 * i as f32], radius: 0.008, valid: i != 25 };
    }
    let pose = |x: f32| RigPose { position: [x, 1.0, -0.4], orientation: [0.0, 0.0, 0.0, 1.0] };
    let local = LocalPresentation {
        display_time: frame_time(1, 60),
        hands: [
            Some(DisplayHand { pose: pose(-0.2), joints: Some(HandJoints(joints)), grip: None }),
            Some(DisplayHand { pose: pose(0.2), joints: None, grip: None }),
        ],
    };
    for own_hands in [OwnHands::LateLatched, OwnHands::Simulated] {
        let settings = DisplaySettings { own_hands, ..DisplaySettings::default() };
        let mut p = Presenter::new(settings, EffectSettings::default(), Environment::default(), 60);
        let f = p.frame(&v, &local, &[]);
        let front = &f.scene.front;
        let ids = |id: u128| front.iter().filter(|i| i.id == ObjectId::from_u128(id)).count();
        let spheres =
            front.iter().filter(|i| i.id == ObjectId::NONE && matches!(i.shape, Shape::Sphere { .. })).count();
        let bones = front.iter().filter(|i| matches!(i.shape, Shape::Capsule { .. })).count();
        assert_eq!(ids(11), 1, "the controller hand keeps its sphere ({own_hands:?})");
        assert_eq!(
            f.scene.flat().items.iter().filter(|i| i.id == ObjectId::from_u128(1)).count(),
            1,
            "the ball is untouched"
        );
        if own_hands == OwnHands::LateLatched {
            assert_eq!(ids(10), 0, "the tracked hand's body sphere is replaced");
            // 25 valid joints; the little finger's tip is invalid, so its last bone (24-25) goes too.
            assert_eq!((spheres, bones), (25, 23));
        } else {
            assert_eq!((ids(10), spheres, bones), (1, 0, 0), "drawn where simulated: the body, no joints");
        }
    }
}

/// The local player's own values of what is drawn replace the shared ones in their picture, field by field, and never
/// in a capture (render.md 7.1; logic.md 7.5).
#[test]
fn a_player_s_own_look_is_drawn_and_a_capture_keeps_the_shared_one() {
    use pe_render::own_looks::{OwnLook, OwnLooks};
    use pe_seams::{Light, LightKind};
    let shared = Light { kind: LightKind::Point, color: [1.0; 3], intensity: 2.0, range: 5.0 };
    let mut lamp = ball(1, at(0.0, 1.0, -1.0), [0.0; 3]);
    lamp.light = Some(shared);
    let v = view(1, frame_time(1, 60), vec![lamp, ball(2, at(0.5, 1.0, -1.0), [0.0; 3])]);
    let local = LocalPresentation { display_time: frame_time(1, 60), hands: [None, None] };
    let draw = |own: Option<fn() -> Arc<OwnLooks>>| {
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        if let Some(own) = own {
            p.set_own_looks(own);
        }
        // What is kept from picture to picture is in the lists too.
        p.frame(&v, &local, &[]).scene.flat()
    };
    let plain = draw(None);
    let mine = draw(Some(|| {
        let own = OwnLook { base_color: Some([1.0, 0.0, 0.0, 1.0]), light_intensity: Some(0.5), ..OwnLook::default() };
        Arc::new(OwnLooks::from([(ObjectId::from_u128(1), own)]))
    }));
    let look = |s: &pe_render::scene::Scene, id| {
        s.items.iter().find(|i| i.id == ObjectId::from_u128(id)).expect("drawn").appearance
    };
    let red = pe_seams::Appearance { base_color: [1.0, 0.0, 0.0, 1.0], ..look(&plain, 1) };
    assert_eq!(look(&mine, 1), red);
    assert_eq!(look(&mine, 2), look(&plain, 2), "another object keeps the shared look");
    assert_eq!((plain.lights[0].light, mine.lights[0].light), (shared, Light { intensity: 0.5, ..shared }));
    let capture = pe_render::scene::Scene::simulated(&v);
    assert_eq!((look(&capture, 1), capture.lights[0].light), (look(&plain, 1), shared));
}

/// A renderer draws its mesh and material, whatever is solid; and a player's own values of a material show on
/// everything that uses it, and in no capture.
#[test]
fn a_renderer_draws_its_mesh_and_a_material_s_own_values_show_on_all_that_use_it() {
    use pe_render::own_looks::{OwnLook, OwnLooks};
    use pe_render::scene::Scene;
    let color = Material::PLAIN.color;
    let material = own_look(9).material;
    let shared = || Some(Drawn { material: material.clone(), ..own_look(9) });
    let alone = |id| ball(id, at(id as f64, 1.0, -1.0), [0.0; 3]);
    // 1 is solid as something else, 2 isn't solid at all, 3 has a material of its own.
    let solid = Some(Shape::Box { half_extents: [1.0; 3] });
    let objects = vec![
        ViewObject { drawn: shared(), shape: solid, radius: 1.8, ..alone(1) },
        ViewObject { drawn: shared(), shape: None, radius: 0.0, ..alone(2) },
        ViewObject { shape: None, radius: 0.0, ..alone(3) },
    ];
    let v = view(1, frame_time(1, 60), objects);
    let looks: Vec<_> = Scene::simulated(&v).items.iter().map(|i| (i.shape, i.radius, i.appearance)).collect();
    let grey = (Shape::Sphere { radius: 0.05 }, 0.05, pe_render::scene::DEFAULT_APPEARANCE);
    assert_eq!(looks, [grey; 3], "drawn the same, whatever is solid");

    let local = LocalPresentation { display_time: frame_time(1, 60), hands: [None, None] };
    let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
    p.set_own_looks(|| {
        let red = OwnLook { base_color: Some([1.0, 0.0, 0.0, 1.0]), ..OwnLook::default() };
        Arc::new(OwnLooks::from([(ObjectId::from_u128(9), red)]))
    });
    let colors: Vec<_> = p.frame(&v, &local, &[]).scene.flat().items.iter().map(|i| i.appearance.base_color).collect();
    let red = [1.0, 0.0, 0.0, 1.0];
    assert_eq!(colors, [red, red, color]);
    assert!(Scene::simulated(&v).items.iter().all(|i| i.appearance.base_color == color), "a capture is everyone's");
}

/// A player's own inputs for a shader show on everything that uses the material, over the shared ones, and in no capture.
/// Those for a version that the material no longer has don't.
#[test]
fn a_player_s_own_inputs_for_a_shader_are_drawn() {
    use pe_render::own_looks::{OwnInput, OwnLook, OwnLooks};
    use pe_render::scene::Scene;
    use pe_seams::{Custom, Hash};
    let shader = Hash([5; 32]);
    let custom = Custom { shader, words: [1, 2, 3, 4].into(), images: [].into(), has_values: false };
    let material = Arc::new(Material { custom: Some(custom), ..(*own_look(9).material).clone() });
    let drawn = || Some(Drawn { material: material.clone(), ..own_look(9) });
    let alone = |id| ball(id, at(id as f64, 1.0, -1.0), [0.0; 3]);
    let objects = vec![
        ViewObject { drawn: drawn(), ..alone(1) },
        ViewObject { drawn: drawn(), ..alone(2) },
        ViewObject { shape: None, radius: 0.0, ..alone(3) },
    ];
    let v = view(1, frame_time(1, 60), objects);
    let words = |s: Scene| -> Vec<Option<Vec<u32>>> {
        let custom = |i: &pe_render::scene::DrawItem| Some(i.material.as_ref()?.custom.as_ref()?.words.to_vec());
        s.flat().items.iter().map(custom).collect()
    };
    let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
    p.set_own_looks(|| {
        let input = |k, first, words: &[u32]| OwnInput { shader: Hash([k; 32]), first, words: words.into() };
        // The third would run over the end, and the last is another version's.
        let inputs = vec![input(5, 1, &[7, 8]), input(5, 2, &[9]), input(5, 3, &[9, 9]), input(6, 0, &[9])];
        Arc::new(OwnLooks::from([(ObjectId::from_u128(9), OwnLook { inputs, ..OwnLook::default() })]))
    });
    let local = LocalPresentation { display_time: frame_time(1, 60), hands: [None, None] };
    let mine = Some(vec![1, 7, 9, 4]);
    assert_eq!(words(p.frame(&v, &local, &[]).scene), [mine.clone(), mine, None]);
    let shared = Some(vec![1, 2, 3, 4]);
    assert_eq!(words(Scene::simulated(&v)), [shared.clone(), shared, None], "a capture is everyone's");
}

/// What a local script places is drawn there, what is under it with it, its light too, and nothing else learns of it:
/// the display layer's frame, which pointing reads, and a capture keep every object where it is (render.md 7.1, DR3,
/// DR11). A held object takes only its own offset, a blocked one none (DR4); a cycle draws at the default.
#[test]
fn placements_move_the_picture_only() {
    use pe_render::placements::{Placement, Placements, Space, Takes};
    use pe_render::scene::Scene;
    use pe_seams::{BlobRef, Face, Hash, Light, LightKind, Shows};
    let id = ObjectId::from_u128;
    let half = std::f32::consts::FRAC_1_SQRT_2;
    // A quarter turn about +Y.
    let turned = [0.0, half, 0.0, half];
    let me = MemberKey([7; 32]);
    let mut objects: Vec<ViewObject> = (1..=11).map(|i| ball(i, at(i as f64, 1.0, 0.0), [0.0; 3])).collect();
    objects[0].rotation = turned;
    objects[1].light = Some(Light { kind: LightKind::Point, color: [1.0; 3], intensity: 2.0, range: 5.0 });
    let shows = Shows::Picture { file: BlobRef(Hash([5; 32])), both_sides: false };
    objects[1].face = Some(Arc::new(Face { shows, size: [1.0, 0.5], lift: 0.0, by: me }));
    for (i, flags) in [(6, ViewFlags::default()), (7, ViewFlags::default().with(ViewFlags::HELD_BLOCKED))] {
        objects[i].held_by = Some(Holder { member: MemberKey([9; 32]), hand: ObjectId::NONE });
        objects[i].flags = flags;
    }
    objects[10].hand_of = Some((me, Hand::Left));
    let v = view(1, frame_time(1, 60), objects);
    let still = Placement { space: Space::Own, offset: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3] };
    let own_up = Placement { offset: [0.0, 1.0, 0.0], ..still };
    let placements = Placements {
        placed: [
            // 2 in the world, turned; 3 is 1 m from it and rides along.
            (2, Placement { space: Space::World(at(0.0, 5.0, 0.0)), rotation: turned, scale: [2.0; 3], ..still }),
            // Ball 1 is turned: a label above it isn't, a hat is.
            (4, Placement { space: Space::Of(id(1), Takes::Position), offset: [1.0, 0.0, 0.0], ..still }),
            (5, Placement { space: Space::Of(id(1), Takes::Pose), offset: [1.0, 0.0, 0.0], ..still }),
            // 6 follows the placed 2, where it is drawn.
            (6, Placement { space: Space::Of(id(2), Takes::Position), ..still }),
            (7, own_up),
            (8, own_up),
            (9, Placement { space: Space::Of(id(10), Takes::Pose), ..own_up }),
            (10, Placement { space: Space::Of(id(9), Takes::Pose), ..own_up }),
            (11, own_up),
        ]
        .into_iter()
        .map(|(o, p)| (id(o), p))
        .collect(),
        under: [(id(3), id(2))].into(),
    };
    let local = LocalPresentation { display_time: frame_time(1, 60), hands: [None, None] };
    let mut layer = DisplayLayer::new(DisplaySettings::default());
    let frame =
        frame_of(&mut layer, FrameInput { view: &v, display_time: local.display_time, volumes: &[], local: &local });
    let plain = Scene::displayed(&v, &frame);
    let moved = Scene::displayed_to(&v, &frame, &Default::default(), &placements);
    let find = |s: &Scene, o: u128| s.items.iter().chain(&s.front).find(|i| i.id == id(o)).expect("drawn").clone();
    let near = |o: u128, x: f64, y: f64, z: f64| {
        let p = find(&moved, o).pose.pos;
        assert!(offset_vec(p - at(x, y, z)).length() < 1e-5, "{o}: {p:?}");
    };
    near(2, 0.0, 5.0, 0.0);
    // Its child was 1 m along x: turned a quarter about y and twice as far, that is 2 m along -z.
    near(3, 0.0, 5.0, -2.0);
    assert_eq!((find(&moved, 2).scale, find(&moved, 3).scale), ([2.0; 3], [2.0; 3]));
    assert_eq!(moved.lights[0].pose, find(&moved, 2).pose, "its light rides along");
    let picture = &moved.faces[0];
    assert!(
        offset_vec(picture.pose.pos - at(0.0, 5.0, 0.0)).length() < 0.01,
        "and its picture: {:?}",
        picture.pose.pos
    );
    assert_eq!((plain.faces[0].size, picture.size), ([1.0, 0.5], [2.0, 1.0]));
    near(4, 2.0, 1.0, 0.0);
    assert!(find(&moved, 4).pose.rot.angle_between(DQuat::IDENTITY) < 1e-6, "a label stays upright");
    near(5, 1.0, 1.0, -1.0);
    assert!(find(&moved, 5).pose.rot.angle_between(find(&plain, 1).pose.rot) < 1e-6, "a hat turns with it");
    near(6, 0.0, 5.0, 0.0);
    near(7, 7.0, 2.0, 0.0);
    for o in [1, 8, 9, 10] {
        assert_eq!(find(&moved, o), find(&plain, o), "{o} is drawn where it is");
    }
    assert!(!placements.resolve(&v, &frame).contains_key(&id(11)), "no script places a hand");
    // Held, it can't be sent into the world.
    let away = Placements {
        placed: [(id(7), Placement { space: Space::World(Pos::ORIGIN), ..still })].into(),
        ..Placements::default()
    };
    assert!(away.resolve(&v, &frame).is_empty());

    let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
    p.set_placements(|| {
        let up =
            Placement { space: Space::Own, offset: [0.0, 9.0, 0.0], rotation: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3] };
        Arc::new(Placements { placed: [(ObjectId::from_u128(1), up)].into(), under: Default::default() })
    });
    let f = p.frame(&v, &local, &[]);
    let drawn = f.scene.flat().items.iter().find(|i| i.id == id(1)).expect("drawn").pose.pos;
    let pointed_at = f.display.object(&v, id(1)).expect("there").pose.pos;
    assert!(offset_vec(drawn - at(1.0, 10.0, 0.0)).length() < 1e-5, "{drawn:?}");
    assert!(offset_vec(pointed_at - at(1.0, 1.0, 0.0)).length() < 1e-5, "{pointed_at:?}");
    assert!(offset_vec(find(&Scene::simulated(&v), 1).pose.pos - at(1.0, 1.0, 0.0)).length() < 1e-5);
}

/// What a placed object carries, link by link: a held object, a blocked one and a hand on the way stay where they are
/// drawn anyway, and so does what is under them; what is under a plain one rides along. Red: each object carried by the
/// nearest placed one above it, which draws a held tool's label 1 m from the tool.
#[test]
fn a_held_object_carries_what_is_under_it_and_the_placed_one_above_does_not() {
    use pe_render::placements::{Placement, Placements, Space, Takes};
    let id = ObjectId::from_u128;
    let mut objects: Vec<ViewObject> = (1..=9).map(|i| ball(i, at(i as f64, 1.0, 0.0), [0.0; 3])).collect();
    for (i, flags) in [(1, ViewFlags::default()), (3, ViewFlags::default().with(ViewFlags::HELD_BLOCKED))] {
        objects[i].held_by = Some(Holder { member: MemberKey([9; 32]), hand: ObjectId::NONE });
        objects[i].flags = flags;
    }
    objects[5].hand_of = Some((MemberKey([9; 32]), Hand::Left));
    let v = view(1, frame_time(1, 60), objects);
    let local = LocalPresentation { display_time: frame_time(1, 60), hands: [None, None] };
    let mut layer = DisplayLayer::new(DisplaySettings::default());
    let frame =
        frame_of(&mut layer, FrameInput { view: &v, display_time: local.display_time, volumes: &[], local: &local });
    let still = Placement { space: Space::Own, offset: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3] };
    let up = Placement { offset: [0.0, 1.0, 0.0], ..still };
    let drawn = |placed: &[(u128, Placement)], under: &[(u128, u128)]| {
        let placements = Placements {
            placed: placed.iter().map(|&(o, p)| (id(o), p)).collect(),
            under: under.iter().map(|&(o, above)| (id(o), id(above))).collect(),
        };
        let r = placements.resolve(&v, &frame);
        (r.iter()).map(|(o, d)| (o.to_u128(), offset_vec(d.pose.pos - Pos::ORIGIN))).collect::<Vec<_>>()
    };
    let is = |got: Vec<(u128, DVec3)>, want: &[(u128, [f64; 3])]| {
        assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), want.iter().map(|w| w.0).collect::<Vec<_>>());
        for ((o, p), (_, w)) in got.iter().zip(want) {
            assert!((*p - DVec3::from_array(*w)).length() < 1e-5, "{o}: {p:?}, not {w:?}");
        }
    };
    // The shelf 1 bobs. Under it: the held 2 with its label 3, the blocked 4 with 5, a hand 6 with 7, a plain 8 with 9.
    let under = [(2, 1), (3, 2), (4, 1), (5, 4), (6, 1), (7, 6), (8, 1), (9, 8)];
    is(drawn(&[(1, up)], &under), &[(1, [1.0, 2.0, 0.0]), (8, [8.0, 2.0, 0.0]), (9, [9.0, 2.0, 0.0])]);
    // Its own script moves the held one in the hand, and the label with it; the label's own may put it in the world.
    let tool = [(1, up), (2, up)];
    let rides = [(1, [1.0, 2.0, 0.0]), (2, [2.0, 2.0, 0.0]), (3, [3.0, 2.0, 0.0])];
    is(drawn(&tool, &under[..2]), &rides);
    let away = Placement { space: Space::World(at(0.0, 7.0, 0.0)), ..still };
    is(drawn(&[(1, up), (3, away)], &under[..2]), &[(1, [1.0, 2.0, 0.0]), (3, [0.0, 7.0, 0.0])]);
    // 1 and 8 follow each other, so both are drawn where they are; 9 follows one of them there.
    let of = |o| Placement { space: Space::Of(id(o), Takes::Position), ..up };
    is(drawn(&[(1, of(8)), (8, of(1)), (9, of(8))], &[]), &[(9, [8.0, 2.0, 0.0])]);
    // A scale past any use stays finite.
    let huge = Placement { scale: [f32::MAX; 3], ..still };
    let p = Placements { placed: [(id(1), huge)].into(), ..Placements::default() };
    let s = pe_render::scene::Scene::displayed_to(&v, &frame, &Default::default(), &p);
    let i = s.items.iter().find(|i| i.id == id(1)).expect("drawn");
    assert!(i.scale.iter().all(|x| x.is_finite()) && i.radius.is_finite(), "{:?} {}", i.scale, i.radius);
}

/// The gap at first contact (render.md 13): a ball comes within reach of the own hand's sphere twice; each first
/// contact counts once and measures the drawn ball against the drawn (late-latched) hand, here 3 cm apart centre to
/// centre, so 3 − 9 − 5 = −11 cm: the hand the player saw was already inside the ball.
#[test]
fn a_first_contact_with_an_own_hand_measures_the_drawn_gap_once() {
    // No blending, so the drawn ball is at its target and the expected gap is exact.
    let settings = DisplaySettings { controls: Controls { blend: false, ..Controls::default() }, ..extrapolating() };
    let mut layer = DisplayLayer::new(settings);
    let vols = volumes();
    let me = MemberKey([7; 32]);
    let local = LocalPresentation {
        display_time: HostTime(0),
        hands: [
            None,
            Some(DisplayHand {
                pose: RigPose { position: [0.12, 0.0, -0.5], orientation: [0.0, 0.0, 0.0, 1.0] },
                joints: None,
                grip: None,
            }),
        ],
    };
    for f in 0..40u64 {
        let t = frame_time(f, 60);
        let mut hand = ball(10, at(0.0, 0.0, -0.5), [0.0; 3]);
        hand.radius = 0.09;
        hand.hand_of = Some((me, Hand::Right));
        hand.flags = ViewFlags::OWN_HAND;
        // Out of reach, in reach (centres 15 cm apart: within 9 + 5 + 2 cm), out, in again.
        let x = if (f / 10) % 2 == 1 { 0.15 } else { 0.5 };
        let v = view(f, t, vec![hand, ball(1, at(x, 0.0, -0.5), [0.0; 3])]);
        let local = LocalPresentation { display_time: t, ..local };
        frame_of(&mut layer, FrameInput { view: &v, display_time: t, volumes: &vols, local: &local });
    }
    let c = layer.counters();
    assert_eq!(c.own_contacts, 2, "{c:?}");
    for g in [c.own_contact_gap_min, c.own_contact_gap_max] {
        let g = g.expect("measured");
        assert!((g + 0.11).abs() < 1e-6, "gap {g}");
    }
    assert!((c.own_contact_gap_sum + 0.22).abs() < 1e-6, "{c:?}");
}

/// Two views in one batch, both touching: the first contact the earlier view started is still measured once
/// (@ballpit-viz's read of 5e985f12).
#[test]
fn a_first_contact_in_a_batch_of_two_views_is_measured_once() {
    let mut layer = DisplayLayer::new(extrapolating());
    let vols = volumes();
    let me = MemberKey([7; 32]);
    let make = |f: u64, x: f64| {
        let mut hand = ball(10, at(0.0, 0.0, -0.5), [0.0; 3]);
        hand.radius = 0.09;
        hand.hand_of = Some((me, Hand::Right));
        hand.flags = ViewFlags::OWN_HAND;
        view(f, frame_time(f, 60), vec![hand, ball(1, at(x, 0.0, -0.5), [0.0; 3])])
    };
    let local = |t: HostTime| LocalPresentation { display_time: t, hands: [None, None] };
    for f in 0..5u64 {
        let v = make(f, 0.5);
        let t = frame_time(f, 60);
        frame_of(&mut layer, FrameInput { view: &v, display_time: t, volumes: &vols, local: &local(t) });
    }
    // Frames 5 and 6 arrive together; the ball touches from frame 5 on.
    let t = frame_time(6, 60);
    layer.take(&make(5, 0.15), t, &vols);
    let v = make(6, 0.15);
    frame_of(&mut layer, FrameInput { view: &v, display_time: t, volumes: &vols, local: &local(t) });
    assert_eq!(layer.counters().own_contacts, 1, "{:?}", layer.counters());
}

/// Locomotion L4b: a player's body capsule, owned by `member`; the local player's own carries `OWN_BODY`.
fn body(id: u128, member: MemberKey, x: f64, vx: f32, own: bool) -> ViewObject {
    let mut o = ball(id, at(x, 0.85, -2.0), [vx, 0.0, 0.0]);
    let capsule = Shape::Capsule { radius: 0.25, half_height: 0.6 };
    (o.shape, o.radius) = (Some(capsule), 0.85);
    o.drawn = Some(Drawn { mesh: capsule, radius: 0.85, ..own_look(id) });
    o.body_of = Some(member);
    if own {
        o.flags = o.flags.with(ViewFlags::OWN_BODY);
    }
    o
}

/// Frame `f` at 60 Hz with two players walking along x at 6 m/s (0.1 m a frame): `them`'s head and capsule, and the
/// local player's own (`me`, hidden).
fn walkers(f: u64, me: MemberKey, them: MemberKey) -> Arc<FrameView> {
    let x = 0.1 * f as f64;
    let mut v =
        (*view(f, frame_time(f, 60), vec![body(1, them, x, 6.0, false), body(2, me, x + 3.0, 6.0, true)])).clone();
    let head = |member, body: u128, x: f64, own| pe_seams::HeadView {
        member,
        body: ObjectId::from_u128(body),
        pos: at(x, 1.6, -2.0),
        rotation: [0.0, 0.0, 0.0, 1.0],
        own,
        away: false,
    };
    v.heads = vec![head(them, 1, x, false), head(me, 2, x + 3.0, true)];
    Arc::new(v)
}

#[test]
fn other_players_heads_are_drawn_at_the_drawn_time_and_the_own_body_never() {
    use pe_render::desktop_hand::Target;
    use pe_render::scene::{HEAD_RADIUS, Scene};
    let (me, them) = (MemberKey([7; 32]), MemberKey([9; 32]));
    let vols = volumes();
    let half = NS / 120;
    let draw = |settings: DisplaySettings, newest: u64, display_time: HostTime| {
        let mut layer = DisplayLayer::new(settings);
        for f in 1..newest {
            layer.take(&walkers(f, me, them), display_time, &vols);
        }
        let v = walkers(newest, me, them);
        let local = LocalPresentation { display_time, hands: [None, None] };
        let out = frame_of(&mut layer, FrameInput { view: &v, display_time, volumes: &vols, local: &local });
        (v, out)
    };

    // Interpolating, halfway between frames 8 and 9: the head is drawn between its two views, keyed by its member.
    let b =
        DisplaySettings { drawn_time: DrawnTime::InterpolateLate { d_render: Duration::ZERO }, ..Default::default() };
    let (v, out) = draw(b, 9, HostTime(frame_time(8, 60).0 + half));
    assert_eq!(out.heads.len(), 1, "only the other player's head: {:?}", out.heads);
    assert_eq!(out.heads[0].member, them);
    assert!(dist(out.heads[0].pose.pos, at(0.85, 1.6, -2.0)) < 1e-6, "{:?}", out.heads[0].pose.pos);
    let scene = Scene::displayed(&v, &out);
    let capsules: Vec<_> = scene.items.iter().filter(|i| matches!(i.shape, Shape::Capsule { .. })).collect();
    assert_eq!(capsules.len(), 1, "the other player's capsule, never the own body's");
    assert_eq!(capsules[0].id, ObjectId::from_u128(1));
    let heads: Vec<_> = scene.items.iter().filter(|i| i.shape == Shape::Sphere { radius: HEAD_RADIUS }).collect();
    assert_eq!(heads.len(), 1);
    assert_eq!((heads[0].id, heads[0].pose.pos), (ObjectId::NONE, out.heads[0].pose.pos));
    assert!(scene.front.iter().all(|i| i.id != ObjectId::from_u128(2)));

    // Shown, past the newest view: the capsule moves on by its velocity, and the head by the velocity its last two
    // views measure, so the two stay together while the player walks.
    let shown = DisplaySettings { drawn_time: DrawnTime::shown(Duration::ZERO, 60), ..Default::default() };
    let (_, out) = draw(shown, 5, HostTime(frame_time(5, 60).0 + 10_000_000));
    let capsule = out.objects.iter().find(|d| d.id == ObjectId::from_u128(1)).expect("drawn");
    assert!(dist(capsule.pose.pos, at(0.56, 0.85, -2.0)) < 1e-4, "{:?}", capsule.pose.pos);
    assert!(dist(out.heads[0].pose.pos, at(0.56, 1.6, -2.0)) < 1e-4, "{:?}", out.heads[0].pose.pos);

    // The simulated scene (captures) hides the own body and head too, and the desktop ray never hits the own body.
    let v = walkers(4, me, them);
    let sim = Scene::simulated(&v);
    assert!(sim.items.iter().all(|i| i.id != ObjectId::from_u128(2)));
    let heads: Vec<_> = sim.items.iter().filter(|i| i.shape == Shape::Sphere { radius: HEAD_RADIUS }).collect();
    assert_eq!(heads.len(), 1);
    assert!(dist(heads[0].pose.pos, at(0.4, 1.6, -2.0)) < 1e-9);
    // A head that jumps 1 m between two views (a correction, a spawn) is not carried on at that jump's speed: past the
    // newest view it moves at most HEAD_SPEED_CAP x the span (@design-reviewer's L1 on b331ffcd).
    let present = Duration::from_millis(33);
    let rule = DrawnTime::Present { l_max: present };
    let (a, mut b) = ((*walkers(4, me, them)).clone(), (*walkers(5, me, them)).clone());
    b.heads[0].pos = at(1.4, 1.6, -2.0);
    let t = HostTime(b.sim_time.0 + 33_000_000);
    let h = pe_render::drawn_time::resolve_head(&rule, &[&a, &b], them, t).expect("a head");
    let past = dist(h.pos, b.heads[0].pos);
    assert!(past <= pe_render::drawn_time::HEAD_SPEED_CAP * 0.033 + 1e-9, "{past}");
    assert!(past > 0.2, "still carried on, at the cap: {past}");
    let pose = |o: &ViewObject| WorldPose::of(o);
    let shown: Vec<&ViewObject> = v.objects.iter().collect();
    assert!(Target::of_object(shown[1], pose(shown[1])).is_none(), "the own body");
    assert!(Target::of_object(shown[0], pose(shown[0])).is_some(), "another player's body");
}

/// What the display layer passes over because it rests is drawn as if it had gone over it: a layer that never lets an
/// object rest draws every object alike at every display frame, under every rule, and counts the same. In the run
/// objects fall and lie, are corrected (also while they lie), are held, let go and lost, touched by a hand, come and go,
/// and views are lost.
///
/// The same of the picture that keeps what it drew before ([`SceneKeeper`]) against one built from nothing, while a material
/// gets a colour of the player's own, another is placed by a script, and others have a light or a picture on them.
#[test]
fn what_rests_is_drawn_as_if_it_were_gone_over() {
    let me = MemberKey([7; 32]);
    let id = ObjectId::from_u128;
    let hand_at = |f: u64| at((f as f64 * 0.05).sin() * 2.0, 0.1, -3.0);
    // Eleven balls that never do anything, and one of each kind.
    let shows = Shows::Picture { file: BlobRef(Hash([5; 32])), both_sides: false };
    let card = Arc::new(Face { shows, size: [1.0, 0.5], lift: 0.0, by: me });
    let world = |f: u64| {
        let mut all: Vec<ViewObject> =
            (20..31).map(|n| ball(n, at(n as f64 * 0.3 - 7.5, 0.0, -3.0), [0.0; 3])).collect();
        let light = Light { kind: LightKind::Point, color: [1.0; 3], intensity: 1.0, range: 5.0 };
        all[1].light = Some(light);
        all[2].face = Some(card.clone());
        // Drawn with 23's material at first, then with its own.
        all[5].drawn = Some(own_look(if f < 60 { 23 } else { 25 }));
        // The faller's twin, never seen: a light only, that goes out at 130.
        let mut lamp = ball(5, at(0.0, 3.0, -3.0), [0.0; 3]);
        (lamp.shape, lamp.drawn, lamp.light) = (None, None, (f < 130).then_some(light));
        all.push(lamp);
        let mut hand = ball(10, hand_at(f), [0.0; 3]);
        (hand.radius, hand.hand_of, hand.flags) = (0.09, Some((me, Hand::Right)), ViewFlags::OWN_HAND);
        all.push(hand);
        // Falls to frame 40, lies, and is corrected in its sleep at 90.
        let mut faller =
            ball(1, at(0.0, (40 - f.min(40)) as f64 * 0.05, -4.0), [0.0, if f < 40 { -3.0 } else { 0.0 }, 0.0]);
        if f >= 90 {
            faller.pos = at(0.4, 0.0, -4.0);
        }
        if f == 90 || f == 20 {
            faller.flags = ViewFlags::CORRECTED;
        }
        all.push(faller);
        // Held from 30 to 60, let go; held from 100 to 120, lost.
        let mut held = ball(2, at(1.0, 0.5, -3.0), [0.0; 3]);
        if (30..60).contains(&f) || (100..120).contains(&f) {
            held.pos = hand_at(f).checked_add(Offset([0.0, 0.15, 0.0])).unwrap();
            held.held_by = Some(Holder { member: me, hand: id(10) });
            held.flags = ViewFlags::HELD_LOCAL;
        } else if f == 60 {
            held.flags = ViewFlags::RELEASED_LOCAL;
        } else if f == 120 {
            held.flags = ViewFlags::CORRECTED;
        }
        all.push(held);
        // Comes at 50 and lies still, rolls from 53 on, goes at 70, and is there again from 75 on, elsewhere.
        if (50..70).contains(&f) || f >= 75 {
            let rolls = (53..70).contains(&f);
            let x = if f < 75 { -1.0 + f.saturating_sub(52) as f64 * 0.01 } else { 2.5 };
            all.push(ball(3, at(x, 0.0, -3.5), [if rolls { 0.6 } else { 0.0 }, 0.0, 0.0]));
        }
        // Rolls on for good.
        all.push(ball(4, at(f as f64 * 0.01, 0.0, -5.0), [0.6, 0.0, 0.0]));
        let mut v = (*view(f, frame_time(f, 60), all)).clone();
        v.counters.deepest_rollback = if matches!(f, 20 | 90 | 120) { 40 } else { 0 };
        if f == 120 {
            let key = EffectKey {
                frame: Frame(f),
                cause: EffectCause::Physics,
                object: id(2),
                kind: EffectKind::GrabLost,
                ordinal: 0,
            };
            v.effects.push(Effect {
                key,
                at: Pos::ORIGIN,
                own: true,
                resimulated: false,
                trigger_arrived: None,
                data: Default::default(),
            });
        }
        Arc::new(v)
    };
    let vols = volumes();
    let ms = Duration::from_millis;
    for rule in [
        DrawnTime::Extrapolate { l_max: ms(80) },
        DrawnTime::present(60),
        DrawnTime::shown(Duration::ZERO, 60),
        DrawnTime::shown(ms(30), 60),
        DrawnTime::InterpolateLate { d_render: ms(50) },
    ] {
        let settings = DisplaySettings { drawn_time: rule, ..Default::default() };
        let (mut resting, mut whole) = (DisplayLayer::new(settings), DisplayLayer::new(settings));
        whole.let_none_rest();
        let (mut keeper, mut kept_most) = (SceneKeeper::default(), 0);
        let mut own = Arc::new(OwnLooks::new());
        let mut taken: Option<Arc<FrameView>> = None;
        let mut fewest = usize::MAX;
        for k in 0..400u64 {
            let t = HostTime((k as i64 * NS) / 144);
            let newest = (t.0 * 60 / NS) as u64;
            let from = taken.as_ref().map_or(0, |v| v.frame.0 + 1);
            // Three views are lost, once while things move and once while they lie.
            let from = if from == 35 || from == 88 { newest.max(from + 3) } else { from };
            if from <= newest {
                let views: Vec<_> = (from..=newest).map(&world).collect();
                for l in [&mut resting, &mut whole] {
                    if taken.as_ref().is_some_and(|v| v.frame.0 + 1 != from) {
                        l.gap();
                    }
                    views[..views.len() - 1].iter().for_each(|v| l.take(v, t, &vols));
                }
                taken = views.last().cloned();
            }
            let Some(v) = &taken else { continue };
            let hands = [
                None,
                Some(DisplayHand {
                    pose: RigPose { position: [(k as f32 * 0.02).sin(), 0.1, -3.0], orientation: [0.0, 0.0, 0.0, 1.0] },
                    joints: None,
                    grip: None,
                }),
            ];
            let local = LocalPresentation { display_time: t, hands };
            let input = || FrameInput { view: v, display_time: t, volumes: &vols, local: &local };
            let (a, b) = (resting.frame(input()), whole.frame(input()));
            assert_eq!(b.objects.len(), v.objects.len());
            fewest = fewest.min(a.objects.len());
            for (x, y) in a.all(v).iter().zip(&b.objects) {
                let gap = |p: WorldPose, q: WorldPose| offset_vec(p.pos - q.pos).length() + (p.rot - q.rot).length();
                assert!(
                    x.id == y.id && gap(x.pose, y.pose) < 1e-9 && gap(x.target, y.target) < 1e-9 && x.cue == y.cue,
                    "{rule:?}, view {:?}, picture {k}: {x:?} for {y:?}",
                    v.frame
                );
            }
            if k == 100 || k == 200 {
                let look = OwnLook { base_color: (k == 100).then_some([1.0, 0.0, 0.0, 1.0]), ..Default::default() };
                own = Arc::new([(id(23), look)].into());
            }
            let up = Placement {
                space: Space::Own,
                offset: [0.0, 1.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [2.0; 3],
            };
            let placed = Placements {
                placed: (150..250).contains(&k).then_some((id(24), up)).into_iter().collect(),
                under: Default::default(),
            };
            let picture = keeper.picture(v, &a, &own, &placed);
            kept_most = kept_most.max(picture.kept.len());
            assert!(picture.kept.iter().all(|(id, _)| *id != ObjectId::from_u128(10)), "never a hand");
            let fresh = Scene::displayed_to(v, &b, &own, &placed);
            let sorted = |s: Scene| {
                let mut s = s.flat();
                s.items.sort_by_key(|i| i.id);
                s
            };
            let (s, fresh) = (sorted(picture), sorted(fresh));
            assert_eq!((s.items.len(), s.front.len()), (fresh.items.len(), fresh.front.len()), "picture {k}");
            for (x, y) in s.items.iter().chain(&s.front).zip(fresh.items.iter().chain(&fresh.front)) {
                let y = DrawItem { pose: x.pose, ..y.clone() };
                assert_eq!(*x, y, "{rule:?}, picture {k}");
            }
            let at_of = |s: &Scene| -> Vec<Pos> {
                let drawn = s.items.iter().chain(&s.front).map(|i| i.pose.pos);
                drawn.chain(s.lights.iter().map(|l| l.pose.pos)).chain(s.faces.iter().map(|f| f.pose.pos)).collect()
            };
            let (x, y) = (at_of(&s), at_of(&fresh));
            assert_eq!(x.len(), y.len(), "picture {k}");
            assert!(x.iter().zip(&y).all(|(x, y)| dist(*x, *y) < 1e-9), "{rule:?}, picture {k}");
            assert_eq!(
                s.lights.iter().map(|l| l.light).collect::<Vec<_>>(),
                fresh.lights.iter().map(|l| l.light).collect::<Vec<_>>()
            );
        }
        assert!(kept_most >= 12, "what rests is kept: {kept_most}");
        // Or it may have put right what the comparison would have shown.
        assert_eq!(keeper.missed, 0, "{rule:?}: the rolling check found something wrong");
        // What is seen is sampled only where something isn't at rest.
        let seen = |c: DisplayCounters| DisplayCounters { visible_samples: 0, ..c };
        assert_eq!(seen(resting.counters()), seen(whole.counters()), "{rule:?}");
        assert!(resting.counters().corrections > 0 && resting.counters().hold_ends > 0, "{:?}", resting.counters());
        assert!(fewest <= 4, "at rest all but the hand, the rolling ball and what just changed: {fewest}");
    }
}

/// What comes into view and lies still is at rest at once, however much of it comes in one view after another; what comes
/// moving isn't, nor what was there a moment ago.
#[test]
fn what_comes_and_lies_still_is_at_rest_at_once() {
    let vols = volumes();
    for rule in
        [DrawnTime::shown(Duration::ZERO, 60), DrawnTime::InterpolateLate { d_render: Duration::from_millis(50) }]
    {
        let mut layer = DisplayLayer::new(DisplaySettings { drawn_time: rule, ..Default::default() });
        let mut objects = vec![ball(1, at(0.0, 0.0, -5.0), [0.0; 3])];
        let mut unrested = vec![];
        for f in 0..30u64 {
            match f {
                10..=14 => {
                    objects.extend((0..100).map(|n| ball(u128::from(f * 100 + n), at(n as f64, 0.0, -9.0), [0.0; 3])))
                }
                16 => objects.push(ball(5_000, at(0.0, 3.0, -5.0), [0.0, -1.0, 0.0])),
                18 => objects.retain(|o| o.id != ObjectId::from_u128(1)),
                20 => objects.push(ball(1, at(1.0, 0.0, -5.0), [0.0; 3])),
                _ => {}
            }
            objects.sort_by_key(|o| o.id);
            let t = frame_time(f, 60);
            let v = view(f, t, objects.clone());
            let local = LocalPresentation { display_time: t, hands: [None, None] };
            let d = layer.frame(FrameInput { view: &v, display_time: t, volumes: &vols, local: &local });
            unrested.push(d.objects.iter().map(|o| o.id.to_u128()).collect::<Vec<_>>());
        }
        assert!(unrested[10..16].iter().all(|ids| ids.is_empty()), "{rule:?}: {:?}", &unrested[10..16]);
        assert_eq!(unrested[17], [5_000], "{rule:?}: it falls");
        assert_eq!(unrested[20], [1, 5_000], "{rule:?}: it lay elsewhere a moment ago");
    }
}

/// One ball rolls past others that lie still: a view's arrival, its picture and a search for what the mouse points at go
/// over as many blocks of the view's tree, and over as many objects, in a world of ten thousand as in one of three
/// hundred.
#[test]
fn a_picture_costs_the_same_in_a_world_of_any_size() {
    use pe_render::desktop_hand::Targets;
    let count = |balls: u128| {
        // Ids as the engine's are: spread over all the bits.
        let spread = |n: u128| ObjectId::from_u128(n.wrapping_mul(0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C835));
        let mut objects: pe_seams::ViewObjects = (1..=balls)
            .map(|n| ViewObject { id: spread(n), ..ball(1, at((n % 100) as f64, -9.0, (n / 100) as f64), [0.0; 3]) })
            .collect();
        let vols = volumes();
        let mut layer = DisplayLayer::new(DisplaySettings {
            drawn_time: DrawnTime::shown(Duration::ZERO, 60),
            ..Default::default()
        });
        let (mut keeper, mut targets) = (SceneKeeper::default(), Targets::default());
        let (own, placed) = (Arc::new(OwnLooks::new()), Placements::default());
        let (mut most, mut unrested, mut hit) = (0, 0, 0);
        for f in 0..40u64 {
            objects.put(ViewObject { id: spread(0), ..ball(1, at(f as f64 * 0.01, 0.0, -5.0), [0.6, 0.0, 0.0]) });
            let v = Arc::new(FrameView { objects: objects.clone(), ..(*view(f, frame_time(f, 60), vec![])).clone() });
            let from = pe_seams::idmap::visits();
            let local = LocalPresentation { display_time: frame_time(f, 60), hands: [None, None] };
            let out =
                layer.frame(FrameInput { view: &v, display_time: local.display_time, volumes: &vols, local: &local });
            let picture = keeper.picture(&v, &out, &own, &placed);
            targets.drawn(&v, &out);
            hit = targets.ahead(Pos::ORIGIN, DVec3::NEG_Z).len();
            if f >= 10 {
                most = most.max(pe_seams::idmap::visits() - from);
                unrested = unrested.max(out.objects.len());
            }
            assert_eq!((picture.kept.len(), picture.items.len()), (balls as usize + 1, 0));
        }
        println!("{balls} balls: {most} blocks, {unrested} not at rest, {hit} ahead");
        (most, unrested, hit)
    };
    let (few, many) = (count(300), count(10_000));
    assert_eq!((few.1, many.1), (1, 1), "the rolling ball alone");
    assert_eq!((few.2, many.2), (1, 1));
    // The tree is a few levels deeper.
    assert!(few.0 > 0 && many.0 <= few.0 + 40, "{} blocks for 300 balls, {} for 10,000", few.0, many.0);
}

/// A change the kept picture missed is found by looking round and counted once. The next picture is drawn anew, and
/// after a second one every picture is.
#[test]
fn a_change_the_kept_picture_missed_is_found_by_looking_round() {
    let balls: Vec<ViewObject> = (1..=200).map(|n| ball(n, at(n as f64, 0.0, -5.0), [0.0; 3])).collect();
    let mut layer = DisplayLayer::new(DisplaySettings::default());
    let vols = volumes();
    // Until all are at rest: what isn't is drawn anew in every picture, so nothing of it could stay wrong.
    let (v, out) = (0..40)
        .map(|f| {
            let v = view(f, frame_time(f, 60), balls.clone());
            let local = LocalPresentation { display_time: frame_time(f, 60), hands: [None, None] };
            let input = FrameInput { view: &v, display_time: local.display_time, volumes: &vols, local: &local };
            let out = layer.frame(input);
            (v, out)
        })
        .last()
        .unwrap();
    assert!(out.objects.is_empty(), "{} not at rest", out.objects.len());
    let (own, placed) = (Arc::new(OwnLooks::new()), Placements::default());
    let right = SceneKeeper::default().picture(&v, &out, &own, &placed);
    assert_eq!(right.kept.len(), 200);
    for gone in [false, true] {
        let mut keeper = SceneKeeper::default();
        let picture = |k: &mut SceneKeeper| k.picture(&v, &out, &own, &placed).kept.iter().eq(&right.kept);
        // One round is at most the objects by four a picture.
        assert!((0..60).all(|_| picture(&mut keeper)));
        assert!(keeper.missed == 0 && keeper.compared >= 200, "{}, {}", keeper.missed, keeper.compared);
        let find = |k: &mut SceneKeeper, missed: u64| {
            assert!((0..50).any(|_| {
                picture(k);
                k.missed == missed
            }));
        };
        // What left one wrong may have left others: once one is found, the next picture has the other right too.
        keeper.spoil(ObjectId::from_u128(150), gone);
        keeper.spoil(ObjectId::from_u128(170), !gone);
        find(&mut keeper, 1);
        assert!(!keeper.off());
        assert!(keeper.picture(&v, &out, &own, &placed).kept.iter().eq(&right.kept), "gone: {gone}");
        assert_eq!(keeper.missed, 1, "nobody had to find the other");
        // Found wrong again after that, nothing is kept any more, and what is drawn stays right.
        keeper.spoil(ObjectId::from_u128(190), gone);
        find(&mut keeper, 2);
        assert!(keeper.off());
        keeper.spoil(ObjectId::from_u128(150), gone);
        for _ in 0..3 {
            assert!(keeper.picture(&v, &out, &own, &placed).kept.iter().eq(&right.kept), "gone: {gone}");
        }
        assert_eq!(keeper.missed, 2);
    }
}
