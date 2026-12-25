//! The GPU context (render.md 4): accepted from outside (pe-xr makes it on the runtime's device in VR), or made
//! here for the desktop and for headless captures.
//!
//! - **Backend order:** headless contexts and VR (pe-xr) use Vulkan first [R coordinator, on review M1]. A
//!   desktop-only window on Windows tries D3D12 first, then Vulkan, each in its own instance, so a working D3D12
//!   never loads the Vulkan driver: Intel's (igvk64.dll 31.0.101.2134, UHD 620) crashed when the window opened
//!   [R coordinator, after @fable-reviewer]. [`BACKEND_VAR`] forces either one.
//! - **Logged:** every context made records its backend, adapter and driver ([`record_context`]): the embedding
//!   prints them at start ([`set_context_log`]) and adds them to fault bundles ([`contexts_made`]).
//! - **The DX12 shader compiler is pinned to FXC** (`d3dcompiler_47.dll`, part of Windows). wgpu's default `Auto`
//!   would load any `dxcompiler.dll` found on the PATH, an unregistered native boundary (render.md 2).
//! - **A card reset** (a driver crash or update) loses the device for good. [`GpuContext::new`] watches for it, and
//!   [`GpuContext::lost`] says so: whoever draws then drops everything made on the context and makes a new one. No call
//!   between the loss and that moment may panic, since a panic ends a release build, so nothing here uses
//!   `Device::poll` or `create_buffer_init`, which do: see [`tend`] and [`init_buffer`].
//! - **No GLES:** the crate's wgpu features leave it out, so no khronos-egl and no `opengl32.dll` import.
//! - **Limits:** `Limits::default()`, never an adapter's full limits (wgpu-core asserts `max_buffer_size <=
//!   u32::MAX`, and full limits break it [V M0]).

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Instances, adapters and devices are made one at a time in a process. Made concurrently on D3D12 (WARP, FXC),
/// the process segfaulted in 6 of 15 runs of the GPU tests; serialized, 0 of 50 [V 2026-11-10, render/m1]. Which
/// layer races (wgpu-hal's dx12, FXC's loading, or WARP) is not yet known, so the lock also covers pe-render's
/// shader compiles (`Renderer::new`), in case it is FXC. It does not cover an `Instance` the caller makes itself
/// for [`GpuContext::desktop`] (pe-app's window) or pe-xr's runtime-made context: make those one at a time too.
/// Creation is rare, so the lock costs nothing.
static CREATE: Mutex<()> = Mutex::new(());
/// How many wait for it.
static WAITING: AtomicUsize = AtomicUsize::new(0);

/// The process-wide creation lock. pe-xr and pe-app take it around any instance, adapter, device or pipeline
/// they make themselves (app.md: every context is made on the main thread, one at a time, XR's first).
pub fn creation_lock() -> std::sync::MutexGuard<'static, ()> {
    WAITING.fetch_add(1, Ordering::Relaxed);
    let lock = CREATE.lock().unwrap_or_else(|e| e.into_inner());
    WAITING.fetch_sub(1, Ordering::Relaxed);
    lock
}

/// Lets those who wait for the [`creation_lock`] have it first. For a thread that just gave it back and wants it again: the
/// lock itself goes to whoever is quickest, and that is the one that is awake.
pub(crate) fn others_first() {
    while WAITING.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The device pe-render draws with. In VR mode pe-xr builds it through the runtime and hands it in.
/// A clone is more handles to the same device.
#[derive(Clone)]
pub struct GpuContext {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// Set by wgpu once the device is lost: why.
    lost: Arc<OnceLock<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextError {
    /// No adapter of the kind asked for (a capture reports `capture_unavailable`).
    NoAdapter,
    /// None of the wanted backends is built for this platform: off Windows pe-render builds Vulkan only, which macOS
    /// lacks (no MoltenVK, no Metal). Reported as no adapter is, so a capture says `capture_unavailable` and a GPU
    /// test skips, rather than wgpu panicking.
    NoBackend(wgpu::Backends),
    Device(String),
}

impl fmt::Display for ContextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContextError::NoAdapter => write!(f, "no GPU adapter"),
            ContextError::NoBackend(b) => write!(f, "no GPU backend built for this platform among {b:?}"),
            ContextError::Device(e) => write!(f, "device: {e}"),
        }
    }
}

impl std::error::Error for ContextError {}

/// Which adapters a headless context may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterChoice {
    /// A software rasterizer only (WARP on Windows, lavapipe on Linux; plan 4.6). The gate's tests use this, so a
    /// test never draws on the user's GPU without a go.
    SoftwareOnly,
    /// The best hardware adapter, else software.
    Any,
}

/// A graphics card as another process finds the same one again: the backend, and its maker's number and its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Card {
    pub backend: wgpu::Backend,
    pub vendor: u32,
    pub device: u32,
}

impl Card {
    pub fn of(i: &wgpu::AdapterInfo) -> Card {
        Card { backend: i.backend, vendor: i.vendor, device: i.device }
    }
}

/// `vulkan:10de:2208`.
impl fmt::Display for Card {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{:04x}:{:04x}", self.backend.to_str(), self.vendor, self.device)
    }
}

impl std::str::FromStr for Card {
    type Err = ();

    fn from_str(s: &str) -> Result<Card, ()> {
        let mut parts = s.split(':');
        let name = parts.next().ok_or(())?;
        let backend = wgpu::Backend::ALL.into_iter().find(|b| b.to_str() == name).ok_or(())?;
        let mut number = || u32::from_str_radix(parts.next()?, 16).ok();
        let (vendor, device) = (number().ok_or(())?, number().ok_or(())?);
        if parts.next().is_none() { Ok(Card { backend, vendor, device }) } else { Err(()) }
    }
}

/// The features pe-render asks for, of those the adapter offers: timestamp queries for the frame's GPU time
/// (render.md 10), and multiview with multisampled array textures for one-pass stereo (render.md 5). pe-xr opens its
/// device through the runtime with exactly these.
pub fn wanted_features(offered: wgpu::Features) -> wgpu::Features {
    offered & (wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::MULTIVIEW | wgpu::Features::MULTISAMPLE_ARRAY)
}

/// The most textures a shader reads: the 48 images a player's may have, the shadow map, and a few to spare.
const MOST_TEXTURES: u32 = 56;

/// The limits pe-render asks for: wgpu's defaults (never an adapter's full limits, see the module header), more textures
/// for players' shaders where the adapter has them, and two multiview views where it has those. The default allows none, so without this every two-view pass is
/// refused ("Multiview view count limit violated", seen on the RTX's Vulkan at render/xr 99c0d4f7). pe-xr opens its
/// device through the runtime with these.
pub fn wanted_limits(offered: &wgpu::Limits) -> wgpu::Limits {
    wgpu::Limits {
        max_multiview_view_count: if offered.max_multiview_view_count >= 2 { 2 } else { 0 },
        max_sampled_textures_per_shader_stage: offered
            .max_sampled_textures_per_shader_stage
            .clamp(wgpu::Limits::default().max_sampled_textures_per_shader_stage, MOST_TEXTURES),
        ..wgpu::Limits::default()
    }
}

/// The backends pe-render enables: Vulkan everywhere, plus D3D12 on Windows.
pub fn backends() -> wgpu::Backends {
    if cfg!(windows) { wgpu::Backends::VULKAN | wgpu::Backends::DX12 } else { wgpu::Backends::VULKAN }
}

/// The environment variable that forces one backend for every context pe-render makes itself (the desktop window
/// and headless contexts): `vulkan`, or `dx12` (also `d3d12`), in any case. Unset or empty: pe-render's own order.
/// pe-xr's context is the runtime's Vulkan device and ignores it.
pub const BACKEND_VAR: &str = "PE_RENDER_BACKEND";

/// A backend forced through [`BACKEND_VAR`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendOverride {
    Vulkan,
    Dx12,
}

impl BackendOverride {
    /// `vulkan`, `dx12` or `d3d12`, in any case and with surrounding spaces; `None` for an empty value.
    pub fn parse(value: &str) -> Result<Option<BackendOverride>, ContextError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" => Ok(None),
            "vulkan" => Ok(Some(BackendOverride::Vulkan)),
            "dx12" | "d3d12" => Ok(Some(BackendOverride::Dx12)),
            other => Err(ContextError::Device(format!("{BACKEND_VAR}={other:?}: use vulkan or dx12"))),
        }
    }

    /// The override [`BACKEND_VAR`] sets, if any. A value that isn't a backend is an error, never ignored.
    pub fn from_env() -> Result<Option<BackendOverride>, ContextError> {
        match std::env::var(BACKEND_VAR) {
            Ok(v) => Self::parse(&v),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(e) => Err(ContextError::Device(format!("{BACKEND_VAR}: {e}"))),
        }
    }

    pub fn backends(self) -> wgpu::Backends {
        match self {
            BackendOverride::Vulkan => wgpu::Backends::VULKAN,
            BackendOverride::Dx12 => wgpu::Backends::DX12,
        }
    }
}

/// The backends a desktop-only window tries, in order, each in an instance of its own: the override's alone, else
/// D3D12 then Vulkan on Windows, Vulkan elsewhere.
pub fn desktop_order(over: Option<BackendOverride>) -> Vec<wgpu::Backends> {
    match over {
        Some(o) => vec![o.backends()],
        None if cfg!(windows) => vec![wgpu::Backends::DX12, wgpu::Backends::VULKAN],
        None => vec![wgpu::Backends::VULKAN],
    }
}

/// The backends a headless context may use: the override's alone, else [`backends`] (Vulkan ranked first).
pub fn headless_backends() -> Result<wgpu::Backends, ContextError> {
    Ok(BackendOverride::from_env()?.map_or_else(backends, BackendOverride::backends))
}

/// How many described contexts [`contexts_made`] keeps (the newest).
const MADE_KEPT: usize = 8;
static MADE: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LOG: OnceLock<fn(&str)> = OnceLock::new();

/// Where each context's description goes as it is made (pe-app: its console at start). Set once; later calls are
/// ignored.
pub fn set_context_log(log: fn(&str)) {
    let _ = LOG.set(log);
}

/// Note a context just made: its description goes to the log ([`set_context_log`]) and to [`contexts_made`].
/// [`GpuContext::new`] calls it.
fn record_context(ctx: &GpuContext) {
    let d = ctx.describe();
    {
        let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
        made.push(d.clone());
        let extra = made.len().saturating_sub(MADE_KEPT);
        made.drain(..extra);
    }
    log_line(&d);
}

/// A line for the console ([`set_context_log`]).
pub(crate) fn log_line(line: &str) {
    if let Some(log) = LOG.get() {
        log(line);
    }
}

/// The contexts this process has made, oldest first (the newest [`MADE_KEPT`]), for a fault bundle's build line.
pub fn contexts_made() -> Vec<String> {
    MADE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The instance descriptor every pe-render instance uses: FXC pinned, no environment overrides.
pub fn instance_descriptor(backends: wgpu::Backends) -> wgpu::InstanceDescriptor {
    let mut d = wgpu::InstanceDescriptor::new_without_display_handle();
    d.backends = backends;
    d.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
    d
}

/// A wgpu instance on `backends` ([`instance_descriptor`]), or [`ContextError::NoBackend`] when none of them is built
/// here. When no backend at all is (Vulkan-only builds on macOS), `wgpu::Instance::new` would panic (wgpu-30
/// instance.rs, "No wgpu backend feature").
pub fn instance(backends: wgpu::Backends) -> Result<wgpu::Instance, ContextError> {
    if !wgpu::Instance::enabled_backend_features().intersects(backends) {
        return Err(ContextError::NoBackend(backends));
    }
    Ok(wgpu::Instance::new(instance_descriptor(backends)))
}

fn rank(a: &wgpu::Adapter) -> (u8, u8) {
    let info = a.get_info();
    let kind = match info.device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    };
    let backend = if info.backend == wgpu::Backend::Vulkan { 0 } else { 1 };
    (kind, backend)
}

/// Run what the GPU has finished: the readbacks that have arrived call back. `Device::poll` does the same, but panics
/// on a lost Vulkan device; an empty submission reports the loss instead (wgpu 30, read 2026-12-22).
pub fn tend(queue: &wgpu::Queue) {
    queue.submit([]);
}

/// A buffer holding `bytes`, as `DeviceExt::create_buffer_init` makes one, but without its panic on a lost device: the
/// buffer is then as dead as the device.
pub fn init_buffer(device: &wgpu::Device, label: &str, bytes: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: (bytes.len() as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT),
        usage,
        mapped_at_creation: !bytes.is_empty(),
    });
    if !bytes.is_empty()
        && let Ok(mut to) = buffer.get_mapped_range_mut(..)
    {
        to.slice(..bytes.len()).copy_from_slice(bytes);
        drop(to);
        buffer.unmap();
    }
    buffer
}

impl GpuContext {
    /// A context on a device just made, watched for its loss and recorded ([`contexts_made`]).
    pub fn new(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> GpuContext {
        let lost = Arc::new(OnceLock::new());
        // Called with wgpu's own locks held: it may only take note.
        let note = lost.clone();
        device.set_device_lost_callback(move |reason, message| {
            let _ = note.set(if message.is_empty() { format!("{reason:?}") } else { message });
        });
        // wgpu's own handler panics on any error it doesn't put down to the loss itself. On a lost device such an error
        // follows from the loss; on any other it is a bug, and still panics.
        let after = lost.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            if after.get().is_none() {
                panic!("wgpu error: {e}\n");
            }
        }));
        let ctx = GpuContext { instance, adapter, device, queue, lost };
        record_context(&ctx);
        ctx
    }

    /// Why the device is lost (the card reset, or its driver was replaced), if it is. Nothing made on it draws again.
    pub fn lost(&self) -> Option<&str> {
        self.lost.get().map(String::as_str)
    }

    /// Wait until the GPU has finished everything submitted so far, the device is lost, or `limit` has passed. False
    /// only in the last case.
    pub fn finish(&self, limit: Duration) -> bool {
        let done = Arc::new(AtomicBool::new(false));
        let set = done.clone();
        self.queue.on_submitted_work_done(move || set.store(true, Ordering::Release));
        let until = Instant::now() + limit;
        loop {
            tend(&self.queue);
            if done.load(Ordering::Acquire) || self.lost().is_some() {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A context for a desktop window on the best of `instance`'s adapters that can present to `surface` (when
    /// given): hardware only, or software too when `software`. The window makes one instance per backend, in
    /// [`desktop_order`] (window.rs, `surface_and_context`).
    pub fn desktop(
        instance: wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
        software: bool,
    ) -> Result<GpuContext, ContextError> {
        let all = {
            let _one_at_a_time = creation_lock();
            pollster::block_on(instance.enumerate_adapters(backends()))
        };
        let mut adapters: Vec<wgpu::Adapter> = all
            .into_iter()
            .filter(|a| surface.is_none_or(|s| a.is_surface_supported(s)))
            .filter(|a| software || rank(a).0 < 4)
            .collect();
        // Hardware before software, then Vulkan before D3D12 (each of the window's instances enables one).
        adapters.sort_by_key(rank);
        let adapter = adapters.into_iter().next().ok_or(ContextError::NoAdapter)?;
        Self::on(instance, adapter)
    }

    /// A context with no window, for captures and tests, on [`headless_backends`].
    pub fn headless(choice: AdapterChoice) -> Result<GpuContext, ContextError> {
        Self::headless_on(headless_backends()?, choice)
    }

    /// [`GpuContext::headless`] on the given backends only.
    pub fn headless_on(backends: wgpu::Backends, choice: AdapterChoice) -> Result<GpuContext, ContextError> {
        let (instance, adapter) = {
            let _one_at_a_time = creation_lock();
            let instance = instance(backends)?;
            let mut adapters: Vec<wgpu::Adapter> = pollster::block_on(instance.enumerate_adapters(backends));
            adapters.retain(|a| choice == AdapterChoice::Any || a.get_info().device_type == wgpu::DeviceType::Cpu);
            adapters.sort_by_key(rank);
            (instance, adapters.into_iter().next().ok_or(ContextError::NoAdapter)?)
        };
        Self::on(instance, adapter)
    }

    /// A context with no window on `card`, whatever else this machine has.
    pub fn on_card(card: Card) -> Result<GpuContext, ContextError> {
        let backends = wgpu::Backends::from(card.backend);
        let (instance, adapter) = {
            let _one_at_a_time = creation_lock();
            let instance = instance(backends)?;
            let adapters: Vec<wgpu::Adapter> = pollster::block_on(instance.enumerate_adapters(backends));
            let same = |a: &wgpu::Adapter| Card::of(&a.get_info()) == card;
            (instance, adapters.into_iter().find(same).ok_or(ContextError::NoAdapter)?)
        };
        Self::on(instance, adapter)
    }

    /// A device on `adapter` with pe-render's own limits.
    pub fn on(instance: wgpu::Instance, adapter: wgpu::Adapter) -> Result<GpuContext, ContextError> {
        // Timestamp queries where the adapter has them: the frame's GPU time feeds the quality ladder (render.md 10).
        let desc = wgpu::DeviceDescriptor {
            label: Some("pe-render"),
            required_features: wanted_features(adapter.features()),
            required_limits: wanted_limits(&adapter.limits()),
            ..Default::default()
        };
        let (device, queue) = {
            let _one_at_a_time = creation_lock();
            pollster::block_on(adapter.request_device(&desc)).map_err(|e| ContextError::Device(e.to_string()))?
        };
        Ok(GpuContext::new(instance, adapter, device, queue))
    }

    /// The adapter's name, backend and kind, its PCI vendor and device ids, and its driver and driver version as
    /// wgpu reports them (either may be empty), for logs, reports and fault bundles.
    pub fn describe(&self) -> String {
        describe_info(&self.adapter.get_info())
    }
}

fn describe_info(i: &wgpu::AdapterInfo) -> String {
    let mut s = format!("{} ({:?}, {:?}) [{:04x}:{:04x}]", i.name, i.backend, i.device_type, i.vendor, i.device);
    let driver: Vec<&str> = [i.driver.trim(), i.driver_info.trim()].into_iter().filter(|x| !x.is_empty()).collect();
    if !driver.is_empty() {
        s.push_str(", driver ");
        s.push_str(&driver.join(" "));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_comes_back_from_its_text() {
        let c = Card { backend: wgpu::Backend::Dx12, vendor: 0x1414, device: 0x8c };
        assert_eq!(c.to_string(), "dx12:1414:008c");
        assert_eq!(c.to_string().parse(), Ok(c));
        for no in ["", "dx12", "dx12:1414", "dx12:1414:8c:1", "warp:1414:8c", "dx12:x:8c"] {
            assert_eq!(no.parse::<Card>(), Err(()), "{no}");
        }
    }

    /// A backend this build doesn't carry (pe-render never builds Metal) is an error, not wgpu's panic, so a headless
    /// context on a platform with no built backend (macOS) fails like one with no adapter and GPU tests skip.
    #[test]
    fn a_backend_this_build_lacks_is_an_error_not_a_panic() {
        assert!(!wgpu::Instance::enabled_backend_features().contains(wgpu::Backends::METAL), "Metal stays off");
        assert!(
            matches!(instance(wgpu::Backends::METAL), Err(ContextError::NoBackend(b)) if b == wgpu::Backends::METAL)
        );
        assert!(matches!(
            GpuContext::headless_on(wgpu::Backends::METAL, AdapterChoice::SoftwareOnly),
            Err(ContextError::NoBackend(_))
        ));
    }

    /// Multiview needs its view count raised from wgpu's default of 0, but never past what the adapter offers.
    #[test]
    fn the_limits_allow_two_views_only_where_offered() {
        let rich = wgpu::Limits { max_multiview_view_count: 6, ..wgpu::Limits::default() };
        assert_eq!(wanted_limits(&rich).max_multiview_view_count, 2);
        assert_eq!(wanted_limits(&wgpu::Limits::default()).max_multiview_view_count, 0);
        assert_eq!(wanted_limits(&rich).max_buffer_size, wgpu::Limits::default().max_buffer_size);
    }

    /// More textures than wgpu's default of 16, for players' shaders, but no more than there are.
    #[test]
    fn the_limits_have_more_textures_only_where_offered() {
        let of = |n| {
            let offered = wgpu::Limits { max_sampled_textures_per_shader_stage: n, ..wgpu::Limits::default() };
            wanted_limits(&offered).max_sampled_textures_per_shader_stage
        };
        assert_eq!([16, 40, 1_000_000].map(of), [16, 40, MOST_TEXTURES]);
    }

    /// The override takes either backend in any case, an empty value is no override, and anything else is refused.
    #[test]
    fn the_override_names_one_backend_or_is_refused() {
        assert_eq!(BackendOverride::parse(" Vulkan "), Ok(Some(BackendOverride::Vulkan)));
        assert_eq!(BackendOverride::parse("DX12"), Ok(Some(BackendOverride::Dx12)));
        assert_eq!(BackendOverride::parse("d3d12"), Ok(Some(BackendOverride::Dx12)));
        assert_eq!(BackendOverride::parse(""), Ok(None));
        assert!(BackendOverride::parse("gl").is_err());
    }

    /// A desktop-only window tries D3D12 before Vulkan on Windows, each alone; an override leaves one backend.
    #[test]
    fn the_desktop_tries_d3d12_first_on_windows_unless_overridden() {
        let want = if cfg!(windows) {
            vec![wgpu::Backends::DX12, wgpu::Backends::VULKAN]
        } else {
            vec![wgpu::Backends::VULKAN]
        };
        assert_eq!(desktop_order(None), want);
        assert_eq!(desktop_order(Some(BackendOverride::Vulkan)), [wgpu::Backends::VULKAN]);
        assert_eq!(desktop_order(Some(BackendOverride::Dx12)), [wgpu::Backends::DX12]);
    }

    /// The description names the driver and its version when wgpu has them, and leaves them out when empty.
    #[test]
    fn the_description_carries_the_driver() {
        let mut i = wgpu::AdapterInfo {
            name: "Intel(R) UHD Graphics 620".into(),
            vendor: 0x8086,
            device: 0x5917,
            device_type: wgpu::DeviceType::IntegratedGpu,
            device_pci_bus_id: String::new(),
            driver: "Intel Corporation".into(),
            driver_info: "31.0.101.2134".into(),
            backend: wgpu::Backend::Dx12,
            subgroup_min_size: 0,
            subgroup_max_size: 0,
            transient_saves_memory: None,
            limit_bucket: None,
        };
        assert_eq!(
            describe_info(&i),
            "Intel(R) UHD Graphics 620 (Dx12, IntegratedGpu) [8086:5917], driver Intel Corporation 31.0.101.2134"
        );
        i.driver.clear();
        i.driver_info.clear();
        assert_eq!(describe_info(&i), "Intel(R) UHD Graphics 620 (Dx12, IntegratedGpu) [8086:5917]");
    }
}
