//! pe-diverge on the simulation thread (app.md 3, steps 1 and 5; docs/spec/divergence.md).
//!
//! The loop owns a [`Diverge`] and what pe-diverge leaves to its embedding (M2 F6):
//! - each tick, the frame signatures' pair states (pe-agree's `pair_states()`), the present set and the line;
//! - its actions: a self-test runs here and its verdict goes back ([`Diverge::self_test_done`]); a world to take
//!   goes to the Sim, whose history fetch takes it ([`Diverge::world_taken`]); a fault bundle goes to the I/O
//!   thread's bounded queue, never written on this thread;
//! - the physics self-test: the digest of pe-physics's fixed scene, taken at start-up and again on each
//!   `RunSelfTest`. A different digest fails it; the same passes. Once `--inject-fault-at`'s fault has fired on this
//!   machine, it fails by injection whatever the digest ([`crate::fault`]): the notice and every bundle's `build` line
//!   say so, beside the real digest's verdict.
//!   In M1 it runs on the simulation thread while it takes under a frame on M1's machines (app.md 1), and the
//!   start-up digest is the value R-G1's hello will carry. Both are taken on the simulation thread (the start-up one
//!   at the first step), so both see that thread's floating-point mode, which the digest depends on (@vdw-physics).

use std::path::PathBuf;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;

use pe_diverge::{Action, Config, Counters, Diverge, EvidenceMakings, FaultBundle};
use pe_physics::SelfTestDigest;
use pe_seams::agree::Fault;
use pe_seams::{Agreement, Frame, FrameClock, HostTime, MemberKey, Outgoing, PairView, Replica};

use crate::fault::Fault as InjectedFault;
use crate::sim::SimStats;

/// Fault bundles waiting for the I/O thread: past this many, a bundle is dropped and counted, never waited for.
pub const BUNDLE_QUEUE: usize = 8;

/// The fault-bundle folder of the machine whose identity seed is the file `identity`: `<its name>.bundles` beside it,
/// as the build folder ([`crate::builds::build_dir`]), so two instances on one PC never write one bundle name twice
/// (both members' bundles for one split share a name).
pub fn bundle_dir(identity: &std::path::Path) -> PathBuf {
    let mut name = identity.file_name().map_or_else(|| "identity".into(), |n| n.to_os_string());
    name.push(".bundles");
    identity.with_file_name(name)
}

/// A bundle's `build` line (FaultBundle's doc): the build id the hellos compare (pe-app's version, the script build
/// and the runner's identity, [`crate::net::build_id`]), the platform, and the CPU features a machine's code could
/// branch on. pe-physics takes none of them (its fork runs one scalar path, @vdw-physics), so they only tell two
/// machines apart in a bundle.
fn build_line() -> String {
    let id = String::from_utf8_lossy(crate::net::build_id()).into_owned();
    format!("{id}; {}-{}; cpu {}", std::env::consts::OS, std::env::consts::ARCH, cpu_features())
}

/// The x86-64 features in use or in reach; elsewhere, none named.
fn cpu_features() -> String {
    #[cfg(target_arch = "x86_64")]
    {
        let known = [
            ("sse4.2", std::arch::is_x86_feature_detected!("sse4.2")),
            ("avx", std::arch::is_x86_feature_detected!("avx")),
            ("avx2", std::arch::is_x86_feature_detected!("avx2")),
            ("fma", std::arch::is_x86_feature_detected!("fma")),
            ("avx512f", std::arch::is_x86_feature_detected!("avx512f")),
        ];
        let on: Vec<&str> = known.iter().filter(|(_, on)| *on).map(|(n, _)| *n).collect();
        on.join(",")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        "n/a".to_string()
    }
}

/// Whether the self-test passed: the digest now equals start-up's. It fails when either run could not complete, since
/// nothing then vouches for this machine's physics.
pub fn passed(startup: &Result<SelfTestDigest, String>, now: &Result<SelfTestDigest, String>) -> bool {
    matches!((startup, now), (Ok(a), Ok(b)) if a.digest == b.digest)
}

/// The console's line for a self-test that found the thread's floating-point mode other than the default, and reset it
/// first (pe-physics `SelfTestDigest::mode_reset`; @coordinator-opus): the digest is still the default
/// mode's, but something on this thread changed the mode.
fn mode_notice(which: &str) -> String {
    format!(
        "divergence: the floating-point mode was not the default when the {which} self-test ran; it was reset for it, \
         so the digest is the default mode's (a library on the simulation thread changed the mode)"
    )
}

/// The console's line for a self-test that the injected fault fails ([`crate::fault`]): it names the injection and
/// the real digest's verdict, so nobody reads it as a physics fault.
fn injected_notice(at: Frame, f: &InjectedFault, real_failed: bool) -> String {
    let real = if real_failed { "failed too" } else { "passed" };
    format!(
        "divergence: the physics self-test for the desync at frame {} reports Failed BY INJECTION ({}, a deliberate \
         test fault, not a physics fault); the real self-test {real}",
        at.0,
        f.source()
    )
}

/// pe-physics's self-test, in the default floating-point mode, with its error as text.
pub fn self_test_digest() -> Result<SelfTestDigest, String> {
    pe_physics::self_test_digest().map_err(|e| format!("{e:?}"))
}

/// This process's start-up physics self-test (G1; app.md 3 step 5): taken once, on first use, before the hello names
/// it (net.rs), and that one value is both the hello's digest and pe-diverge's start-up digest. pe-physics resets the
/// calling thread's floating-point mode first, so any thread may take it.
#[derive(Clone, Debug)]
pub struct StartupSelfTest {
    pub digest: Result<SelfTestDigest, String>,
    /// When it was taken, in Unix seconds: the hello's `selftest_unix_s`.
    pub unix_s: u64,
}

/// The process's [`StartupSelfTest`], taken at the first call.
pub fn startup_self_test() -> &'static StartupSelfTest {
    static TAKEN: std::sync::OnceLock<StartupSelfTest> = std::sync::OnceLock::new();
    TAKEN.get_or_init(|| {
        let unix_s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        StartupSelfTest { digest: self_test_digest(), unix_s }
    })
}

/// (M2 F6) A world pe-diverge asked to take: the members to ask, in order, and the frame the image must be at or above
/// (none after a recheck answered `NotKept`).
pub(crate) type Take = (Vec<MemberKey>, Option<Frame>);

/// pe-diverge's state on the simulation thread, with the I/O thread it writes bundles through.
pub(crate) struct DivergeLoop {
    pub(crate) d: Diverge,
    /// The self-test digest taken at start-up: at the first step, on the simulation thread.
    startup: Option<Result<SelfTestDigest, String>>,
    /// The bundles' `build` line ([`build_line`]), computed for the first bundle written.
    build: Option<String>,
    io: Option<BundleWriter>,
}

impl DivergeLoop {
    /// `bundles` is the folder fault bundles are written to, by a `pe-io` thread started here; `None` writes none
    /// (each is counted as dropped and logged).
    pub(crate) fn new(me: MemberKey, cfg: Config, bundles: Option<PathBuf>) -> std::io::Result<DivergeLoop> {
        let io = bundles.map(BundleWriter::start).transpose()?;
        Ok(DivergeLoop { d: Diverge::new(me, cfg), startup: None, build: None, io })
    }

    /// The start-up digest, taken now if not yet.
    fn startup(&mut self) -> &Result<SelfTestDigest, String> {
        self.startup.get_or_insert_with(|| startup_self_test().digest.clone())
    }

    /// Replaces the start-up digest: a test's way to make the next self-test differ.
    #[cfg(test)]
    pub(crate) fn set_startup_digest(&mut self, digest: Result<SelfTestDigest, String>) {
        self.startup = Some(digest);
    }

    pub(crate) fn counters(&self) -> &Counters {
        self.d.counters()
    }

    /// Step 1: a Repair-lane message.
    pub(crate) fn receive(
        &mut self,
        from: MemberKey,
        bytes: &[u8],
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        now: HostTime,
        clock: &dyn FrameClock,
    ) -> Result<(), Fault> {
        self.d.receive(from, bytes, replica, agree, now, clock)
    }

    /// Step 5: the pair states this tick (pe-agree's `pair_states()`), then pe-diverge's time, and its actions. Returns
    /// the Repair-lane messages to send, and the world to take, if pe-diverge asked for one ([`Action::TakeWorld`]: the
    /// members to ask in turn, and the frame its image must be at or above).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn step(
        &mut self,
        pairs: &[PairView],
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        now: HostTime,
        clock: &dyn FrameClock,
        injected: Option<&InjectedFault>,
        stats: &mut SimStats,
        notices: &mut Vec<String>,
    ) -> (Vec<Outgoing>, Option<Take>) {
        // `--inject-fault-at`'s fault, once it has fired here: every self-test from then on fails.
        let injected = injected.filter(|f| f.fired());
        let first = self.startup.is_none();
        if self.startup().as_ref().is_ok_and(|d| d.mode_reset) && first {
            stats.self_test_mode_resets += 1;
            notices.push(mode_notice("start-up"));
        }
        self.d.set_members(&agree.present());
        self.d.set_line(agree.line());
        // The tick first: a rung that ended this tick (a recheck's swap) is seen before the pairs that it brought back
        // in step end the episode, so its cure is counted.
        let out = self.d.tick(now, clock, replica, agree);
        self.d.on_pairs(pairs, now);
        // What pe-diverge did, for the log: a handful per desync, none while healthy.
        notices.extend(self.d.events().into_iter().map(|e| format!("divergence: {e:?}")));
        notices.extend(self.d.notes().into_iter().map(|n| format!("divergence: {n}")));
        stats.desync_episodes = self.d.counters().episodes;
        stats.desync_episodes_ended = self.d.counters().episodes_ended;
        let mut take = None;
        for a in self.d.actions() {
            match a {
                Action::RunSelfTest { at } => {
                    let now_digest = self_test_digest();
                    if now_digest.as_ref().is_ok_and(|d| d.mode_reset) {
                        stats.self_test_mode_resets += 1;
                        notices.push(mode_notice(&format!("desync at frame {}'s", at.0)));
                    }
                    let real = passed(self.startup(), &now_digest);
                    stats.self_tests += 1;
                    if !real {
                        stats.self_tests_failed += 1;
                        notices
                            .push(format!("divergence: the physics self-test for the desync at frame {} failed", at.0));
                    }
                    let mut failed = !real;
                    if let Some(f) = injected {
                        stats.self_tests_injected += 1;
                        failed = true;
                        notices.push(injected_notice(at, f, !real));
                    }
                    self.d.self_test_done(failed, now);
                }
                Action::TakeWorld { from, at_least } => take = Some((from, at_least)),
                Action::WriteBundle(mut b) => {
                    stats.bundles_differing_unknown +=
                        u64::from(b.rung == 2 && b.diff_kind == pe_diverge::DiffKind::Unknown);
                    stats.bundles_sets_differ +=
                        u64::from(b.rung == 2 && b.diff_kind == pe_diverge::DiffKind::SetsDiffer);
                    let startup = match self.startup() {
                        Ok(h) => format!("{h:?}"),
                        Err(e) => format!("failed: {e}"),
                    };
                    let name = b.name();
                    // Only a bundle that will be written needs its build line; the first one computes it here, on the
                    // simulation thread (the hello has computed `build_id` already in a session).
                    let mut evidence = None;
                    if self.io.is_some() {
                        // (D7) The episode's first bundle carries the replay evidence. Its makings are copied here,
                        // before a world taken replaces my state, and put together on the writer's thread.
                        if b.rung == 0 && b.state_at_base.is_empty() {
                            evidence = self.d.evidence_makings(&b, replica, agree, clock.rate_hz());
                        }
                        let build = self.build.get_or_insert_with(build_line);
                        b.build = format!("{build}; self-test at start-up {startup}");
                        if let Some(f) = injected {
                            let ball = f.ball().map_or_else(|| "none".into(), |b| format!("{:x}", b.to_u128()));
                            b.build.push_str(&format!(
                                " BY INJECTION: {} changed ball {ball} on this machine, a deliberate test fault",
                                f.source()
                            ));
                        }
                    }
                    match self.io.as_ref().map(|io| io.tx.try_send((b, evidence)).map_err(drop)) {
                        Some(Ok(())) => stats.bundles += 1,
                        Some(Err(())) | None => {
                            stats.bundles_dropped += 1;
                            notices.push(format!("divergence: fault bundle {name} not written"));
                        }
                    }
                }
            }
        }
        (out, take)
    }
}

/// A bundle to write, with the makings of the replay evidence it is to carry.
type Job = (Box<FaultBundle>, Option<EvidenceMakings>);

/// The I/O thread for fault bundles (app.md 1): a bounded queue, and a `pe-io` thread writing each under its name.
/// Dropping it closes the queue and waits for what is queued to be written (shutdown, app.md 4).
struct BundleWriter {
    tx: SyncSender<Job>,
    thread: Option<JoinHandle<()>>,
}

impl BundleWriter {
    fn start(dir: PathBuf) -> std::io::Result<BundleWriter> {
        let (tx, rx) = sync_channel::<Job>(BUNDLE_QUEUE);
        let thread = std::thread::Builder::new().name("pe-io".into()).spawn(move || {
            for (mut b, evidence) in rx {
                if evidence.is_some_and(|e| !e.fill(&mut b)) {
                    crate::err!("divergence: fault bundle {} goes without the state to replay it from", b.name());
                }
                let path = dir.join(b.name());
                let written = b.encode().map_err(|e| format!("{e:?}")).and_then(|bytes| {
                    std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, &bytes)).map_err(|e| e.to_string())
                });
                match written {
                    Ok(()) => crate::err!("divergence: fault bundle written to {}", path.display()),
                    Err(e) => crate::err!("divergence: fault bundle {} not written: {e}", path.display()),
                }
            }
        })?;
        Ok(BundleWriter { tx, thread: Some(thread) })
    }
}

impl Drop for BundleWriter {
    fn drop(&mut self) {
        // Closing the queue ends the thread's loop once it has written what is queued.
        let (closed, _) = sync_channel(0);
        drop(std::mem::replace(&mut self.tx, closed));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The same digest passes; a changed digest, or a self-test that could not run, fails (@coordinator-opus).
    #[test]
    fn a_changed_digest_fails() {
        let now = self_test_digest();
        assert!(passed(&now, &self_test_digest()));
        // pe-physics's own test shows a perturbed scene gives another digest; here, any other digest fails.
        let other = Ok(SelfTestDigest { digest: pe_physics::CheckHash([0x5a; 32]), mode_reset: false });
        assert_ne!(other, now);
        assert!(!passed(&other, &now));
        assert!(!passed(&Err("no".into()), &now));
    }

    /// A bundle goes to the I/O thread and lands in the folder; dropping the writer waits for it.
    #[test]
    fn a_bundle_is_written_by_the_io_thread() {
        // Beside the test binary, in the cargo target folder: no working files on C: (team rule).
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap().join(format!("pe-app-bundles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let b = FaultBundle { at: Frame(240), ..FaultBundle::default() };
        let name = b.name();
        let w = BundleWriter::start(dir.clone()).unwrap();
        w.tx.try_send((Box::new(b.clone()), None)).unwrap();
        drop(w);
        let bytes = std::fs::read(dir.join(&name)).expect("written");
        assert_eq!(FaultBundle::decode(&bytes).unwrap(), b);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
