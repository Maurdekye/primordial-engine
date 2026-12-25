//! For tests only: a renderer on a headless device, one at a time in a process.
//!
//! WARP (D3D12's software rasterizer, which the GPU tests draw on) crashes the process now and then when two of its
//! devices work at once in one process: an access violation inside d3d10warp.dll, on one of WARP's own worker
//! threads, after the tests that made the devices had passed [V 2026-11-28, Session 1, 4 copies of each test binary
//! at once: 3 crashes in 240 runs with the test harness's parallel threads, 0 in 320 with `--test-threads=1`]. The
//! creation lock ([`crate::gpu::creation_lock`]) doesn't cover it: the crash comes while devices draw or are
//! dropped, not while they are made. So a test holds [`TestRenderer`], which holds the process's headless-device
//! lock from before its device is made until after it is dropped, and the tests that draw run one at a time.
//!
//! A machine without a software adapter, or whose adapter lacks a feature, can't run some tests. Every such test
//! leaves through [`skip`], which names it in the run's output. Where the renderer is supposed to be there
//! (`PE_RENDER_EXPECT`, set by scripts/ci_render_driver.sh on hosted runners), `skip` fails the test instead.

use std::cell::Cell;
use std::fmt::Display;
use std::io::Write;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::faces::{FaceImage, FaceSource, Has, ImageKey, ImageSource, Read, fitted};
use crate::gpu::{AdapterChoice, GpuContext};
use crate::scene::{RenderSettings, Renderer};

static ONE_DEVICE: Mutex<()> = Mutex::new(());

/// One image for every face, which a test can change, or take away.
pub struct OneImage(Mutex<(u64, Option<Arc<FaceImage>>)>);

impl OneImage {
    pub fn new(image: FaceImage) -> OneImage {
        OneImage(Mutex::new((1, Some(Arc::new(image)))))
    }

    pub fn set(&self, image: Option<FaceImage>) {
        let mut now = self.0.lock().expect("no test failed holding it");
        *now = (now.0 + 1, image.map(Arc::new));
    }

    fn now(&self) -> (u64, Option<Arc<FaceImage>>) {
        self.0.lock().expect("no test failed holding it").clone()
    }
}

impl ImageSource for OneImage {
    fn image(&self, _: &ImageKey, side: u32, has: Option<Has>) -> Option<(u64, Arc<FaceImage>)> {
        let (version, image) = self.now();
        let image = image?;
        let had = has.is_some_and(|h| h.version == version && h.side >= fitted(image.side(), side));
        (!had).then_some((version, image))
    }
}

impl FaceSource for OneImage {
    fn face(&self, face: &pe_seams::Face) -> Option<ImageKey> {
        self.now().1.map(|_| ImageKey::File(*face.shows.file(), Read::Colour))
    }

    fn average(&self, _: &pe_seams::Face) -> Option<[f32; 3]> {
        self.now().1?.average()
    }
}

thread_local! {
    /// This thread holds [`ONE_DEVICE`]: taking it again would wait on itself forever.
    static HELD: Cell<bool> = const { Cell::new(false) };
}

/// The turn [`one_device_at_a_time`] gives: the lock, let go when this drops.
pub struct DeviceTurn {
    _lock: MutexGuard<'static, ()>,
}

impl Drop for DeviceTurn {
    fn drop(&mut self) {
        HELD.with(|h| h.set(false));
    }
}

/// The process's headless-device lock, for a test that makes its own [`GpuContext`] rather than a
/// [`TestRenderer`]. Hold it until the context and everything made on it are dropped. A test that failed while
/// holding it doesn't stop the others. A thread that already holds it panics rather than wait on itself: a test that
/// wants two devices makes them one after the other.
pub fn one_device_at_a_time() -> DeviceTurn {
    assert!(
        !HELD.with(Cell::get),
        "a test holds two headless devices at once: make them one after the other (pe_render::testing)"
    );
    let lock = ONE_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    HELD.with(|h| h.set(true));
    DeviceTurn { _lock: lock }
}

/// What a test can need of the machine's software adapter. The words are `PE_RENDER_EXPECT`'s.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Need {
    /// `adapter`: that there is one.
    Adapter,
    /// `timestamps`: timestamp queries.
    Timestamps,
    /// `multiview`: one pass that draws both eyes, with MSAA.
    Multiview,
}

/// The variable that lists, separated by spaces, what this machine's software adapter is supposed to have.
const EXPECT: &str = "PE_RENDER_EXPECT";

/// Reads [`EXPECT`]'s value. An unknown word is an error: a typo would otherwise switch the check off unseen.
fn expected(words: &str) -> Result<Vec<Need>, String> {
    words
        .split_whitespace()
        .map(|w| match w {
            "adapter" => Ok(Need::Adapter),
            "timestamps" => Ok(Need::Timestamps),
            "multiview" => Ok(Need::Multiview),
            _ => Err(format!("{EXPECT} has an unknown word, {w:?}: it takes adapter, timestamps and multiview")),
        })
        .collect()
}

/// [`expected`] of this process's environment; panics on an unknown word.
fn expected_here() -> Vec<Need> {
    match std::env::var(EXPECT) {
        Ok(words) => expected(&words).unwrap_or_else(|e| panic!("{e}")),
        Err(std::env::VarError::NotPresent) => Vec::new(),
        Err(e) => panic!("{EXPECT}: {e}"),
    }
}

/// The line that says a test skipped itself. The test is named by its thread, and by the place of the call, since
/// under `--test-threads=1` every test runs on a thread called `main`.
fn skipped_line(thread: Option<&str>, at: &Location<'_>, why: &dyn Display) -> String {
    let test = thread.filter(|&t| t != "main").unwrap_or("a test");
    format!("SKIPPED: {test} ({}:{}): {why}", at.file().replace('\\', "/"), at.line())
}

/// Why a test may not skip itself for want of `need`, when this machine is supposed to have it.
fn refusal(line: &str, need: Need, expected: &[Need]) -> Option<String> {
    expected.contains(&need).then(|| format!("{line}, but {EXPECT} lists {need:?}"))
}

/// A test that can't run here for want of `need` calls this, then returns. It writes a `SKIPPED:` line past the test
/// harness's capture, so that the line shows although the test passes (scripts/candidate_checks.sh lists them in a
/// run's summary). Where [`EXPECT`] lists `need`, it panics with that line instead. A function that calls this for a
/// test is `#[track_caller]` too, so the line names the test's place and not its own.
#[track_caller]
pub fn skip(need: Need, why: impl Display) {
    let line = skipped_line(std::thread::current().name(), Location::caller(), &why);
    if let Some(refused) = refusal(&line, need, &expected_here()) {
        panic!("{refused}");
    }
    // `eprintln!` would be captured. One write, so that two tests' lines don't mix.
    let _ = std::io::stderr().write_all(format!("{line}\n").as_bytes());
}

/// Whether this machine has a software adapter, for a test whose device is made elsewhere; [`skip`]s where it hasn't.
/// The caller holds [`one_device_at_a_time`]'s turn: this makes a device and drops it.
#[track_caller]
pub fn has_software_adapter() -> bool {
    software_device().is_some()
}

/// A software device for a test that draws without a [`Renderer`]; [`skip`]s where there is none. The caller holds
/// [`one_device_at_a_time`]'s turn for as long as it has the device.
#[track_caller]
pub fn software_device() -> Option<GpuContext> {
    expected_here();
    match GpuContext::headless(AdapterChoice::SoftwareOnly) {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            skip(Need::Adapter, format_args!("no software adapter ({e})"));
            None
        }
    }
}

/// [`software_device`], and one that can time a picture.
#[track_caller]
pub fn timing_device() -> Option<GpuContext> {
    let ctx = software_device()?;
    if !ctx.device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        skip(Need::Timestamps, "the software adapter has no timestamps");
        return None;
    }
    Some(ctx)
}

/// A [`Renderer`] on a headless device, holding the process's headless-device lock while it lives.
pub struct TestRenderer {
    // Declared first, so dropped first: the renderer and its device go before the lock is let go.
    renderer: Renderer,
    _one: DeviceTurn,
}

impl TestRenderer {
    /// A renderer on a headless device of `choice`, after waiting for any other test's device to go. It prints the
    /// adapter, or [`skip`]s and returns `None` where there's none.
    #[track_caller]
    pub fn new(choice: AdapterChoice, settings: RenderSettings) -> Option<TestRenderer> {
        expected_here();
        let one = one_device_at_a_time();
        match GpuContext::headless(choice) {
            Ok(ctx) => {
                eprintln!("adapter: {}", ctx.describe());
                Some(TestRenderer { renderer: Renderer::new(ctx, settings), _one: one })
            }
            Err(e) => {
                skip(Need::Adapter, format_args!("no software adapter ({e})"));
                None
            }
        }
    }
}

impl Deref for TestRenderer {
    type Target = Renderer;
    fn deref(&self) -> &Renderer {
        &self.renderer
    }
}

impl DerefMut for TestRenderer {
    fn deref_mut(&mut self) -> &mut Renderer {
        &mut self.renderer
    }
}

/// A shared object at the origin that draws nothing and isn't solid, for a test to fill in.
pub fn view_object(id: u128) -> pe_seams::ViewObject {
    pe_seams::ViewObject {
        id: pe_seams::ObjectId::from_u128(id),
        class: pe_seams::ObjectClass::World,
        pos: pe_seams::Pos::ORIGIN,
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
        flags: pe_seams::ViewFlags::default(),
        version: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second turn on the same thread panics with the reason instead of deadlocking; once the first is let go,
    /// the thread takes a turn again.
    #[test]
    fn a_second_device_on_one_thread_panics_instead_of_waiting() {
        let first = one_device_at_a_time();
        let again = std::panic::catch_unwind(|| drop(one_device_at_a_time()));
        let payload = again.expect_err("refused");
        let msg =
            payload.downcast_ref::<&str>().map(|m| m.to_string()).or_else(|| payload.downcast_ref::<String>().cloned());
        let msg = msg.unwrap_or_default();
        assert!(msg.contains("two headless devices at once"), "{msg}");
        drop(first);
        drop(one_device_at_a_time());
    }

    #[test]
    fn expected_takes_its_three_words_and_refuses_any_other() {
        assert_eq!(expected(""), Ok(vec![]));
        assert_eq!(expected(" adapter  multiview\n"), Ok(vec![Need::Adapter, Need::Multiview]));
        assert_eq!(expected("timestamps"), Ok(vec![Need::Timestamps]));
        for typo in ["adaptor", "adapter,multiview", "Adapter", "adapter multiveiw"] {
            assert!(expected(typo).is_err(), "{typo}");
        }
    }

    #[test]
    fn a_skip_is_refused_only_for_what_the_machine_should_have() {
        let line = "SKIPPED: a test (a.rs:1): why";
        for need in [Need::Adapter, Need::Timestamps, Need::Multiview] {
            assert_eq!(refusal(line, need, &[]), None, "nothing is expected here");
            let refused = refusal(line, need, &[need]).expect("refused where it's expected");
            assert!(refused.starts_with(line) && refused.contains(&format!("{need:?}")), "{refused}");
        }
        assert_eq!(refusal(line, Need::Multiview, &[Need::Adapter, Need::Timestamps]), None);
    }

    #[test]
    fn a_skip_names_its_test_by_thread_and_place() {
        let here = Location::caller();
        let place = format!("testing.rs:{}): why", here.line());
        let named = skipped_line(Some("tests::draws"), here, &"why");
        assert!(named.starts_with("SKIPPED: tests::draws (") && named.ends_with(&place), "{named}");
        let alone = skipped_line(Some("main"), here, &"why");
        assert!(alone.starts_with("SKIPPED: a test (") && alone.ends_with(&place), "{alone}");
    }

    /// What in a source file skips a renderer test past [`skip`]: a printed line that starts with "skipped", in a file
    /// that uses headless devices, or a software device made by hand to see whether there is one.
    fn by_hand(source: &str) -> Vec<&'static str> {
        let flat: String = source.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
        let mut found = Vec::new();
        let devices = ["testrenderer", "one_device_at_a_time", "gpucontext::headless"].iter().any(|d| flat.contains(d));
        if devices && ["print!(\"skip", "println!(\"skip"].iter().any(|p| flat.contains(p)) {
            found.push("prints that it skips: call pe_render::testing::skip");
        }
        let made = flat.split("gpucontext::headless(").skip(1);
        if made.filter_map(|rest| rest.split(')').next()).any(|arg| arg.ends_with("adapterchoice::softwareonly")) {
            found.push("makes a software device: use TestRenderer or has_software_adapter");
        }
        found
    }

    /// Every skip for want of a renderer goes through [`skip`], so that none passes unseen. Examples aren't tests.
    #[test]
    fn no_test_skips_by_hand_for_want_of_a_renderer() {
        assert_eq!(by_hand("fn renderer() -> TestRenderer { x }\n eprintln!(\n  \"SKIPPED: none\");").len(), 1);
        assert_eq!(by_hand("if let Err(e) = GpuContext::headless(\n AdapterChoice::SoftwareOnly) {}").len(), 1);
        assert_eq!(by_hand("eprintln!(\"skipped: no console\");").len(), 0, "a file without headless devices");
        assert_eq!(by_hand("GpuContext::headless(AdapterChoice::Any)?;").len(), 0);

        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let (mut dirs, mut read, mut found) = (vec![crates.to_path_buf()], 0, Vec::new());
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if path.is_dir() {
                    if !["examples", "target", "box3d-fork"].contains(&&*name) {
                        dirs.push(path);
                    }
                } else if name.ends_with(".rs") && !path.ends_with("pe-render/src/testing.rs") {
                    read += 1;
                    let source = std::fs::read_to_string(&path).unwrap();
                    found.extend(by_hand(&source).into_iter().map(|f| format!("{} {f}", path.display())));
                }
            }
        }
        assert!(read > 100, "only {read} source files read");
        assert!(found.is_empty(), "{found:#?}");
    }
}
