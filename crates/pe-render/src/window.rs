//! The desktop window and its loop (render.md 9, 10): one winit window, paced by its present (`Fifo`), drawing the
//! newest frame view through the display layer, with the desktop hand.
//!
//! - **Threads:** winit's event loop runs on the thread that calls [`run_desktop`]; in desktop mode that thread is the
//!   render thread (render.md R5, WS-app's call). The simulation publishes into the [`FrameSlot`] from its own thread
//!   and never waits on this one.
//! - **Pacing:** the period is the monitor's reported refresh rate, else the measured present interval; the display
//!   time is the next present (now plus one period). The quality ladder runs on durations.
//! - **Minimized or occluded:** nothing is drawn; the simulation keeps running.
//! - **Camera:** right-drag looks. In a world with a body for the player (friend-test locomotion, L4b), W A S D,
//!   Space and the look's yaw go to the simulation through [`DesktopConfig::moves`] (`crate::desktop_move`), and the
//!   eye is the body's head on the view's rig: the simulation walks and turns the body. In a world without one (the
//!   ball pit), the M1 fly controls stay: WASD moves the eye in the rig frame, Space and C up and down.
//! - **The render scale** is not applied on the desktop yet: the desktop ladder only records it. MSAA is applied.

use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::{DQuat, DVec3};
use pe_seams::{FrameView, HostTime, RigPose, ViewFlags};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::camera::{Camera, DepthRange, Fov};
use crate::counters::RunReport;
use crate::desktop_hand::{DesktopHand, DesktopHandFeed, DesktopHandSettings, PointerInput, Target, Targets};
use crate::desktop_move::{DesktopMove, DesktopMoveFeed, DesktopMoveSettings, MoveKeys};
use crate::effects::EffectCommand;
use crate::gpu::{BackendOverride, ContextError, GpuContext, desktop_order};
use crate::labels::text_width;
use crate::notices::{Line, StripCache, window_overlay, window_text_px};
use crate::pacing::{DESKTOP_LADDER, Pacer, PacerSettings, PeriodSource};
use crate::pose::quat;
use crate::present::{FrameSlot, Presenter};
use crate::scene::{EyeView, RenderSettings, Renderer};
use crate::{DisplayHand, LocalPresentation};

/// Where sounds and haptics go (pe-app); pe-render plays particles itself.
pub trait EffectSink {
    fn command(&mut self, c: &EffectCommand);
}

/// The desktop's settings.
pub struct DesktopConfig {
    pub title: String,
    pub size: [u32; 2],
    /// `Fifo` (vsync) by default; `Mailbox` as a setting (render.md 10).
    pub present_mode: wgpu::PresentMode,
    pub vertical_fov: f32,
    /// The shared host clock (QPC on Windows), the one the simulation stamps `sim_time` with.
    pub clock: Arc<dyn Fn() -> HostTime + Send + Sync>,
    pub presenter: Presenter,
    pub render: RenderSettings,
    pub hand: DesktopHandSettings,
    /// The eye's starting pose in the rig frame.
    pub eye: RigPose,
    /// Close the window after this long (tests, demos); `None` runs until closed.
    pub run_for: Option<Duration>,
    /// Write the window's own frame to a PNG once, this long after the window opens: the swapchain image read back
    /// in-process before it is presented, so nothing outside pe-render's drawing can appear in it.
    pub snapshot: Option<(Duration, std::path::PathBuf)>,
    /// `view_capture`'s orders (api.md 8), served once a frame after the present, from the frame's view, with this
    /// window's camera as the player's.
    pub captures: Option<Arc<crate::capture_service::CaptureQueue>>,
    /// The menus (render.md 8.2, `crate::menu`): aimed with the mouse, toggled with Tab. A left press that lands on a
    /// panel goes to it, not to the hand.
    pub ui: Option<Box<dyn crate::menu::Ui>>,
    /// Whether to show [`MENU_HINT`] now; the UI's owner says when. `None`: never.
    pub menu_hint: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The desktop's locomotion (L4b): sampled once a display frame from W A S D, Space and the look, for the
    /// simulation's move feed. `None`: nothing reads it (the demos).
    pub moves: Option<Arc<DesktopMoveFeed>>,
    pub walk: DesktopMoveSettings,
    /// Told of each display frame as it starts: now, and when the frame is shown. It must not wait. For the local scripts
    /// (logic.md 7.5).
    pub on_frame: Option<fn(HostTime, HostTime)>,
}

/// What a run measured (render.md 13's per-frame numbers, summarized).
#[derive(Clone, Debug, Default)]
pub struct DesktopReport {
    pub adapter: String,
    /// The window's setup, milliseconds: its surface and context, and the renderer's pipelines (FXC compiles them on
    /// D3D12). 0 for a view on a context the caller made.
    pub setup_ms: f64,
    pub frames: u64,
    /// Present intervals, milliseconds.
    pub intervals_ms: Vec<f64>,
    pub cpu_record_ms: Vec<f64>,
    /// GPU time per frame, from timestamp queries (empty on an adapter without them).
    pub gpu_ms: Vec<f64>,
    pub skipped: u64,
    pub quality_changes: u64,
    /// How often the graphics card reset, and the window made everything on it again.
    pub resets: u64,
    pub monitor_mhz: Option<u32>,
    /// The snapshot's outcome, when one was asked for.
    pub snapshot: Option<Result<std::path::PathBuf, String>>,
    /// The presenter's counters for the whole run (render.md 13), set when the window closes; None before.
    pub render: Option<RunReport>,
}

/// A lost surface is made again on the same window and device (review L3). False if that fails, so the caller backs
/// off instead of retrying at once.
fn recreate_surface(window: &Arc<Window>, g: &mut Gfx) -> bool {
    let made = {
        let _one_at_a_time = crate::gpu::creation_lock();
        g.renderer.context().instance.create_surface(window.clone())
    };
    match made {
        Ok(s) => {
            // Drop the old surface and its swapchain before configuring the new one: on Vulkan, two swapchains on one
            // window can fail with VK_ERROR_NATIVE_WINDOW_IN_USE_KHR (recheck nit, part 2a).
            drop(std::mem::replace(&mut g.surface, s));
            g.surface.configure(&g.renderer.context().device, &g.config);
            true
        }
        Err(_) => false,
    }
}

/// Read the swapchain image back before present and write it as an RGBA PNG.
fn snapshot(
    g: &Gfx,
    tex: &wgpu::Texture,
    size: [u32; 2],
    path: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    if !g.config.usage.contains(wgpu::TextureUsages::COPY_SRC) {
        return Err("the surface does not allow copies".into());
    }
    use wgpu::TextureFormat as F;
    if !matches!(g.config.format, F::Bgra8Unorm | F::Bgra8UnormSrgb | F::Rgba8Unorm | F::Rgba8UnormSrgb) {
        return Err(format!("snapshots read 8-bit RGBA or BGRA only, not {:?}", g.config.format));
    }
    let ctx = g.renderer.context();
    let row = (size[0] * 4).div_ceil(256) * 256;
    let buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("window snapshot"),
        size: row as u64 * size[1] as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = ctx.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(size[1]) },
        },
        wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
    );
    ctx.queue.submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    if !ctx.finish(Duration::from_secs(5)) {
        return Err("the readback timed out".into());
    }
    let data = buf.slice(..).get_mapped_range().map_err(|e| format!("{e:?}"))?;
    let bgra = matches!(g.config.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
    let mut rgba = Vec::with_capacity((size[0] * size[1] * 4) as usize);
    for y in 0..size[1] as usize {
        for px in data[y * row as usize..y * row as usize + size[0] as usize * 4].chunks(4) {
            if bgra {
                rgba.extend_from_slice(&[px[2], px[1], px[0], 255])
            } else {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255])
            }
        }
    }
    drop(data);
    buf.unmap();
    let img = crate::capture::Image { width: size[0], height: size[1], rgba };
    std::fs::write(path, img.encode_png()).map_err(|e| e.to_string())?;
    Ok(path.to_path_buf())
}

#[derive(Default)]
struct Pointer {
    pos: Option<[f64; 2]>,
    left: bool,
    right: bool,
    shift: bool,
    /// F, held: a strike draws (desktop_hand's module doc).
    strike: bool,
    wheel: f64,
    last_drag: Option<[f64; 2]>,
    keys: [bool; 8], // W A S D Space C Q E
    /// H, held: the controls show.
    help: bool,
    /// Tab was pressed since the last frame: the menu toggles.
    tab: bool,
    /// R presses since the last frame: the held Index's next page (pe-app's index).
    turns: u32,
    /// Left presses since the last frame.
    clicks: u32,
    grip: crate::desktop_hand::MouseGrip,
    /// The look's drag since the last frame, pixels: the walker's turn and pitch.
    look: [f64; 2],
    /// Ctrl is down (Ctrl+V pastes into a text field).
    ctrl: bool,
    /// The UI's text field has the keyboard (its last frame's [`crate::menu::UiOutput::text`]): keys are typed, not
    /// controls.
    typing: bool,
    /// The keys typed since the last frame, while `typing`.
    typed: Vec<crate::menu::Typed>,
}

impl Pointer {
    fn left_button(&mut self, down: bool) {
        self.clicks += u32::from(down && !self.left);
        self.left = down;
    }

    /// Whether the mouse holds the hand closed in this frame, whose menus gave `ui`. The clicks are used up.
    fn closes_hand(&mut self, ui: Option<&crate::menu::UiOutput>) -> bool {
        let clicks = std::mem::take(&mut self.clicks);
        self.grip.closed(self.left, clicks, ui)
    }
}

/// A movement key's place in [`Pointer::keys`].
fn control_index(k: PhysicalKey) -> Option<usize> {
    Some(match k {
        PhysicalKey::Code(KeyCode::KeyW) => 0,
        PhysicalKey::Code(KeyCode::KeyA) => 1,
        PhysicalKey::Code(KeyCode::KeyS) => 2,
        PhysicalKey::Code(KeyCode::KeyD) => 3,
        PhysicalKey::Code(KeyCode::Space) => 4,
        PhysicalKey::Code(KeyCode::KeyC) => 5,
        PhysicalKey::Code(KeyCode::KeyQ) => 6,
        PhysicalKey::Code(KeyCode::KeyE) => 7,
        _ => return None,
    })
}

/// What a key press types into a text field that has the keyboard, if anything: the layout's characters (no control
/// characters), Backspace and the left and right arrows (repeating), Enter, Escape and Ctrl+V. With Ctrl down a letter types nothing (Ctrl+V is
/// paste), but any other character still types: Windows reports AltGr as Ctrl+Alt, and AltGr gives `[` and `]` (an
/// IPv6 address's brackets) on German and French layouts (@engine-architect L3). winit's `text` leaves Ctrl out.
fn typed_keys(key: &Key, text: Option<&str>, repeat: bool, ctrl: bool, out: &mut Vec<crate::menu::Typed>) {
    use crate::menu::Typed;
    match key {
        Key::Named(NamedKey::Backspace) => out.push(Typed::Backspace),
        Key::Named(NamedKey::ArrowLeft) => out.push(Typed::Left),
        Key::Named(NamedKey::ArrowRight) => out.push(Typed::Right),
        Key::Named(NamedKey::Enter) if !repeat => out.push(Typed::Enter),
        Key::Named(NamedKey::Escape) if !repeat => out.push(Typed::Escape),
        Key::Character(c) if ctrl && c.eq_ignore_ascii_case("v") => {
            if !repeat {
                out.push(Typed::Paste);
            }
        }
        Key::Character(c) if ctrl && c.chars().any(char::is_alphabetic) => {}
        _ => out.extend(text.unwrap_or("").chars().filter(|c| !c.is_control()).map(Typed::Char)),
    }
}

/// All the window has to say of its controls by itself (the user, 2026-12-22: "just whats needed to open the menu"), while
/// [`DesktopConfig::menu_hint`] asks for it.
pub const MENU_HINT: &str = "Tab: menu";
/// The desktop controls (render.md 9), two lines at the bottom of the window while H is held.
pub const HELP_LINES: [&str; 2] = [
    "Point: mouse  ·  Grab: hold the left button, let go to throw  ·  While holding, nearer / farther: wheel  ·  Push: Shift",
    "Look: right-drag  ·  Move: W A S D, Space up, C down  ·  Roll: Q / E  ·  Strike: F + drag down  ·  Menu: Tab",
];
/// The controls' second line in a world with a body for the player (L4b): the keys walk it.
pub const HELP_WALK: &str =
    "Look: right-drag  ·  Walk: W A S D  ·  Jump: Space  ·  Roll: Q / E  ·  Strike: F + drag down  ·  Menu: Tab";

/// What the window says of its controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Help {
    Nothing,
    /// [`MENU_HINT`].
    Menu,
    /// All of them, H being held; the walking ones when `walk`.
    All {
        walk: bool,
    },
}

/// The lines the window shows over the scene, top first: the status line, the controls, then the notices.
pub fn window_lines(status: Option<&str>, help: Help, notices: &[Line]) -> Vec<Line> {
    let line = |t: &str| Line { text: t.to_string(), alpha: 1.0 };
    let help: &[&str] = match help {
        Help::Nothing => &[],
        Help::Menu => &[MENU_HINT],
        Help::All { walk: false } => &HELP_LINES,
        Help::All { walk: true } => &[HELP_LINES[0], HELP_WALK],
    };
    status.into_iter().chain(help.iter().copied()).map(line).chain(notices.iter().cloned()).collect()
}

/// The text size for `lines` in a window `width` pixels wide: [`window_text_px`]'s, smaller if the widest line would
/// not fit in 94 % of the width.
pub fn fitted_text_px(lines: &[Line], window: [u32; 2]) -> f32 {
    let px = window_text_px(window[1]);
    let widest = lines.iter().map(|l| text_width(&l.text, px)).fold(0.0, f32::max);
    let room = 0.94 * window[0] as f32 - 0.8 * px;
    if widest > room && widest > 0.0 { (px * room / widest).max(8.0) } else { px }
}

/// What draws on the graphics card: all of it goes when the card resets.
struct Gfx {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    format: wgpu::TextureFormat,
    renderer: Renderer,
}

/// The desktop view: pe-app's main thread owns the winit window and its event loop, and forwards the window's
/// events here (app.md, WS-app). [`run_desktop`] is the same view with its own event loop, for demos and tests.
pub struct DesktopView {
    cfg: DesktopConfig,
    slot: Arc<FrameSlot>,
    feed: Arc<DesktopHandFeed>,
    sink: Box<dyn EffectSink>,
    window: Arc<Window>,
    /// `None` between a card reset and the first try after it that succeeds.
    gfx: Option<Gfx>,
    resets: Resets,
    pacer: Pacer,
    hand: DesktopHand,
    pointer: Pointer,
    yaw: f64,
    pitch: f64,
    eye_pos: DVec3,
    walker: DesktopMove,
    /// `Occluded(true)` from the window system.
    occluded: bool,
    /// A zero-sized window (minimized), kept apart from `occluded` (review L5).
    minimized: bool,
    /// After a failed acquire, no redraw is asked for before this.
    backoff_until: Option<Instant>,
    started: Instant,
    last_present: Option<Instant>,
    last_frame: Option<HostTime>,
    /// The newest view taken, drawn again when no new one was published.
    last_view: Option<Arc<FrameView>>,
    /// `view_capture`'s server, when the config gives a queue.
    captures: Option<crate::capture_service::CaptureServer>,
    targets: Targets,
    /// What the local player's hand holds, as a solid at its drawn pose: the strike's axis (desktop_hand's module doc).
    held: Option<Target>,
    /// The notices strip's image (render.md 8.1).
    strip: StripCache,
    report: DesktopReport,
    /// The demo recorder, with `PE_RECORD_DIR` set (recorder.rs).
    recorder: Option<crate::recorder::Recorder>,
}

/// A desktop-only window's surface and a GPU context that can present to it (render.md 4): each backend of
/// [`desktop_order`] (D3D12, then Vulkan, on Windows; or the one [`crate::gpu::BACKEND_VAR`] forces) in an instance of
/// its own, hardware first, then software. A backend whose turn never comes is never loaded. A window that mirrors
/// VR draws on pe-xr's context instead ([`DesktopView::on`]). The instance, adapter and device are made under the
/// creation lock.
pub fn surface_and_context(window: Arc<Window>) -> Result<(wgpu::Surface<'static>, GpuContext), ContextError> {
    surface_and_context_among(window, &[false, true])
}

/// [`surface_and_context`] on hardware (`false`) and software (`true`) adapters in the order given.
fn surface_and_context_among(
    window: Arc<Window>,
    kinds: &[bool],
) -> Result<(wgpu::Surface<'static>, GpuContext), ContextError> {
    let order = desktop_order(BackendOverride::from_env()?);
    let mut failed = Vec::new();
    for &software in kinds {
        for &backends in &order {
            match surface_and_context_on(window.clone(), backends, software) {
                Ok(made) => return Ok(made),
                Err(e) => failed.push((backends, software, e)),
            }
        }
    }
    Err(attempts_failed(failed))
}

/// Every failed attempt's reason in one error, so a machine that fails everywhere still reports why hardware D3D12
/// failed (@shader-reviewer, on review of the backend order). `NoBackend` when no attempt had a backend built here,
/// `NoAdapter` when none found an adapter (some may have had no backend).
fn attempts_failed(failed: Vec<(wgpu::Backends, bool, ContextError)>) -> ContextError {
    // No backend built here for any attempt (macOS): NoBackend; no adapter on any (some maybe no backend): NoAdapter.
    if !failed.is_empty()
        && let Some(all) = failed.iter().try_fold(wgpu::Backends::empty(), |all, (_, _, e)| match e {
            ContextError::NoBackend(b) => Some(all | *b),
            _ => None,
        })
    {
        return ContextError::NoBackend(all);
    }
    if failed.iter().all(|(_, _, e)| matches!(e, ContextError::NoAdapter | ContextError::NoBackend(_))) {
        return ContextError::NoAdapter;
    }
    let each: Vec<String> = failed
        .iter()
        .map(|(b, software, e)| {
            let name = match *b {
                wgpu::Backends::DX12 => "D3D12".to_string(),
                wgpu::Backends::VULKAN => "Vulkan".to_string(),
                other => format!("{other:?}"),
            };
            format!("{name} {}: {e}", if *software { "software" } else { "hardware" })
        })
        .collect();
    ContextError::Device(format!("no desktop context; {}", each.join("; ")))
}

fn surface_and_context_on(
    window: Arc<Window>,
    backends: wgpu::Backends,
    software: bool,
) -> Result<(wgpu::Surface<'static>, GpuContext), ContextError> {
    let (instance, surface) = {
        let _one_at_a_time = crate::gpu::creation_lock();
        let instance = crate::gpu::instance(backends)?;
        let surface = instance.create_surface(window).map_err(|e| ContextError::Device(e.to_string()))?;
        (instance, surface)
    };
    let ctx = GpuContext::desktop(instance, Some(&surface), software)?;
    Ok((surface, ctx))
}

impl Gfx {
    /// `surface` configured on `ctx` for `cfg`, and a renderer.
    fn new(
        window: &Window,
        surface: wgpu::Surface<'static>,
        ctx: GpuContext,
        cfg: &DesktopConfig,
    ) -> Result<Gfx, ContextError> {
        let size = window.inner_size();
        let Some(mut config) = surface.get_default_config(&ctx.adapter, size.width.max(1), size.height.max(1)) else {
            return Err(ContextError::Device("the surface is not supported by the adapter".into()));
        };
        config.present_mode = cfg.present_mode;
        config.desired_maximum_frame_latency = 2;
        if cfg.snapshot.is_some()
            && surface.get_capabilities(&ctx.adapter).usages.contains(wgpu::TextureUsages::COPY_SRC)
        {
            config.usage |= wgpu::TextureUsages::COPY_SRC;
        }
        // Draw through an sRGB view, so the window reads as the capture and the headset do.
        let format = config.format.add_srgb_suffix();
        if format != config.format {
            config.view_formats = vec![format];
        }
        surface.configure(&ctx.device, &config);
        let mut renderer = Renderer::new(ctx, cfg.render);
        // The window goes at once, and the home is saved, however long a driver is at a player's shader.
        renderer.leave_compiles();
        if let Some(source) = cfg.presenter.mesh_source() {
            renderer.set_mesh_source(source);
        }
        if let Some(source) = cfg.presenter.face_source() {
            renderer.set_face_source(source);
        }
        if let Some(source) = cfg.presenter.custom_source() {
            renderer.set_custom_source(source);
        }
        Ok(Gfx { surface, config, format, renderer })
    }
}

/// Resets within this long of each other count together.
const RESETS_WITHIN: Duration = Duration::from_secs(60);
/// More of them than this, and the window draws in software: something on the card resets it each time.
const RESETS_BEAR: usize = 3;
/// How long only the card itself is tried: a driver being replaced takes a while, and the window would otherwise stay on
/// the slow software adapter.
const CARD_ONLY: Duration = Duration::from_secs(30);

/// The window's graphics card resets (render.md 4.1), and when to try to draw again.
#[derive(Default)]
struct Resets {
    /// Those of the last [`RESETS_WITHIN`].
    recent: Vec<Instant>,
    /// While nothing draws: since when, and when the next try is.
    down: Option<(Instant, Instant)>,
    /// The device that was lost drew in software.
    was_software: bool,
}

impl Resets {
    fn noticed(&mut self, now: Instant, was_software: bool) {
        self.recent.retain(|t| now.saturating_duration_since(*t) < RESETS_WITHIN);
        self.recent.push(now);
        self.down = Some((now, now));
        self.was_software = was_software;
    }

    /// The adapters to try now: `None` before the next try is due, else [`surface_and_context_among`]'s.
    fn due(&self, now: Instant) -> Option<&'static [bool]> {
        let (since, next) = self.down?;
        if now < next {
            return None;
        }
        Some(if self.recent.len() > RESETS_BEAR {
            &[true, false]
        } else if self.was_software || now - since >= CARD_ONLY {
            &[false, true]
        } else {
            &[false]
        })
    }

    /// A try failed: the next is a second later, and every five seconds once the card had its time.
    fn failed(&mut self, now: Instant) {
        if let Some((since, next)) = &mut self.down {
            *next = now + Duration::from_secs(if now - *since < CARD_ONLY { 1 } else { 5 });
        }
    }
}

impl DesktopView {
    /// The view on `window`: its surface and context (see [`surface_and_context`]), configured for `cfg`.
    pub fn new(
        window: Arc<Window>,
        cfg: DesktopConfig,
        slot: Arc<FrameSlot>,
        feed: Arc<DesktopHandFeed>,
        sink: Box<dyn EffectSink>,
    ) -> Result<DesktopView, ContextError> {
        let t0 = Instant::now();
        let (surface, ctx) = surface_and_context(window.clone())?;
        let mut view = Self::on(window, surface, ctx, cfg, slot, feed, sink)?;
        view.report.setup_ms = t0.elapsed().as_secs_f64() * 1e3;
        Ok(view)
    }

    /// The view on a surface and context the caller made (one at a time, under [`crate::gpu::creation_lock`]).
    pub fn on(
        window: Arc<Window>,
        surface: wgpu::Surface<'static>,
        ctx: GpuContext,
        cfg: DesktopConfig,
        slot: Arc<FrameSlot>,
        feed: Arc<DesktopHandFeed>,
        sink: Box<dyn EffectSink>,
    ) -> Result<DesktopView, ContextError> {
        let report = DesktopReport { adapter: ctx.describe(), ..Default::default() };
        let gfx = Gfx::new(&window, surface, ctx, &cfg)?;
        let f = quat(cfg.eye.orientation) * DVec3::NEG_Z;
        // The inverse of eye_rot: forward is (-sin yaw cos pitch, sin pitch, -cos yaw cos pitch).
        let (yaw, pitch) = ((-f.x).atan2(-f.z), f.y.clamp(-1.0, 1.0).asin());
        let eye_pos = DVec3::new(cfg.eye.position[0] as f64, cfg.eye.position[1] as f64, cfg.eye.position[2] as f64);
        let captures = cfg.captures.clone().map(crate::capture_service::CaptureServer::new);
        Ok(DesktopView {
            pacer: Pacer::new(PacerSettings::default(), &DESKTOP_LADDER),
            hand: DesktopHand::new(cfg.hand),
            walker: DesktopMove::new(cfg.walk),
            cfg,
            slot,
            feed,
            sink,
            window,
            gfx: Some(gfx),
            resets: Resets::default(),
            pointer: Pointer::default(),
            yaw,
            pitch,
            eye_pos,
            occluded: false,
            minimized: false,
            backoff_until: None,
            started: Instant::now(),
            last_present: None,
            last_frame: None,
            last_view: None,
            captures,
            targets: Targets::default(),
            held: None,
            strip: StripCache::default(),
            report,
            recorder: crate::recorder::Recorder::from_env(),
        })
    }

    pub fn window(&self) -> &Arc<Window> {
        &self.window
    }

    pub fn report(&self) -> &DesktopReport {
        &self.report
    }

    /// Ask winit for the next frame. [`DesktopView::schedule`] calls it when there is a frame to draw.
    pub fn request_redraw(&self) {
        self.window().request_redraw();
    }

    /// Call from the event loop's `about_to_wait`; pe-app's loop and [`run_desktop`]'s both do. It sets the control
    /// flow, and requests a redraw only when it will draw (review L1, part 2a, with @engine-architect):
    /// - a frame to draw: a redraw and `Poll`; the swapchain acquire paces the loop;
    /// - minimized or occluded: `Wait` (until `run_for` ends, if set); the `Resized` or `Occluded(false)` that ends
    ///   the state wakes the loop;
    /// - before the first frame view, or backing off after a failed acquire: a wait of one display period, since a
    ///   publish doesn't wake winit;
    /// - `run_for` passed: exit.
    pub fn about_to_wait(&self, el: &ActiveEventLoop) {
        if self.done() {
            el.exit();
            return;
        }
        let now = Instant::now();
        let flow = if self.occluded || self.minimized {
            match self.cfg.run_for {
                Some(d) => ControlFlow::WaitUntil(self.started + d),
                None => ControlFlow::Wait,
            }
        } else if self.slot.newest().is_none() {
            ControlFlow::WaitUntil(now + self.pacer.period())
        } else if let Some(t) = self.backoff_until.filter(|t| *t > now) {
            ControlFlow::WaitUntil(t)
        } else {
            self.request_redraw();
            ControlFlow::Poll
        };
        el.set_control_flow(flow);
    }

    /// `run_for` has passed.
    pub fn done(&self) -> bool {
        self.cfg.run_for.is_some_and(|d| self.started.elapsed() >= d)
    }

    fn eye_rot(&self) -> DQuat {
        DQuat::from_rotation_y(self.yaw) * DQuat::from_rotation_x(self.pitch)
    }

    fn eye_pose(&self) -> RigPose {
        let q = self.eye_rot();
        RigPose {
            position: [self.eye_pos.x as f32, self.eye_pos.y as f32, self.eye_pos.z as f32],
            orientation: [q.x as f32, q.y as f32, q.z as f32, q.w as f32],
        }
    }

    fn move_eye(&mut self, dt: f64) {
        let k = &self.pointer.keys;
        let f = self.eye_rot() * DVec3::NEG_Z;
        let flat = DVec3::new(f.x, 0.0, f.z).normalize_or(DVec3::NEG_Z);
        let right = flat.cross(DVec3::Y);
        let mut v = DVec3::ZERO;
        v += flat * ((k[0] as i32 - k[2] as i32) as f64);
        v += right * ((k[3] as i32 - k[1] as i32) as f64);
        v += DVec3::Y * ((k[4] as i32 - k[5] as i32) as f64);
        self.eye_pos += v.normalize_or_zero() * 1.5 * dt;
    }

    fn draw(&mut self) {
        if self.slot.newest().is_none() {
            return;
        }
        if self.gfx.as_ref().is_some_and(|g| g.renderer.context().lost().is_some()) {
            self.card_reset();
        }
        if self.gfx.is_none() && !self.draw_again() {
            return;
        }
        let Some(g) = self.gfx.as_mut() else { return };
        // Acquire first. The acquire waits for vsync, so the clock and the frame view are sampled after it, as fresh
        // as they can be (review L2, part 2a), and the wait is never counted as the frame's cost (b06783b4). A
        // failed acquire skips the frame before the display layer or the effects move.
        let tex = match g.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            failed => {
                self.report.skipped += 1;
                let retry_now = match failed {
                    wgpu::CurrentSurfaceTexture::Outdated => {
                        g.surface.configure(&g.renderer.context().device, &g.config);
                        true
                    }
                    wgpu::CurrentSurfaceTexture::Lost => recreate_surface(&self.window, g),
                    _ => false,
                };
                if !retry_now {
                    self.backoff_until = Some(Instant::now() + self.pacer.period());
                }
                return;
            }
        };
        let t0 = Instant::now();
        // Every view published since the last frame (render.md 3); the camera and the hand use the newest.
        let batch = self.slot.take();
        let Some(view) = batch.views.last().cloned().or_else(|| self.last_view.clone()) else { return };
        self.last_view = Some(view.clone());
        let g = self.gfx.as_ref().expect("checked above");
        let mhz = self.window.current_monitor().and_then(|m| m.refresh_rate_millihertz());
        let size = [g.config.width, g.config.height];
        let now = (self.cfg.clock)();
        let dt = self.last_frame.map_or(0.0, |t| now.secs_since(t)).clamp(0.0, 0.1);
        self.last_frame = Some(now);
        self.report.monitor_mhz = mhz;
        self.pacer.update_period(mhz.map_or(PeriodSource::Measured, PeriodSource::Monitor));
        let display_time = self.pacer.desktop_display_time(now);
        if let Some(f) = self.cfg.on_frame {
            f(now, display_time);
        }

        // The walker's sample for the simulation, every frame. With a body for the player in the view, the eye is
        // its head on the rig, which the simulation walks and turns; without one, the fly controls move the eye.
        // While flying, the walker stands still: the look, Space (up) and WASD are the fly controls', so no heading
        // or jump accumulates to carry over when a body appears (@xr-eng's L1, @design-reviewer's note on b331ffcd).
        let walking = view.objects.has(pe_seams::ViewHas::flag(ViewFlags::OWN_BODY));
        let (k, look) = (self.pointer.keys, std::mem::take(&mut self.pointer.look));
        let keys = MoveKeys { forward: k[0], left: k[1], back: k[2], right: k[3], jump: k[4], look };
        let walk = self.walker.sample(now, &if walking { keys } else { MoveKeys::default() });
        if let Some(moves) = &self.cfg.moves {
            moves.push(walk);
        }
        let eye = if walking {
            walk.head
        } else {
            self.move_eye(dt);
            self.eye_pose()
        };
        // The rig the eye, the hand and the menus stand on (render.md 7; locomotion L4c): the views' rigs at this
        // frame's drawn time, turned about the head by the walker's heading lead over the view's, so a walk doesn't
        // judder and a turn shows at once. frame_batch draws the own hands through the same rig.
        let rig = self.cfg.presenter.drawn_rig(&batch, display_time, Some(&walk)).unwrap_or(view.local_rig);
        let aspect = size[0] as f32 / size[1].max(1) as f32;
        let fov = Fov::symmetric(self.cfg.vertical_fov, aspect);
        let camera = Camera::of_eye(&rig, &eye, fov, DepthRange::DESKTOP);

        // The desktop hand: the ray from the camera through the cursor.
        let (nx, ny) = self.pointer.pos.map_or((0.0, 0.0), |[x, y]| {
            (x / size[0].max(1) as f64 * 2.0 - 1.0, 1.0 - y / size[1].max(1) as f64 * 2.0)
        });
        let (tx, ty) = ((fov.right as f64).tan(), (fov.up as f64).tan());
        let pointed = DVec3::new(nx * tx, ny * ty, -1.0).normalize();
        let dir = camera.pose.rot * pointed;
        let roll = (self.pointer.keys[7] as i32 - self.pointer.keys[6] as i32) as f64;
        // The menus first: a press that lands on a panel is theirs, and the hand doesn't see it.
        let ui_out = self.cfg.ui.as_mut().map(|ui| {
            ui.frame(&crate::menu::UiInput {
                now,
                head: camera.pose,
                camera_parent: !walking,
                parent: if walking {
                    crate::pose::WorldPose { pos: rig.pos, rot: crate::pose::quat(rig.rotation) }
                } else {
                    camera.pose
                },
                scale: f64::from(rig.scale),
                aspect: f64::from(aspect),
                rays: vec![crate::menu::UiRay {
                    pointer: 2,
                    origin: camera.pose.pos,
                    dir,
                    pressed: self.pointer.left,
                    clicks: self.pointer.clicks,
                }],
                toggled: std::mem::take(&mut self.pointer.tab),
                wrist: None,
                draw_rays: false,
                view: Some(view.clone()),
                turns: std::mem::take(&mut self.pointer.turns),
                typed: std::mem::take(&mut self.pointer.typed),
                keyboard: true,
            })
        });
        let left = self.pointer.closes_hand(ui_out.as_ref());
        let dir = camera.pose.rot * self.pointer.grip.aims(pointed, ui_out.as_ref());
        // A text field took the keyboard: the controls held then let go, so the player stops where they are.
        let typing = ui_out.as_ref().is_some_and(|o| o.text);
        if typing && !self.pointer.typing {
            let p = &mut self.pointer;
            (p.keys, p.strike, p.help) = ([false; 8], false, false);
        }
        self.pointer.typing = typing;
        let input = PointerInput {
            at: now,
            origin: camera.pose.pos,
            dir,
            left,
            shift: self.pointer.shift,
            wheel: std::mem::take(&mut self.pointer.wheel),
            roll,
            strike: self.pointer.strike,
            cursor_y: self.pointer.pos.map_or(0.0, |p| p[1]),
            held_axis: self.held.as_ref().map(|t| crate::desktop_hand::long_axis(t, dir)),
        };
        let (_, hand) = self.hand.update(&input, &self.targets.ahead(input.origin, dir), &rig);
        self.feed.push(hand);
        let local = LocalPresentation {
            display_time,
            hands: [None, Some(DisplayHand { pose: hand.pose, joints: None, grip: None })],
        };

        let Some(mut frame) = self.cfg.presenter.frame_batch(&batch, &local, &[camera]) else { return };
        let help = if self.pointer.help {
            Help::All { walk: walking }
        } else if self.cfg.menu_hint.as_ref().is_some_and(|h| h.load(std::sync::atomic::Ordering::Relaxed)) {
            Help::Menu
        } else {
            Help::Nothing
        };
        let lines = window_lines(frame.status.as_deref(), help, &frame.notices);
        // The menu first, then the status, help and notices strip, so an open menu never hides a notice (render.md 8.2).
        if let Some(o) = ui_out {
            frame.scene.overlays.splice(0..0, o.overlays);
        }
        frame
            .scene
            .overlays
            .extend(self.strip.get(&lines, fitted_text_px(&lines, size)).map(|img| window_overlay(&camera, size, img)));
        for c in &frame.effects {
            self.sink.command(c);
        }
        // The hand hits every shape in the view, drawn or not (a collider without an appearance still stops it:
        // render.md 6), never its own hand or what it holds.
        self.targets.drawn(&view, &frame.display);
        self.held = frame.display.objects.iter().find_map(|d| {
            let o = view.object(d.id)?;
            let shape = o.shape.as_ref().filter(|_| o.flags.contains(pe_seams::ViewFlags::HELD_LOCAL))?;
            Some(Target::of_shape(d.pose, shape, o.scale, o.radius as f64))
        });

        let g = self.gfx.as_mut().expect("checked above");
        let color =
            tex.texture.create_view(&wgpu::TextureViewDescriptor { format: Some(g.format), ..Default::default() });
        let stats = g.renderer.render_views(&frame.scene, &[EyeView { camera, color: &color, format: g.format, size }]);
        // The frame's cost: everything after the acquire, up to the submit (not the snapshot, a test aid).
        let cpu = t0.elapsed();
        if let Some((at, path)) = self.cfg.snapshot.clone()
            && self.started.elapsed() >= at
        {
            self.cfg.snapshot = None;
            self.report.snapshot = Some(snapshot(g, &tex.texture, size, &path));
        }
        self.window.pre_present_notify();
        g.renderer.context().queue.present(tex);
        if let Some(r) = self.recorder.as_mut() {
            r.frame(&mut g.renderer, &frame.scene, camera, size);
        }
        if let Some(c) = self.captures.as_mut() {
            let at = (self.cfg.clock)();
            for e in c.serve(&mut g.renderer, &view, Some(&camera)) {
                self.cfg.presenter.capture_event(at, e);
            }
        }
        self.report.frames += 1;
        self.report.cpu_record_ms.push(stats.cpu_record_ms);
        if let Some(ms) = stats.gpu_ms {
            self.report.gpu_ms.push(ms);
        }
        let p = Instant::now();
        if let Some(l) = self.last_present {
            self.report.intervals_ms.push((p - l).as_secs_f64() * 1e3);
        }
        self.last_present = Some(p);
        let done = (self.cfg.clock)();
        self.cfg.presenter.drawn(done, &stats, self.pacer.quality());
        self.pacer.presented(done);
        if let Some(q) = self.pacer.frame_done(done, cpu, stats.gpu_ms.map(|ms| Duration::from_secs_f64(ms / 1e3))) {
            self.report.quality_changes += 1;
            g.renderer.set_msaa(q.msaa);
        }
    }

    /// The graphics card reset (render.md 4.1): everything made on it goes, and the player's controls are let go. The game
    /// itself doesn't need the card and runs on.
    fn card_reset(&mut self) {
        let Some(g) = self.gfx.take() else { return };
        let ctx = g.renderer.context();
        let software = ctx.adapter.get_info().device_type == wgpu::DeviceType::Cpu;
        self.resets.noticed(Instant::now(), software);
        self.report.resets += 1;
        crate::gpu::log_line(&format!("the graphics card reset ({}), making it again", ctx.lost().unwrap_or_default()));
        // The old surface goes before a new one is made: a window has one swapchain.
        drop(g);
        if let Some(c) = self.captures.as_mut() {
            c.card_reset();
        }
        if let Some(r) = self.recorder.as_mut() {
            r.card_reset();
        }
        self.stand_still();
        self.window.set_title(&format!("{}: the graphics card reset, one moment", self.cfg.title));
    }

    /// Try to draw again after a reset, if a try is due. True once the window can.
    fn draw_again(&mut self) -> bool {
        let Some(kinds) = self.resets.due(Instant::now()) else { return false };
        let made = surface_and_context_among(self.window.clone(), kinds)
            .and_then(|(surface, ctx)| Gfx::new(&self.window, surface, ctx, &self.cfg))
            .and_then(|g| match g.renderer.context().lost() {
                Some(why) => Err(ContextError::Device(format!("lost again: {why}"))),
                None => Ok(g),
            });
        let now = Instant::now();
        let mut g = match made {
            Ok(g) => g,
            Err(e) => {
                crate::gpu::log_line(&format!("the graphics card can't be used yet: {e}"));
                self.resets.failed(now);
                self.backoff_until = self.resets.down.map(|(_, next)| next);
                return false;
            }
        };
        g.renderer.set_msaa(self.pacer.quality().msaa);
        let software = g.renderer.context().adapter.get_info().device_type == wgpu::DeviceType::Cpu;
        let slow = software && !self.resets.was_software;
        self.report.adapter = g.renderer.context().describe();
        self.gfx = Some(g);
        self.resets.down = None;
        self.backoff_until = None;
        self.last_present = None;
        // What was clicked and typed at a frozen picture isn't done now.
        let p = &mut self.pointer;
        (p.clicks, p.turns, p.tab, p.wheel) = (0, 0, false, 0.0);
        p.typed.clear();
        self.window.set_title(&self.cfg.title);
        self.cfg.presenter.note(
            if slow {
                "The graphics card can't be used, so the picture is slow now. Restart the game to try the card again."
            } else {
                "The graphics card reset. The picture is back."
            },
            Duration::from_secs(if slow { 20 } else { 6 }),
        );
        true
    }

    /// The window stops drawing or loses the keys (minimized, occluded, unfocused): every key, the look and the mouse's
    /// grab are let go,
    /// and the walker's feed gets a standstill, since `draw`, which samples it, may not run again for a while.
    fn stand_still(&mut self) {
        self.pointer.keys = [false; 8];
        self.pointer.look = [0.0; 2];
        // The button's release may never arrive while unfocused: a held grab lets go (@design-reviewer, bf02b942).
        self.pointer.left = false;
        self.pointer.shift = false;
        // Ctrl too: one stuck down would keep a text field from taking any character (@engine-architect L2).
        self.pointer.ctrl = false;
        self.pointer.strike = false;
        let at = (self.cfg.clock)();
        let still = self.walker.standstill(at);
        if let Some(moves) = &self.cfg.moves {
            moves.push(still);
        }
    }

    /// One window event. Returns true when the window should close (closed, or `run_for` passed).
    pub fn window_event(&mut self, event: &WindowEvent) -> bool {
        match *event {
            WindowEvent::CloseRequested => return true,
            WindowEvent::Occluded(o) => {
                self.occluded = o;
                if o {
                    self.stand_still();
                }
            }
            WindowEvent::Focused(false) => self.stand_still(),
            WindowEvent::Resized(s) => {
                if s.width == 0 || s.height == 0 {
                    self.stand_still();
                }
                self.minimized = s.width == 0 || s.height == 0;
                if let Some(g) = self.gfx.as_mut().filter(|_| !self.minimized) {
                    g.config.width = s.width;
                    g.config.height = s.height;
                    g.surface.configure(&g.renderer.context().device, &g.config);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = [position.x, position.y];
                if self.pointer.right
                    && let Some(l) = self.pointer.last_drag
                {
                    self.yaw -= (p[0] - l[0]) * 0.005;
                    self.pitch = (self.pitch - (p[1] - l[1]) * 0.005).clamp(-1.5, 1.5);
                    self.pointer.look[0] += p[0] - l[0];
                    self.pointer.look[1] += p[1] - l[1];
                }
                self.pointer.last_drag = self.pointer.right.then_some(p);
                self.pointer.pos = Some(p);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let down = state == ElementState::Pressed;
                match button {
                    MouseButton::Left => self.pointer.left_button(down),
                    MouseButton::Right => {
                        self.pointer.right = down;
                        self.pointer.last_drag = if down { self.pointer.pos } else { None };
                    }
                    _ => {}
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.pointer.wheel += match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64,
                    MouseScrollDelta::PixelDelta(p) => p.y / 40.0,
                };
            }
            WindowEvent::ModifiersChanged(ref m) => {
                self.pointer.shift = m.state().shift_key();
                self.pointer.ctrl = m.state().control_key();
            }
            WindowEvent::KeyboardInput { ref event, .. } => {
                let down = event.state == ElementState::Pressed;
                // While a text field has the keyboard, a press types; Tab still toggles the menu. A release still
                // lets go of a control pressed before (none is held: they were let go when typing began).
                if self.pointer.typing && event.physical_key != PhysicalKey::Code(KeyCode::Tab) {
                    if down {
                        let (p, text) = (&mut self.pointer, event.text.as_deref());
                        typed_keys(&event.logical_key, text, event.repeat, p.ctrl, &mut p.typed);
                    } else if let Some(i) = control_index(event.physical_key) {
                        self.pointer.keys[i] = false;
                    }
                    return false;
                }
                if event.physical_key == PhysicalKey::Code(KeyCode::KeyH) {
                    self.pointer.help = down;
                    return false;
                }
                if event.physical_key == PhysicalKey::Code(KeyCode::KeyF) {
                    self.pointer.strike = down;
                    return false;
                }
                // The group-tint debug view (crate::groups), on or off.
                if event.physical_key == PhysicalKey::Code(KeyCode::KeyG) {
                    if down && !event.repeat {
                        crate::groups::toggle();
                    }
                    return false;
                }
                if event.physical_key == PhysicalKey::Code(KeyCode::KeyR) {
                    self.pointer.turns += u32::from(down && !event.repeat);
                    return false;
                }
                if event.physical_key == PhysicalKey::Code(KeyCode::Tab) {
                    self.pointer.tab |= down && !event.repeat;
                    return false;
                }
                let Some(i) = control_index(event.physical_key) else { return false };
                self.pointer.keys[i] = down;
            }
            WindowEvent::RedrawRequested => {
                if !self.occluded && !self.minimized {
                    self.draw();
                }
                if self.cfg.run_for.is_some_and(|d| self.started.elapsed() >= d) {
                    return true;
                }
            }
            _ => {}
        }
        false
    }
}

/// What a [`DesktopView`] is made from, held until the window exists.
type Parts = (DesktopConfig, Arc<FrameSlot>, Arc<DesktopHandFeed>, Box<dyn EffectSink>);

/// [`run_desktop`]'s own event loop around a [`DesktopView`].
struct Standalone {
    parts: Option<Parts>,
    view: Option<DesktopView>,
    error: Option<ContextError>,
}

impl ApplicationHandler for Standalone {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        let Some((cfg, slot, feed, sink)) = self.parts.take() else { return };
        let attrs = Window::default_attributes()
            .with_title(cfg.title.clone())
            .with_inner_size(winit::dpi::PhysicalSize::new(cfg.size[0], cfg.size[1]));
        let made = el
            .create_window(attrs)
            .map_err(|e| ContextError::Device(e.to_string()))
            .and_then(|w| DesktopView::new(Arc::new(w), cfg, slot, feed, sink));
        match made {
            Ok(v) => self.view = Some(v),
            Err(e) => {
                self.error = Some(e);
                el.exit();
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if let Some(v) = self.view.as_mut()
            && v.window_event(&event)
        {
            el.exit();
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if let Some(v) = &self.view {
            v.about_to_wait(el);
        }
    }
}

/// Open the window on this thread and run until it closes (or `run_for` passes). Needs a desktop session.
pub fn run_desktop(
    cfg: DesktopConfig,
    slot: Arc<FrameSlot>,
    feed: Arc<DesktopHandFeed>,
    sink: Box<dyn EffectSink>,
) -> Result<DesktopReport, ContextError> {
    let el = EventLoop::new().map_err(|e| ContextError::Device(format!("event loop: {e}")))?;
    let mut app = Standalone { parts: Some((cfg, slot, feed, sink)), view: None, error: None };
    el.run_app(&mut app).map_err(|e| ContextError::Device(format!("event loop: {e}")))?;
    match (app.error, app.view) {
        (Some(e), _) => Err(e),
        (None, Some(mut v)) => {
            v.report.render = Some(v.cfg.presenter.counters().run());
            Ok(v.report)
        }
        (None, None) => Err(ContextError::Device("the window was never made".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What has a panel stays in the hand as the button goes up, also while the pointer crosses the panel with it still down;
    /// a click on the panel or a menu is theirs, and one beside them puts it down, once, and takes nothing. All else is held
    /// for as long as the button is.
    #[test]
    fn what_has_a_panel_stays_in_the_hand_until_a_click_beside_it() {
        use crate::menu::UiOutput;
        let ui = |stays, took| UiOutput { stays, took: [false, false, took], ..Default::default() };
        let mut p = Pointer::default();
        let mut hand = |button: Option<bool>, stays: bool, took: bool| {
            button.into_iter().for_each(|down| p.left_button(down));
            p.closes_hand(Some(&ui(stays, took)))
        };
        // A plain thing, and a press that a menu takes.
        assert!(!hand(None, false, false) && hand(Some(true), false, false) && hand(None, false, false));
        assert!(!hand(Some(false), false, false) && !hand(Some(true), false, true) && !hand(Some(false), false, false));
        // One with a panel: the view says so only after a while.
        assert!(hand(Some(true), false, false) && hand(None, true, false) && hand(None, true, true));
        assert!(hand(Some(false), true, false) && hand(None, true, false), "without the button");
        assert!(hand(Some(true), true, true) && hand(Some(false), true, false), "its button is pressed");
        assert!(!hand(Some(true), true, false), "a click beside it");
        assert!(!hand(None, true, false) && !hand(None, false, false), "and that press takes nothing");
        assert!(!hand(Some(false), false, false) && hand(Some(true), false, false), "the next one does");
        // Let go of before the view shows it held: that stays so once the view does, and after it.
        assert!(!hand(Some(false), false, false));
        assert!(
            (0..3).all(|_| !hand(None, true, false)) && !hand(None, false, false),
            "a quick click takes and lets go"
        );
        assert!(hand(Some(true), false, false) && hand(None, true, false) && hand(Some(false), true, false));
        // While the pointer is on the panel, the hand points where it last did beside it.
        let (aside, on, off) = (DVec3::new(-0.1, 0.0, -1.0), DVec3::new(0.3, 0.0, -1.0), DVec3::new(0.9, 0.0, -1.0));
        let over = UiOutput { stays: true, over: true, ..Default::default() };
        assert_eq!(p.grip.aims(aside, Some(&ui(true, false))), aside);
        assert_eq!([on, off].map(|d| p.grip.aims(d, Some(&over))), [aside; 2]);
        assert_eq!(p.grip.aims(off, Some(&ui(true, false))), off);
    }

    /// Keys typed into a text field: the layout's characters, Backspace that repeats, one Enter or Escape per press,
    /// Ctrl+V as paste and nothing else with Ctrl.
    #[test]
    fn a_text_field_gets_the_typed_characters_and_its_editing_keys() {
        use crate::menu::Typed;
        let mut out = Vec::new();
        let ch = |c: &str| Key::Character(c.into());
        typed_keys(&ch("1"), Some("1"), false, false, &mut out);
        typed_keys(&ch(":"), Some(":"), true, false, &mut out);
        typed_keys(&Key::Named(NamedKey::Backspace), Some("\u{8}"), true, false, &mut out);
        typed_keys(&Key::Named(NamedKey::Enter), Some("\r"), false, false, &mut out);
        typed_keys(&Key::Named(NamedKey::Enter), Some("\r"), true, false, &mut out);
        typed_keys(&Key::Named(NamedKey::Escape), Some("\u{1b}"), false, false, &mut out);
        typed_keys(&ch("v"), Some("v"), false, true, &mut out);
        typed_keys(&ch("V"), Some("V"), true, true, &mut out);
        typed_keys(&ch("a"), Some("a"), false, true, &mut out);
        typed_keys(&Key::Named(NamedKey::Tab), Some("\t"), false, false, &mut out);
        typed_keys(&Key::Named(NamedKey::Shift), None, false, false, &mut out);
        // AltGr+8 on a German layout: Windows says Ctrl (and Alt) is down.
        typed_keys(&ch("["), Some("["), false, true, &mut out);
        let want = [
            Typed::Char('1'),
            Typed::Char(':'),
            Typed::Backspace,
            Typed::Enter,
            Typed::Escape,
            Typed::Paste,
            Typed::Char('['),
        ];
        assert_eq!(out, want);
    }

    /// After a reset the card alone is tried once a second for a while; then software too, less often. A card that
    /// resets again and again is given up for software first.
    #[test]
    fn a_reset_card_is_tried_again_and_given_up_when_it_keeps_resetting() {
        let t = Instant::now();
        let s = Duration::from_secs;
        let mut r = Resets::default();
        assert_eq!(r.due(t), None, "nothing reset");
        r.noticed(t, false);
        assert_eq!(r.due(t), Some(&[false][..]), "the card itself, at once");
        r.failed(t);
        assert_eq!(r.due(t + Duration::from_millis(900)), None);
        assert_eq!(r.due(t + s(1)), Some(&[false][..]));
        r.failed(t + s(29));
        assert_eq!(r.due(t + s(30)), Some(&[false, true][..]), "a card that stays away: software too");
        r.failed(t + s(30));
        assert_eq!((r.due(t + s(34)), r.due(t + s(35))), (None, Some(&[false, true][..])));
        r.down = None;
        assert_eq!(r.due(t + s(100)), None, "it draws again");
        for k in 0..4 {
            r.noticed(t + s(200 + k), false);
            assert!(r.due(t + s(200 + k)).is_some());
        }
        assert_eq!(r.due(t + s(203)), Some(&[true, false][..]), "four resets within a minute");
        r.noticed(t + s(400), false);
        assert_eq!(r.due(t + s(400)), Some(&[false][..]), "a minute without one counts afresh");
        // A machine with no card to come back to doesn't wait for one.
        r.noticed(t + s(900), true);
        assert_eq!(r.due(t + s(900)), Some(&[false, true][..]));
    }

    /// (The user, 2026-12-22: "minimize it to just whats needed to open the menu") Only the menu's key shows by itself; H
    /// shows them all, the menu's among them.
    #[test]
    fn the_window_shows_the_status_then_the_controls_then_the_notices() {
        let notice = [Line { text: "Out of reach.".into(), alpha: 0.5 }];
        let texts = |l: Vec<Line>| l.into_iter().map(|l| l.text).collect::<Vec<_>>();
        let hint = window_lines(Some("Joining: catching up…"), Help::Menu, &notice);
        assert_eq!(texts(hint), ["Joining: catching up…", "Tab: menu", "Out of reach."]);
        assert_eq!(texts(window_lines(None, Help::All { walk: false }, &[])), HELP_LINES);
        assert_eq!(texts(window_lines(None, Help::All { walk: true }, &[])), [HELP_LINES[0], HELP_WALK], "walking");
        assert!([HELP_LINES[1], HELP_WALK].iter().all(|l| l.ends_with("Menu: Tab")));
        assert_eq!(texts(window_lines(None, Help::Nothing, &notice)), ["Out of reach."], "the hint gone");
        assert!(window_lines(None, Help::Nothing, &[]).is_empty());
    }

    #[test]
    fn the_controls_fit_a_narrow_window() {
        let mut lines = window_lines(None, Help::All { walk: false }, &[]);
        lines.extend(window_lines(None, Help::All { walk: true }, &[]));
        let wide = [3840, 1080];
        assert_eq!(fitted_text_px(&lines, wide), window_text_px(1080), "room to spare: the usual size");
        assert_eq!(fitted_text_px(&lines, [1280, 720]), window_text_px(720), "pe-app's window: the usual size");
        assert!(fitted_text_px(&lines, [640, 720]) < window_text_px(720), "half as wide: smaller text");
        for w in [640, 1280] {
            let px = fitted_text_px(&lines, [w, 720]);
            let widest = lines.iter().map(|l| text_width(&l.text, px)).fold(0.0, f32::max);
            assert!(widest + 0.8 * px <= 0.94 * w as f32 + 0.5, "{w} px wide: {widest} fits");
        }
        assert!(ab_glyph::Font::glyph_id(crate::labels::font(), '·').0 != 0, "the font has the separator");
    }

    #[test]
    fn a_failure_everywhere_keeps_every_attempts_reason() {
        let hw = |b, e| (b, false, e);
        let failed = vec![
            hw(wgpu::Backends::DX12, ContextError::Device("adapter lost".into())),
            hw(wgpu::Backends::VULKAN, ContextError::NoAdapter),
            (wgpu::Backends::DX12, true, ContextError::NoAdapter),
            (wgpu::Backends::VULKAN, true, ContextError::NoAdapter),
        ];
        let ContextError::Device(m) = attempts_failed(failed) else { panic!("a device error expected") };
        assert!(m.contains("D3D12 hardware: device: adapter lost"), "{m}");
        assert!(m.contains("Vulkan hardware: no GPU adapter"), "{m}");
        assert!(m.contains("Vulkan software: no GPU adapter"), "{m}");
        // Nothing found anywhere is still NoAdapter, which a capture reports as unavailable.
        let none = vec![
            hw(wgpu::Backends::DX12, ContextError::NoAdapter),
            hw(wgpu::Backends::VULKAN, ContextError::NoAdapter),
        ];
        assert_eq!(attempts_failed(none), ContextError::NoAdapter);
        // No backend built for any attempt (macOS) keeps its kind; mixed with no adapter, it is no adapter.
        let unbuilt = vec![hw(wgpu::Backends::VULKAN, ContextError::NoBackend(wgpu::Backends::VULKAN))];
        assert_eq!(attempts_failed(unbuilt), ContextError::NoBackend(wgpu::Backends::VULKAN));
        let mixed = vec![
            hw(wgpu::Backends::DX12, ContextError::NoAdapter),
            hw(wgpu::Backends::VULKAN, ContextError::NoBackend(wgpu::Backends::VULKAN)),
        ];
        assert_eq!(attempts_failed(mixed), ContextError::NoAdapter);
    }
}
