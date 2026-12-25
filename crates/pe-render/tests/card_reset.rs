//! A graphics card reset (render.md 4.1), on a software adapter: the device is lost on purpose (`Device::destroy`), as a
//! reset loses it. Skipped without a software adapter, like the other GPU tests. `PE_RENDER_TEST_HARDWARE=1` uses the
//! card instead, which loses this test's own device and disturbs nothing else.

use std::time::{Duration, Instant};

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::capture::{CaptureError, Image};
use pe_render::capture_service::{Aim, CaptureQueue, CaptureServer, LookAt, Order, ShotError};
use pe_render::gpu::{AdapterChoice, GpuContext, init_buffer, tend};
use pe_render::kept::{Kept, KeptObject};
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, RenderSettings, Renderer, Scene};
use pe_render::testing::{Need, one_device_at_a_time, skip};
use pe_render::wgpu;
use pe_seams::{
    Appearance, DomainId, Frame, FrameView, Health, HostTime, ObjectId, Offset, Pos, RigTransform, Shape, ViewCounters,
};

const SIZE: [u32; 2] = [160, 90];

#[track_caller]
fn context() -> Option<GpuContext> {
    let hardware = std::env::var_os("PE_RENDER_TEST_HARDWARE").is_some_and(|v| v == "1");
    let choice = if hardware { AdapterChoice::Any } else { AdapterChoice::SoftwareOnly };
    match GpuContext::headless(choice) {
        Ok(ctx) => {
            eprintln!("adapter: {}", ctx.describe());
            Some(ctx)
        }
        Err(e) => {
            skip(Need::Adapter, format_args!("no software adapter ({e})"));
            None
        }
    }
}

/// A floor and a ball, which rest on the card, and a capsule of `aspect`, whose mesh is uploaded when it is first drawn.
fn scene(aspect: f32) -> (Scene, Camera) {
    let item = |id, d: [f64; 3], shape, base_color| DrawItem {
        id: ObjectId::from_u128(id),
        pose: WorldPose { pos: Pos::ORIGIN.checked_add(Offset(d)).unwrap(), rot: DQuat::IDENTITY },
        scale: [1.0; 3],
        shape,
        appearance: Appearance { base_color, ..DEFAULT_APPEARANCE },
        radius: 3.0,
        material: None,
        outline: None,
        ghost: None,
        shadows: true,
    };
    let kept = [
        item(1, [0.0, -0.05, -3.0], Shape::Box { half_extents: [3.0, 0.05, 3.0] }, [0.5, 0.5, 0.55, 1.0]),
        item(2, [-0.5, 0.3, -3.0], Shape::Sphere { radius: 0.3 }, [0.8, 0.2, 0.15, 1.0]),
    ]
    .map(|it| (it.id, Kept::from(KeptObject { item: Some(it), ..Default::default() })))
    .into_iter()
    .collect();
    let capsule = Shape::Capsule { radius: 0.1, half_height: 0.1 * aspect };
    let items = vec![item(3, [0.4, 0.4, -3.0], capsule, [0.3, 0.75, 0.3, 1.0])];
    let eye = Pos::ORIGIN.checked_add(Offset([0.0, 1.6, 0.0])).unwrap();
    let camera = Camera::placed(
        WorldPose { pos: eye, rot: DQuat::from_rotation_x(-0.45) },
        Fov::symmetric(1.0, 16.0 / 9.0),
        DepthRange::DESKTOP,
    );
    (Scene { kept, items, ..Scene::default() }, camera)
}

/// Draw it, through the calls a running game makes.
fn draw(r: &mut Renderer, aspect: f32) -> Result<Image, CaptureError> {
    let (scene, camera) = scene(aspect);
    let shot = r.capture(&scene, camera, SIZE)?;
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(done) = shot.poll(r.context()) {
            return done;
        }
        assert!(Instant::now() < until, "the readback never ended");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Lose the device. wgpu tells of a real loss from the very call that meets it (`Device::lose`, read in wgpu-core 30), so
/// no call is made on a dead device before that. It tells of this one only when polled.
fn lose(ctx: &GpuContext) {
    ctx.device.destroy();
    let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
    assert!(ctx.lost().is_some(), "noticed");
}

/// Everything a frame does between the loss and the moment it is noticed goes by without a panic, which would end a
/// release build. A new renderer on a new device then draws the same picture.
#[test]
fn a_lost_device_never_panics_and_a_new_one_draws_the_same() {
    let _one = one_device_at_a_time();
    let Some(ctx) = context() else { return };
    let mut r = Renderer::new(ctx.clone(), RenderSettings::default());
    let before = draw(&mut r, 1.0).expect("drawn");
    assert!(before.rgba.as_chunks::<4>().0.iter().any(|p| p[0] > p[2].saturating_add(60)), "the red ball shows");

    // New meshes are uploaded, targets are made and the timer is read, until whoever draws looks whether it is lost.
    lose(&ctx);
    for aspect in [1.0, 2.5, 3.5] {
        let (scene, camera) = scene(aspect);
        let _ = r.capture(&scene, camera, [SIZE[0] + aspect as u32, SIZE[1]]);
    }
    for aspect in [1.0, 4.5] {
        assert!(draw(&mut r, aspect).is_err(), "nothing comes back from a lost device");
    }
    init_buffer(&ctx.device, "on a lost device", &[1, 2, 3], wgpu::BufferUsages::VERTEX);
    tend(&ctx.queue);
    let asked = Instant::now();
    assert!(
        ctx.finish(Duration::from_secs(20)) && asked.elapsed() < Duration::from_secs(5),
        "nothing left to wait for"
    );
    // A renderer can even be made on it: a second loss while the first is being repaired.
    drop(Renderer::new(ctx.clone(), RenderSettings::default()));
    drop((r, ctx));

    let ctx = context().expect("the adapter is still there");
    let mut r = Renderer::new(ctx, RenderSettings::default());
    assert_eq!(draw(&mut r, 1.0).expect("drawn again").rgba, before.rgba);
}

/// The buffer the helper makes holds what it was given, at any length.
#[test]
fn a_buffer_made_with_its_bytes_holds_them() {
    let _one = one_device_at_a_time();
    let Some(ctx) = context() else { return };
    for n in [0usize, 1, 4, 7] {
        let bytes: Vec<u8> = (1..=n as u8).collect();
        let b = init_buffer(&ctx.device, "bytes", &bytes, wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
        assert_eq!(b.size(), n.next_multiple_of(4) as u64);
        if n == 0 {
            continue;
        }
        b.slice(..).map_async(wgpu::MapMode::Read, |r| r.expect("mapped"));
        assert!(ctx.finish(Duration::from_secs(20)));
        tend(&ctx.queue);
        assert_eq!(b.slice(..).get_mapped_range().expect("mapped")[..n], bytes[..]);
    }
    assert_eq!(ctx.lost(), None);
}

/// A picture asked for just before the reset is answered, not left to its deadline.
#[test]
fn a_capture_in_flight_is_told_of_the_reset() {
    let _one = one_device_at_a_time();
    let Some(ctx) = context() else { return };
    let mut r = Renderer::new(ctx.clone(), RenderSettings::default());
    let queue = CaptureQueue::new();
    let mut server = CaptureServer::new(queue.clone());
    let order = Order {
        aim: Aim::Placed {
            at: Pos::ORIGIN,
            look_at: LookAt::Point(Pos::ORIGIN.checked_add(Offset([0.0, 0.0, -1.0])).unwrap()),
            fov_deg: None,
        },
        size: SIZE,
        highlight: vec![],
        labels: vec![],
        visible: false,
    };
    let asked = std::thread::spawn(move || queue.request(order, Instant::now() + Duration::from_secs(60)));
    let view = FrameView {
        frame: Frame(1),
        domain: DomainId(0),
        sim_time: HostTime(0),
        final_frame: None,
        health: Health::Agreed,
        local_rig: RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
        objects: Default::default(),
        effects: vec![],
        retracted: vec![],
        counters: ViewCounters::default(),
        changes: vec![],
        activations: vec![],
        activations_retracted: vec![],
        hits: vec![],
        hits_from: None,
        unlisted_corrections: None,
        heads: vec![],
        places: None,
    };
    let until = Instant::now() + Duration::from_secs(30);
    while !server.busy() {
        assert!(Instant::now() < until, "the order never arrived");
        server.serve(&mut r, &view, None);
    }
    lose(&ctx);
    server.card_reset();
    assert!(!server.busy());
    assert!(matches!(asked.join().unwrap(), Err(ShotError::Failed(why)) if why.contains("reset")));
}
