# pe-render: the window, the scene renderer, the display layer, the desktop hand and captures

WS-render, @ballpit-viz. Plan: docs/refound-plan.md, 3.1 (WS-render) and decision C4 ("write a small wgpu renderer for
M1, with a short design document first; evaluate adopting one before M5"). Docket:
@item:primordial-engine/ws-render-m1-pe-render-window-scene-renderer-fro.

Marks: **[V]** measured or read in the named source; **[I]** inferred or proposed; **[R]** a ruling, with its source.
Numbers marked [I] are starting values, tuned at the M1 headset test.

## 0. The page in short

- **pe-render draws what the machine holds, never more.**
  - It reads the frame view that pe-replica publishes (S5), and never simulation state.
  - Between frame views, its display layer decides where each object is drawn: two poses per object, blended
    corrections, and the local player's own hands and held objects never corrected (divergence.md 8, D1-D8).
- **One renderer, three outputs.** The desktop window, the headset's eyes (through pe-xr) and the offscreen capture
  (WorldApi's `view_capture`) all use one call over a list of views. Only the capture skips the display layer: it draws
  simulated poses.
- **wgpu 30**, with the M0 check's findings applied [V m0/feasibility-xr f8e9c776]:
  - default features off, so no GLES;
  - the DX12 shader compiler pinned;
  - a GPU context accepted from outside;
  - Vulkan first, on Windows too, with multiview; D3D12 with FXC and two passes is the fallback [R coordinator, on review
    M1].
- **Pacing follows the display.** pe-render paces to whatever period the monitor or the runtime reports, and budgets
  per period [R: "work with whatever the runtime gives actually"].
- **Camera-relative everything.** A position reaches the GPU only as `object Pos − camera Pos`, an f64 difference cast
  to f32 near the camera (world-model.md 4.2).
- **The drawn time (X8) is a setting.** In VR, world objects are drawn at the engine's present (`Present`), never
  extrapolated to the headset's display time [R user 2026-11-17 13:50Z, to @fable-reviewer; coordinator]. The desktop extrapolates to its next present. Interpolating a little late stays as an override for
  tests.

## 1. Scope

**In M1** (plan M1, demo steps 1-5 and 7; acceptance tests "Rendering", "The display layer", "The agent"):
- the desktop window, and B's desktop-only view;
- the scene: the world's primitives and meshes with their materials and `Light`, at 500 balls in VR within budget;
- the display layer, D1-D8;
- the desktop hand (a mouse ray), producing the same `HandInput` as pe-xr's tracked hands;
- the offscreen capture for `view_capture`;
- the GPU context and view interface pe-xr uses (xr.md 8.2), and drawing the own hands late-latched (xr.md 5.6);
- the counters of divergence.md 7 that pe-render owns, and frame-time counters for pe-xr.

**Not in M1:**
- the UI lab and the Gnosarium skin: right after M1 (decision C12);
- user shaders and their time budget (file 09, A6);
- avatars (A7);
- a material `BlobRef` beyond base colour, emissive, roughness and metalness;
- the evaluation of adopting an existing renderer before M5 (C4).

## 2. Dependencies and native boundaries

- **Crates:** `wgpu` and `wgpu-hal` 30, with `default-features = false` and only the `std`, `parking_lot`, `wgsl`,
  `dx12` (Windows) and `vulkan` features; `winit` 0.30; `glam`; `bytemuck`; `png` (encode, pure Rust); `ab_glyph`
  for capture labels (pure Rust). pe-render **re-exports `wgpu` and `wgpu-hal`**, and pe-xr uses only those (xr.md 8.2).
- **Why no GLES:** wgpu's default features pull GLES. That adds khronos-egl ("links a system library") and a static
  import of `opengl32.dll`; without it, both are gone [V M0, `imports-windows.txt`].
- **The DX12 shader compiler is pinned to FXC** (`Dx12Compiler::Fxc`, `d3dcompiler_47.dll`, part of Windows), for
  the D3D12 fallback. wgpu's default `Auto` loads any `dxcompiler.dll` found on the PATH [V wgpu-types 30 source],
  an unregistered boundary.
  - **The cost:** with FXC, wgpu-hal runs D3D12 at shader model 5.1, and D3D12 multiview needs view instancing and
    SM 6.1. So the D3D12 path draws two passes per frame [V @shader-reviewer, wgpu-hal 30 dx12/adapter.rs:436, 722].
  - **Shipping DXC is out:** it would distribute a native Microsoft binary, beyond the boundaries the user's D1
    ruling allows, unless the user asks for it [R coordinator, on review M1].
- **The register of boundaries** (plan A8) gets pe-render's rows, from the M0 report section 4:
  - the Vulkan loader and driver;
  - `d3d12.dll`, `dxgi.dll` and the D3D12 driver;
  - FXC;
  - on Linux, the system's Vulkan loader and the display server's libraries, which winit loads at run time [I].
- **Shaders are WGSL,** compiled by naga, which is Rust. User shaders are out of M1.

## 3. Threads and data flow

```
 simulation thread ──publishes──► FrameSlot (queue of Arc<FrameView>) ◄──takes a batch── render thread
                                                                        │
       pe-xr (VR mode): xrWaitFrame paces it; it hands eye views        ├─► window (desktop mode)
       desktop: present (Fifo) paces it                                 ├─► headset eyes (via pe-xr)
                                                                        └─► captures (slotted between frames)
 render thread ──HandFeed (desktop hand)──► simulation thread
 render thread ──effects to play──► audio sink (pe-app), haptics (pe-xr)
```

- **The render thread** owns the GPU context, the display layer's state and the desktop hand. In VR mode it is pe-xr's
  XR thread (xr.md 7.1).
- **The frame-view queue** (@coordinator-opus's ruling). A view's `CORRECTED` flags, `changes` and
  `retracted` hold since the last publication, so a reader that took only the newest view would lose those of the
  views between. Test 6 found that: a late push re-publishes a frame with `CORRECTED` and the next frame follows 4 ms
  later, inside one 90 Hz display frame. Under X8 (b) that drew uncued jumps of up to 1.8 m.
  - `FrameSlot` keeps every view published since the reader last took, in order and numbered. `take` hands them over
    as a `Batch`, and `Presenter::frame_batch` feeds each to the display layer, the effect gate and the notices, then
    draws the newest. The simulation and the render thread hold the slot's lock only to push one view or to drain.
  - **Bounded by time:** `SLOT_SPAN`, about 250 ms of simulated time (8 views at 30 Hz, 30 at 120 Hz). Past it the
    oldest go unread.
  - **A gap** is a batch that doesn't start where the reader's last one ended: views lost to the span (a hitch), or
    taken by another reader (a handoff between the window and the XR thread). Then the display layer blends every
    object from where it was drawn to the frame's target, by D3's rules with the cue, once the whole batch is in. The
    notices read what the lost views said of entries (8.1). The effect gate keeps every played effect of a frame below
    the `final_frame` of the last view it took before the gap: those were final, so no lost view can have retracted
    them, and a sustained one plays on (@coordinator-opus). It stops the newer ones, whose retraction may have been
    lost, unless the newest view lists them. S5 lists effects as emitted, not what is on, so a reader can know no more.
    A "what's on" field in S5 would be needed once a sustained effect kind exists; M1's six kinds are events. pe-world's
    views carry no effects yet, so test 6 counts them (0) and display_layer.rs tests the rule.
  - **Worlds** (pe-app's in-game Join and New session, app.md 4.1): one slot and one presenter serve every session a
    process runs. Once a session's simulation thread has ended, pe-app calls `FrameSlot::begin_world(WorldStart)`.
    That drops the views not yet taken and numbers the next world. It keeps `newest`, since the window waits while
    it is `None`, and `newest_current()` is `None` until the new world publishes. Each `Batch` names its world.
    - **The presenter starts over** at the first batch of a new world that holds a view: a new display layer with the
      same settings (`Shown` takes the world's delay; an explicit rule stays), `Stop` for every effect played, and the
      notices, the rig track and the last view cleared. That is not a gap: nothing is blended from the old world,
      and no gap, correction or cue is counted. Steam Audio's observer hears it as a gap and drops its hit history.
    - **Until then** the old world's last view is drawn again: moved on by its velocity for at most `l_max`, then
      held there. Those frames count only as `RunReport::held_for_swap`, so the swap's length doesn't age the view
      or add frames drawn past the newest. The run's other counters go on across worlds.
    - [V: tests/world_swap.rs.]
  - **One reader at a time.** If two ever run at once, each gets its own queue (`FrameSlot::reader()`, not built).
  - `Presenter::frame` (one view, the newest) stays for tests and for callers not yet on batches; it reads nothing
    published between its calls.
- **winit's event loop** must run on the main thread on some platforms [V winit 0.30 docs]. WS-app decides where:
  either the main thread is the render thread, or the event loop forwards events to it.
- **The simulation never waits on rendering,** and keeps stepping while the window is minimized or the headset is off.

## 4. The GPU context

```rust
pub struct GpuContext { pub instance: wgpu::Instance, pub adapter: wgpu::Adapter,
                        pub device: wgpu::Device, pub queue: wgpu::Queue, .. }  // made by GpuContext::new
```

- **Accepted from outside** (xr.md 4.1). In VR mode pe-xr creates it on the runtime's adapter. In desktop mode
  pe-render creates it.
- **Vulkan first for VR and headless contexts** [R coordinator, on review M1], with `Features::MULTIVIEW` when offered.
- **A desktop-only window on Windows tries D3D12 first, then Vulkan** [R coordinator, after
  @fable-reviewer]. Intel's Vulkan driver (igvk64.dll 31.0.101.2134, UHD 620) crashed with an access
  violation when pe-app's window opened in the first two-machine run; D3D12 drew 11,285 frames there with 0 skipped
  [V engine-architect/m1run]. Each backend gets an instance of its own, hardware adapters first, then software, so a
  backend whose turn never comes is never loaded. There is no probe process and no list of bad drivers. A desktop
  window that mirrors VR stays on pe-xr's Vulkan context (`DesktopView::on`); only a window pe-render makes its own
  context for (`surface_and_context`) takes this order. D3D12 compiles shaders with FXC, so a first frame may compile
  more slowly. The fallback covers making the context only: a D3D12 context that is made but then fails in
  `DesktopView::on` (configuring the surface, or a pipeline FXC can't compile) is an error, never retried on Vulkan,
  as the no-probe ruling intends. When every attempt fails, the error names each one's reason.
  - **Override:** `PE_RENDER_BACKEND=vulkan` or `dx12` (also `d3d12`, any case) forces one backend for every context
    pe-render makes itself: the desktop window and headless contexts. Any other value is an error, never ignored.
    pe-xr's context is the runtime's device and ignores it.
  - **Test coverage** [R coordinator]: headless contexts keep Vulkan first on any one class of device,
    so hardware test runs (`PE_RENDER_TEST_HARDWARE=1`) and hardware captures land on Vulkan. Software tests on Windows
    run on D3D12 (WARP), since Windows has no software Vulkan adapter; pinning them to Vulkan would skip them silently.
    Vulkan coverage comes from hardware runs and VR.
  - **Logged:** every context records its backend, adapter, PCI ids and driver (`gpu::record_context`, pe-xr's
    included). pe-app prints each at start (`render: ...`), and `gpu::contexts_made` gives them to a fault bundle's
    build line (divergence.md 6).
  - **When VR is configured at start,** pe-xr creates the context through the runtime from the start
    (`xrCreateVulkanInstanceKHR` and `xrCreateVulkanDeviceKHR`), and the window draws on it. Entering and leaving VR
    then re-create nothing: those Vulkan objects are the application's to destroy, so they outlive the session
    (xr.md 4.1, draft 6 ab625b58) [I until checked in code].
  - **The context is re-created only** when VR is entered from a context pe-render made itself (the runtime must create
    the VkInstance and VkDevice), or when the runtime names a different device after instance loss. pe-render handles
    a new context at any time (section 4, losing the context). The display layer's CPU state survives, so nothing
    jumps.
  - **A context made through the runtime keeps the runtime's library loaded** until the context is destroyed, even
    after `xrDestroyInstance`, because the runtime may have hooked the Vulkan dispatch. pe-xr's loader owns the
    library (xr.md 4.1); pe-render only drops the context first.
  - **The D3D12 fallback,** chosen at start if the runtime's Vulkan path fails: a DX12 context on the runtime's LUID,
    drawing two passes (FXC, section 2). This is the only case in which a DX12 context is kept across entering and
    leaving VR: a desktop-only window's own D3D12 context is replaced on entering VR, like any context pe-render made
    itself.
  - M0 measured both on the user's headset: Vulkan 944 of 944 frames, D3D12 941 of 941, at 120 Hz [V].
- **Limits:** pe-render states its own limit set, `Limits::default()` raised only where it needs more. It never asks
  for an adapter's full limits: wgpu-core asserts `max_buffer_size <= u32::MAX`, and the full limits break that
  [V M0 headset run].
- **Contexts are made one at a time in a process.** Making several concurrently on D3D12 (WARP, FXC) segfaulted in 6
  of 15 test runs; serialized, 0 of 50 [V render/m1 a9ec4cee]. The racing layer is not yet known, so pe-render's lock
  also covers its shader and pipeline creation. pe-app and pe-xr make their own instances one at a time too.
- **Losing the context** (session loss, leaving VR on Vulkan): pe-render drops every GPU resource and rebuilds from the
  next frame view. Meshes and materials are derived from world data, so nothing but time is lost. The display layer's
  CPU state survives, so drawn poses don't jump on a rebuild.

### 4.1 A graphics card reset

A driver that crashes or is updated, or a shader that never ends, resets the graphics card. Everything on it is then lost
for good, while the game's own state isn't on the card at all. So the simulation runs on, no other player is affected, and
only the picture has to be made again.

- **Noticing it:** `GpuContext::new` listens for wgpu's report of the loss, and `GpuContext::lost` says why. wgpu reports it
  from whichever call meets it first.
- **No panic in between.** A release build ends on a panic, so nothing between the loss and the moment it is noticed may
  panic. Two calls of wgpu 30 do [read in its source]: `Device::poll` on a lost Vulkan device, which used to run every
  frame, and `create_buffer_init`. pe-render and pe-xr use `gpu::tend`, `GpuContext::finish` and `gpu::init_buffer`
  instead. Any other error on a device already lost is dropped; on a good device it still panics, because it is a bug.
- **The window** drops the surface, the renderer and the context, then makes all three again (`DesktopView`). While that
  fails it tries again every second, on the card alone for 30 s, because a driver update takes a while. After that it takes
  the software adapter too and tries every 5 s. More than three resets within a minute mean something resets the card each
  time, so software goes first. The window's title says what is going on while nothing draws, and the status line says
  when the picture is back. Keys and clicks from the frozen time are dropped.
- **VR:** the session ends at once (`FrameSink::device_lost`), and pe-app starts VR again, for anyone and for up to three
  minutes. An open menu closes. After more than three resets within a minute the window opens instead.
- **Captures:** one in flight is answered with an error, and the headless thread opens the card again at the next order.
- **Tested** by losing the device on purpose (`Device::destroy`, tests/card_reset.rs). A real reset hasn't been tried yet.

## 5. Views, cameras and coordinates

```rust
pub struct EyeView {
    pub pose: RigPose,                 // in the rig frame, at the display time
    pub fov: Fov,                      // asymmetric angles; a desktop view gives a symmetric one
    pub color: wgpu::TextureView,      // one array layer, or its own texture
    pub depth: Option<wgpu::TextureView>,
    pub viewport: Rect,
}
pub struct LocalPresentation {
    pub display_time: HostTime,
    pub hands: [Option<DisplayHand>; 2],   // late-latched pose and joints, from pe-xr; None on the desktop
}
impl Renderer {
    pub fn new(ctx: GpuContext, settings: RenderSettings) -> Renderer;
    pub fn render_views(&mut self, view: &dyn FrameView, eyes: &[EyeView], local: &LocalPresentation) -> FrameStats;
}
```

- **The camera's world position** is the rig's `Pos` (from the frame view's `local_rig`) plus the eye's rig-frame
  pose, times the rig's rotation and scale.
- **Every object's model matrix is relative to the frame's anchor,** the first view's camera `Pos`: translation
  `(object Pos − anchor Pos)` per axis, as world-model 4.2's pinned f64 subtraction, then cast to f32, along world
  axes. Each view's matrix carries only its eye's rotation and its small offset from the anchor (computed in f64).
  The precision equals rotating into each camera's frame, and both eyes share one instance upload, which suits
  multiview [agreed in code review, part 1]. Far objects lose precision only where it doesn't show. A raw absolute
  never reaches the GPU. What the kept world draws (section 6) takes the same way in two steps: each object relative to
  its region's middle, once, and each region's middle relative to the anchor, per frame.
- **Projection:** reverse Z, with an infinite far plane on the desktop and in captures. In VR the far plane is finite
  and stated, because the depth layer (`XR_KHR_composition_layer_depth`) carries near and far. Whether Virtual
  Desktop's runtime takes an infinite far is open (R2).
- **The player's scale** is unbounded (xr.md). Near and far scale with the rig's scale, so a giant's world and an
  ant's world both fit the depth range [I].
- **Stereo:** with `Features::MULTIVIEW` (Vulkan), both eyes in one pass. Without it, which includes the D3D12
  fallback under FXC, one pass per eye, as the M0 check does; that cost is measured at the headset test.
  - **A way out:** `PE_VR_ONE_PASS=0` makes pe-app draw one pass per eye on any device, for a graphics driver that has
    trouble with both in one. The log says at VR's start which of the two it is.
  - **Multiview with MSAA** also needs `Features::MULTISAMPLE_ARRAY` (a multisampled two-layer target; Vulkan only).
    Without it, MSAA in VR draws two passes. `gpu::wanted_features` asks for both, and timestamp queries, where the
    adapter offers them; pe-xr opens its device through the runtime with exactly those.
  - **One shader source, two variants:** the uniform carries a view-projection and an eye per view. The multiview
    variant indexes them by `@builtin(view_index)`; the single-view variant reads index 0, from one uniform slot
    per view.

```rust
pub struct StereoTarget<'a> {
    pub color: &'a wgpu::Texture,          // two layers, sRGB, wrapped in COLOR_TARGET
    pub depth: Option<&'a wgpu::Texture>,  // two layers, wrapped in DEPTH_STENCIL_WRITE (Depth32Float preferred)
    pub extent: [u32; 2],                  // the drawn rectangle from the origin: the render scale
}
impl Renderer {
    pub fn render_stereo(&mut self, scene: &Scene, eyes: [Camera; 2], target: &StereoTarget) -> FrameStats;
}
impl DepthRange { pub fn xr_depth_info(&self) -> XrDepthInfo; }   // min/max depth, near_z, far_z
```

- **`render_stereo`** draws both eyes and submits. Its work ends with the colour image transitioned back to
  COLOR_TARGET and the depth image to DEPTH_STENCIL_WRITE (xr.md 4.2), so pe-xr releases the images once it
  returns. pe-render keeps no reference to them. The glue (pe-app's `FrameSink`, with pe-xr's `XrTargets`) feeds
  it the frame view through the `Presenter`, with `FrameRequest.hands` as `LocalPresentation.hands`.
- **The render scale is a viewport:** only `extent` is drawn, so the swapchain never changes size. The projection
  layer's `imageRect` is the extent.
- **The depth layer** (`XR_KHR_composition_layer_depth`, review L2):
  - **Range:** `DepthRange::xr_depth_info` gives `min_depth` 0 and `max_depth` 1. With reverse Z, 0 lies at the
    far plane, so `near_z` is the far plane and `far_z` the near one; `near_z > far_z` is how the extension marks
    reversed depth. The far plane is VR's finite one (R2).
  - **Physical metres, unscaled:** the layer's distances are in its reference space. A camera at rig scale `s`
    works in world metres (near and far times `s`), and its depth at world distance `d·s` equals the unscaled
    range's at `d`. So the range comes from `DepthRange`, never from a scaled camera (review M1, part 2b).
  - **Timing:** the depth resolves are inside the frame's timestamp pair.
  - **Stored:** single-sampled Depth32Float is drawn into directly, with its store op Store. With MSAA (or another
    depth format), the scene draws its own depth, and a fullscreen pass per eye writes the nearest of each
    pixel's samples into the headset's depth (wgpu resolves no depth). Nearest, so a foreground edge never takes
    the background's depth in the compositor's reprojection. The alternatives were dropping MSAA whenever depth is
    submitted (an aliased image), or a second, depth-only draw of the scene (the vertex cost twice); the
    resolve costs one fullscreen triangle per eye.

## 6. The scene renderer (M1)

**What it draws, from each `ViewObject`** (world-model.md 9.3):

| From | Drawn as |
|---|---|
| A box, sphere or capsule (a plane is a thin box) | Built-in unit meshes, scaled and instanced. Capsules are a cylinder and two half-spheres, generated per radius-to-length ratio and cached |
| A collider mesh's blob | The blob's own triangles (mesh v1, `PEM1`, the same bytes as the collider), flat-shaded: each triangle gets its face normal, so a low-poly model draws faceted as modelled. `PEM1` carries no colour: a multi-material model is one child object per material (world-model's converter), each drawn in its own material's colours. pe-render reads the bytes through a `MeshSource` the app gives it (pe-app: the published world's blob store), uploads each blob once and frees it ~10 s after it was last drawn. Until the bytes are here, or if they can't be read, a box inscribed in the bounding sphere stands in |
| A display mesh `BlobRef` (`PED1`) | Its triangles with the normals it holds, when its bytes are here; the same stand-in until then. Below ("Display meshes") |
| `drawn`: a `Renderer` with its material (S5 v1.18) | Its mesh with its material's colours, whatever the object's solid shape; nothing else is drawn of an object but its `face`. A built-in mesh is a box, sphere, capsule or flat rectangle of the renderer's `size`; a stored one is drawn as above. `shadows` off: it casts none. The rest of the material, its images, holes, see-through parts and sides: 6.2 |
| A material's colours | Base colour, emissive, roughness, metalness: a small PBR-ish forward shader (Lambert plus GGX specular), one material uniform per instance |
| `Light` | Forward-lit: up to 256 point and spot lights per view, picked by distance and intensity from those whose reach touches the view (`lights.rs`; a headset's two eyes are one view), so lamps behind the camera never put out one in front. An average pixel is shaded with at most 16 of them (`light_limit.rs`): where more overlap, the weakest fade out. A light grid gives each pixel only the lights that may reach it (`light_grid.rs`: 16 × 16 columns and 32 depth slices round the view, built on the CPU, looked up by position, one grid for both eyes); plus one directional key light from the world's environment. Only the key light casts a shadow in M1 (R3) |
| `face`: a picture or a file's card (S5 v1.17) | A textured quad on the object, below ("Faces") |
| Hands (`hand_of`) and the own hands | Section 8 |

- **Invisible by default** (the user: "all things that do not directly render should be invisible by default, as in
  resonite"): only a `Renderer` draws. An object with a `Collider` and no `Renderer` (a trigger, a shape a script or the API
  made without a look) draws nothing, in the window, in VR and in captures; it still collides,
  and the desktop hand's hover still hits it; the Index's ray does while the debug markers are shown. A `Light` lights without drawing anything. A hand's
  push sphere (pe-replica's 9 cm shape for a hand with none) is such a collider: a hand with no look of its own
  draws instead as its avatar's **hand marker** (`avatars::hand_marker`), an avatar fallback as the head sphere is: a
  sphere of the hand's 9 cm reach in the mantle colour of the player's palette, wherever no fox covers the hand (8.5:
  a player with no body, as in the ball pit, a fox that failed to load, and the desktop's own hand in every world, its
  depth cue) [R @coordinator-opus, option A]. Nothing in the simulation changes: this is the renderer's choice alone.
- **Debug markers** (the user: "a debug mode that renders billboarded sprites or simple geometry overtop of objects
  that have no rendered component to them, to see where they are, toggleable on or of"; `markers.rs`): a local view
  switch, off by default, from the console's `markers on|off` and the Debug views page's "Debug markers" button. While on,
  each object of the view that draws nothing gets an 8 cm glowing cube at its drawn pose, coloured by kind: a collider
  (without a renderer) magenta, a light yellow, anything else placed (a group, a spawn point, a script's
  holder, a sound: replica.md's marker-only entries) cyan. Hands and players' bodies get none: their avatar stands for
  them. While on, pe-app's Index picks such an object by its marker too, so the inspector reaches lights, groups and
  spawn points. Display only: no machine sets it for another.

- **Lights** (`lights.rs`, `light_grid.rs`, `lit.wgsl`): clustered forward shading, built on the CPU, with no compute
  pass and no depth pass.
  - **Per view:** each view picks its own lights and has its own grid, a headset's two eyes being one view. So a second
    camera never takes lights from the first.
  - **The grid** is a pyramid holding both eyes' views: 16 × 16 columns and 32 slices, the slices exponential from
    0.25 m to 128 m times the rig's scale. A column and a slice each have a bit per light that may touch them, and a
    pixel's lights are the bits set in both. The masks have a fixed size (9 KB a view), so no light is dropped where
    lights crowd. Views too wide for a pyramid (a side past 80°) use the slices alone.
  - **Looked up by position**, not by screen pixel or depth, so one lookup serves either eye, one pass or two, MSAA,
    and transparent surfaces.
  - **Without the grid:** a view with few lights, or up to 16 that nearly all overlap, shades every pixel with each,
    from its uniforms, since finding a light through the grid costs a little too.
  - **The limit** (`light_limit.rs`) is on what lights cost, not how many there are: at most 16 to an average pixel
    (`RenderSettings::max_light_load`), and 256 a view (`max_lights`). The load is a bound from the grid at half its
    resolution: the most lights that share a depth slice of each column, averaged over the columns. Best lights first,
    by brightness and distance; one that doesn't fit is left out, and a smaller one may still fit. The bound is about
    twice what pixels are really shaded with, so many lamps spread over a floor are cut too: of 256 that each light
    2.5 m, 66 stay.
  - **Nothing pops:** each view remembers its lights. One that loses its place fades out over 0.3 s, and one that gains
    a place fades in once there is room; a drawn light keeps its place against one less than 25 % better. Past twice the
    limit, as in a quick turn, they fade out in 50 ms, and past four times it, as after a jump to another place, at
    once. A capture has no memory: it draws the best lights at full strength.
  - **To see it:** `FrameStats` has the lights drawn (`lights`), those left out (`lights_left_out`) and the load
    (`light_load`), and the headset's render log prints the most of each. A lamp that stays dark in a crowd of others is
    one left out: give them shorter ranges.
  - **For shaders:** `shade_at` lights a surface whole. A shader with its own response to light walks `lights_at`,
    `next_light` and `light_sample`, and takes the key light, shadow included, from `key_sample`. No shader reads the
    light buffers themselves, whose layout may change.
  - **Cost** [V, `examples/light_timing.rs`: 2 × 2016 × 2240 in one pass on an RTX 3080 Ti, medians of five runs; the
    forward shading before this, which drew at most 16 lights, in brackets]: no lamp 0.35 ms of GPU (0.35); 4 lamps
    spread over a floor 0.40 (0.59); 16 spread 0.45 (1.34); 64 spread 0.72 (1.34, drawing 16); 256 spread 1.01, 66 of
    them drawn (1.34, drawing 16). The most it costs is with every lamp over every pixel: 1.31-1.34 with 16, 64 or 256
    (1.35). The CPU takes 0.16 ms a frame with no lamp and 0.41 with 256 (0.23).
  - **Which way to shade** [V, same runs]: a light that reaches every pixel costs about 7 % more through the grid, or
    22 % if it has no end. So a view goes through it when the load is under 0.7 of its lights, or they are over 16.
- **The kept world** (`kept.rs`, `instances.rs`, `regions.rs`): a frame costs what changed and what is in view, not what
  the world holds (Isolation Invariance).
  - **What is kept:** the objects drawn as the view has them. `Scene::kept` is a tree whose copies share their branches,
    so the renderer compares it with the last one it drew and finds what changed without going over the rest. Hands,
    what they hold, cues and heads stay in the scene's lists, which are written anew each frame.
  - **Records on the card:** 96 bytes per object, in buffers of 65,536, written when the object changes and never because
    the head moved: its place is relative to its region's middle.
  - **Regions:** cells of 16 m; for a thing under 25 cm, smaller ones, at most 128 times its size; for one over 16 m, larger
    ones, up to 1,024 m. So a place in f32 is never coarser than about a millionth of a metre for things of up to 16 m.
    Cells lie in cells twice as wide, up to 8 km (those under 16 m in cells up to 8 times as wide), and a search leaves out
    a whole cell with all it holds.
  - **Per frame:** the regions that touch a view (either eye), and those that touch the key light's shadow box, whether in
    view or not, each give one offset. What lies in them is listed, 8 bytes per object. One draw for each mesh and buffer,
    however many regions there are.
  - **The order is fixed:** by region, then by id. Of two surfaces in the same place the same one shows from everywhere.
  - Lights are found by the reach of their light, and pictures and cards by their place, in the same way. Those within
    16 m are kept ready behind you.
  - **What still grows:** the objects in view that are near ("Far things" below), on the card and by their list entry, and
    distinct missing mesh files, 16 of which are asked for each frame. A capture lists the whole world.
  - **Mesh files on the card** that nothing draws are freed after 900 frames. A frame looks at 16 of them.
  - **A rolling check** looks at 4 more kept objects per frame though nothing changed: whether each is listed where it is.
    Its record is written again, since the card can't be read back cheaply. If one is wrong, everything is made anew
    from the kept world, which is the one case that goes over all of it; it is counted in `RunReport::missed` and logged.
    After a second time every frame makes everything anew until the world changes, as for the picture (below).
  - `FrameStats` has the kept objects drawn (`kept`), the regions looked into (`regions`) and the records written
    (`kept_written`: 0 at rest, without the rolling check's 4). `examples/kept_timing.rs` times it.
  - Changed records that don't lie side by side go to the card in one buffer and are put in their places there, if there
    are more than 8 runs of them (`kept_writes`): every write makes a buffer of its own in the graphics layer.
- **Far things** (`simpler.rs`, `far.rs`): beyond a distance, a picture costs its pixels and not the objects in view. All
  distances go by pixels, never by metres, so a player of any size gets the same. `RenderSettings::simplify` turns it off.
  - **Simpler models:** balls and capsules have versions with 16 and 8 sides, and a mesh blob up to four with its corners
    moved to a grid of 64 to 8 steps. A kept object is drawn with the simplest one that lies less than half a pixel from
    the real surface; the largest thing of its mesh in its region decides for all of them. An avatar has no such version.
  - **Stand-ins:** a cell of 16 m or more with at least 8 parts of objects is drawn as one model of all that lies in it once
    a 64th of its width covers less than 3 pixels: for a 16 m cell in a headset, from about 110 m on [I]. It gives way again
    over 3.6 pixels, so nobody can stand where it changes back and forth.
  - **How one is made:** every corner is moved to the nearest point of the cell's grid, triangles that lose their area go,
    and equal ones become one, with the average of their colours. So a small thing becomes a whole step wide or vanishes, by
    where it lies, and what a heap covers stays about the same. At most 8,192 triangles: a fuller cell, from about 1,200
    boxes in 16 m on [I], takes a coarser grid. Its stand-in then takes over twice as far away or further (with 10,000
    things in 16 m, 8 times), and until then its things are drawn one by one: the one case where far things still cost
    each. A 16 m cell's is made of its things, a larger one's of the stand-ins of the at most 8 cells within it.
  - **Never missing, doubled or in its old place:** a stand-in holds only what has been as it is for 2 s. When one of those
    changes, its cell's stand-in and those of all cells around it are gone in that same picture, and what they held is
    drawn from its parts again. A thing that keeps changing is drawn on its own, and doesn't have its cell made anew: each
    time it changes soon after it was at rest, it has to be so for twice as long, at most 64 s.
  - **What it costs to make:** at most 500 things come to rest and 300 are gathered in a frame; the rest is done on a thread
    of its own. Over 128 MB of stand-ins, those not drawn for 10 s go.
  - Pictures and cards are in a stand-in with their average colour, which the app keeps without the image; one mostly
    see-through isn't in it, so lettering on a clear ground vanishes that far away. The shadow has the things themselves.
  - Display only: two machines may show different versions of the same world.
- **What comes and goes with its place** (regions; `RenderSettings::fades`, on by itself from the first picture of a world
  that this machine has only a part of): when a part of the world is loaded or dropped, its things fade in or out over
  0.3 s. What is made, removed or thrown in beside the player does so at once, and never waits.
  - **Which those are** is told, never guessed: `FrameView::places` names the objects that came or went so in the last
    quarter of a second (replica.md 7), with all that `Edge` needs below. One that isn't named appears or vanishes as ever, so a mistake costs a fade and hides nothing.
  - **They thin out pixel by pixel** (`left_out`, scene.wgsl), so nothing has to be sorted. The pattern lies on the thing
    itself, with a grain that goes by its distance in steps of two: it turns and moves with the thing, and both eyes see
    the same holes. Where a player's shader moves the surface, it stays on the unmoved mesh. A see-through thing gets
    fainter as a whole. Shadows, pictures and cards fade with their thing.
  - **What it costs:** an object's record says when its fade began, and is written then and at its end, at most 500 ends in
    a picture. Fading things have pipelines of their own, made beside the frames once fades are on and after all others,
    since leaving out pixels would keep the card from skipping hidden ones. Until they are there, things are drawn as ever
    and vanish at once. All else is drawn by the same shaders as without fades.
  - **One whose mesh file isn't here** begins once it is, after a second at the latest. Within 16 m of the player it
    doesn't wait: what is solid there, a floor say, has to be seen, if only as a box. One that comes back while it goes
    goes on from there.
  - **A new renderer** (as VR starts, or after the card was reset) shows at once what is there, whatever it came with.
  - **In portions** (`pe_replica::arriving`; replica.md 7): a step lets 500 drawn parts into the view or 200 out of
    it, or a share of each. What comes goes first, and of either the nearest. A thing's parts go together. What is
    within 16 m of the player, moves, is touched or is deleted doesn't wait.
  - **Another player** fades as their things do (avatars.rs; 8.5): in by their pose as it is, out as they last stood. The
    own fox never fades. Until the pipelines are there, its shadow is whole and then gone.
  - Not yet: far things' models, which give way to their things as one of them leaves.
- **Lights and sounds go out towards the edge of the world that is there** (regions; edge.rs, `Edge`; no edge by default, and
  then nothing changes). A thing is there while it lies in the player's cell of its size or in one of the next n to it on
  every side; n is the world's setting, 2 or 4. So its light or sound is out n cells' widths from the player and full up to
  n - 1, by the largest of the three axes: nothing closer than n is ever dropped, wherever the cells' borders lie.
  - **Which cell** is told, never worked out from where a lamp is: what rides on a ship lies in the ship's cell. A light or
    sound that isn't named keeps its full strength. A sun, which is an object of its own with a directional light and no
    body, lies in the largest cell there is and is never out. One on something solid goes by that thing's size, as a lamp.
    Once it is out, the scene has the light of a world without a sun (`Environment`), at once: known, and rare.
  - **One whose place comes late,** or that a jump brings into view, comes up over the 0.3 s in which its thing fades in.
  - **A capture** (`view_capture`) shows lights at full strength: it is of the world and not of what a player sees.
- **Faces** (`faces.rs`): a picture, or the card a file is drawn as, on an object's +Z side.
  - It is a thing in the world, unlike an overlay: lit, fogged and depth-tested with the object, 0.5 mm off its surface.
    A part under half opaque is cut out, not blended. A picture shows from its front, and from behind too (mirrored) if
    the world says so; a card is on the front and the back.
  - Images come from a `FaceSource` the app gives the renderer (pe-app `picture`), asked each frame and never blocking. A
    file still arriving shows its progress; one that isn't a picture this build reads says so.
  - A picture whose file isn't all here has a notice in its place until it is whole on the graphics card, and a card keeps its
    last look until the next one is there.
  - A face casts no shadow of its own: the object it is on does.
- **Images** (`images.rs`): one store holds the images of all faces on the card, each once, by what it shows.
  - An image has all its smaller levels, averaged in linear light. At most 4 MB are uploaded a frame, what looks largest
    first and of each image the smallest level first. It is used once it is whole, and freed ~10 s after it was last drawn,
    like a mesh.
  - Only what is in view, or within 16 m, is asked for. Pictures farther off are a colour (`far.rs`). An image that is there
    as it should be is asked for every 16th frame, so at rest a face costs one lookup a frame.
  - **Together they take at most 1 GB** on a card with memory of its own, else 256 MB [I]. When that is full, the image with
    the most pixels for how large it looks is halved, down to 64 pixels a side: nothing disappears. So many images that they
    don't fit even at that size go past the limit. At most 16 are halved a frame; a new image that needs more room waits.
    How large one looks goes by its distance and not by where the player looks, so turning round changes no size. The limit
    is each renderer's own: a window beside the headset has a store too.
  - Halving copies the smaller levels on the card. With room again, or once an image looks much larger than others, it is
    read from its file again at twice the size, one at a time. The app keeps no second copy: it lets an image go 1 s after
    the renderer has it.

- **Display meshes** (crate `pe-mesh`): the drawn mesh of an object, which physics never reads.
  - **The file**, little-endian: the magic `PED1`, `u32` flags, a `u32` vertex count, a `u32` triangle count, then each
    list whole: positions (`f32 x3`, metres), normals (`f32 x3`, unit), and if their flag is set, texture coordinates
    (bit 0, `f32 x2`, `v` down), tangents (bit 2, `f32 x4`: MikkTSpace's, the sign last, `cross(normal, tangent) * sign` pointing up the picture) and vertex
    colours (bit 3, `u8 x4`, linear, multiplied into the material's colour); then the triangles (`u32 x3`, front
    counter-clockwise). Exactly as long as the counts say, at most 16 MiB, every number finite, no coordinate past
    1,000 km. Bit 1 is kept for a second set of texture coordinates. A file with a flag this build doesn't know is
    refused, and its object draws the stand-in.
  - **What goes by what:** pointing at something to edit goes by what is seen (`ViewObject::seen_radius`), and touching,
    grabbing and finding a player's body go by what is solid (`ViewObject::shape`).
  - **Hidden players:** a material says who made its object (`Material::by`). Where the maps are drawn, a player who hides
    that maker sees none of them, on any object that uses the material; its colours stay.
  - **A player's own values** of a material are found under the material's object, so they show on everything that uses it.
    Those of a player's shader's inputs too (6.3), its numbers: an image can't be a player's own yet.
    The kept picture knows which objects use which material, so such a change costs those objects and no others.
  - **Texture coordinates, tangents and colours** are drawn by materials (6.2). A mesh without coordinates shows a
    material's values alone.
  - **Loading never holds a frame up:** a frame reads and uploads at most 128 KiB of mesh files itself, so a small mesh is
    there at once. The rest load on a thread of the renderer's own, and their objects are stand-ins until then
    (`Renderer::meshes_loading`).
  - **A stand-in is never a wall before the eyes:** one for a mesh that isn't here yet is drawn only if every eye is at
    least 1.5 times its bounding sphere's radius from its middle; else neither eye sees it, and it casts no shadow. A
    building's box would else fill the street beside it. A small thing's shows from a step away.
- **Batching:** one instanced draw per (mesh, pipeline). Instances are rewritten each frame from the display layer's
  drawn poses: 500 balls is 500 × 80 bytes, trivial to upload.
- **Shadows:** one shadow map for the key light (2048², 3×3 PCF), as in the video renderer. Contact matters in VR
  (balls on a floor), and it costs one depth pass [I: under 0.5 ms for 500 instanced spheres, to be measured].
- **Anti-aliasing:** 4× MSAA on the desktop. In VR, 4× MSAA if the per-period budget allows, else 2× or none, chosen
  by the render scale controller (section 10; not yet: it's 4 everywhere).
- **Colour:** linear lighting into an sRGB target, with a filmic tone map (Narkowicz's ACES fit). A target whose format
  isn't sRGB gets the transfer in the shader (review L1). No HDR display output in M1.
- **Scale and mirroring:** a mesh or built-in shape draws at its object's signed scale, as physics collides with a mesh;
  a scale with an odd number of negative axes mirrors it, so it draws from a copy with its triangles' winding reversed,
  keeping its outside out. What a material draws on it is mirrored with it, and a flat shape's front is where its own Z
  axis points. A stand-in takes the scale once (the view's `radius` already holds it) and without its sign.
- **Sky and fog:** the environment's `sky` is the clear colour and the fog's. Fog is exponential squared in each
  fragment's distance from the eye (`fog_density` per metre), toward the sky, so distant ground ends in the sky
  rather than at an edge; overlays are never fogged. One lighting core (`lit.wgsl`: the globals, the key shadow,
  the BRDF, the tone map, the encode and the fog) starts every lit pipeline's source, so built-in shapes, meshes and
  skinned bodies are lit and fogged alike. The home (pe-app `look`) is a misty off-white (linear 0.80, 0.83, 0.86)
  with 0.0139/m: half a surface's colour is left at ~60 m, none past ~150 m, inside VR's 2 km far plane [I, tuned
  on captures; the user judges].
  A world may have a look of its own (`present::WorldLook`, given with its start; pe-app `look::of` its genesis record's
  preset, so every member sees the same): its environment and its reveal's length. Only The Mercaz has one: a dusky
  violet sky and haze (linear 0.088, 0.068, 0.106 at 0.0045/m, half gone at ~185 m), a low moon as the key light, and a
  6 s reveal. It is entered from the home's white, which darkens to its own sky as the veil lifts [I, from its VRChat
  version; the user judges].
- **The white void (entry):** the environment's `veil`, 0 to 1, thickens the fog toward a density whose reach is
  0.5 m (at 1 the world is white but for the player's own hands), evenly in the density's logarithm. The presenter
  lifts it from 1 to 0 over the reveal (pe-app: 4 s), from the first frame drawn of each world, by this machine's
  display clock: held white for the first quarter, then an exponential ease-out with a time constant of a quarter of
  the reveal, ending after three time constants and rescaled to end at exactly 0 (for 4 s: a 1 s hold, tau 1 s;
  VRChat's hold and time constant, the user's choice, kept within the 4 s). It is display only: nothing simulated
  reads it, and no machine sets it for another.
- **The fog closing in (Enter):** before this machine changes to another domain it is connected to, the same fog closes
  in over about 1.5 s of display time (`fog::CLOSE_SECS`, eased at both ends) and goes past the void: a veil of 2 is
  12 per metre (`SHUT_DENSITY`), which leaves under 1 % of a surface 0.2 m away, where the void leaves 85 %. The app
  asks for it (`fog::Fog::close`) and changes domains only once a frame was drawn with it shut, or once none has been
  drawn for 0.5 s, when nobody sees the change. It stays shut until the new world's first view, whose reveal then
  starts from it: the fog thins to the void's over the reveal's hold, and the rest is the reveal as it always is.
  Called off, it recedes the way it came. World sound follows it as it follows the reveal.
- **Markers for the user:** an outline pass (for `view_capture`'s highlight, and for the correction cue, D3): the back
  faces of a shell pushed out along the normals by a width that grows with distance, alpha-blended, no stencil.
  Box faces have flat normals, so a box's outline can crack at its edges and corners [I]; smoothed shell normals fix
  it if the headset test shows it.

### 6.1 Edited shaders in a running development build

The user, 2026-12-22, approved this for our own test builds. `cargo run -p pe-app --features shader-reload --
--watch-shaders` starts the game and watches the five shader files in crates/pe-render/src (reload.rs). A saved change
shows within about a second [I].

- **Never in a released build:** the code is behind the feature `shader-reload`, which scripts/feature_policy.txt
  forbids in every shipped crate. With the feature, it is still off without the flag.
- **Only the picture changes.** Nothing here reaches the simulation, so other players notice nothing.
- **From save to screen:** a thread reads the files ten times a second and takes a change once it has read the same
  text twice. It checks every variant of the text (naga). Each renderer then makes the new pipelines on a thread of
  its own, so no frame waits for them, and swaps them in between two frames. Only what an edited file is part of is
  made again.
- **A mistake leaves the shaders that were drawing.** A warning, in the headset too, says the file, the line and what is
  wrong until the file is right; the console also shows the line itself. What only the graphics driver finds is caught the
  same way.
- **What needs a rebuild:** anything Rust shares with a shader. A binding whose type or layout changed, or a new one,
  is refused by name. A number written in both (`GRID_SLICES`) can't be told from any other, so changing one side
  alone draws wrongly.
- **What can't be caught:** a shader that never ends. The driver then resets the graphics card.
- **shaders.rs holds everything made from the shader files,** apart from the buffers and textures, and its `caught`
  turns wgpu's errors into a message. Custom shaders will need both.

### 6.2 Materials beyond plain colours

An object's `Material` and `Standard` (world-model.md 3.2b) as they are drawn (`materials.rs`, `mapped.wgsl`). Display only.

- **A plain material costs nothing new.** Solid, one-sided and lit, without images, it is drawn as before, by the same
  shader and from the same 112 bytes. Only the others use a second shader and a second vertex buffer (texture
  coordinates, tangents and colours, 28 bytes a vertex).
- **Drawn together** is what has the same mesh and the same *look*: images, blending, sides, sampling and maker. The
  numbers of a material (tile, offset, strengths, cutoff, unlit) are a row of 32 bytes in one table, so a script that
  changes them regroups nothing. A row or a look that nothing has any more is forgotten, a few looked at in each frame.
- **What rests costs what is seen of it.** Each see-through thing in view is looked up and sorted in every picture, which
  takes about 0.4 µs of processor time, or 7 µs for one that is a draw of its own, with another image than its neighbours
  in the order [both eyes on a fast desktop PC, `materials_timing`]. A far cell with a thing with holes in it is drawn thing
  by thing.
- **The images** come from the one store (above). Colour and glow are read as sRGB, the rest as plain numbers: roughness
  from green, metalness from blue, occlusion from red, as glTF packs them. The alpha counts in the colour of a cut-out or
  see-through surface alone: in a solid one, and in a glow, a file's colours show whatever its alpha. Until an image is
  there, or for a player who hides the material's maker, the values are drawn alone. **They say nothing of what is wrong:**
  a picture whose file can't be read is its material's colour, without a notice.
- **Another image in a material:** the one it had stays until the new one or its preview is here, two seconds at most.
- **A script can't flood the reader:** an image is read once it has been asked for 0.1 s without a gap. One that was read
  before waits twice as long each time, up to 10 s. Once it was left alone for twice its wait it starts anew, so a
  slideshow never slows down. Those are read one at a time, take at most half of the reader's time and 64 million pixels a
  second together, so an image that is new isn't held up by them [pe-app, picture.rs]. One that waits for its larger size
  stays as it is meanwhile, and others get theirs before it.
- **Normal maps:** green up, as in glTF, unless the material says down. Their axes are the mesh's tangents, or without them
  worked out per pixel from how the picture lies on the surface. A smaller level keeps in its alpha how much the
  directions under it differed, and the surface is rougher by that, so a distant shiny thing doesn't sparkle.
- **Occlusion** dims the ambient light alone.
- **The built-in shapes have coordinates:** a box shows the picture whole on each side, upright on the four round it, its
  upper edge at -Z on the top and at +Z on the bottom. A ball or capsule shows it once round and once along, its middle
  toward +Z.
- **Unlit** shows the colour as it is, past the tone map. Fog still covers it.
- **Cut-out:** the edge covers as many of a pixel's samples as it takes, or without MSAA is a sharp one at the cutoff.
  Smaller levels count for a little more alpha, or leaves would thin out far away. The shadow has the holes.
- **See-through:** drawn after everything solid, without writing depth, far to near by the middle of each thing from between
  the eyes, those equally far by id. Its colour is weighted by its alpha and its shine isn't, so clear glass shines. With
  both sides, the back is drawn first. It casts no shadow. **Limits:** large panes and panes that cross can be in the
  wrong order, and each run of different ones is a draw of its own. Several cameras in one picture share one order, from
  the middle between them: right for two eyes, wrong for views from different places, which need a picture each.
- **Far away** a stand-in (above) has the average of each image, of a mesh's own colours, and an unlit colour as a glow.
  Things with holes and see-through things are never in one: they are drawn on their own at any distance.
- **The first one costs no frame:** the pipelines are made on a thread when the first such surface comes into a picture.
  Until then its colours are drawn by the plain ones.

### 6.3 Players' own shaders (M3, in work)

A `Material` can name a shader that a player wrote. `pe-shader` reads, checks and changes its text; `custom.rs` and
`custom.wgsl` draw it. Display only: a shader decides nothing in the simulation, and machines may draw it differently.

**The text (`pe-shader`)** is WGSL with `fn surface(p: Pixel) -> Surface`, and if the author likes `fn moved` (where a
corner goes) and `fn light` (its own answer to one light). A `struct Inputs` with its `const DEFAULTS` says which inputs
it has, and images are plain `var name: texture_2d<f32>;`. What it can use besides is `helpers.wgsl`, version 1. That
file never changes once a build has shipped with it.

- **Refused, with the line and what to do instead:** entry points, buffers, storage images, `discard`, a `@group` or
  `@binding` of the author's, names that start with `pe_`, a plain image read or derivative in a loop, in `moved` or in
  `light`, and whatever is past a limit below.
- **Images are flat ones.** For the other kinds a shader language has (layers, cubes, solid), no file holds one yet. The
  helpers `in_tile` and `in_panorama` find a place in a flat image of tiles, or in one of all that is around.
- **What comes out** is written by naga, not by the author. What the renderer calls is `u_surface` and its kin; everything
  else of the author's gets a number in its name (`u_f3_wave`), so nothing they name can take the place of one of those.
  Functions that nothing calls are left out.
- **Loops pay for their turns.** Each pixel, and each corner, has a budget, and a turn costs what is in it: 1 for
  adding, 30 for dividing whole numbers, 300 for an image read, since an author can make every read one that no cache
  holds. When it is spent, each loop ends at its next turn and the rest runs through once. Nothing returns early, since
  cards work out pixels in groups of four. The price of `light` is paid for every lamp; the lamps left after that are
  answered in the usual way.

| Limit | Now [I, to be measured] |
|---|---|
| Text | 256 KiB |
| Price of running it through once | 20,000 |
| Budget of a pixel | 100,000; 10,000 a layer where something shows behind it (see-through or cut-out) |
| Budget of a corner, and price of `moved` | 5,000 |
| Price of `light` for one lamp | 5,000 |
| Images | 48, or as many as the graphics card reads at once |
| What a pixel remembers at once: inputs, variables, values still to be used, those of the functions called | 4 KiB |
| Constants | 16 KiB together |
| Finished text | 1 MiB |
| Nesting of expressions, and of blocks | 64 |
| Depth of calls | 16 |
| Numbers in one input | 64 |

**The drawing (`custom.rs`, `custom.wgsl`):**

- **The shader takes the place of the six images.** Lights, fog, both eyes, see-through order, holes and their shadows are
  the same code as for other materials.
- **Only the nearest solid surface of a pixel is worked out,** however many lie behind it and in whatever order they are
  drawn. All solid surfaces with a player's shader come after the other solid things, in two goes: first their depth,
  then those that nothing is nearer than. Both goes have the same depth to the last bit (`@invariant`). So a corner is
  worked out twice for each eye. See-through and cut-out surfaces don't have this, which is why a layer has less to spend.
  Pictures and cards come after them, so that one lying flat on such a wall is seen.
  - **In the very same place** each of several is worked out, so a stack of plates there costs what all of them do. What
    makes pictures slow is turned off (below), also when many shaders share the blame (tested with 40 plates and ten).
- **Its inputs** are a run of 32-bit words in one table, a run for each different set of values. Changing one regroups
  nothing. A thing whose number of words or images isn't the shader's shows its plain values. The table takes 64 MB at
  most [I]; whatever finds no room there has zeros for its inputs until there is some. When it is full, all runs are laid
  out anew in one picture, which writes every row again: a cost of what rests, but seldom, and nothing at ordinary sizes.
- **Another image for one of its inputs:** the one it had stays until the new one is here, as with other materials (6.2).
- **What it returns is cleaned:** a number that isn't finite is 0, colours and glow are at most 100, the rest is within its
  range, and a normal of no length is the surface's own. So one bad pixel doesn't spread.
- **`moved` moves a corner by at most 10 cm,** and the shadow with it. The thing counts as that much larger when what is in
  view is picked.
- **The time** it sees is the drawn time in seconds, from 0 again every hour.
- **A lamp that doesn't reach a pixel** isn't given to `light` there. The key light always is.
- **The plain values show,** with both sides and without light if the material says so, until its pipelines are made,
  on a thread and only those that a picture needs; where it doesn't compile; and for a player who hides who made the
  material. It is tried once, and the source is told why it failed.
- **wgpu's own checks stay on** for this text: reads past the end of a list, and loops.
- **Far away** a stand-in has the plain values. A thing without any is drawn on its own at any distance.
- **One that makes pictures slow is turned off (`watch.rs`),** for this run of the game, and its things have their plain
  values. What a shader costs shows only in the picture: how close a thing is, how many lie on each other, how many lamps and
  shadows there are. So when 15 pictures in a row take the graphics card longer than one and a half of the display's
  periods (25 ms in a window) [I], no player's shader is drawn for a moment. Then they come back one by one, a dozen pictures
  each, and when a picture is too long again, the one that costs the most of it goes for good. If pictures are as slow
  without any, none is to blame, and the next search comes 3,000 pictures later at the earliest. Captures don't count.
  - **It needs the card's own clock** (`TIMESTAMP_QUERY`). On a card without one the trial (below) turns every shader down.
  - **It can't stop one picture that takes seconds.** That is what the trial is for, and what follows a reset.
  - **While one is being tried** (below) no picture counts: the card has other work then too.
- **When the graphics card resets (4.1), those in the last four pictures aren't drawn again** in this run, nor one that was
  being compiled: any of them may have done it. Captures count. After a driver update that is unjust to them, until the next start. If one
  was being tried just then, or its trial went wrong in the last 5 s [I], it takes the blame alone, and
  gets one more trial in a later run, as one that took too long. A trial's end excuses the others once, and only if it lost
  the card itself or gave no answer. Their 20 s (below) begin anew. A new commit gives one another chance at once.
- **A player can turn them all off** in the menu, under Configuration > Display, from the next picture on (setting
  `shaders.players`; the row is there in a run that can draw them). Then none is asked for, read or tried either. Hiding a
  player hides theirs, with their pictures and sounds, and they aren't asked for, tried or compiled either.
- **What nobody looks at costs nothing:** only shaders in the picture are asked for, and one that no look has any more is
  forgotten.

**Each shader is tried apart before the game draws with it** (`trial.rs`; pe-app's `shader_trial.rs`). The game starts itself
once more, without a window or a world, and that process draws the shader's defaults on the same card: solid, with holes and
see-through, 16, 64 and 256 pixels wide, and once for both eyes. The driver's compiler and the card meet the shader there
first, and what breaks is that process.

- **Turned down is** what would take longer than 500 ms for a headset picture full of it [I], what the driver fails on, and
  what isn't done 20 s after the trial has the card [I]. What goes wrong before that isn't put down to the shader.
- **Turning them all off, closing the game or changing to another card ends a trial.** It counts as if it hadn't begun. One that wasn't done, that lost the card or gave no answer, or during whose trial the
  game ended, gets one more in a later run.
- **The game's own pictures wait** while the card is at one of the trial's. So a step that would take longer than 50 ms isn't
  drawn [I], and between two pictures the trial pauses for about one of the game's. Of the first and smallest nothing is
  known beforehand: when two in a row take longer than 200 ms [I], the trial ends there.
- **It has limits on memory, processors and time, but no walls:** a graphics driver can't be reached from inside the sandbox.
  Its text has been through `pe-shader-read` and the game's checks, and the same driver would compile it in the game next.
- **Once for each card, driver and version of the game,** whose text is around the player's. On Windows the window (DX12) and
  the headset (Vulkan) count as two cards. How it went is kept in `shaders.txt` (below), for the last four.
- **One after the other.** After three of a player's failed, no more of theirs is tried until the next start [I]. That goes
  by who made the material.
- **It has seen one case only:** the defaults, four lamps, one layer. The rest is for the budget and for `watch.rs`.

**Not measured yet:** how long the game's own pictures take during a trial, and whether a reset of the card in that
process holds them up. How long the renderer's own compiling takes has no limit: its thread holds the lock under which
pipelines are made, so meanwhile a new kind of picture (the headset's, as it starts) and quitting wait for it. The
driver has seen the text by then, and keeps what it made of it.

**So the game draws no player's shader yet,** unless it is started with `PE_PLAYER_SHADERS=1`, and then those that were
committed on that machine, or with `PE_PLAYER_SHADERS=all`, and then everyone's (`crates/pe-app/src/player_shaders.rs`), for
trying them out. Committing, saving and sending them works everywhere (world-model.md 7.9c, api.md 7), and who doesn't draw
one sees the material's plain values.

- **The text is read by `pe-shader-read`** beside the game, in the sandbox, one at a time, with 512 MiB and 10 s. Its list of
  inputs has to be the one the shader was committed with, and the authors' helpers this game's version.
- **`shaders.txt`** beside the settings says which shaders were committed on this machine and how each did on each card. The
  thread that has them tried writes it, never the one that draws. A second game on the same computer only reads it. A line
  is written before a shader's trial, another before the renderer gets it, and one once the renderer has had it for 20 s, or
  refused it, or the game closes. If the game ended after the second without a third, the shader isn't tried again until it
  is committed anew: it may be what ended the game. Nor is one whose trial failed.

## 7. Time: interpolation, the drawn time (X8) and rates

- **Frame views arrive at the simulation rate,** a fixed tick set per world within a supported range (60 Hz by
  default) and never tied to the display [R]. Each carries its `sim_time` (a
  `HostTime`). The display runs at its own rate. **D8:** the same code serves any display rate against any simulation
  rate, and interpolation is never counted as a correction.
- **The drawn time `t_draw`** for a display frame is a setting [X8, with @xr-eng]:
  - **VR's rule follows the simulate-ahead switch** (the user, 2026-12-09: "lets make it optional and turn it off
    for now, i want to see if the delay is a problem for gameplay"; 2026-12-21: "also enable the vr sim-ahead by
    defsult"; @ticket:primordial-engine/vr-simulate-ahead-shown-present-becomes-an-optio; app.md 3.3): Shown while it
    is on, Present at two simulation frames while it is off, **on by default** (off by default 2026-12-09 to 12-21).
    The VR sink reads the switch each drawn frame and sets the display layer's rule (`DisplayLayer::set_drawn_time`);
    `--drawn-time` fixes the rule instead.
  - **Shown (VR's default from 2026-11-19 to 2026-12-09 and again from 2026-12-21: simulate-ahead on)** [R user "B";
    @item:primordial-engine/vr-run-the-local-simulation-at-the-moment-the-he; app.md 3.3]: `t_draw` is the runtime's
    predicted display time less the session's delay (0 by default), the moment the head and hands are drawn at. pe-app
    runs the local simulation that far ahead, plus a period and the publication's margin, so `t_draw` lies between two
    frame views and every object is interpolated as under (b): nothing is guessed, and a ball let go leaves the drawn
    hand where it is. Past the newest view (a display frame whose lead exceeds the simulation's 95th percentile),
    each object is moved from it by its velocity for at most `l_max` (2 simulation frames), never held, and
    `drawn_past_newest` counts the frame. It replaces Present for VR; Present stays a setting (`--drawn-time
    present:<ms>`), and the VR sink then records no lead, so the simulation stays at the present.
  - **Present (VR's default until 2026-11-19)** [R user 2026-11-17 13:50Z, to @fable-reviewer; coordinator]: `t_draw` is the host clock's `now` when the display frame is built, not the runtime's predicted
    display time. Each object is moved from the newest frame view by its velocity over the view's age only (`now −
    sim_time`, about 0-25 ms), capped at `L_max` = 2 simulation frames plus one display period in case a view is
    late. It is never extrapolated by the headset's lead.
    - **Why the display period is in the cap** [R coordinator, after @diverge-eng]: D2
      resolves the previous view at the new display frame's `t_draw` (review M3). By then that view can be one
      simulation period, the publish delay and one display period old: 29.2 ms at a 75 Hz simulation and a 72 Hz
      display, past a 2-frame cap of 26.7 ms. The old prediction would be clamped and the new one not, and steady
      motion would show a false change of prediction (0.93 mm at 75/72 [V, D8 test]; about 1.1 cm at 1.5 m/s at
      120/72). The cap still guards a stalled view: nothing is extrapolated much past the newest one.
    - **The display period** is measured by the layer from its own frames, so a first frame or a long hitch can't
      inflate it: the median of its last 15 display-frame intervals, clamped to 4-25 ms (240-40 Hz) [I]. Until the
      first interval it is the clamp's top, 25 ms. At a 60 Hz simulation on a 90 Hz headset the cap is about 44 ms.
    - **In code** (`DrawnTime::Present { l_max }`): pe-render resolves it as (a) does. The contract is the caller's:
      pe-app's VR sink passes the host's `now` as `LocalPresentation.display_time`, never a prediction, and the
      blends, cues and effects run on that clock too. The eye cameras and `hands` keep OpenXR's predicted time. A
      desktop window passes now plus one refresh, so on the desktop Present is (a). `L_max` comes from the world's
      simulation rate (33 ms at 60 Hz) plus the measured display period.
    - **The user's ruling, verbatim:** "i think you should just ignore all delays between the pc and headset, and
      assume any latency there is just the responsibility of the individual vr user to manage with their particular
      vr setup". So balls are drawn at the engine's present, the same moment as the user's hands are simulated
      (@fable-reviewer's reading).
    - **Head and hands are unchanged:** they still use OpenXR's predicted display time, late-latched (section 5).
    - **Why not "(a) with `L_max` = 0":** that draws every object at the newest view's pose. D2 then compares two
      histories whose newest poses differ by `v × dt` at every arrival, so plain motion becomes a change of
      prediction on every tick: 8.3 cm at 5 m/s and 60 Hz, a cue at 6 m/s, and blending would leave a ball about
      `v × T_blend / 2` behind (25 cm at 5 m/s). It also fails the D8 test below. Present extrapolates both histories
      to the same `now` by their velocities, so steady motion gives the same pose from either, and D2 sees only real
      misses, about a third the size of those at the 38-63 ms lead [I, by span].
  - **(a) Extrapolate (the desktop's default):** `t_draw = display_time`. Each object is moved from the newest frame
    view by its velocity (S5 carries linear and angular velocity, section 12). The extrapolation span is capped at
    `L_max`, the measured display lead plus one simulation frame. This is design.md 18.3's rule and xr.md 7.2's
    proposal; in VR, Present replaces it.
  - **(b) Interpolate late (an override for tests):** `t_draw = display_time − D_render`, between the two frame views
    around it. Nothing is drawn from a guess, but the world (not the head or the own hands) is that much late.
  - **The rule and its numbers are a setting either way,** so a test or a headset comparison can pick any of the three.
- **What each costs, at the lead measured on Virtual Desktop** (38-63 ms p50-p95 [V M0]). Present doesn't pay
  either cost for the lead: the world is drawn as of the engine's present, and the lead is the VR user's to manage.
  - (a) draws a ball at 5 m/s up to 30 cm from where the next frame view puts it, when it hits something meanwhile.
    The display layer blends that miss exactly as a correction (D2), uncued unless a deep rollback caused it
    (D3): the player sees a jump the same way whatever caused it
    [R coordinator, on review M2]. `extrapolation_error` reports them apart as well.
  - (b) shows every object 40-60 ms or more after its simulated time.
  - Neither makes a pushed ball react sooner: the simulation hasn't seen the push yet.
- **Counted under every rule** (for pe-xr's counters too): `t_draw − display_time`, the extrapolation span, the age
  of the frame view drawn, and `extrapolation_error` under (a) and Present. Under Present in VR the display time
  passed in is now, so pe-app measures the lead itself: OpenXR's predicted display time minus now, per frame.
- **Desktop:** the display time is the next present, estimated as now plus one refresh period; the same rule applies.
- **The test of D8:** displays at 72, 90, 120 and 165 Hz against simulations at 60 Hz, 90 Hz and one odd rate in
  the range, in a fake clock. Each
  display frame's `t_draw` must follow from its display time and the frame views by the chosen rule, and the drawn
  pose of an object in steady motion must be continuous, its step bounded by velocity × display period.

- **The local rig at the drawn time** (locomotion L4c; `crates/pe-render/src/rig.rs` [V]). In a world with player
  bodies the views' `local_rig` moves with the player's body, so a display frame takes the rig resolved at its own
  drawn time, as it does the objects (`Presenter::drawn_rig`, called before the cameras; `frame_batch` then draws the
  own hands and their joints through the same rig): between the two views around `t_draw`, or, past the newest,
  moved on for at most the rule's `l_max` by the motion of the point under the own head over the last two views,
  with the newest view's rotation. The point under the head, not the rig's origin: in a smooth turn the origin swings
  round the head while the head stays still (@design-reviewer's M2 on L4c). A change of that velocity between view
  pairs past `SNAP_DV` (8 m/s) is a correction and snaps (the user's 1a: no glide setting); it is never carried on. A
  steady motion is, however fast; with only two views yet, up to 40 m/s (`UNPROVEN_SPEED`, past a fall). Set back by
  more than 1 m from where the motion led (`CUT`), the rig is drawn where it was until the new view's time, never
  halfway. Another domain, a frame below the newest kept
  and a gap between batches start the track over. While the newest view has the local player's own body, the rig is
  then turned about the head by the local move feed's heading lead over the view's (`rig::pivot`, the shorter way
  round, up to half a turn: a VR recentre's, xr.md 3.2), so a turn shows at once and pivots on the head, and the
  lead is zero once the simulation has stepped that heading. Between two views the point under the head is
  interpolated as well and the rig rebuilt from it, so a large turn in one view keeps the head still.
  Walking keeps the simulation's lag (about a tick plus the display delay, the plan's stick-to-photon budget [I],
  measured in L6). Without bodies the views' rig is the identity and nothing turns it. The VR sink takes the rig
  this way, and so does the desktop window, with its walker's sample for the frame (section 9).

### 7.1 Per-frame drawing never feeds the simulation (design, not built)

The user's rulings of 2026-11-24, from @fable-reviewer's file 21
(`fable-reviewer/review/21-draw-systems.md` v13: sections 3, 7, 8 and 9), verbatim on
@item:primordial-engine/draw-systems-define-the-exact-restrictions-of-pe. Nothing here is built, and building
needs its own go after the friend test. Draw systems, the script side, are logic.md 7.3; the kinds of value,
world-model.md 3.7. File 21's restrictions are named DR1 to DR12 here and in logic.md, apart from this file's
open points R1 to R12 (section 15).

- **The rule, reworded (decision 11, adopted):** engine state updates on a fixed timestep, and
  anything drawn per rendered frame never feeds the simulation. A local script's per-frame code may also write its
  own player's local values, and those can enter the simulation as that player's input, sampled at a step (the user,
  2026-11-28; logic.md 7.5). The invariant: for a fixed input log, every simulation result is the same whether draw
  rules run, fail, are slow or are absent.
- **Built in:** attachment to a player's head, hand or view at an offset, evaluated at the last moment from
  tracking. UI is personal by default (`Local` objects, world-model.md 3.1).
- **DR3, pointing and touch never read script output.** Every pick, ray, hover, grab and hit is tested against an
  **interaction scene** built before draw systems run: the engine's time-resolved simulated poses at `t_draw`, plus
  the display layer's correction offsets (8, D1-D3), plus built-in attachments. Only script draw output is left out
  (@coordinator-opus, after @ballpit-viz's second read and @fable-reviewer's check). So pointing matches the picture whenever no script moves it. Two conditions hold with it:
  - the correction offsets feed only local picking and nothing else, as DR2 bans step-side reads of draw state;
  - DR3's test holds the correction state fixed (below).

  Shared hits and grabs are then judged on the fixed step, as today. So during a correction's blend, the picture
  and the simulated pose differ by the current offset, which `visible_error_max` bounds (8). Nothing marks it
  unless a rollback deeper than half a second caused it (D3), when the object carries the cue. A grab in that time
  is still judged at the simulated pose, and can be refused or land off by that offset. The desktop hand's ray
  (9, "Hit testing") reads the last drawn poses today, which are this scene while no script draws; it must move to
  the interaction scene before any script can change a drawn pose. A click on personal UI is tested against the
  same scene, which for an attached panel is where it is drawn.
- **DR4, the held-object rule is protected.** No draw rule can override the rule that a blocked held object is
  drawn where it is simulated (replica.md, the 5 cm / 3 cm rule; 8, D4). Beyond it there is **no general limit**
  on how far a picture may be from what is solid (ruled, "No limit, opt-in"): content may turn on "keep the
  picture aligned with the touchable shape" per object. A script can't change what is solid or where.
- **DR9, the camera is not an output.** No draw rule moves the viewer's head, rig or view.
- **DR11, the world's own captures stay simulated:** `view_capture` (11), object bounds and visibility lists show
  simulated values, as today.
- **The engine's own UI stays reachable.** There is no player control to clear what scripts put in a player's view
  or hand space (ruled), and any shared script may place things there (ruled). So the
  layer for the engine's own UI stays reserved: when its menu is open it is drawn above all content, and its
  invocation, focus and hit-testing take priority over script content [I]. Abuse falls to the trust system and the
  world's admins.

**Order within a display frame** (file 21, 8): the engine resolves simulated poses to `t_draw` and builds the
interaction scene; `state_at` systems run; `draw` systems run in the step systems' order (asset id, then index);
parent and late-latched spaces are resolved; the held-object rule is checked last, on the final placement, and
where it applies no later transform moves the object; then the frame is drawn. Both eyes share one result. A
script's overrides that overran, trapped or aren't built are dropped for the frame, and its objects are drawn by
the default: the simulated pose at `t_draw`, a built-in attachment still applying.

**The test of DR3** (file 21, 11): the same raw mouse input and the same correction offsets give the same desktop
hand input, whatever a draw system does to the visual, displaced arbitrarily.

**Handoffs** (file 21, 7). A handoff is an ordinary action at one simulation step; the drawing never decides it.
- **Attach or grab:** from the action's step the object is attached; the owner's machine draws it from tracking
  from the first display frame at or after that step.
- **Detach or release:** from the action's step the simulation gives the object its pose and velocity from its own
  record of the hand, and the drawing switches to the simulated pose with no blend (8, "When the player lets go").
  A jump is still possible when the hold was corrected or lost.
- **Leaving a path in time:** the object continues from the pose and velocity the simulation stored at that step;
  for a blocked solid, the solved ones.
- **Placing a personal preview into the world:** the input producer computes the pose and sends the command; the
  preview is removed in the display frame where the new object first appears.
- **Draw-local state is dropped** at every handoff, and a rollback may make a draw rule's output jump. That is
  allowed.

## 8. The display layer (divergence.md 8, D1-D8)

State: per object id, on the render thread, a **drawn pose** and a **correction offset** (position and rotation)
that decays to zero. The simulated pose comes from S5; time-resolving it (section 7) gives the **target pose**.

- **D1. Two poses.** drawn = target ∘ offset. The simulation never reads the drawn pose.
- **D2. Blending a correction.** On **every new frame view**, for every object not held (D4), the offset becomes
  `drawn_before − target_now`, both taken at **this display frame's `t_draw`** (review M3):
  - `drawn_before` is the old state resolved to `t_draw`: the previous frame views time-resolved to `t_draw` (section
    7), composed with the current offset. It is not the pose drawn at the previous display frame, which lags a moving
    object by v × one display period and would put a hitch on every moving object at every simulation tick;
  - `target_now` is the new frame views resolved to the same `t_draw`.

  So the offset is exactly the change of prediction, and the drawn pose never moves at the instant a frame view
  arrives.
  - **Each change of prediction is its own blend component,** decaying independently; the drawn pose is the target
    composed with all live components (positions summed; rotations composed oldest outermost, newest innermost, so
    a rotation added mid-blend turns nothing; review M1). A single blend restarted at every frame view would never
    settle under X8 (a): gravity alone is a miss at every tick, and its steady offset would be about 11 cm, past
    `E_cue`. D3 classifies each change of prediction, not the accumulated offset; `visible_error_max` bounds the
    accumulated one.
  - **Under X8 (b),** the new view isn't drawn yet when it arrives, so its change of prediction there is zero and a
    correction would show as one simulation period of fast motion. Instead a corrected view's pose is replaced by
    the old timeline's velocity continuation until the drawn time reaches it; there the offset becomes the
    continuation minus the real pose, and it blends and cues like any correction.

  A non-zero offset has two causes, and both blend under D3:
  - **a correction:** S5 marks the object `corrected` (its simulated pose was rewritten by a replay, repair or merge
    since the last publication). It counts in `corrections_per_min`;
  - **an extrapolation miss** under X8 (a): the object did something between frame views that its velocity didn't
    predict. It counts in `extrapolation_error`, and in `snaps_in_view` and `cueless_large_corrections` exactly like
    a correction [R coordinator, on review M2].
  - Under X8 (b) and for objects in steady motion, the offset is zero up to float error, so nothing blends.
  The blend itself:
  - the offset then decays with a monotone smoothstep over the blend time. Position decays linearly in the gap;
    rotation decays by slerp to identity. There is no overshoot;
  - a further correction mid-blend restarts from the current drawn pose, never jumping back.
- **D3. By size and by view.** With `e` the offset's size (position, or angle as a distance at the object's bounding
  radius):
  - `e < E_small` (5 cm or 10° [I]): blend over `T_blend` (100 ms);
  - `E_small` ≤ `e` ≤ `E_snap`, out of every view: blend over `T_blend`, with no cue (review L1);
  - `e > E_snap` (1 m or 90°) and out of every view: jump, with offset 0;
  - in view: blend over `T_blend`, or over `T_fast` (40 ms) above `E_snap`;
  - **the cue only for a deep rollback** (user ruling, 2026-11-26, replacing the 2026-11-13 rule that
    every in-view correction above `E_cue` carries it): an in-view correction above `E_cue` (a hand's width, 10 cm
    [R]) carries the cue only when the view's rollback (`counters.deepest_rollback` frames at the
    frame period between views) went deeper than `CUE_MIN_ROLLBACK`, 0.5 s. Any other correction just blends to its
    place, with no outline and no ghost, counted in `cues_withheld`. (At the 2026-11-26 friend test the cue showed
    1,767 times in 716 s and 7,028 times in 2,257 s, whenever the other player started, stopped, turned or touched
    anything; the deepest rollback of either run was 31-33 frames.) The cue (R6): a 250 ms fading outline on the
    object, plus a faint ghost at the pose it left, fading over the same time. `cueless_large_corrections` counts a
    deep one left uncued, and must be zero; `DisplaySettings::cue_min_rollback` zero restores the old rule, which
    test 6 checks the cue's coverage with;
  - "in view" means inside any current view frustum (either eye, the window), tested with the object's bounding
    sphere;
  - the "jump if the blend's path would pass through a solid" rule is after M1 [I, divergence.md 8].
- **D4. Never correct what the player holds.** The local player's own hands, and objects `held_by` the local member,
  get no offset, ever.
  - In VR the own hands are drawn at pe-xr's late-latched pose (`LocalPresentation.hands`), and a held object at
    that pose times the S5 grip offset (xr.md 5.6, X1). The offset is the held object's simulated pose relative to
    its hand's, both resolved to `t_draw` (under Shown the newest view runs ahead of it, and an offset read there
    would carry the hold spring's give from a later moment of a swing). "Draw where simulated" is the other setting.
  - **The break-away** (the user's ruling of 2026-11-19: a blocked held object stays held and visibly
    separates from the hand; @coordinator-opus; S5 v1.9): a held object the simulation keeps more than
    `BREAK_AWAY` (5 cm, provisional) from its place in the hand, blocked by a wall the hand went through, say, or too
    heavy to follow (world-model.md 8.1, the tight hold), is marked `HELD_AWAY` by pe-replica at publication, since
    only it knows each grab's place; it stays `HELD_LOCAL`, never corrected, and is no hold end. **Only one that also
    touches something** other than its holder's hands in the simulation (`HELD_BLOCKED`, from pe-physics's touching
    contacts; neither of the holder's hands counts, since both run the same lead; another player's hand does), or did
    within the last `BLOCKED_HOLD` publications (8, about 130 ms, provisional; so a scrape that makes and breaks
    contact doesn't flip the drawn pose by the hand's lead every frame, @shader-reviewer), is drawn where it is simulated, at its time-resolved pose with no offset and no cue, so it is never drawn through
    what blocks it. One away only because it lags (too heavy or too fast to follow, nothing touching it) stays at the
    drawn hand at its simulated offset from the simulated hand, as a held object in its place is: drawn where
    simulated, it would follow the simulated hand, which under Shown runs up to the display's lead (about 49 ms) past
    the newest tracked sample, so every quick stop threw it out along the hand's path and back (the 11-27 friend
    test's arc; @coordinator-opus after @fable-reviewer, 11-27;
    @item:primordial-engine/friend-test-11-27-feedback-held-object-arc-still). This is D4's reading, not a change to it:
    the break-away shows what stops a held object, and with nothing touching it the only cause of the gap is lag, which
    the drawn hand's offset shows honestly and steadily.
    It is drawn at the hand again once back within `BREAK_BACK` (3 cm, provisional), so a gap hovering near 5 cm
    doesn't flicker between the two (@design-reviewer's L1): a jump of the hand's lead, which the user's ruling on
    responsiveness accepts.
  - On the desktop the own hand is drawn at its current input pose (the mouse ray now, section 9): the desktop's
    late-latch, never extrapolated or corrected. A held object follows it at the grip offset.
  - **Markers** (`hands::markers`): when the frame view has no own-hand object to move (no simulation, as in pe-xr's
    smoke run, or before the session publishes the local member's hand bodies), each tracked hand is drawn as a
    4 × 6 × 12 cm block along its pose's Z with a 12 cm pointer out of the −Z face, blue for the left hand and
    orange for the right, sized in the rig frame. They carry `ObjectId::NONE`, so no highlight, label or
    `visible_list` entry lands on them, and go in `Scene::front` (8.1).
  - **A tracked hand is drawn as its joints** [R coordinator; the user: "my hands wrre
    just the same spheres that were drawn for my controllers"]. When `DisplayHand.joints` is `Some` (pe-xr's 26
    late-latched joints, xr.md 6), the hand is drawn as a sphere per joint the runtime located, at the runtime's
    radius (at least 4 mm [I]), and a capsule per bone whose two joints it located: the wrist to each metacarpal,
    then along each digit, 0.7 of the thinner joint wide [I]. Blue left, orange right, sized in the rig frame,
    `ObjectId::NONE`, in `Scene::front`. They replace the `OWN_HAND` object's own shape (`hands::draw_tracked_joints`,
    only while the own hands are late-latched) or the block and pointer (`markers`). It is display only: the
    simulation's hand body stays the 9 cm sphere, the capture still draws the hand marker (6), and a controller or the
    desktop hand (`joints: None`) draws as before. A skinned or meshed hand is out of scope. On the own fox's hand
    (VR, 8.5) neither the sphere nor the joints are drawn.
  - **When the player lets go** (a hand-off; @item:primordial-engine/letting-go-in-vr-the-ball-flies-at-once-with-no-g,
    @coordinator-opus): a hold that ends in a view marking the object `RELEASED_LOCAL`
    (pe-app marks it from its own applied `Release`, app.md 3 step 6) and not `CORRECTED` is not a correction. The
    object goes straight to its simulated pose, with no blend and no cue, so it leaves at its own speed at once (the
    user's ruling: "jumps and fast reativity than smoothness"). It counts in `hand_offs`, with
    `hand_off_gap_max` and `hand_off_gap_sum`: how far its first free pose was from where the hand would have drawn it
    then. Under Present in VR that gap is the display lead × the hand's speed (16 cm at 3.5 m/s with a 46 ms lead
    [V, tests/display_layer.rs]), the jump @item:primordial-engine/vr-run-the-local-simulation-at-the-moment-the-he
    removes; on one clock it is none.
  - **When a hold ends any other way** (undone because a race was lost, a lapsed claim, or a release a replay moved
    as it happened, `CORRECTED`), the object enters the display layer with its last drawn pose. Its offset is set
    from there and blends as a correction; a lost grab plays its short cue under D3's rule
    (D7). Nothing emits `GrabLost` in
    the app yet [V, @astra-deliberator], so a lost race is cued by size alone.
  - **When a hold starts,** the object snaps to the hand (xr.md 5.6).
  - `own_error` measures the offset applied to own hands and held objects, which must be exactly zero. It doesn't
    measure "drawn equals simulated", which late-latching breaks on purpose (xr.md 5.6, as agreed with
    @engine-architect).
- **D5. Remote hands blend** like any object.
- **D6. One-shot effects fire once.** None plays before the drawn time reaches its frame: under Shown the simulation
  runs ahead of the moment drawn (7; app.md 3.3), so a sound or a haptic pulse waits for the frame that shows it
  (@coordinator-opus). The presenter passes the gate the drawn time; under the other rules a frame view
  is never ahead of it, and nothing waits.
  - pe-render keeps the set of effect keys already played (frame, causing entry or "physics", object, kind,
    ordinal), covering `W_fg` (2 s) (divergence.md 069e147d);
  - a key seen again is not replayed;
  - **a new one-shot effect plays only if its causing entry arrived at this machine within `T_effect_lag` (1 s) of
    the effect's frame.** An effect that arises only from a merge, or from a replay with no newly arrived cause, is
    never played; its sustained state shows as state. So a remote push at 0.6 s one-way still sounds its collision
    once, and a 60 s merge plays nothing (divergence.md 8, D6);
  - a sustained effect whose key lands in S5's retracted list stops, fading over `T_blend`;
  - own effects play at once; others' wait `D_effect`, a duration (default 0 s).
  - pe-render plays visual effects (particles) itself. It hands sound and haptic plays and stops, already
    de-duplicated, to their sinks: audio to pe-app, haptics to pe-xr.
- **D7. Lost races and refusals are told** (P3, P4, P5). A grab lost to a hand in view: the slide out of the grip
  plus its cue (D4), and no words, since the winner is in view. A refusal of the local player's grabs, pushes or
  hand inputs for a reason they can't see, and an entry of theirs voided as late, are told by a notice (section
  8.1). A refused edit reaches the agent that made it, through WorldApi; in M1 the player makes no edits.
- **D8.** Section 7.
- **After a gap** (section 3): the history and every pending correction start over from the batch's first view. Under
  X8 (a) the batch's other views are history only; under (b) a `CORRECTED` one among them waits as usual. At the
  frame that took the batch, every object blends from where it was drawn to that frame's target, as a correction by
  D3's rules: cued when a view of the batch rolled back deeper than `CUE_MIN_ROLLBACK`, otherwise an uncued blend
  (@coordinator-opus's ruling, narrowed by the user's). Counted in `gaps`.
- **Known edge:** an object corrected out of view blends over `T_blend` with no cue (D3). If it comes into view while
  blending, the rest of the blend shows uncued, up to about `1.5 × e / T_blend` per second (16 cm a 90 Hz frame for
  a 1 m correction). Test 6 saw none; a cue on entering view would close it.
- **Controls that bite** (divergence.md 8): with blending switched off, `snaps_in_view` must rise; with the own hand
  blended, `own_error` must go non-zero. The tests catch both.

**What rests costs nothing.** A picture costs what changed since the last one, however many objects lie still:

- **Views share their objects** ([replica.md](replica.md) 7), so what changed is found by comparing two views.
- **The display layer** (`display.rs`) has a state only for objects that aren't at rest: changed in one of the 8 views it
  keeps, moving, blended or cued, touched just now, or the local player's own. Any other is drawn where its view has it,
  which is where every drawn-time rule puts it. `DisplayFrame::objects` lists those not at rest; `DisplayFrame::object`
  gives any.
  What comes into view and lies still never needs one, if none of those 8 views has it: a place that is loaded comes as
  thousands of such things.
- **The picture is kept** (`kept.rs`): `SceneKeeper` changes `Scene::kept`, a shared tree by id, only for objects that
  changed, weren't at rest, or have another look or place of the player's own. Hands, what they hold, players' bodies and
  anything cued go into the scene's lists, new in each picture.
- **What a ray meets or a hand touches** is looked up by place (`near.rs`): a grid for each size of object, brought up to a
  view by what changed in it. The desktop hand, the Index, the Archive, the media cards and the count of first contacts
  use it. The desktop hand looks 60 m ahead: pointed at something farther off, it stays where it was, as when pointed
  at the sky.

**A few objects are drawn anew in every picture only to compare them** with what is kept: four of the view's and four of
the kept ones, another four each time, in the released game too. One that differs is put right in that picture, counts in
`RunReport::missed` and is logged: each is a bug, and nothing else would show it. What left it wrong may have left
others, so the next picture draws every object anew. If one is found wrong again after that, every picture does until the
world changes: a large world then costs more, and the log says so. `RunReport::compared` counts the objects compared.

Tests hold each against its plain form, and count that the work is the same with 300 and 10,000 objects.

### 8.1 Notices (D7: P3, P4, P5)

A notice is one short line of plain text telling the local player that something they did did not happen. Nothing
else uses notices in M1.

**What is told** (coordinator rulings, on @fable-reviewer's and @shader-reviewer's
advice). Only the local member's own **Input-class** entries: grabs, pushes and hand inputs.
- **Edits are not told in M1.** Every edit entry is signed with the member's own key, an agent's too (api.md 4.5),
  and `StepRecord` doesn't say who produced it, so an agent's refused edit would read as the player's. The agent
  gets its refusals through WorldApi. When the inspector exists, its edit toast (docs/ux inspector.md 3.5) is driven
  by the submissions the inspector tracks itself.
- **Refused** (P3): a `StepRecord` in a frame view's `changes` whose `author` is the local member, whose `class` is
  `Input` and whose outcome is `Refused`. A re-stepped entry appears again and the newest verdict wins, so
  `notices::Notices` keeps a pending record per refused entry until the view's `final_frame` passes its frame: by
  then every member agrees on the verdict (R10, ruled: told once final; the setting `tell_at: AtOnce` exists). A cut
  at `f` covers the entries stamped below `f` (S3), so an entry stamped at `final_frame` itself waits for the next
  one (@engine-architect).
  - **After a gap** (section 3) nothing is lost at first: the slot keeps the `changes` of views that went unread for 5
    s of simulated time, as long as a notice shows (`Batch::missed`). The notices read them before the batch's first
    view, whose `final_frame` then says what is final, so each verdict is told once and as it was decided last. After
    a longer stall, or where another reader took the views between, a newer record of a pending entry may be gone:
    then everything pending goes untold (`dropped_at_gaps`), and what the kept records say is told. A reader's first
    batch, and a new world's, isn't a gap: what went before it isn't told.
  - The delay after the lost grab's slide and cue is the cut lag plus finality: about 0.3-0.6 s with today's cut lag
    and two-chain finality [I, the coordinator's estimate; to be measured in the test-6 run].
  - While finality stalls (quorum lost, play unconfirmed), the refusal waits. If its verdict reverses in a replay
    (`Applied`), it is dropped and never told.
  - **What this needs from S5** (review L1, sent to @engine-architect): a view's `changes`, together with earlier
    views', carry the final verdict of every entry stamped below its `final_frame`, including entries re-stepped inside
    `finalize`. Otherwise a grab refused on the predicted line and applied in the final order would be told as
    refused. Nothing on main fills `changes` yet; a test goes with the producer.
  - **After a repair** (@coordinator-opus's ruling): `final_frame` is the agreed cut's frame, so a
    told verdict agrees with every honest replica and is never taken back. Entries a repair can't decide arrive as
    `Outcome::Unknown { repaired_at }` before `final_frame` passes them. The player gets one line per repair, not per
    entry, and only when an entry of theirs is among them: "Resynced. Some of your last actions may not have
    happened." A refusal of such an entry still pending is never told.
  - **Resyncing:** while the views' `health` is `Repairing` for longer than `resync_after_s` (1.5 s), a status line
    "Resyncing…" shows above the other lines, until a view says `Agreed`.
  - **pe-app's status line** (`notices::StatusLine`, `Presenter::set_status`): a line pe-app keeps up while a state
    lasts, carried as `PresentedFrame::status`. The window shows it above the controls and the notices (section 9).
    A second lasting line (`set_beside`: the tower game being prepared) shows after it, joined with " · ". A
    warning (`set_warning`: something is wrong and the player could lose by not knowing) shows before it, by its name,
    and a note (`note`) shows over them all for its time.
    M1's one use is a joiner's "Joining: catching up…". pe-app's VR sink places no text panel yet: the headset shows the
    warnings alone, on a label of pe-app's (app.md 4.1a).
- **Dropped** (S2 v1.5, @coordinator-opus's ruling): an entry the replica stepped and a final cut left
  out arrives as `Outcome::Dropped { reason }` before `final_frame` passes its frame. It is told as a void, at once,
  in the void's words, and only once whether it comes as a record or as S3's `Voided`. A refusal of it already told
  is replaced; one still pending goes.
  - **Not handled in M1:** S3's `AgreeEvent::Refused` (an entry refused before ordering: a bad signature, the wrong
    line, a rate limit). A grab predicted as refused would be told with the predicted reason, and one predicted as
    applied would be undone with no words. Treating it like a void is the likely fix, a product call after M1.
- **A grab lost to a hand the player can see gets no words**: the hands' slide and cue tell it, and the winner is in
  view (docs/ux api-surface.md 6.3). "In view" here: the refusal names a member (`Held { by }`) one of whose hands is
  in the frame view, or the local member's other hand. A grab refused for a reason the player can't see is told:
  held by a member with no hand in view (an agent's hold), a lock, the claim cap, out of reach, a cooldown. The
  setting `lost_grabs` tells every lost grab.
- **Voided** (P5): S3's `AgreeEvent::Voided` with the local member as `author`, handed in by pe-app, for an entry the
  views stepped as `Input` (the local member's entries are stepped here first, so its class is known). A void is
  decided by a final cut, so it is told at once.
  - A void drops the entry's pending refusal. If that refusal was already told (the view showing `final_frame` past
    it arrived before the void), the void replaces its line, so one entry is never told twice.

**The words** (English in M1; names from pe-app's roster, `MemberKey -> String`; an unknown member reads "another
player", the local member "you"):

| Cause | Text |
|---|---|
| `Held { by }`, no hand of `by` in view | "{by} is holding it." |
| `Deleted { by, .. }` | "Your action was refused: {by's author} deleted it." |
| `Protected { owner }` | "Refused: {owner} protects it." |
| `NoPermission` | "Refused: you don't have permission for that." |
| `Cooldown { until }` | "You can grab it again in {n} s.", or "… now." if it already ended |
| `TooFast { .. }` | "Your push was refused: too fast." |
| `OutOfReach` | "Out of reach." |
| `Supports` | "You can't pick up what you're standing on." |
| `TooManyClaims { limit }` | "You can hold {limit} things at once." |
| another reason pe-render knows | "Your action was refused: {a plain phrase}." (e.g. `Unknown`: "it no longer exists"; `NotYourHand`: "that isn't your hand") |
| a reason added later | "Your action was refused." |
| `Voided { reason: Late }` | "An action of yours arrived too late and was undone." |
| `Voided { reason: BackStamped }` | "An action of yours was undone: it arrived out of order." |

- `Deleted`'s `by` is an `EntryRef` (a hash, with no author in it). Its author is looked up among the entries
  stepped in the last `W_fg` (2 s) of views; an older one reads "someone".
- `Cooldown`'s n is counted from the frame of the view that tells it, not the frame the grab was stepped at, and
  rounded up.

**How long.** A notice shows for 5 s and fades out over its last 0.5 s. Up to 3 lines show, newest at the bottom;
a fourth pushes the oldest out. The same text again while it shows refreshes it and counts up ("(×3)"). All cooldown
refusals share one line, whose seconds count down as it shows (to "now" once the cooldown ends; the newest refusal
sets the end), so a held grab button against a cooldown is one line, not a scroll.

**Where.**
- **The window:** a strip centred at the bottom, 3 % of the height above the edge, text 1/30 of the window's height
  (at least 14 px), each line white on its own 60 % black box (`notices::window_overlay`).
- **The headset** (R11, ruled: head-locked for M1; `notices::Panel`):
  - **Head-locked** (the default): 1 m ahead (× the rig's scale) and 20° below the head's forward direction, text
    3 cm tall (about 1.7°), facing the head.
  - **Lazy follow** (a mode switchable in the headset, for the user to compare at the headset test): the panel stays
    fixed in the world until the head turns more than 25° from it, then glides to the head-locked place (time
    constant 0.3 s) and stops there.
  - Drawn in both eyes at its place, so it has true stereo depth, after the scene's items and without the depth
    test, so nothing in the world hides it.
- **Never over the hands:** the own hands and what they hold (`OWN_HAND`, `HELD_LOCAL`, and the markers) go in
  `Scene::front`, drawn after the strip with the depth test. A notice never covers them; an ordinary object nearer
  than the strip is still covered by it.
- **Captures** never draw notices: an agent gets refusals from WorldApi.

**How.** `notices::Notices` holds the lines (pure CPU, tested without a GPU): `observe(&FrameView, now)`,
`agreement(&AgreeEvent, now)`, `lines(now)`. The `Presenter` holds it (`set_notices`, `agreement`): each new view
feeds it once, and each `PresentedFrame` carries `notices`, the lines to show. `notices::strip` draws them on the
CPU with the labels' font (section 11) into one image; `notices::StripCache` rebuilds it only when the lines change
(a fade's alpha rounded to 1/16). The desktop window places it with `window_overlay`, corners on whole pixels so the
text stays sharp; pe-xr with `Panel::place`. The scene renderer draws it
as `Scene::overlay`, a textured quad posed in the world: in front of the camera for the window, at the panel's place
in VR. An OpenXR quad composition layer in view space (drawn by the compositor, sharper, with no second resampling)
is the alternative for VR; that is @xr-eng's call, after the headset test.

### 8.2 Menus (friend test, S3)

`menu` (pure CPU, tested without a GPU) draws flat panels of buttons and tests rays against them; pe-app owns what
the buttons do and where the panels sit (app.md 4.1).

- **A panel** (`PanelSpec`) shows an optional title, buttons and lines. A standard panel is 480 px wide at
  0.75 mm per pixel (0.36 m at rig scale 1). The dash pages are twice their previous width at the same pixel density,
  with the My Domain floor map centred in its wider page. The home map names the pointed or selected object in a
  separate space beside the map. Labels shrink to fit their boxes and abbreviate longer text at small sizes.
  The renderer clips glyph coverage at the label box on standard panels and dash pages.
  A disabled button is dimmed and can't be pressed. `MenuPanel` rebuilds the image only when its content, tones,
  hovered button or pressed button changes.
- **Line colours** (v0.1.1, pe-app's lag readout, app.md 4.1): `MenuPanel::tones` gives each text line a `Tone`:
  `Plain` (the panel's text colour, the default and what every other panel uses), or a traffic light, `Good` green,
  `Fair` yellow, `Bad` red. They are text colours only, distinct from the inspector's purple and the agents' teal.
- **Drawing:** each panel, ray and cursor is an `Overlay`, a textured surface posed in the world. `Scene::overlays`
  holds any number, drawn in order after the scene's items and without the depth test, so a panel is never hidden
  inside a wall. The menus come first and the notices' strip (section 8.1) last, so an open menu never hides a
  notice (@ballpit-viz's L1 on S3). A ray is a thin quad from the hand to its hit,
  turned toward the eye as far as its direction allows; the cursor is a small disc facing the eye.
- **The world behind the pages is out of focus** [the user, 2026-12-22: "blur behind the menu, to make it more legible
  in a compound way"], with no panel and no tint (backdrop.rs). `Overlay::blur` says how much, 0 to 1; only the two
  pages have it. Each gets a patch as large as itself, with round corners, that fades in from its edges, so no
  rectangle shows.
  - The scene pass is then drawn in two halves. The first is the world, resolved into a picture of our own. That is
    made an eighth of the size and blurred by a Gaussian of 16 pixels. The second half draws the patches, then the
    own fox (8.5), every overlay and the front items. So nothing of the menu, the own hands or what they hold is ever
    blurred. Other players are part of the world.
  - A frame with no blurred overlay is drawn in one pass, as before, so a closed menu costs nothing. The pipelines are
    made with the others; the pictures (about 40 MB for two eyes of 2016 x 2240) are made at the first opening and
    kept.
  - It costs 0.14 ms for both eyes of 2016 x 2240 and 0.21 ms at 2688 x 2880, on an RTX 3080 Ti
    (`examples/backdrop_timing.rs`, two pages open).
  - While a page is open, the own fox is drawn over see-through things (6.2) that are nearer than its hands, as it is
    drawn after the world.
  - The blur is a fixed number of pixels: in a lower render scale it is wider to the eye, and on a sharper headset
    narrower.
  - Without MSAA there is no blur: the scene pass draws straight into the swapchain's image, which can't be read back.
    That is only the desktop's last quality steps (section 10). The lettering has its own outline.
- **Curved surfaces.** An overlay with a positive radius wraps its width as arc length around a vertical cylinder.
  Its centre tangent is the pose's XY plane and the axis runs through local (0, 0, radius). The vertex shader
  draws 64 strips per radian (rounded up, at most 256) in one draw with continuous texture coordinates.
  The armillary projects a ray onto the inward face, using the exit intersection. Horizontal position is the
  signed angle from the panel centre times the radius. Captured scroll drags keep projecting beyond the edges.
- **Flat hit testing** is in the panel's own plane: the quad lies in its pose's XY plane, facing +Z, and a ray hits only
  from the front and within the quad (`hit_quad`); `button_at` maps the hit to a button.
- **Placement helpers:** `place_in_front` (ahead of the head along its level forward, upright, facing it),
  `place_beside` (a side panel, turned toward the head), and `wrist_place` (the back of the left wrist, from the
  grip pose: 9 cm toward the wrist along its +Y, 3.5 cm out of the hand's back along its -X, facing out, its text
  toward the fingers and its top on the little finger's side, as a watch reads; until v0.2.1 it took the grip's axes
  wrongly and floated beside the little finger).
- **The `Ui` seam:** a caller's UI gets `UiInput` each drawn frame (the head or the camera in the world, the rig's
  scale, every pointer's ray with its held select and clicks since the last frame, a toggle, the left wrist's pose
  while tracked, and whether to draw rays) and returns its overlays and which pointers' presses it took. pe-app's VR
  sink fills the rays from `FrameRequest::pointers` (xr.md 5.7); the window from the mouse (pointer 2, its ray not
  drawn), with Tab as the toggle. A press the UI takes isn't also a grab (section 9). The window's keyboard goes to the
  UI only while the UI asks for it (`UiOutput::text`, a text field that has it, from the next frame on): its presses
  then come as `UiInput::typed` (the layout's characters, Backspace, Enter, Escape and Ctrl+V as paste) and the window's
  controls let go and stay idle, Tab still toggling the menu. VR has no keyboard of its own (`UiInput::keyboard` is
  false): `typed` stays empty, and pe-app's menu opens the in-game one (8.2a). Whether a press is the UI's is
  decided when it begins, on a panel or not, and kept until its release, so a held grab can sweep across a panel. Everything here runs per drawn
  frame from the frame's own poses, never from the simulation's step (the user's ruling).

### 8.2a The in-game keyboard (`pe-render::keyboard`)

@ticket:primordial-engine/in-game-keyboard-for-typing-in-the-dash-addresse. The user, 2026-12-22: "pointing, like the
keyboards in vrchat and resonite"; "style of A but with the rectangular straight edge shape and draggability of B" (A:
the menu's gold lines, nothing solid behind the keys; B: a flat board with handles).

- **When:** pe-app's menu opens it in VR while a text field has the keyboard, and closes it when the field lets go. It
  gives the same `Typed` keys as the window's keyboard, so a field knows no difference. A desktop window opens none.
- **Typing:** each hand's ray presses with its trigger, both at once, a letter at its press. Held 0.45 s, a letter offers
  its accents above the key, and letting go over one puts it in the letter's place, unless the other hand typed
  meanwhile. Backspace and the caret keys repeat while held. Shift is for one letter; pressed twice within 0.4 s it stays
  on. A press on the text moves the caret there.
- **Whose press it is:** a press that began on the board is the board's until it is let go, wherever its ray goes, so it
  presses nothing behind it. pe-app's `vr.rs` doesn't pass `UiOutput::took` on to the hands yet. That's harmless while a
  hand grasps with the squeeze and types with the trigger; on the simple controller, whose select is also its squeeze
  (xr.md 5.7), every typed letter closes the hand too.
- **Languages** (`layout::Language`): English, German, French, Spanish, Russian and Greek, whose letters the embedded
  font has. The key steps through them; the last one used is kept (`keyboard.language`).
- **Placing:** 63 cm wide, below the globe and leaned back, about 83 cm from the eyes. A handle at either side carries it
  with the ray that holds it, always level. It stays where it is let go, a walk carries it as it does the menu, and it
  opens there again, from the player's head, until the game ends.
- **Drawing:** one image for each set of letters, kept, with small ones over it for the text, the keys pointed at or held
  and the accents. While nothing changes, nothing is drawn or uploaded again. A large image takes 37 to 48 ms (release,
  2026-12-23), so a thread of its own makes them: a language's letters, capitals and symbols, when the menu opens in VR
  (`keyboard::prepare`). Until the first is there the board isn't shown; while another language's are made, the last stays.
  A press on keys whose board isn't shown yet does nothing. The accents are made one a frame.
- **Felt:** a light tick when a hand's ray comes to another key, a short pulse for a press and for the board picked up or
  let go, each once (`UiOutput::felt`). pe-xr doesn't play them yet.
- **Heard:** a quiet click for each press, by the player who types only, at the game's sound level (pe-app's `click`).
- **For others:** a faint empty rectangle where it stands (app.md 4.1c).
- **Not yet:** text fields in the world, and
  languages that need other fonts.

### 8.3 Players' bodies and heads (friend-test locomotion, L4b)

A player's body is objects with `body_of` set: its root and its drawn capsule. Another player's are ordinary objects,
drawn, corrected and hit like any other. The local player's own carry `OWN_BODY` and are never drawn, in VR or on
the desktop, nor hit by the desktop ray, since the camera is in them; `Scene::simulated` (captures) hides them too.

A head is in `FrameView::heads`, one per body. pe-render draws a sphere (0.11 m [I]) for each head that isn't `own`,
at the head's pose resolved to the drawn time by member (`drawn_time::resolve_head`): interpolated between the views
around the drawn time; where objects move on by their velocity (Extrapolate, Present, and Shown past the newest
view), the head moves by the velocity its last two views measure, over the same span, so it stays on its capsule
while the player walks. That speed is capped at 8 m/s [I], since a head can jump between views without walking there
(a correction, a room-scale step, a spawn). A head names no object (id `NONE`, as the hand markers), so no highlight or label lands on it.

### 8.4 The group-tint debug view

The user asked (2026-11-30) for a debug view that colour-codes groups of related physics objects. A group is the unit
re-solve step 4 hashes and restores: an island, awake or asleep, or a non-static body with no island (pe-physics
`live_groups`, the same grouping `group_digests` hashes). A replay's reach is made of several groups, closed over
couplings, so the tint is not the replay set. Display only, off by default; the console's
`groups on|off`, the desktop window's G and the Debug views page's "Physics groups" button switch it
(`pe_render::groups`).

- **Where the groups come from:** while the view is on, pe-app's simulation thread reads the live physics groups
  through S2's `physics_groups()` (replica.md 8) each time it publishes a new view, and keeps the reading only if it
  is at the view's own frame. It pushes the reading before the view, into a slot of the last 16 frames. A re-step
  after a rollback replaces that frame's reading.
- **What is drawn:** the presenter tints a view's objects only with the reading at that view's frame. A view with
  none is drawn untinted, so a frame is never shown with another frame's grouping. Each member of a group is drawn
  in a hue hashed from the group's least member, and an asleep group in the same hue, darker. A static body is dark
  grey, an object with no body light grey. Markers naming no object (hand markers, heads) keep their look. The own
  hands and what they hold are tinted too. Outlines and ghosts stay.
- **Stable colours:** keying the hue by the least member means a merge keeps the colour of the part whose least
  member is least, and a split leaves it with the part that keeps that member, so colours don't flicker as groups
  change. Two groups can still get similar hues.
- **Tests:** a GPU readback on the software adapter (pe-render tests/gpu.rs, no screen capture), the presenter's
  frame rule (present.rs), the colour rules and the slot (groups.rs), and the grouping itself (pe-physics
  tests/live_groups.rs).

### 8.5 The fox: the player avatar (v0.2.0)

The user asked (2026-12-01) for "the current version of the character model we have as the player character, with
basic ik and some walking / jumping animations". Each player is drawn as the default avatar, the fox, in one of its
seven palettes. Display only: nothing here changes what the simulation computes.

- **The asset:** @fox-astra's Fox 02 [the user, 2026-12-12: "make that the new model"], with @world-fable's clips.
  scripts/avatar_pea.py converts its GLB into one PEA1 blob, version 3 (`crates/pe-render/data/avatar/fox.pea`,
  compiled in; `--check` reconverts and compares). The conversion only copies bytes, so the blob is the same on every
  machine. It holds:
  - one skinned mesh: 6,034 triangles, 72 joints, at most 4 weights per vertex. The joints carry the engine's VRM
    1.0 names, mapped from the asset's by rule (`UpperArm.L` is `leftUpperArm`; the asset's thumb Proximal,
    Intermediate and Distal are VRM's Metacarpal, Proximal and Distal);
  - the clips: idle, walk (1.1 m/s), run (5.0 m/s), jump_start, jump_air and jump_land, all in place, with the walk's
    and run's footfalls as events;
  - a material per slot per palette: base colour, emissive, roughness and metalness, from the GLB's
    KHR_materials_variants (one variant per palette, one primitive per slot: fur, mantle, lining, fold, hollow, ink,
    pad, ivory, clasp, eye). Only the eyes emit, and the clasp is half metal. The GLB's KHR_materials_specular is not
    read: the scene's shading has one dielectric reflectance.
- **Shutting the eyes** [the user, 2026-12-22: "make the geometry of the eye itself close shut"]: the opening in the
  face closes by its own edges. scripts/fox_eyes.py prepares Fox 02's GLB for it before the conversion; it adds no
  face and no vertex, only joints, weights and a clip, so the open fox is the asset as it was made.
  - An eye's opening has four corners. The inner and the outer one stay; the upper and the lower one move together,
    and the fur, the socket's walls and the eye go along. Shut, 2 mm are left between them: the socket's dark wall
    shows there as the line of the shut eye.
  - The joints are `EyelidUpper.L`, `EyelidLower.L`, `EyelidUpper.R` and `EyelidLower.R`, under the head.
  - One clip moves them and nothing else: `eyes_shut`, played by position, 0 open (the rest pose exactly), 0.5 half
    shut, 1 shut. Outside 0 to 1 it holds its ends. No other clip touches them.
  - The facets that stretch keep their open normals, so their shade doesn't follow their tilt.
  - A test checks that points that stand together stay together, that no fur facet folds over, that open the eye's
    points stand where the head alone would put them, and from 25 directions round each eye that nothing of it shows
    when shut.
- **pe-anim** samples and blends the clips and holds the IK: analytic two-bone and aim. It is pure Rust on pe-core's
  deterministic maths, with no ozz code or port as a dependency (ozz-animation was read as a reference only). Every
  solver is total: degenerate inputs have stated tie rules and never give NaN.
- **The body model** (`pe_render::fox`) poses one player from what the view says about them:
  - root: at the body's feet as drawn, turned to a yaw that follows the head's facing past a 35° dead zone. The dead zone
    closes while walking;
  - legs and body: idle on the clip clock (this machine's display clock, the frame's drawn time), and walk and run
    on one shared phase, advanced by the feet's speed over the ground (so a room-scale step walks too). A move faster
    than 10 m/s is a correction or a snap and is skipped. The jump runs from the body's vertical velocity: takeoff
    past 2.5 m/s up (running up a ramp stays below it), the air loop, then the landing at the impact (falling faster
    than 1 m/s, then still), or after 0.25 s still in the air (onto a ledge at the top);
  - head: the spine leans so the head joint lands under the head, and the neck and head turn to the drawn head's
    orientation. A remote head is placed at the view's own head-over-feet offset from the drawn feet: the display
    layer extrapolates the head sphere and the capsule each its own way, and in a jump they part by tens of
    centimetres, which the IK would fold the spine to reach. A head lower than the fox's crouches it (v0.2.1, the
    12-21 test: "it doesnt take into account head height"): the hips drop by the difference, up to 70 % of the leg,
    and each leg bends with two-bone IK to keep its foot where the clip put it, knees forward. In the
    air too, so a low head's hips don't spring up at a take-off and drop at the landing;
  - size (v0.2.1) [the user: "less scale up + slightly longer arms"]: the fox is drawn 1.06 times its modelled
    size (`fox::FOX_SCALE`; eyes at 1.70 m, ear tips 1.92 m), and each arm bone 1.15 times its length
    (`fox::ARM_LENGTH`, a scale along the bone; the hand takes the inverse and keeps its size), a reach of 0.63 m
    from shoulder to grip. The walk and run play at the scaled stride;
  - arms: two-bone IK to each drawn hand, the elbow toward a fixed pole (down, back and out), the fingers along the
    grip pose's -Y and the palm facing as the drawn hand's. OpenXR's grip pose: -Z through the closed hand from the
    little finger to the thumb, +X out of the left palm and into the right, so the fingers run along -Y
    (`fox::FINGERS_IN_GRIP`; v0.2.1: before it the fingers were taken along -Z, and a paw on a held controller
    pointed up its handle). The desktop hand and other players' hands are read the same way (xr.md 5.1). The own
    tracked hand's palm comes from its joints instead (`fox::palm_in_hand`). A hand beyond 1.3 times the arm's reach
    starts to let go of the arm, and past 1.8 times the arm keeps the clips' pose (`fox::REACH_DROP_FROM`, `_TO`): a
    desktop hand hovering on a wall metres away isn't reached for with a locked-out arm. An empty remote
    hand follows the view's hand-from-feet offset from the drawn feet, with a time constant of 30 ms
    (`avatars::HAND_EASE`), keeping its drawn orientation: drawn where the display layer put it, it jittered against
    the body while the player moved, as the simulated hand stalls and catches up with its entries (v0.2.1). The price:
    a fast-waving empty hand trails by its speed times the view's age plus 30 ms, about 7 cm on average at a 2 m/s
    peak [I, a model]. A remote hand that holds something is placed from the drawn object, as the view has the two, so
    they never part;
  - fingers [the user: "make the paw follow the fingers"]: each finger joint bends toward the palm,
    about an axis across the digit's first bone and the palm, by the angle the local hand gives. A tracked hand's
    joints give each joint's bend from the bone before it (`fox::fingers_from_joints`); a controller's grip (its
    squeeze value, `DisplayHand::grip`) goes from an open hand to a fist (`fox::fingers_from_grip`, all fingers
    alike; the trigger isn't read). Only the bend is followed, not the spread; the thumb's metacarpal is not driven,
    and the thumb bends toward the palm, not across it, so a fist's thumb doesn't wrap over the fingers. A fingertip
    joint starts from its bind pose. A digit with a joint the runtime didn't locate stays as posed. Another player's
    paw follows their recorded finger bends (S5's `ViewObject::fingers`; world-model.md 8.1, "Fingers"), or, without
    them (a controller, tracking lost), closes by the grip their hand entries carry (S5's `ViewObject::grip`), from
    open to fist, every finger alike [the user: "Grip-only now, recorded fingers after"]. A hand with neither keeps
    the clips' fingers. Display only, like the rest of the fox.
  - eyes [the user: "when you arent in a world, your eyes close"; "make his eye geometry actually close shut instead
    of changing the eye texture"]: a player who is present in another domain (S5's `HeadView::away`) has their lids shut,
    over 0.2 s each way (`avatars::EYES_SHUT_SECS`); someone first seen away has them shut at once. The eye's own
    geometry closes: the edges of its opening in the face follow joints under the head (`EyelidUpper.L` and so on), moved
    only by the clip `eyes_shut`, from open (the bind pose) at its start to shut at its end. The game plays it by place (`FoxInput::eyes_shut`, 0 to 1), not by the
    clock. A model without that clip keeps its eyes open.
  - limit (v0.2.0): the body faces where the head faces and the gait clips only go forward, so walking backwards or
    sideways moonwalks.
- **Where the feet come from:** the body's drawn capsule (world-model.md 8.2), whose lower end is on the feet; the
  view has no row for the body's root, which has no shape. Its velocity is the body's. A body with no capsule drawn
  keeps its own parts and gets no fox.
- **Drawing** (skin.rs, skin.wgsl): the mesh and palettes are uploaded once. Each frame, each fox's joint matrices go
  into a storage buffer, its origin minus the frame's anchor taken in f64 before the cast (5). All foxes are one
  instanced draw in the scene pass, before anything blended, and one in the shadow pass. skin.wgsl follows lit.wgsl,
  so light, shadow and fog match the scene's; each vertex's slot picks its palette's material. The fox replaces its player's capsule, head sphere and hand markers (6)
  [the user, v0.1.3: "drop the spheres on the hands please"]: the fox's own hands show where the hands are. The hand
  bodies stay in the simulation unchanged (they still grab and hold), and what a hand holds is its own object and
  stays drawn. A tracked hand's joints, which stand in for its hand marker (5), go with it: `draw_tracked_joints`
  runs after the foxes. A player drawn without a fox keeps their hand markers, so the desktop's own hand (8.3, no own
  fox) stays. A cue drawn on a hand object (a correction's outline, D3, or a capture highlight) goes with its sphere:
  a corrected hand shows only as the fox's hand moving. `PE_HAND_SPHERES=1` (pe-app; `Presenter::set_hand_spheres`)
  keeps them all, as a debug view. The group tint (8.4) colours objects only, so a fox keeps its palette while the
  view is on.
- **Who sees what:** other players see your fox. In VR you see your own fox without its head, since the camera is in
  it, and with its collar and neck pressed down onto the shoulders (`own_body` in skin.rs, a mesh of its own), or
  looking down would put the eye in the collar (v0.2.1). Nothing of the body is cut open, so one never looks into it,
  and nothing is left out for being near: a hand brought to the eyes stays whole. Its shadow is the whole fox's, head
  included; what was pressed down gets no shadow from what is within 18 cm of it, or its own old collar would darken it. On the desktop your own body stays hidden (first person, 8.3). A
  player's palette is a hash of their member key over the seven palettes.
- **Why display-only fits the IK ruling** (deterministic IK, @coordinator-opus's brief): nothing in the game depends
  on a limb yet. No limb is solid or hittable, no script reads a bone, and the capsule stays the only collider. The
  fox is posed from the display layer's drawn poses (extrapolated and corrected) on this machine's display clock, so
  two machines draw a player's fox a little differently, as they draw everything else. Nothing about it is agreed
  or owned, so no machine has authority over it. The solvers are pure and total, so the IK is deterministic, and the
  same code is ready for the agreed path when a limb starts to matter. It would then be fed the view's simulated
  poses, with the simulated frame as the clip clock, and the driver's memory would become controller state: the
  gait phase, the yaw and its dead zone, the smoothed speed, the air state and its timers, the last time and the
  last feet.

## 9. The desktop hand

B has no headset (plan M1, demo step 4: "B's desktop hand, a mouse ray, does the same").

- **The ray:** from the camera through the cursor. Hovering, the hand sits where the ray first hits a drawn solid,
  3 cm short of the surface, so pointing at something never disturbs it. With nothing hit, it sits at the last depth
  used (default 1.5 m).
- **Grab:** the left button closes the hand (`closed = true`, `grip = 1`). While closed, the ray's depth is locked at
  the grab distance, so the held object moves in the plane facing the camera. The wheel changes the depth. Releasing
  the button opens the hand; the hand's velocity at release throws.
- **Push (deliberate, review L3):** holding Shift drives the hand along the ray, 10 cm past the surface it hovers
  over, at about 1 m/s, and moving the cursor then sweeps it through what it touches. The hand is a physical body in
  the simulation, as tracked hands are; only Shift or a grab puts it into contact.
- **Orientation:** a grip pose with OpenXR's axes, as a controller's (xr.md 5.1): the fingers (-Y) along the ray and,
  unrolled, the palm facing down. Q and E roll it about the ray (for the "rotation" a hand entry carries).
- **Camera and walking (friend-test locomotion, L4b):** right-drag looks. In a world with a body for the local player
  (an `OWN_BODY` object in the view), W A S D, Space and the look go to the simulation: once a display frame
  `desktop_move` samples a `MoveInput` (the stick from W A S D, diagonals no faster, `stick_yaw` 0; the look's yaw
  into the wrapping heading; its pitch into the head, which stays over the feet at the eye height, 1.6 m [I]; each
  Space press one jump) into a `MoveFeed` pe-app's `SwitchedMove` reads while no XR session runs. The eye is that head
  on the rig, which the simulation walks and turns (@engine-architect, answer 3). The camera, the hand
  and the menus stand on `Presenter::drawn_rig` (section 7, L4c), so the look's turn shows at once. While flying, and
  whenever the window stops drawing or loses focus (minimized, occluded, unfocused), the walker stands still: keys let
  go, no stick, no new jump, the same heading, so a held key never walks the body on unseen and nothing carries over
  when a body appears. In a world without one (M1's pit), the M1 fly controls stay: WASD moves the eye in the rig
  frame, Space and C up and down. The on-screen controls name the keys of the mode in use.
- **Output:** `HandInput { source: Desktop, ... }` in the rig frame, pushed to a ring that implements `HandFeed`
  (xr.md 8.1), so the simulation reads desktop and tracked hands the same way. `discontinuity` is bumped when the hit
  depth jumps by more than 20 cm (ray moved onto a far object), so a jump is never read as a throw [I].
- **Hit testing** uses each drawn object's own shape, scaled (a sphere, a box, a capsule; a mesh by its bounding
  sphere until pe-render reads blobs), on the CPU, against the last drawn poses, not physics queries, so the render
  thread never asks the simulation [I]. Before draw systems exist, this moves to the interaction scene (7.1, DR3):
  the simulated poses with the display layer's correction offsets, which is what it reads now while no script draws.
  A ray hits a solid only where it enters it from outside: a solid the camera is inside (the pit's floor box, a
  wall, a ball the eye flew into) is never a hit at distance 0. [V, the M1 session
  of 2026-11-20: with bounding spheres and hits at 0, the floor's 2.87 m sphere held the eye at every spawn slot and
  pinned the hand 0.2 m in front of the camera; pe-render's tests/desktop_hit.rs checks it in M1's pit.]
- **On screen** (the same session: the user couldn't tell what the controls were): two lines at the bottom of the
  window list the controls while H is held. By itself the window shows only "Tab: menu", while the menu is closed and
  until the player has opened it in the window once on this PC (the user, 2026-12-22: "minimize it to just whats needed
  to open the menu, and hide it after the first time the menu's opened"; `DesktopConfig::menu_hint`, kept as pe-app's
  setting `menu.known`). The menu's Display page says that H shows the rest. Their text shrinks to fit a narrow window. Above them, pe-app's status line (`Presenter::set_status`):
  "Joining: catching up…" from a join's start until the joiner's replica first reaches the present. The notices stay
  below (section 8.1).

## 10. The window and pacing

- **winit 0.30,** one window. Present mode `Fifo` (vsync) by default, `Mailbox` as a setting.
  `desired_maximum_frame_latency` 2.
- **Who drives it** (R5, decided by WS-app, app.md 3): pe-app's main thread owns winit's event loop and forwards
  the window's events to a `DesktopView` (`surface_and_context`, `DesktopView::new` or `on`, `window_event`,
  `request_redraw`). `run_desktop` is the same view with its own loop, for demos. Every GPU context in the process
  is made under `gpu::creation_lock` (section 4).
- **Pace to what the display gives:** pe-render reads the monitor's refresh rate (winit `refresh_rate_millihertz`) and
  measures present intervals. In VR it reads the runtime's predicted display period every frame. It never assumes 90
  or 120 Hz [R].
- **Budget per period:** CPU recording and GPU time are measured each frame (GPU time with timestamp queries when the
  adapter has them).
  - **Acquire first, then sample:** the swapchain acquire waits for vsync, so the frame acquires its image before
    it reads the clock and the newest frame view, which are then a period fresher (review L2, part 2a). A failed
    acquire skips the frame before the display layer or the effects move.
  - **The CPU cost is the frame's own work,** from the acquire's return to the submit: never the vsync wait.
    Counted in, every frame looked one period long, and the first window run dropped quality twice at a steady
    165 Hz [V render/m1 b06783b4].
  - **GPU time:** a timestamp pair around the frame's passes, in a three-slot ring read back without blocking. The
    ladder uses each reading once, on the frame it arrives (one or two frames late). A frame whose slot is still
    mapping goes untimed, and captures are never timed. A single miss is the compositor's (VR) or vsync's (desktop) to absorb.
- **Nothing is lowered yet when pictures take too long.** `pacing.rs` has the steps for it: over budget in more than a
  quarter of the frames of the last 0.25 s, the render scale drops a step (0.1, down to 0.7), and within 70% of budget
  for 2 s it goes back up. Every limit there is a duration, never a frame count [R]. But the window takes only MSAA from
  it, which is 4 on every step, and the headset doesn't use it. So the render scale in the counters (13) isn't what was
  drawn. It comes with the lighting after v0.4.0.
- **Passes per frame in VR:** the Vulkan path, one multiview pass plus the key light's shadow pass. The D3D12 fallback,
  two eye passes plus the shadow pass, so its CPU recording and vertex cost about double. The 120 Hz budget
  (xr.md 7.3: about 6 ms of GPU) is checked on both paths at the headset test, with 500 balls [I until measured].
- **Measured baseline** [V M0, a feasibility renderer with 40 bodies]:
  - window at 165 Hz: p50 6.06 ms, p99 7.28 ms present interval;
  - pe-render's own window, `desktop_demo` (a stand-in scene, debug build, idle priority; RTX 3080 Ti, Vulkan, 165 Hz)
    [V render/m1 0c45414f]: 1,627 frames in 10 s, none skipped, present interval p50 6.06 ms and p99 6.66 ms, no
    quality change;
  - headset at 120 Hz (Quest 3 via Virtual Desktop), D3D12 and Vulkan: 941 and 944 of 941 and 944 frames submitted
    in 8 s.
- **Minimized or occluded:** stop drawing, keep the simulation running.
- **The event loop never spins** (`DesktopView::about_to_wait`, which pe-app's loop calls; review L1, part 2a):
  `Poll` with a redraw only while there is a frame to draw, since the acquire paces it. Minimized or occluded, `Wait`
  (the event that ends it wakes the loop). Before the first frame view, or after a failed acquire, a wait of one
  period. A lost surface is made again on the same device; an outdated one is reconfigured.
- **A snapshot of the window** (`DesktopConfig::snapshot`) is the swapchain image read back in-process before it
  is presented, so nothing but pe-render's own drawing can appear in it. Screen captures are never used: they can
  record the user's other windows.
- **A desktop mirror of the headset** (VR mode, optional): copy the left eye into the window inside the frame's work,
  before the swapchain image's state is restored (xr.md 4.2).

## 11. The offscreen capture (`view_capture`)

As agreed with @api-eng (api.md 8):
- **What it draws:** the snapshot the request names, at its **simulated** poses. The display layer is bypassed, so
  the image shows what the world holds.
- **Cameras:**
  - a player's head (default: mine);
  - an orbit around an object, framed by its bounds when no distance is given;
  - a placed camera.
  Size up to 1920×1080, default 768×432.
- **Where it runs:** on the render thread's device, into its own offscreen target, slotted between frames. Only the
  readback is deferred: the buffer map completes on a later frame, so a capture never stalls a present, and if the
  frame budget is tight it waits a frame. The caller's deadline bounds the wait. PNG encoding runs on a worker
  thread.
  - **In VR a capture runs after the frame ends.** `VrSink::render` only notes the view it drew and its left eye's
    camera; `FrameSink::after_frame` serves the queue from them once the swapchain image is released and `xrEndFrame`
    has returned (xr.md 7.1, step 9). The scene build, the label placement and the capture pass then run before the
    next `xrWaitFrame`, in time it would spend waiting, and delay the next frame only by however much they overrun it. A frame that went out undrawn serves
    nothing (@item:primordial-engine/vr-captures-serve-view-capture-after-xrendframe-a). Not yet measured: the first
    VR run with an agent reads pe-xr's `missed_frames` around a capture.
  - Measured [V M0]: 1280×720, about 40 bodies, 4.5-5.2 ms with readback on an RTX 3080 Ti; two draws give
    identical pixels.
- **Highlight and labels:**
  - **Highlight:** `Scene::highlight(ids)` gives those objects the outline pass (section 6) in amber, so a highlight
    never reads as the correction cue's soft white. Captures draw simulated poses, so there is no cue to
    replace; on a displayed scene a highlight replaces the object's cue outline.
  - **Names:** the caller passes `(id, name)` pairs (pe-api reads the names from the snapshot). `labels::place_labels`
    runs when the capture is recorded, with its scene and camera. Each label sits beside its object's anchor: the
    projected circle of its bounding sphere, cut to `visible_list`'s box (that box comes from a cube around the
    sphere, up to √3 too wide). It goes to the right, else to the left, above or below: the first spot inside the
    image covering no other label and no other named object, failing that the first covering no label. An object
    out of view gets no label; a name wider than the image is cut with an ellipsis. The order of the names is the
    placement priority, so pe-api passes the highlighted objects first.
  - **Limit:** for a long shape (a capsule seen from the side) the bounding sphere is wider than the silhouette, so
    its label sits further off, about 35 px for the example's capsule at 768×432. Shape-aware bounds fix it if
    agents find it confusing.
  - **Drawing:** `Image::draw_labels` draws them on the CPU, on the read-back image, beside the PNG encoding on the
    worker thread, so a label never costs the render thread. White text on a dark box, blended in linear light;
    18 px at the default 432 rows (height / 24, from 12 to 28 px).
  - **The font:** Inter Regular, embedded with `ab_glyph` (SIL OFL 1.1, `crates/pe-render/fonts/`). It covers Latin,
    Greek and Cyrillic; any other character shows as the missing-glyph box, never dropped silently.
```rust
impl Scene { pub fn highlight(&mut self, ids: &[ObjectId]); }
pub fn place_labels(scene: &Scene, camera: &Camera, size: [u32; 2], names: &[(ObjectId, String)]) -> Vec<LabelPlace>;
impl Image { pub fn draw_labels(&mut self, labels: &[LabelPlace]); }
```
- **`visible_list`:** projected bounding boxes without occlusion in M1, marked `visible_approx: true`. An id pass (an
  R32Uint target in the same draw) can follow.
- **Headless:** a software adapter (WARP on Windows, lavapipe on Linux; plan 4.6). With no adapter,
  `capture_unavailable`.
  - Running in Session 0 is still to be measured; it's the first test of the capture path.
- **One capture in flight per principal;** another gets `rate_limited` (api.md).

**The demo recorder** (development aid, `pe_render::recorder`, off unless `PE_RECORD_DIR` is set): the desktop window
draws each displayed frame's scene a second time offscreen, at the display layer's drawn poses, unlike
`view_capture`, and saves it as `frame-NNNNN.png` at 30 fps. It never reads the screen, a window or the swapchain.
Readbacks are polled, never waited on, and a writer thread encodes them from a bounded queue (a full queue drops
the frame). A 30 fps slot with no frame written repeats the last one written, so the files play back at the real
pace. The last few frames, still being read back at close, are not written. Cost measured with one remote fox: +0.4 ms CPU per frame
(p50), plus the untimed second draw.

## 12. What pe-render needs from S5 (to @engine-architect, @world-model, @vdw-physics)

Beyond world-model.md 9.3's object fields (id, class, simulated `Pos`, rotation and scale, solid shape, look, light,
`hand_of`, `held_by`, edit version) and xr.md 8.1's `sim_time` and `local_rig`:
- **linear and angular velocity** per moving object, for extrapolation (X8 (a)) and for a released object's starting
  velocity;
- **`corrected`** per object: the simulated pose was rewritten by a replay since the last publication (divergence.md
  11.3). Interpolation can't tell a correction from fast motion;
- **the grip offset** of a held object (xr.md 8.1);
- **effect events** with their stable keys, plus the retracted list, and per effect the arrival time of its causing
  entry, or a flag that it arose with no newly arrived cause (D6);
- **a bounding radius** per object, or the shape that gives it, for view tests, the desktop hand and captures;
- **a frame view that can be held:** the render thread keeps two (newest and previous), and a capture keeps its
  snapshot until drawn. So frame views are `Arc`s that the simulation never mutates after publishing.

## 13. Counters

pe-render reports, per second and as distributions over a run, to pe-diverge's table (divergence.md 7) and to pe-xr's
(xr.md 9):
- `corrections_per_min`, `visible_error` (mean and max, drawn against target, objects in view that aren't at rest), `snaps_in_view`,
  `cueless_large_corrections` (must be 0), `own_error` (must be 0);
- `extrapolation_error`: under X8 (a), the gap between where an object was drawn and where the next frame view put
  it, kept apart from corrections;
- `hold_ends`, and of them `hand_offs` with `hand_off_gap_max` and `hand_off_gap_sum` (D4's hand-off), kept apart
  from corrections so a release never reads as one;
- under Shown, `drawn_past_newest` and `drawn_past_newest_max`: display frames drawn past the newest frame view, and
  the most a drawn time was past it (7);
- per display frame: CPU recording time, GPU time, render scale and MSAA, `t_draw − display_time`, the age of the
  frame view drawn;
- captures: queued, drawn, deferred, timed out.

`counters::RenderCounters`, held by the `Presenter` (so the window and the headset report the same way):
- **Fed:** `Presenter::frame` takes the display layer's counters every frame (`DisplayLayer::counters` then reads
  only the current frame's) with the drawn time and the view's age; the caller reports each draw
  (`Presenter::drawn`: `FrameStats` and the `Quality` drawn at) and each capture event (`Presenter::capture_event`).
- **Read:** pe-app reads `Presenter::counters()` and passes them to pe-diverge's table, pe-xr's and MCP; pe-render
  pushes nothing. `run()` walks every histogram, so it is read once a second or on request, never per frame.
  `Presenter::drawn` is called once per presented frame: a stereo frame is one draw, not one per eye.
  - **Per second** (`Second`): the display counters folded (sums added, maxima the largest), draws, the largest CPU
    and GPU times, the lowest render scale, frames per MSAA level, captures. Seconds close on the host clock; the
    newest 600 are kept, and a gap (a minimized window) counts as empty seconds.
  - **Over the run** (`RunReport`): totals, `corrections_per_min`, and distributions (count, mean, p50, p95, p99,
    max) per display frame of the CPU and GPU times, `display_time − t_draw`, the frame view's age and the render
    scale, and per second of `visible_error`'s mean and max and of corrections. Quantiles are within 1 % (log
    buckets); means and maxima are exact.

## 14. Tests

On the gate, in pe-render, with a software adapter where a GPU is needed:
1. **Display layer, pure CPU** (no GPU):
   - the drawn pose reaches the target within `T_blend` of the last correction;
   - a mid-blend correction never jumps;
   - no overshoot;
   - every in-view correction above `E_cue` from a rollback deeper than `CUE_MIN_ROLLBACK` has a cue, and a shallower
     one has none;
   - `own_error == 0`, including a hold that ends by a lost race;
   - the two controls of section 8.
2. **Effects:** a replayed key fires once; a retracted sustained effect stops; own effects play at once.
3. **Rates (D8):** section 7's fake-clock test at 72/90/120/165 Hz displays against 60 Hz, 90 Hz and one odd
   simulation rate in the range (e.g. 75 Hz), under all three X8 rules. **Steady motion keeps a zero offset** (to float
   tolerance) across every frame-view arrival, at every rate pair (review M3).
4. **Coordinates:** a scene placed at 10^15 m from the origin draws the same image as at the origin (pixels equal on
   one adapter), because only differences reach the GPU.
5. **Capture:** an image of a known scene has the expected coverage and identical pixels twice; `visible_list` names
   the highlighted object; `capture_unavailable` without an adapter.
6. **Against pe-harness scenarios** (with WS-harness): the counters of section 13 for every network scenario, and the
   user's convergence target "no correction larger than a hand's width in view without a cue" over 20 seeds and 5 delays
   (plan M1 acceptance). Built as tests/ballpit.rs over pe-harness's ball-pit run (3 members, 48 balls, 6 s, a push
   every 400 ms, one-way delays 10, 25, 50, 75 and 100 ms). Each member's views go through a `FrameSlot` and a
   `Presenter` at 90 Hz, under X8 (a), (b) and Present, each also with a 300 ms reader stall. The target is checked on
   the display layer's counter and, independently, on the drawn output: no object in view moves more than `E_cue` in one
   display frame without a cue, except where its own views jump without `CORRECTED` (a push's edit, drawn as it
   happened). It runs with `cue_min_rollback` zero (every correction above `E_cue` cued), so it checks the cue's
   coverage rather than the shipped rule (D3). The quick form (1 seed)
   is on the gate; the full grid is `--ignored`, run in release.
7. **By hand, on the headset** (each run with a go through @coordinator-opus): the frame time with 500 balls and one
   remote hand at 60 ms; the cue's look; hand tracking enabled in Virtual Desktop first (the user will). X8 is now a single confirmation run under Present: swat, push slowly and catch, on the user's word
   with SteamVR closed (coordinator).

Golden images are compared within a tolerance, per adapter, because software and hardware rasterizers differ in their
last bits [I].

## 15. Open points

For @coordinator-opus unless marked; my proposal first.

| # | Point | Proposal |
|---|---|---|
| R1 (with @xr-eng) | X8, the drawn time | **Superseded 2026-11-19 by Shown (7; app.md 3.3), the user's "B".** Before: **Ruled** [R user 2026-11-17 13:50Z, to @fable-reviewer; coordinator]: in VR, Present (`t_draw` = the engine's `now`, extrapolated by the view's age only, capped at 2 simulation frames plus one display period); never extrapolated to the headset's display time. The desktop keeps (a). (a) and (b) stay as overrides for tests. Misses blend, cue and count under every rule (ruled, review M2). Section 7 has why not `L_max` = 0 |
| R2 (with @xr-eng) | Infinite far plane in VR's depth layer | Finite in VR (2 km × rig scale [I], past the home's 1 km platform) until Virtual Desktop's runtime is shown to accept infinite |
| R3 | Shadows in M1 | One shadow-casting key light; lamps unshadowed |
| R4 | The graphics path and shader compiler | **Ruled** (on review M1): Vulkan first, with multiview; D3D12 with FXC, two passes, as the fallback; no shipped DXC |
| R5 (WS-app) | The window's thread | **Decided** (app.md 3): pe-app's main thread runs winit and drives `DesktopView`; in VR the XR thread draws |
| R6 | The correction cue's form | A 250 ms fading outline, plus a ghost at the old pose |
| R7 | The desktop hand's controls | As section 9; revisited in the UI lab |
| R8 (with @xr-eng) | Gravity in X8 (a)'s extrapolation | Measured [V, CPU test]: a falling ball (60 Hz simulation, 90 Hz display, 50 ms lead) misses by up to 1.14 cm a tick and is drawn up to 4.0 cm from its target, never with a cue. @shader-reviewer's suggestion: extrapolate unsupported dynamic bodies with the world's gravity, which needs the gravity vector or a flag in S5. Under Present the span is the view's age (at most 2 frames), so the miss shrinks with it [I]. Judged at the headset test |
| R9 | Known limits of the M1 scene | Metals read dark (no environment lighting); a mesh blob is flat-shaded only (no smooth normals, no textures); a mesh blob is read and uploaded on the render thread the first time it is drawn, so a large one arriving mid-session (an import) costs that frame (up to ~6 MB of vertices for a 960 KiB blob: a dropped frame in VR; the home's load under the veil); a box's outline may crack at corners (section 6) |
| R10 | Notices (8.1): told when final, or at once | **Ruled**: when final. Never a notice for a grab won after the replay; costs the cut lag plus finality (about 0.3-0.6 s [I], measured in the test-6 run) |
| R11 | Notices (8.1) in the headset | **Ruled**: head-locked for M1, 1 m ahead, 20° down; the lazy-follow panel is a mode switchable in the headset, for the user to compare at the headset test |
| R12 | Draw systems (7.1), open from file 21's section 12 | Where draw systems run so the frame loop never blocks: on the render thread within its budget, or a worker a frame ahead. The engine menu's drawing, invocation, focus and hit-testing priority over script content, to confirm when built |

## 16. Size and order

About 6-8 engineer-weeks of M1's "renderer and VR with hands" (8-12, shared with WS-xr) [I]:

| Step | Size (weeks) | Needs |
|---|---|---|
| Context, window, pacing, the scene renderer over a mock frame view; camera-relative transforms | 2 | S5 v0 (mockable) |
| The display layer and its tests, effects | 1.5 | S5's `corrected`, velocities and effect keys |
| `render_views` for pe-xr: multiview, late-latched own hands (`render_stereo`, render/xr) | 1 | pe-xr's skeleton |
| The offscreen capture, outline and labels, for `view_capture` (labels: render/labels) | 1 | pe-api's port |
| The desktop hand | 0.5 | `HandFeed` in S5 |
| Counters, harness scenarios, headset tuning | 1-1.5 | pe-harness; the coordinator's go |
