//! Opening My Domain without its scripts (logic.md 6.2c;
//! @ticket:primordial-engine/a-saved-domain-and-a-saved-object-keep-their-scr): the way back when a script makes the
//! home unplayable.
//!
//! - **The hold is the domain's own state** (pe-world's `ScriptsHeld`), so every member sees it and the world refuses every
//!   commit while it is there. [`Switch`] says whether it is, and takes it away for an admin.
//! - **A player asks for it** (`session::Want::WithoutScripts`), **or a crash does:** [`Mark`] is a file in the home's folder
//!   that is there from before a script can start until it has run for [`QUIET`]. An opening that finds it follows a game that
//!   ended without closing the home, so that one is held. A normal end takes it away, and so does Windows shutting down or
//!   logging off ([`watch_for_shutdown`]).
//! - **Before, not after:** a script that hangs or crashes the game in its first step leaves nobody to write the mark. So
//!   this machine writes it before it sends a commit or its vote for one ([`pe_api::queue::EditQueue::before_code`]), and
//!   before it hands the runner a module ([`crate::builds::Builder::before_run`]). [`follow`] adds the commits of others
//!   that wait, on a thread that never builds.
//! - **It holds for that opening alone:** no save has it, and the next one starts the scripts again.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use pe_seams::world_api::{ApplyOpts, WorldApi};
use pe_seams::{MemberKey, Version};
use pe_world::script::AssetId;
use pe_world::{WorldSnapshot, perm};

use crate::api::ApiShared;
use crate::builds::BuildThread;

/// The mark's file, in the home's folder.
pub const MARK: &str = "scripts.started";
/// How long a script has to run before a crash is no longer laid to it.
pub const QUIET: Duration = Duration::from_secs(60);
/// How long [`follow`] waits for a snapshot before it looks whether to stop.
const LOOK: Duration = Duration::from_millis(250);

/// The mark of one session of the home (module doc). The caller holds the home's lock.
pub struct Mark {
    path: PathBuf,
    state: Mutex<MarkState>,
}

#[derive(Default)]
struct MarkState {
    until: Option<Instant>,
    ended: bool,
}

type Marks = Mutex<Vec<Weak<Mark>>>;

/// The marks of the sessions that run, for a shutdown.
static MARKS: Marks = Mutex::new(Vec::new());

impl Mark {
    /// The mark in the home's folder `dir`, and whether the last session there left one: the game ended without closing
    /// the home. That one is taken away.
    pub fn open(dir: &Path) -> (Arc<Mark>, bool) {
        let mark = Arc::new(Mark { path: dir.join(MARK), state: Mutex::default() });
        let left = mark.path.exists();
        mark.remove();
        let mut all = MARKS.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|m| m.strong_count() > 0);
        all.push(Arc::downgrade(&mark));
        (mark, left)
    }

    /// A script may start from `now` on, or has just started.
    pub fn started(&self, now: Instant) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.ended {
            return;
        }
        if s.until.replace(now + QUIET).is_none() {
            // On the disk at once: a script may stop the whole PC.
            let written = std::fs::File::create(&self.path).and_then(|mut f| {
                f.write_all(b"This file is here while a script of this domain has just started.\n")?;
                f.sync_all()
            });
            if let Err(e) = written {
                crate::err!("home: {} couldn't be written ({e}): a crash now won't be noticed", self.path.display());
            }
        }
    }

    /// Takes the mark away once [`QUIET`] has passed at `now`.
    pub fn look(&self, now: Instant) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.until.is_some_and(|t| now >= t) {
            s.until = None;
            self.remove();
        }
    }

    /// The session ends as it should: the mark goes, for good.
    pub fn end(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (s.until, s.ended) = (None, true);
        self.remove();
    }

    fn remove(&self) {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                crate::err!("home: {} couldn't be deleted ({e})", self.path.display())
            }
            _ => {}
        }
    }
}

/// What of the scripts was there at the last look.
#[derive(Default)]
struct Starts {
    last: Option<Arc<WorldSnapshot>>,
    seen: BTreeMap<AssetId, Version>,
    /// A commit waits for its votes, so its script may start any time.
    waits: bool,
}

impl Starts {
    /// Whether one has started since the last look, at a new `snap`. While no script changes it costs a look at what waits.
    fn look(&mut self, snap: &Arc<WorldSnapshot>) -> bool {
        self.waits = snap.pending().values().any(|p| p.void.is_none());
        if self.last.replace(snap.clone()).is_some_and(|l| std::ptr::eq(l.modules(), snap.modules())) {
            return false;
        }
        let now: BTreeMap<AssetId, Version> = snap.modules().iter().map(|(a, m)| (*a, m.version)).collect();
        let started = now.iter().any(|(a, v)| self.seen.get(a) != Some(v));
        self.seen = now;
        started
    }

    /// Keeps `mark` at `now`, when `new` has come since the last turn or nothing has. Its minute only runs out at a new
    /// snapshot: while none comes the simulation stands still, maybe in a script, and the player may end the game.
    fn turn(&mut self, mark: &Mark, new: Option<&Arc<WorldSnapshot>>, now: Instant) {
        if new.is_some_and(|s| self.look(s)) || self.waits {
            mark.started(now);
        }
        if new.is_some() {
            mark.look(now);
        }
    }
}

/// Keeps `mark` by the snapshots pe-app publishes (`shared`): it is there while a commit waits and for [`QUIET`] after each
/// start. A thread of its own, since the ones that build look at nothing for minutes.
pub fn follow(mark: Arc<Mark>, shared: Arc<ApiShared>) -> std::io::Result<BuildThread> {
    watch_for_shutdown();
    BuildThread::spawn("pe-script-mark", 256 << 10, move |stop| {
        let mut starts = Starts::default();
        let (mut seen, snap) = shared.wait_newer(0, Duration::ZERO);
        starts.turn(&mark, Some(&snap), Instant::now());
        while !stop.load(Ordering::Acquire) {
            let (published, snap) = shared.wait_newer(seen, LOOK);
            starts.turn(&mark, (published != seen).then_some(&snap), Instant::now());
            seen = published;
        }
    })
}

/// The player ends the game by ending the PC's session: no crash.
#[cfg_attr(not(windows), allow(dead_code))]
fn all_end(marks: &Marks) {
    let all: Vec<_> = marks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
    for m in all {
        m.end();
    }
}

/// Whether the domain a session is in has its scripts held back, for its page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Held {
    /// Its scripts run, or start as they are built.
    #[default]
    No,
    /// It was opened without them.
    Yes {
        /// Because this machine's last session of it ended in a crash.
        after_crash: bool,
        /// Whether this machine's member may start them.
        may_start: bool,
    },
}

/// One session's view of the hold, and its button (module doc).
pub struct Switch {
    shared: Arc<ApiShared>,
    api: Arc<dyn WorldApi>,
    me: MemberKey,
    after_crash: bool,
}

impl Switch {
    pub fn new(shared: Arc<ApiShared>, api: Arc<dyn WorldApi>, me: MemberKey, after_crash: bool) -> Switch {
        Switch { shared, api, me, after_crash }
    }

    pub fn held(&self) -> Held {
        let snap = self.shared.newest();
        match snap.scripts_held() {
            None => Held::No,
            Some(_) => {
                let may_start = snap.perms(self.me).is_some_and(|p| p & perm::ADMIN != 0);
                Held::Yes { after_crash: self.after_crash, may_start }
            }
        }
    }

    /// Starts the domain's scripts, for the player at the controls: takes the hold away. It returns at once; a refusal is
    /// logged, and [`Switch::held`] then still says `Yes`.
    pub fn start(&self) {
        let snap = self.shared.newest();
        let Some(tx) = start_tx(&snap) else { return };
        let (api, caller) = (self.api.clone(), crate::spawn::person(self.me));
        let job = move || match api.apply(&caller, tx, &ApplyOpts::default()) {
            Ok(o) if o.refusal.is_none() => crate::out!("scripts: started by the player"),
            Ok(o) => crate::err!("pe-app: the scripts weren't started: {:?}", o.refusal),
            Err(e) => crate::err!("pe-app: the scripts weren't started: {e:?}"),
        };
        if let Err(e) = std::thread::Builder::new().name("pe-start-scripts".into()).spawn(job) {
            crate::err!("pe-app: the scripts weren't started: {e}");
        }
    }
}

/// The edit that takes the hold away, if there is one.
pub fn start_tx(snap: &WorldSnapshot) -> Option<pe_seams::world_api::Transaction> {
    let id = pe_seams::world_api::ObjectId::from(snap.scripts_held()?).to_string();
    let op = serde_json::json!({ "op": "remove", "id": id, "component": "ScriptsHeld" });
    serde_json::from_value(serde_json::json!({ "label": "Start the scripts", "ops": [op] })).ok()
}

/// Hears Windows end the PC's session, once per process: Windows tells windows, so a thread keeps one that is never shown.
/// Elsewhere a shutdown reaches [`crate::console`] as a signal, which ends the game as it should.
#[cfg(windows)]
pub fn watch_for_shutdown() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let started = std::thread::Builder::new().name("pe-shutdown".into()).spawn(os::run);
        if let Err(e) = started {
            crate::err!("pe-app: Windows shutting down won't be heard: {e}");
        }
    });
}

#[cfg(not(windows))]
pub fn watch_for_shutdown() {}

#[cfg(windows)]
mod os {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW, WM_ENDSESSION, WNDCLASSW,
    };

    unsafe extern "system" fn hears(w: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // 0 is a shutdown another program called off.
        if message == WM_ENDSESSION && wparam != 0 {
            super::all_end(&super::MARKS);
            return 0;
        }
        // SAFETY: Windows' own arguments, handed on.
        unsafe { DefWindowProcW(w, message, wparam, lparam) }
    }

    pub fn run() {
        let name: Vec<u16> = "pe-shutdown\0".encode_utf16().collect();
        // SAFETY: plain Win32 calls: `name` and `class` outlive the loop, and the window belongs to this thread. An
        // ordinary window without a style is never shown; a message-only one wouldn't be told.
        unsafe {
            let class = WNDCLASSW { lpfnWndProc: Some(hears), lpszClassName: name.as_ptr(), ..std::mem::zeroed() };
            let null = std::ptr::null_mut;
            let made = RegisterClassW(&class) != 0
                && !CreateWindowExW(0, name.as_ptr(), name.as_ptr(), 0, 0, 0, 0, 0, null(), null(), null(), null())
                    .is_null();
            if !made {
                crate::err!("pe-app: Windows shutting down won't be heard: {}", std::io::Error::last_os_error());
                return;
            }
            let mut m: MSG = std::mem::zeroed();
            while GetMessageW(&mut m, null(), 0, 0) > 0 {
                DispatchMessageW(&m);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pe-app-held-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The mark is there for a minute after each start, counted from the last, and only a session that ended without
    /// closing leaves one.
    #[test]
    fn a_crash_within_a_minute_of_a_start_leaves_the_mark() {
        let (d, now) = (dir("mark"), Instant::now());
        let there = || d.join(MARK).exists();
        let (m, left) = Mark::open(&d);
        assert!(!left && !there(), "a home that never crashed");
        m.started(now);
        assert!(there());
        m.look(now + QUIET / 2);
        m.started(now + QUIET / 2);
        m.look(now + QUIET);
        assert!(there(), "the minute starts over with each script");
        m.look(now + QUIET + QUIET / 2);
        assert!(!there(), "a quiet minute");
        m.started(now + 2 * QUIET);
        drop(m);
        let (m, left) = Mark::open(&d);
        assert!(left && !there(), "the crash is said once");
        m.started(now);
        m.end();
        m.started(now);
        assert!(!there(), "a normal end, and nothing after it");
        assert!(!Mark::open(&d).1);
        let _ = std::fs::remove_dir_all(d);
    }

    /// The mark is there as soon as a commit waits, so before its script's first step, and also while this machine is busy
    /// building another. Then it stays for the script's first minute. Red: marked once the script runs.
    #[test]
    fn the_mark_is_there_before_a_script_starts() {
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        use pe_seams::{Class, Frame, Hash, Outcome};
        use pe_world::edit::{Actor, AssetTarget, Op, Transaction};
        use pe_world::script::{pack_source, tag_desc};
        let d = dir("before");
        let there = || d.join(MARK).exists();
        let keys = TestKeys::new(1, 2);
        let mut w = pe_world::World::new(1, pe_world::BlobStore::default());
        // Two voters, so the commit waits for the second.
        for k in 0..2 {
            w.set_member(keys.key(k), perm::EDITOR);
        }
        let me = keys.key(1);
        let facts = crate::api::Facts {
            world_name: "My Domain".into(),
            line: pe_seams::LineId::origin(),
            rate: pe_seams::SimRate::DEFAULT,
            me: Some(me),
        };
        let ports = crate::api::Ports::new(w.snapshot(Frame(1)), facts, || {});
        let (mark, _) = Mark::open(&d);
        let thread = follow(mark.clone(), ports.shared.clone()).unwrap();
        std::thread::sleep(2 * LOOK);
        assert!(!there(), "no script");

        let archive = pack_source(&[("src/lib.rs", b"// it hangs in its first step\n".as_slice())]).unwrap();
        let v = Hash(pe_world::BlobRef::of(&archive).hash);
        let [toolchain, sdk, module] = [1, 2, 3].map(|n| Hash([n; 32]));
        let commit = Op::commit_script(AssetTarget::New(0), None, archive.into(), toolchain, sdk, module, 1);
        let ops = vec![Op::Register { components: vec![tag_desc(&v)], modes: vec![] }, commit];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let e = EntryBuilder::new(&keys, 0).next(Class::Edit, Frame(1), bytes::Bytes::from(tx.encode()));
        assert!(matches!(w.apply_edit(Frame(1), &e).0, Outcome::Applied { .. }));
        w.end_frame(Frame(1));
        assert!(w.modules().is_empty() && w.pending().len() == 1);
        // The last snapshot there ever is.
        ports.shared.keep(w.snapshot(Frame(2)));
        let until = Instant::now() + Duration::from_secs(20);
        while !there() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(there(), "a commit waits");
        thread.stop();

        // The minute counts from its start, however long it waited, and from each new version's.
        let mut starts = Starts::default();
        assert!(!starts.look(&w.snapshot(Frame(2))) && starts.waits);
        let asset = *w.pending().keys().next().unwrap();
        let ops = vec![Op::AttestBuild { script: asset, version: v, module }];
        let e = EntryBuilder::new(&keys, 1).next(
            Class::Edit,
            Frame(2),
            bytes::Bytes::from(Transaction { ops, ..tx }.encode()),
        );
        assert!(matches!(w.apply_edit(Frame(2), &e).0, Outcome::Applied { .. }));
        w.end_frame(Frame(2));
        assert!(starts.look(&w.snapshot(Frame(3))) && !starts.waits, "it starts");
        assert!(!starts.look(&w.snapshot(Frame(4))), "it runs");

        // No snapshot for a minute: it hangs, and the mark stays for whoever ends the game now.
        let (mut starts, t0) = (Starts::default(), Instant::now());
        starts.turn(&mark, Some(&w.snapshot(Frame(4))), t0);
        starts.turn(&mark, None, t0 + 2 * QUIET);
        assert!(there(), "the simulation stands still");
        starts.turn(&mark, Some(&w.snapshot(Frame(5))), t0 + 2 * QUIET);
        assert!(!there(), "it went on");
        mark.end();
        let _ = std::fs::remove_dir_all(d);
    }

    /// A shutdown ends every mark there is, and each session's is among them.
    #[test]
    fn a_shutdown_is_no_crash() {
        let d = dir("shutdown");
        let (m, _) = Mark::open(&d);
        m.started(Instant::now());
        // (A list of its own: the other tests' marks stay as they are.)
        let mine = Arc::downgrade(&m);
        assert!(MARKS.lock().unwrap().iter().any(|w| w.ptr_eq(&mine)));
        all_end(&Mutex::new(vec![mine]));
        assert!(!d.join(MARK).exists());
        let _ = std::fs::remove_dir_all(d);
    }

    /// An admin's press takes the hold away; a member who isn't one is told so.
    #[test]
    fn only_an_admin_starts_the_scripts() {
        use pe_world::preset::home::home_on;
        let line = pe_seams::LineId(pe_seams::Hash([7; 32]));
        let blobs = pe_world::BlobStore::default();
        let content = pe_world::content::Content::default();
        let mut w = home_on(line, 5, blobs, pe_seams::Pos::ORIGIN, &content).unwrap().world;
        let [admin, member] = [MemberKey([1; 32]), MemberKey([2; 32])];
        w.set_member(admin, perm::EDIT | perm::ADMIN);
        w.set_member(member, perm::EDIT);
        let switch = |w: &pe_world::World, me| {
            let facts = crate::api::Facts {
                world_name: "My Domain".into(),
                line,
                rate: pe_seams::SimRate::DEFAULT,
                me: Some(me),
            };
            let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts, || {});
            Switch::new(ports.shared.clone(), ports.api(), me, true)
        };
        assert_eq!(switch(&w, admin).held(), Held::No);
        assert!(start_tx(&w.snapshot(pe_seams::Frame(0))).is_none());
        w.hold_scripts().unwrap();
        assert_eq!(switch(&w, admin).held(), Held::Yes { after_crash: true, may_start: true });
        assert_eq!(switch(&w, member).held(), Held::Yes { after_crash: true, may_start: false });
        let tx = start_tx(&w.snapshot(pe_seams::Frame(0))).expect("an edit");
        let dry = ApplyOpts { mode: pe_seams::world_api::Mode::DryRun, ..Default::default() };
        let refusal = |me| {
            let s = switch(&w, me);
            s.api.apply(&crate::spawn::person(me), tx.clone(), &dry).expect("an answer").refusal.map(|r| r.code)
        };
        assert_eq!(refusal(admin), None);
        assert_eq!(refusal(member), Some(pe_seams::world_api::RefusalCode::NotPermitted));
    }
}
