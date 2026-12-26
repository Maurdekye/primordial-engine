//! One frame of the Index (pe-app `index`) drawn with the engine's own renderer on the software adapter, read back to a
//! PNG (never a screen capture): `cargo run -p pe-app --release --example index_png -- <out.png>`.
//!
//! What is real and what is staged:
//! - Real: the plane world (pe-world's preset, stepped a second on pe-replica), the target's components and fields
//!   (read by the Index's own worker through pe-api's `world_query`), the pick, the panel, the ray and the cursor
//!   (pe-app's `IndexUi`, the code the app runs), and the drawing.
//! - Staged: the hold. The Index isn't spawned and grabbed by a hand here. An Index object and a right hand are added
//!   to the view, the Index marked held by that hand ([`ViewFlags::HELD_LOCAL`]), and the hand's ray aimed at the
//!   target. The camera stands where a player's head would.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use glam::DVec3;
use pe_app::index::{INDEX_COLOUR, INDEX_HALF, Index, IndexUi};
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::gpu::{AdapterChoice, GpuContext};
use pe_render::menu::{Ui, UiInput, UiRay};
use pe_render::pose::{WorldPose, offset_vec};
use pe_render::scene::{RenderSettings, Renderer, Scene};
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::TestKeys;
use pe_seams::view::{Drawn, Hand, Holder, Material, ObjectClass, Shape, ViewFlags, ViewObject};
use pe_seams::{DomainId, EntrySource, Frame, Hash, HostTime, LineId, ObjectId, Offset, Pos, Replica, SignedEntry};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, perm};

struct Empty;

impl EntrySource for Empty {
    fn entries_at(&self, _frame: Frame) -> Option<&[SignedEntry]> {
        Some(&[])
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).expect("in range")
}

fn object(id: ObjectId, pos: Pos) -> ViewObject {
    ViewObject {
        id,
        class: ObjectClass::World,
        pos,
        rotation: [0.0, 0.0, 0.0, 1.0],
        scale: [1.0; 3],
        linear_velocity: [0.0; 3],
        angular_velocity: [0.0; 3],
        shape: None,
        light: None,
        sound: None,
        drawn: None,
        face: None,
        file: None,
        radius: 0.0,
        hand_of: None,
        body_of: None,
        held_by: None,
        grip: None,
        fingers: None,
        flags: ViewFlags::default(),
        version: None,
    }
}

fn main() {
    let out = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "index.png".into()));
    let keys = TestKeys::new(3, 2);
    let me = keys.key(0);
    let line = LineId(Hash([7; 32]));
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(me, perm::ADMIN | perm::EDITOR), (keys.key(1), perm::EDITOR)],
    };
    let world = m1_session(&s, BlobStore::default()).expect("the plane");
    let facts = pe_app::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(me) };
    let api = pe_app::api::Ports::new(world.snapshot(Frame(0)), facts, || {}).api();
    let clock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };
    let config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(clock));
    let mut r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    r.advance(Frame(60), &mut Empty);
    let mut view = (*r.view()).clone();

    // The target: the box nearest the spawn ground that isn't a player's or the floor (the course's nearest piece); the head 3 m south of it at standing height, facing it.
    let target = view
        .objects
        .iter()
        .filter(|o| matches!(o.shape, Some(Shape::Box { .. })) && o.body_of.is_none() && o.radius < 2.0)
        .filter(|o| offset_vec(o.pos - Pos::ORIGIN).y > -5.0)
        .min_by(|a, b| {
            let d = |o: &ViewObject| offset_vec(o.pos - Pos::ORIGIN).length();
            d(a).total_cmp(&d(b))
        })
        .map(|o| (o.id, o.pos))
        .expect("a shaped object on the plane");
    let t = offset_vec(target.1 - Pos::ORIGIN);
    eprintln!("target {:?} at {t:?}", target.0);
    let head = WorldPose { pos: at([t.x, 1.6, t.z + 3.0]), rot: glam::DQuat::IDENTITY };
    let to = offset_vec(target.1 - head.pos);
    let rot = glam::DQuat::from_rotation_arc(DVec3::NEG_Z, DVec3::new(to.x, 0.0, to.z).normalize());
    let head = WorldPose { pos: head.pos, rot };

    // Staged: a right hand down and to the right of the head, holding an Index.
    let hand_at = head.moved(rot * DVec3::new(0.0, -0.17, -0.45)).pos;
    let (hand_id, index_id) = (ObjectId::from_u128(u128::MAX - 1), ObjectId::from_u128(u128::MAX));
    let mut hand = object(hand_id, hand_at);
    hand.hand_of = Some((me, Hand::Right));
    let mut index = object(index_id, hand_at);
    let aim = offset_vec(target.1 - hand_at).normalize();
    index.pos = WorldPose { pos: hand_at, rot: glam::DQuat::IDENTITY }.moved(aim * 0.08).pos;
    let lr = glam::DQuat::from_rotation_arc(DVec3::NEG_Z, aim);
    index.rotation = [lr.x as f32, lr.y as f32, lr.z as f32, lr.w as f32];
    index.shape = Some(Shape::Box { half_extents: INDEX_HALF });
    index.drawn = Some(Drawn {
        mesh: Shape::Box { half_extents: INDEX_HALF },
        radius: 0.09,
        shadows: true,
        material: Arc::new(Material { color: INDEX_COLOUR, roughness: 0.5, metalness: 0.3, ..Material::PLAIN }),
    });
    index.radius = 0.09;
    index.held_by = Some(Holder { member: me, hand: hand_id });
    index.flags = ViewFlags::HELD_LOCAL;
    view.objects.put(hand);
    view.objects.put(index);
    let view = Arc::new(view);

    let mut types = pe_app::index::Types::default();
    types.refresh(&*api, &pe_app::index::reader(me));
    let read = pe_app::index::read(&*api, &pe_app::index::reader(me), target.0, &types);
    eprintln!("the worker's read: title {:?}, {} lines, first {:?}", read.title, read.lines.len(), read.lines.first());
    let worker = Index::start(api, me).expect("the Index's worker");
    let mut ui = IndexUi::staged(None, worker, [index_id].into_iter().collect::<HashSet<_>>());
    let input = UiInput {
        camera_parent: false,
        parent: head,
        now: HostTime(2_000_000_000),
        head,
        scale: 1.0,
        aspect: 16.0 / 9.0,
        rays: vec![UiRay { pointer: 1, origin: hand_at, dir: aim, pressed: false, clicks: 0 }],
        toggled: false,
        wrist: None,
        draw_rays: true,
        view: Some(view.clone()),
        turns: 0,
        typed: Vec::new(),
        keyboard: false,
    };
    // The first frame aims the worker; a later one shows what it read.
    ui.frame(&input);
    std::thread::sleep(Duration::from_millis(800));
    let shown = ui.frame(&input);
    eprintln!("{} overlays", shown.overlays.len());

    let mut scene = Scene::simulated(&view);
    scene.overlays.extend(shown.overlays);
    let ctx = GpuContext::headless(AdapterChoice::SoftwareOnly).expect("software adapter");
    eprintln!("adapter: {}", ctx.describe());
    let mut renderer = Renderer::new(ctx, RenderSettings::default());
    let cam = Camera::placed(head, Fov::symmetric(1.0, 16.0 / 9.0), DepthRange::DESKTOP);
    let img = renderer
        .capture(&scene, cam, [1280, 720])
        .expect("capture")
        .wait(&renderer.context().device, Duration::from_secs(120))
        .expect("readback");
    std::fs::write(&out, img.encode_png()).expect("write");
    eprintln!("wrote {}", out.display());
}
