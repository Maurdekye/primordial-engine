//! (Domain browser M2, Q6 slice 3a) Answering browse requests (app.md 4.3; transport.md 6.9; design
//! api-eng/q6/design.md 5): a player who isn't a member lists this domain's top-level objects and copies one out.
//!
//! pe-net carries the request (its own connection, never a peer) and raises it in the lifecycle; the session's net
//! hook hands it to [`Serve`], whose worker thread answers from the session's newest published snapshot, never on the
//! simulation or network thread, and hands the reply back for the hook to send.
//!
//! A request is judged by [`answer`]:
//! - **One answer for every reason the domain won't answer** (`Unavailable`): not browsable, this machine doesn't
//!   answer browse requests ([`answers`]), its world isn't in, another line or another build. So nothing is probed
//!   (fable-reviewer's condition 2).
//! - **A key this replica holds as removed for cause** (a kick or a split) gets `Unavailable` for the list and for
//!   every copy but of an object it protected itself (the coordinator's amendment, option (b)). A removed player
//!   under a new key isn't blocked: keys are free.
//! - **A copy is judged as an actor with no role** (condition 1): only an object's owner may copy it while it, or
//!   anything under it, is protected (world-model.md 7.8; `copy_blocked_by`), and `Protected` names nobody
//!   (condition 3). The owner is told by the requester's TLS key, which it can't fake.
//! - **The list shows what the My Domain page's tab shows and no more** (condition 6): content roots without the
//!   home's scenery, hands or bodies, each with its name, glyph, place, and whether it is protected and whether its
//!   copy can be placed. Nothing about the players there.
//! - **Sizes before the download** (condition 5): a copy the take-out's insert wouldn't take
//!   (`pe_api::edit::insert_fits`, judged from the blob references alone) is listed as not placeable and refused
//!   `TooLarge` unsent.
//! - **The cost** (@engine-architect's and @design-reviewer's Medium): a list reads each root's shape (its blob
//!   references and protection) without copying a blob, and is reused for [`LIST_FRESH`]; only an `Object` copies, and
//!   only once its shape fits. The worker runs below normal priority.
//! - **A local trace** (condition 4): each copy served is noted in [`Log`] on this machine only, never in the world.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use pe_net::browse::{Ask, Body, Entry, MAX_COPY, MAX_LIST, Refused, Reply, Request};
use pe_seams::{MemberKey, ObjectId, Pos};
use pe_world::WorldSnapshot;
use pe_world::content::ContentError;

use crate::mydomain::{Glyph, Key, copy_blocked_by, live_items};

/// How long a list is reused, whatever the world did since: it is for display, and a copy is judged afresh.
pub const LIST_FRESH: Duration = Duration::from_secs(1);

/// Requests waiting for the worker; past it, a request is answered `Busy` at once.
pub const QUEUE: usize = 16;

/// The local setting's file, beside the machine's identity: "this machine answers browse requests" (fable-reviewer's
/// addition: no rule obliges a member to serve). On by default; the file says `off` to turn it off.
pub const ANSWERS_FILE: &str = "answers-browse.txt";
/// The served-copy log's file, beside the machine's identity.
pub const LOG_FILE: &str = "copies-taken.txt";
/// The most lines the log keeps: repeats of one key and object fold into one line with a count.
pub const LOG_MAX: usize = 1000;

static ANSWERS: AtomicBool = AtomicBool::new(true);
/// The folder the setting was read from, where a change is written (none: a change isn't kept).
static ANSWERS_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Whether this machine answers browse requests (the local setting; on unless turned off).
pub fn answers() -> bool {
    ANSWERS.load(Ordering::Relaxed)
}

/// Reads the local setting from `dir` (on without a file, or with anything but `off`); a change is written there.
pub fn load_answers(dir: &Path) {
    let off = std::fs::read_to_string(dir.join(ANSWERS_FILE)).is_ok_and(|t| t.trim() == "off");
    ANSWERS.store(!off, Ordering::Relaxed);
    let _ = ANSWERS_DIR.set(dir.to_path_buf());
}

/// Sets the local setting (the Sessions page's switch), and writes it where it was read from. The session's hook
/// offers or withdraws the browse connection at its next once-a-second look.
pub fn set_answers(on: bool) -> std::io::Result<()> {
    ANSWERS.store(on, Ordering::Relaxed);
    match ANSWERS_DIR.get() {
        Some(dir) => std::fs::write(dir.join(ANSWERS_FILE), if on { "on\n" } else { "off\n" }),
        None => Ok(()),
    }
}

/// What the session's net hook keeps current, once a second: what a request is judged by.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// The agreed world says browsable.
    pub browsable: bool,
    /// There is an agreed world: its world is in.
    pub ready: bool,
    /// Keys removed for cause (a kick or a split) that this replica holds.
    pub removed: BTreeSet<MemberKey>,
    /// (The Private item) The agreed world isn't open to anyone: only a key it admits, or a member, is answered.
    pub private: bool,
    /// The keys such a world admits here besides its members (`address::WorldAccess::admitted`).
    pub admitted: BTreeSet<MemberKey>,
    /// The session's members now: a member isn't judged by the list, as at a join (@engine-architect's L1).
    pub members: BTreeSet<MemberKey>,
}

/// What a session's answers are built from, fixed for its life.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    /// This build's id, which a request must name (the hello's).
    pub build: Vec<u8>,
    /// The session's line, which a request must name: its card's (`StatusCard::line`, the genesis line).
    pub line: [u8; 32],
    /// The home's scenery, never listed or copied.
    pub exclude: Vec<ObjectId>,
}

/// The glyph's code on the wire.
pub fn glyph_code(g: Glyph) -> u8 {
    match g {
        Glyph::Box => 1,
        Glyph::Sphere => 2,
        Glyph::Capsule => 3,
        Glyph::Folder => 4,
        Glyph::Other => 0,
    }
}

/// The glyph of a code on the wire (an unknown one is `Other`).
pub fn glyph_of(code: u8) -> Glyph {
    match code {
        1 => Glyph::Box,
        2 => Glyph::Sphere,
        3 => Glyph::Capsule,
        4 => Glyph::Folder,
        _ => Glyph::Other,
    }
}

/// Whether a copy of this shape can be placed by a take-out: the insert's own rule (`pe_api::edit::insert_fits`) on
/// its blob references, which bounds it well under pe-net's `MAX_COPY`. Never one that names a file or a drawn mesh past
/// what an edit carries: a visitor who hasn't joined can't fetch its bytes, so it would be a broken object (blobs.md 2a).
fn placeable(shape: &pe_world::content::Shape) -> bool {
    use pe_world::{components::BuiltinMesh, inline::is_carried};
    let here =
        |(b, sim): &(pe_world::BlobRef, bool)| b.len == 0 || is_carried(b, *sim) || BuiltinMesh::named(b).is_some();
    !shape.files && shape.blobs.iter().all(here) && pe_api::edit::insert_fits(&shape.blobs).is_ok()
}

/// The list: each content root (not `exclude`, not a member's hand or body), as the My Domain page's tab shows it,
/// at most `MAX_LIST`.
pub fn list(snap: &WorldSnapshot, exclude: &[ObjectId]) -> Vec<Entry> {
    // Live roots only, then the cap, so the cap counts only what is listed (browser-eng's L2).
    live_items(snap, exclude, Pos::ORIGIN)
        .into_iter()
        .filter_map(|i| {
            let Key::Live(id) = i.key else { return None };
            // Its shape, read without copying a blob.
            let shape = snap.content_shape(id);
            // One that isn't all here can be asked for: whoever asks reads why there is no copy.
            let not_here = matches!(shape, Err(ContentError::Part | ContentError::Guess));
            let shape = shape.ok();
            let protected = !not_here && shape.as_ref().is_none_or(|s| s.protected);
            let placeable = not_here || shape.as_ref().is_some_and(placeable);
            let cm = |m: f64| (m * 100.0).round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            Some(Entry {
                id: id.to_u128(),
                name: i.name,
                at_cm: [cm(i.at[0]), cm(i.at[1])],
                glyph: glyph_code(i.glyph),
                protected,
                placeable,
                files: shape.is_some_and(|s| s.files),
            })
        })
        .take(MAX_LIST)
        .collect()
}

/// A request's answer from `snap`, by `st` and `ctx`, to `key`, with `on` the local setting: the reply's body, and the
/// name of the object copied, if one was.
pub fn answer(
    snap: &WorldSnapshot,
    st: &State,
    ctx: &Ctx,
    on: bool,
    key: MemberKey,
    req: &Request,
    label: &str,
) -> (Body, Option<String>) {
    let no = |r| (Body::Refused(r), None);
    if !st.browsable || !on || !st.ready || req.line != ctx.line || req.build != ctx.build {
        return no(Refused::Unavailable);
    }
    // (The Private item) Such a domain answers a key it admits (invited, an admin, a friend) or a member; anyone else
    // gets the one answer, as for every other reason (Q6 condition 2: nothing is probed).
    if st.private && !st.admitted.contains(&key) && !st.members.contains(&key) {
        return no(Refused::Unavailable);
    }
    let removed = st.removed.contains(&key);
    match req.ask {
        // (Private) The machine-wide ask is the hook's (`net::MemberHook::on_browse`); pe-net never sends it on a
        // browse connection.
        Ask::Here => no(Refused::Unavailable),
        Ask::List if removed => no(Refused::Unavailable),
        Ask::List => (Body::List { label: label.into(), roots: list(snap, &ctx.exclude) }, None),
        Ask::Object(o) => {
            let id = ObjectId::from_u128(o);
            // A removed key may copy only an object it protected itself; anything else is the one answer.
            if removed && snap.protected_by(id) != Some(key) {
                return no(Refused::Unavailable);
            }
            if id.is_none() || ctx.exclude.contains(&id) || !snap.content_roots(&ctx.exclude).contains(&id) {
                return no(Refused::Unknown);
            }
            // Its shape first, so nothing too large to place is copied at all.
            let shape = match snap.content_shape(id) {
                Ok(shape) => shape,
                Err(ContentError::Part | ContentError::Guess) => return no(Refused::NotHere),
                Err(_) => return no(Refused::Unknown),
            };
            if !placeable(&shape) {
                return no(if shape.files { Refused::Files } else { Refused::TooLarge });
            }
            let Ok(piece) = snap.content(&[id], Pos::ORIGIN, Some(key)) else { return no(Refused::Unknown) };
            if copy_blocked_by(&piece, Some(key)).is_some() {
                return no(Refused::Protected);
            }
            let bytes = piece.encode();
            if bytes.len() > MAX_COPY {
                return no(Refused::TooLarge);
            }
            (Body::Object(bytes.into()), Some(snap.name(id).unwrap_or_default()))
        }
    }
}

/// One line of the served-copy log: who took a copy of what, how often, and when last (Unix seconds).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Served {
    pub key: MemberKey,
    pub name: String,
    pub count: u32,
    pub last_unix_s: u64,
}

/// "Copies taken from this machine" (fable-reviewer's condition 4): on this machine only, in a file beside its
/// identity, at most [`LOG_MAX`] lines, newest first; repeats of one key and object fold into one line with a count,
/// so small repeated copies can't push others out.
#[derive(Debug, Default)]
pub struct Log {
    path: Option<PathBuf>,
    lines: Mutex<VecDeque<Served>>,
}

impl Log {
    /// A log kept in memory only (tests, or no identity folder).
    pub fn memory() -> Log {
        Log::default()
    }

    /// The log in `dir`, read back from its file if there is one (lines it can't read are skipped).
    pub fn at(dir: &Path) -> Log {
        let path = dir.join(LOG_FILE);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let lines = text.lines().filter_map(Self::read_line).take(LOG_MAX).collect();
        Log { path: Some(path), lines: Mutex::new(lines) }
    }

    fn read_line(l: &str) -> Option<Served> {
        let mut f = l.splitn(4, '\t');
        let key = MemberKey(crate::recent::unhex32(f.next()?)?);
        let count = f.next()?.parse().ok()?;
        let last_unix_s = f.next()?.parse().ok()?;
        Some(Served { key, count, last_unix_s, name: f.next()?.to_string() })
    }

    /// Notes a copy of `name` taken by `key` now.
    pub fn note(&self, key: MemberKey, name: &str) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        self.note_at(key, name, now);
    }

    fn note_at(&self, key: MemberKey, name: &str, now: u64) {
        let mut l = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        let mut line = match l.iter().position(|s| s.key == key && s.name == name) {
            Some(i) => l.remove(i).unwrap_or_else(|| Served { key, name: name.into(), count: 0, last_unix_s: now }),
            None => Served { key, name: name.into(), count: 0, last_unix_s: now },
        };
        line.count = line.count.saturating_add(1);
        line.last_unix_s = now;
        l.push_front(line);
        l.truncate(LOG_MAX);
        if let Some(p) = &self.path {
            let text: String = l
                .iter()
                .map(|s| {
                    let name: String = s.name.chars().filter(|c| *c != '\t' && *c != '\n' && *c != '\r').collect();
                    format!("{}\t{}\t{}\t{name}\n", crate::recent::hex32(&s.key.0), s.count, s.last_unix_s)
                })
                .collect();
            if let Err(e) = std::fs::write(p, text) {
                crate::err!("browse: the served-copy log wasn't written ({}): {e}", p.display());
            }
        }
    }

    /// The log's lines, newest first.
    pub fn lines(&self) -> Vec<Served> {
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }

    /// Its newest `n` lines, and how many there are in all (the page reads this each frame).
    pub fn newest(&self, n: usize) -> (Vec<Served>, usize) {
        let l = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        (l.iter().take(n).cloned().collect(), l.len())
    }
}

static LOG: std::sync::OnceLock<Arc<Log>> = std::sync::OnceLock::new();

/// Installs this machine's log (main, once, from its identity's folder).
pub fn install_log(dir: &Path) {
    let _ = LOG.set(Arc::new(Log::at(dir)));
}

/// This machine's log; in memory only if none was installed.
pub fn log() -> Arc<Log> {
    LOG.get_or_init(|| Arc::new(Log::memory())).clone()
}

/// A session's browse server: the net hook gives it requests and takes its answers; its worker thread answers from
/// the session's newest snapshot once [`Serve::attach`]ed.
pub struct Serve {
    state: Mutex<State>,
    jobs: Mutex<VecDeque<(u64, MemberKey, Request)>>,
    wake: Condvar,
    answers: Mutex<Vec<(u64, Reply)>>,
    stop: AtomicBool,
    attached: AtomicBool,
    log: Arc<Log>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Lists this server built (a list reused builds nothing); its own, so other servers' don't count.
    built: std::sync::atomic::AtomicUsize,
}

impl Serve {
    pub fn new(log: Arc<Log>) -> Arc<Serve> {
        Arc::new(Serve {
            state: Mutex::new(State::default()),
            jobs: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            answers: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            attached: AtomicBool::new(false),
            log,
            worker: Mutex::new(None),
            built: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    /// The hook's view of the world, once a second.
    pub fn set_state(&self, st: State) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = st;
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether its worker runs, so browsable may be offered.
    pub fn attached(&self) -> bool {
        self.attached.load(Ordering::Acquire) && !self.stop.load(Ordering::Acquire)
    }

    fn answer_now(&self, conn: u64, id: u32, r: Refused) {
        self.answers.lock().unwrap_or_else(|e| e.into_inner()).push((conn, Reply { id, body: Body::Refused(r) }));
    }

    /// A request on browse connection `conn` from `key`: queued for the worker, or answered at once (`Unavailable`
    /// with no worker, `Busy` with [`QUEUE`] waiting).
    pub fn request(&self, conn: u64, key: MemberKey, req: Request) {
        if !self.attached() {
            return self.answer_now(conn, req.id, Refused::Unavailable);
        }
        let mut q = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() >= QUEUE {
            drop(q);
            return self.answer_now(conn, req.id, Refused::Busy);
        }
        q.push_back((conn, key, req));
        self.wake.notify_one();
    }

    /// Browse connection `conn` closed: its waiting request is dropped.
    pub fn closed(&self, conn: u64) {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).retain(|j| j.0 != conn);
    }

    /// The answers ready, for the hook to send.
    pub fn take_answers(&self) -> Vec<(u64, Reply)> {
        std::mem::take(&mut *self.answers.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Starts the worker on the session's published snapshots. Once only.
    pub fn attach(self: &Arc<Self>, shared: Arc<crate::api::ApiShared>, ctx: Ctx, label: String) {
        let mut w = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if w.is_some() {
            return;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new().name("pe-browse-serve".into()).spawn(move || {
            // Below the simulation, render and network threads (a member may be in VR).
            crate::world::lower_priority();
            // A list, reused for `LIST_FRESH`.
            let mut cached: Option<(std::time::Instant, Vec<Entry>)> = None;
            loop {
                let job = {
                    let mut q = me.jobs.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if me.stop.load(Ordering::Acquire) {
                            return;
                        }
                        if let Some(j) = q.pop_front() {
                            break j;
                        }
                        q = me.wake.wait_timeout(q, Duration::from_millis(500)).unwrap_or_else(|e| e.into_inner()).0;
                    }
                };
                let (conn, key, req) = job;
                let snap = shared.wait_newer(0, Duration::ZERO).1;
                let st = me.state();
                let (body, copied) = match req.ask {
                    Ask::List if st.browsable && answers() && st.ready && !st.removed.contains(&key) => {
                        let fresh = (req.line == ctx.line && req.build == ctx.build).then(|| match &cached {
                            Some((at, roots)) if at.elapsed() < LIST_FRESH => roots.clone(),
                            _ => {
                                me.built.fetch_add(1, Ordering::Relaxed);
                                let roots = list(&snap, &ctx.exclude);
                                cached = Some((std::time::Instant::now(), roots.clone()));
                                roots
                            }
                        });
                        match fresh {
                            Some(roots) => (Body::List { label: label.clone(), roots }, None),
                            None => (Body::Refused(Refused::Unavailable), None),
                        }
                    }
                    _ => answer(&snap, &st, &ctx, answers(), key, &req, &label),
                };
                if let Some(name) = copied {
                    me.log.note(key, &name);
                }
                me.answers.lock().unwrap_or_else(|e| e.into_inner()).push((conn, Reply { id: req.id, body }));
            }
        });
        match spawned {
            Ok(t) => {
                *w = Some(t);
                self.attached.store(true, Ordering::Release);
            }
            Err(e) => crate::err!("browse: the serving thread didn't start, so this domain can't be browsed: {e}"),
        }
    }

    /// Stops the worker (the session's stop).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.wake.notify_all();
        let t = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(t) = t {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pe_world::components::ids;
    use pe_world::preset::home::starter;

    const LINE: [u8; 32] = [3; 32];

    /// A home of the starter objects, its second one protected by its creator (the zero key, the genesis author):
    /// its snapshot, the protected root and a free one, and the scenery.
    fn world() -> (Arc<WorldSnapshot>, ObjectId, ObjectId, Vec<ObjectId>) {
        let line = pe_seams::LineId(pe_seams::Hash(LINE));
        let mut content = starter();
        let protected = content.tops().nth(1).unwrap();
        content.items[protected as usize].rows.push((ids::PROTECTION, vec![0; 32]));
        content.items[protected as usize].rows.sort_by_key(|r| r.0);
        let protected_name = crate::mydomain::offline_items(&content)[protected as usize].name.clone();
        let snap = pe_world::preset::home::home_on(line, 1, pe_world::BlobStore::default(), Pos::ORIGIN, &content)
            .unwrap()
            .world
            .snapshot(pe_seams::Frame(0));
        let scenery = pe_world::preset::home::scenery_ids().to_vec();
        let roots = snap.content_roots(&scenery);
        let locked = *roots.iter().find(|r| snap.name(**r).as_deref() == Some(protected_name.as_str())).unwrap();
        let free = *roots.iter().find(|r| **r != locked).unwrap();
        (snap, locked, free, scenery)
    }

    /// A plane's snapshot at genesis: its settings root is a root like any other, with no scenery list.
    pub(crate) fn plane() -> Arc<WorldSnapshot> {
        let session = pe_world::preset::Session {
            seed: 9,
            origin: Pos::ORIGIN,
            preset: pe_world::preset::Preset::Plane,
            line: pe_seams::LineId(pe_seams::Hash(LINE)),
            rate: pe_seams::SimRate::new(60).unwrap(),
            gravity: [0.0, -9.81, 0.0],
            agree: vec![],
            members: vec![(SAM, pe_world::perm::ADMIN | pe_world::perm::EDITOR)],
        };
        pe_world::preset::m1_session_with(&session, pe_world::BlobStore::default(), None)
            .unwrap()
            .snapshot(pe_seams::Frame(0))
    }

    /// The plane's settings root, found by its name.
    pub(crate) fn settings_of(snap: &WorldSnapshot) -> ObjectId {
        let name = pe_world::preset::plane_names::SETTINGS;
        *snap.roots().iter().find(|r| snap.name(**r).as_deref() == Some(name)).expect("the settings root")
    }

    fn st() -> State {
        State {
            browsable: true,
            ready: true,
            removed: BTreeSet::new(),
            private: false,
            admitted: BTreeSet::new(),
            members: BTreeSet::new(),
        }
    }

    fn ctx(scenery: &[ObjectId]) -> Ctx {
        Ctx { build: b"pe 0.2".to_vec(), line: LINE, exclude: scenery.to_vec() }
    }

    fn req(ask: Ask) -> Request {
        Request { build: b"pe 0.2".to_vec(), line: LINE, id: 1, ask }
    }

    const SAM: MemberKey = MemberKey([7; 32]);
    const OWNER: MemberKey = MemberKey([0; 32]);

    /// Every reason the domain won't answer is the one answer `Unavailable`, for the list and a copy alike
    /// (fable-reviewer's condition 2).
    #[test]
    fn every_reason_not_to_answer_is_the_one_answer() {
        let (snap, _, free, scenery) = world();
        let c = ctx(&scenery);
        let un = Body::Refused(Refused::Unavailable);
        let cases: Vec<(&str, State, bool, Request)> = vec![
            ("not browsable", State { browsable: false, ..st() }, true, req(Ask::List)),
            ("not answering here", st(), false, req(Ask::List)),
            ("world not in", State { ready: false, ..st() }, true, req(Ask::List)),
            ("another line", st(), true, Request { line: [4; 32], ..req(Ask::List) }),
            ("another build", st(), true, Request { build: b"pe 0.1".to_vec(), ..req(Ask::List) }),
            ("Private, not invited", State { private: true, admitted: [OWNER].into(), ..st() }, true, req(Ask::List)),
        ];
        // (The Private item) An invited key, or a member not on the list, is answered.
        for s in [
            State { private: true, admitted: [SAM].into(), ..st() },
            State { private: true, members: [SAM].into(), ..st() },
        ] {
            assert!(matches!(answer(&snap, &s, &c, true, SAM, &req(Ask::List), "Home").0, Body::List { .. }), "{s:?}");
        }
        for (what, s, on, r) in cases {
            assert_eq!(answer(&snap, &s, &c, on, SAM, &r, "Home").0, un, "{what}: list");
            let r = Request { ask: Ask::Object(free.to_u128()), ..r };
            assert_eq!(answer(&snap, &s, &c, on, SAM, &r, "Home"), (un.clone(), None), "{what}: copy");
        }
    }

    /// (Regions) A machine that has only a part of the domain says so when it is asked for something it hasn't got all of, and
    /// its list lets it be asked for: it is neither too large nor protected. What it has all of, it gives. Red with "too busy",
    /// which a game would go on asking after.
    #[test]
    fn what_isnt_all_here_is_refused_with_a_reason() {
        use pe_sim::{Component, Transform};
        use pe_world::components::{Collider, RigidBody};
        use pe_world::edit::Row;
        let mut b = pe_world::content::Builder::default();
        fn row<T: Component>(v: T) -> Row {
            Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
        }
        let at = |x: f64| row(Transform::local([x, 1.0, 0.0]));
        let solid = [row(Collider::default()), row(RigidBody::DYNAMIC_DEFAULT)];
        let town = b.top(&[at(0.0)], "Town");
        b.child(town, &[&[at(3.0)][..], &solid].concat(), "Lamp");
        b.child(town, &[&[at(900.0)][..], &solid].concat(), "Far lamp");
        b.top(&[&[at(6.0)][..], &solid].concat(), "Box");
        let line = pe_seams::LineId(pe_seams::Hash(LINE));
        let whole = pe_world::preset::home::home_on(line, 1, pe_world::BlobStore::default(), Pos::ORIGIN, &b.finish());
        let whole = whole.unwrap().world;
        let find = |n: &str| pe_world::preset::find(&whole, n).unwrap();
        let mut p = whole.part([find("Lamp"), find("Box")]).unwrap();
        // Above the largest cells: none is here.
        p.set_here(pe_world::here::Here::only_from(65));
        let snap = p.snapshot(pe_seams::Frame(0));
        let c = ctx(&pe_world::preset::home::scenery_ids());
        let ask = |n: &str| answer(&snap, &st(), &c, true, SAM, &req(Ask::Object(find(n).to_u128())), "H").0;
        assert_eq!(ask("Town"), Body::Refused(Refused::NotHere));
        assert!(matches!(ask("Box"), Body::Object(_)));
        let mut flags: Vec<_> =
            list(&snap, &c.exclude).into_iter().map(|e| (e.name, e.protected, e.placeable)).collect();
        flags.sort();
        assert_eq!(flags, [("Box".into(), false, true), ("Town".into(), false, true)]);
    }

    /// The list is the tab's: content roots without the scenery, each with its name, glyph and place, protected and
    /// placeable flags, and nothing about players (conditions 5 and 6).
    #[test]
    fn the_list_is_what_the_tab_shows_with_protection_and_placeable() {
        let (snap, locked, free, scenery) = world();
        let (body, copied) = answer(&snap, &st(), &ctx(&scenery), true, SAM, &req(Ask::List), "Robin's home");
        assert_eq!(copied, None);
        let Body::List { label, roots } = body else { panic!("{body:?}") };
        assert_eq!(label, "Robin's home");
        let tab = live_items(&snap, &scenery, Pos::ORIGIN);
        assert_eq!(roots.len(), tab.len());
        for (e, i) in roots.iter().zip(&tab) {
            assert_eq!(
                (Key::Live(ObjectId::from_u128(e.id)), e.name.as_str(), glyph_of(e.glyph)),
                (i.key, i.name.as_str(), i.glyph)
            );
            assert_eq!(e.at_cm, [(i.at[0] * 100.0).round() as i32, (i.at[1] * 100.0).round() as i32]);
            assert!(!scenery.contains(&ObjectId::from_u128(e.id)));
            assert!(e.placeable, "{}", e.name);
        }
        let flag = |o: ObjectId| roots.iter().find(|e| e.id == o.to_u128()).unwrap().protected;
        assert!(flag(locked) && !flag(free));
    }

    /// A copy is judged as an actor with no role (condition 1): another key is refused the protected object, naming
    /// nobody, its owner gets it; a free object is copied and named for the log; scenery and an unknown id are Unknown.
    #[test]
    fn a_copy_is_the_owner_s_alone_when_protected() {
        let (snap, locked, free, scenery) = world();
        let c = ctx(&scenery);
        let ask = |o: ObjectId| req(Ask::Object(o.to_u128()));
        assert_eq!(answer(&snap, &st(), &c, true, SAM, &ask(locked), "H").0, Body::Refused(Refused::Protected));
        let (body, name) = answer(&snap, &st(), &c, true, OWNER, &ask(locked), "H");
        assert!(matches!(body, Body::Object(_)) && name.is_some(), "the owner gets its own: {body:?}");
        let (body, name) = answer(&snap, &st(), &c, true, SAM, &ask(free), "H");
        let Body::Object(bytes) = body else { panic!("{body:?}") };
        let back = pe_world::content::Content::decode(&bytes).expect("the copy decodes");
        assert_eq!(back.tops().count(), 1);
        assert_eq!(name, snap.name(free));
        for o in [scenery[0], ObjectId::from_u128(0xdead_beef), ObjectId::NONE] {
            assert_eq!(answer(&snap, &st(), &c, true, SAM, &ask(o), "H").0, Body::Refused(Refused::Unknown), "{o:?}");
        }
    }

    /// (12-17, the coordinator's ruling) A domain's settings root is no object to browse or take: the plane's
    /// `World settings` (its Limits and Access rows; no scenery list holds it there) isn't on the list, and a copy
    /// asked for by its id is Unknown, as scenery is.
    #[test]
    fn the_settings_root_is_neither_listed_nor_copied() {
        let snap = plane();
        let settings = settings_of(&snap);
        let c = ctx(&[]);
        let Body::List { roots, .. } = answer(&snap, &st(), &c, true, SAM, &req(Ask::List), "Plane").0 else {
            panic!("a list")
        };
        assert!(!roots.is_empty() && roots.iter().all(|e| e.id != settings.to_u128()), "{roots:?}");
        let ask = req(Ask::Object(settings.to_u128()));
        assert_eq!(answer(&snap, &st(), &c, true, SAM, &ask, "Plane").0, Body::Refused(Refused::Unknown));
    }

    /// A key removed for cause gets `Unavailable` for the list and others' objects, and its own protected object's
    /// copy (the coordinator's amendment, option (b)).
    #[test]
    fn a_removed_key_gets_only_what_it_protected() {
        let (snap, locked, free, scenery) = world();
        let c = ctx(&scenery);
        for k in [SAM, OWNER] {
            let mut s = st();
            s.removed.insert(k);
            let un = Body::Refused(Refused::Unavailable);
            assert_eq!(answer(&snap, &s, &c, true, k, &req(Ask::List), "H").0, un);
            assert_eq!(answer(&snap, &s, &c, true, k, &req(Ask::Object(free.to_u128())), "H").0, un);
            let own = answer(&snap, &s, &c, true, k, &req(Ask::Object(locked.to_u128())), "H").0;
            if k == OWNER {
                assert!(matches!(own, Body::Object(_)), "its own protected object: {own:?}");
            } else {
                assert_eq!(own, un);
            }
        }
    }

    /// Too large to place, by the insert's own rule on the references alone: a simulation blob over the carried cap, a
    /// display blob over 256 B, or more carried bytes than one change may. The shape agrees with the copy: the same
    /// blobs, and protected exactly where the copy has a `Protection` row.
    #[test]
    fn placeable_is_the_insert_s_rule_and_the_shape_matches_the_copy() {
        use pe_world::BlobRef;
        use pe_world::content::Shape;
        let b = |n: u8, len: usize, sim| (BlobRef { hash: [n; 32], len: len as u64 }, sim);
        let shape = |blobs| Shape { blobs, ..Shape::default() };
        assert!(placeable(&shape(vec![b(1, 200, false), b(2, 300 * 1024, true)])));
        assert!(!placeable(&shape(vec![b(1, pe_world::inline::MAX_CARRIED_BLOB + 1, true)])), "over the carried cap");
        assert!(!placeable(&shape(vec![b(1, 300, false)])), "a display blob over 256 B doesn't travel in an edit");
        let half = pe_api::edit::CARRIED_MAX / 2 + 1;
        assert!(!placeable(&shape(vec![b(1, half, true), b(2, half, true)])), "more carried bytes than one change may");
        assert!(!placeable(&Shape { files: true, ..Shape::default() }), "only members fetch a file's bytes");
        let (snap, locked, free, _) = world();
        for id in [locked, free] {
            let s = snap.content_shape(id).unwrap();
            let piece = snap.content(&[id], Pos::ORIGIN, None).unwrap();
            let hashes: BTreeSet<[u8; 32]> = s.blobs.iter().map(|(r, _)| r.hash).collect();
            assert_eq!(hashes, piece.blobs.keys().copied().filter(|h| *h != [0; 32]).collect(), "the same blobs");
            assert_eq!(s.protected, copy_blocked_by(&piece, None).is_some());
        }
    }

    /// The served-copy log: newest first, repeats of one key and object fold into one line with a count, at most
    /// [`LOG_MAX`] lines, and read back from its file (condition 4).
    #[test]
    fn the_served_copy_log_folds_repeats_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("pe-serve-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = Log::at(&dir);
        log.note_at(SAM, "Lamp", 10);
        log.note_at(OWNER, "Crate", 11);
        log.note_at(SAM, "Lamp", 12);
        let want = vec![
            Served { key: SAM, name: "Lamp".into(), count: 2, last_unix_s: 12 },
            Served { key: OWNER, name: "Crate".into(), count: 1, last_unix_s: 11 },
        ];
        assert_eq!(log.lines(), want);
        assert_eq!(Log::at(&dir).lines(), want, "read back");
        for i in 0..LOG_MAX + 5 {
            log.note_at(SAM, &format!("Thing {i}"), 20);
        }
        assert_eq!(log.lines().len(), LOG_MAX);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The worker answers what is queued, from the session's newest snapshot; with no worker, or a full queue, the
    /// answer comes at once.
    #[test]
    fn the_worker_answers_from_the_newest_snapshot() {
        let (snap, _, free, scenery) = world();
        let facts = crate::api::Facts {
            world_name: "Home".into(),
            line: pe_seams::LineId(pe_seams::Hash(LINE)),
            rate: pe_seams::SimRate::DEFAULT,
            me: None,
        };
        let ports = crate::api::Ports::new(snap.clone(), facts, || {});
        let log = Arc::new(Log::memory());
        let s = Serve::new(log.clone());
        s.set_state(st());
        s.request(1, SAM, req(Ask::List));
        assert_eq!(
            s.take_answers(),
            vec![(1, Reply { id: 1, body: Body::Refused(Refused::Unavailable) })],
            "no worker yet"
        );
        s.attach(ports.shared.clone(), ctx(&scenery), "Home".into());
        s.request(2, SAM, req(Ask::List));
        s.request(3, SAM, req(Ask::Object(free.to_u128())));
        s.request(4, SAM, req(Ask::List));
        // Up to 10 s, a liveness bound and not a timing claim: the worker runs at lowered priority (it yields to a
        // member in VR), and on a loaded Windows runner it waited past the 2 s this row had (hosted run 49987031319).
        let mut got = Vec::new();
        for _ in 0..1000 {
            got.extend(s.take_answers());
            if got.len() == 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(matches!(&got[0], (2, Reply { body: Body::List { .. }, .. })));
        assert!(matches!(&got[1], (3, Reply { body: Body::Object(_), .. })));
        assert_eq!(got[2].1.body, got[0].1.body, "the second list is the first");
        assert_eq!(s.built.load(Ordering::Relaxed), 1, "a list within LIST_FRESH is reused, not built again");
        assert_eq!(log.lines().len(), 1, "the copy is in the log");
        s.stop();
        assert!(!s.attached());
    }
}
