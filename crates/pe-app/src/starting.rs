//! Starts a saved domain's scripts when it opens (logic.md 6.2c;
//! @ticket:primordial-engine/a-saved-domain-and-a-saved-object-keep-their-scr).
//!
//! A saved domain brings its scripts' source and data, but nothing that runs: each script is an [`IdleScript`] until its
//! first commit here is attested. This module's thread builds each of them in the background and commits it under its
//! old id, so the data that is on the objects already is the running script's.
//!
//! - **Every member who may change scripts does it,** a joiner too: nobody has a special role, and the scripts still
//!   start if the player who opened the domain leaves. Each waits [`STAGGER`] for every such member before it in key
//!   order, so normally only one sends the sources. If two do, the second is refused as `Stale` and nothing changes.
//! - **A commit carries no `Register`:** the domain knows the components. So one for a script that was removed or replaced
//!   meanwhile is refused, and never brings it back.
//! - **A build has no time limit** beyond pe-logic's: nobody waits for it, and a slow PC must get its domain back too.
//! - **Tries end.** After [`COMMITS`] commits that were voided or lost, or [`BUSY`] this machine couldn't send, the script
//!   stays as it is, data and all, and [`Starting::not_running`] says why. [`ApiShared::start_again`] (the script page's
//!   button) starts over; so does the next opening. A failed build is not tried again by itself: it would fail the same.
//!
//! - **A PC too slow to keep up starts them too** ([`lag`]), or its home would never get them back. While it lags it sends
//!   a script again only once it has seen a commit voided, or after [`LOST`]: one shows only when the world here reaches
//!   its step.
//! - **A home opened without its scripts** ([`crate::held`]) starts none until an admin does.
//!
//! A look costs nothing once no script is idle and none has changed.

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use pe_api::queue::{EditQueue, Receipt};
use pe_seams::{Hash, MemberKey, Version};
use pe_world::edit::{Actor, AssetTarget, Op, Transaction};
use pe_world::script::{AssetId, IdleScript, VoidKind};
use pe_world::{GENESIS, WorldSnapshot, perm};

use crate::api::ApiShared;
use crate::builds::{BuildThread, Builder};

/// How long a member waits for each member before it.
const STAGGER: Duration = Duration::from_secs(2);
/// How long a commit has to show in the world, and how long a refused or voided one waits before the next.
const SETTLE: Duration = Duration::from_secs(5);
/// How long a commit from a machine that lags has to show, instead: a refused one never does.
const LOST: Duration = Duration::from_secs(60);
/// The commits of one script before it is left alone: this machine's lost ones, or anyone's voided ones.
const COMMITS: u32 = 3;
/// The tries this machine couldn't send (a player joining, a full queue), [`SETTLE`] apart: about ten minutes.
const BUSY: u32 = 120;
/// How often the thread looks at the world.
const LOOK: Duration = Duration::from_millis(250);

/// A saved script that doesn't run yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub script: AssetId,
    pub why: String,
    /// This machine doesn't try again unless it is asked to. Without that, `why` only says how far it has got.
    pub gave_up: bool,
}

/// What a build gave, as a commit needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    pub module: Hash,
    /// This machine's toolchain and SDK ([`Builder::ids`]).
    pub ids: (Hash, Hash),
    /// The version's component ids, ascending, its tag among them.
    pub components: Vec<pe_sim::ComponentId>,
    pub local: bool,
}

/// One idle script, as this machine tries to start it.
struct Entry {
    /// The first step it ever ran at, which orders the builds.
    born: u64,
    source: Hash,
    built: Option<Module>,
    /// No commit from here before this.
    from: Instant,
    sent: u32,
    /// Until when a commit from here may still be on its way, if no voided one has been seen since.
    open: Option<Instant>,
    voided: u32,
    busy: u32,
    /// The voided commit counted last.
    counted: Option<Version>,
    /// Why this machine stopped trying.
    gave_up: Option<String>,
}

/// What to do next ([`Starting::next`]).
#[derive(Debug)]
pub enum Next {
    /// Build this script's source, then [`Starting::built`].
    Build(AssetId, Arc<[u8]>),
    /// Submit this, then [`Starting::sent`].
    Send(AssetId, Transaction),
}

/// The scripts being started (module doc).
#[derive(Default)]
pub struct Starting {
    entries: BTreeMap<AssetId, Entry>,
    /// The scripts someone asked for here that no saved domain brought.
    asked: std::collections::BTreeSet<AssetId>,
    /// This machine lags behind the domain ([`lag`]), so a commit from here that doesn't show isn't lost.
    behind: bool,
}

impl Starting {
    /// Follows `snap`'s idle scripts at `now`. `place`: how many members who may change scripts come before this one.
    pub fn look(&mut self, snap: &WorldSnapshot, place: u32, now: Instant) {
        let idle = snap.idle_scripts();
        if snap.scripts_held().is_some() {
            // Each turn is counted from when they are started.
            self.entries.clear();
            return;
        }
        self.asked.retain(|a| idle.contains_key(a));
        self.entries.retain(|a, e| idle.get(a).is_some_and(|i| i.v() == e.source));
        let turn = STAGGER * place;
        for (a, i) in idle {
            // A shader isn't started: it's there as soon as the domain is.
            if i.kind == pe_world::script::Kind::Shader {
                continue;
            }
            // One that a commit made here is its author's to try again, unless someone asks.
            if i.version != GENESIS && !self.asked.contains(a) {
                continue;
            }
            let e = self.entries.entry(*a).or_insert_with(|| Entry::new(i, now + turn));
            let void = snap.pending().get(a).filter(|p| p.v() == e.source && e.counted != Some(p.version));
            if let Some((p, (_, kind))) = void.and_then(|p| Some((p, p.void?))) {
                e.counted = Some(p.version);
                e.voided += 1;
                e.open = None;
                e.from = now + SETTLE + turn;
                if e.voided >= COMMITS {
                    e.gave_up = Some(voided(kind));
                }
            }
        }
    }

    /// Starts over with script `a`, whatever became of it.
    pub fn again(&mut self, a: AssetId, now: Instant) {
        self.asked.insert(a);
        if let Some(e) = self.entries.get_mut(&a) {
            // A build that worked is kept, and the void that ended the last tries stays counted.
            (e.sent, e.open, e.voided, e.busy, e.from, e.gave_up) = (0, None, 0, 0, now, None);
        }
    }

    /// What is due at `now` for member `me`: a commit first, else a build, the script that has run longest before the others.
    /// `all`: `me` starts every script here ([`place`]). A guest starts only one of their own, and only if they asked.
    pub fn next(&mut self, snap: &WorldSnapshot, me: MemberKey, all: bool, now: Instant) -> Option<Next> {
        let may = |a: &AssetId| all || self.asked.contains(a) && snap.may_change_script(a, me);
        let mut order: Vec<(u64, AssetId)> =
            (self.entries.iter()).filter(|(a, e)| e.gave_up.is_none() && may(a)).map(|(a, e)| (e.born, *a)).collect();
        order.sort();
        for (_, a) in &order {
            let (Some(e), Some(i)) = (self.entries.get_mut(a), snap.idle_scripts().get(a)) else { continue };
            let Some(m) = &e.built else { continue };
            let open = self.behind && e.open.is_some_and(|until| now < until);
            if now < e.from || open || snap.pending().get(a).is_some_and(|p| p.void.is_none()) {
                continue;
            }
            if e.sent >= COMMITS {
                e.gave_up = Some(format!("starting it didn't work, {COMMITS} times"));
                continue;
            }
            let Some(archive) = snap.blob(&i.source) else { continue };
            return Some(Next::Send(*a, commit(*a, archive, m)));
        }
        order.into_iter().find_map(|(_, a)| {
            let source = &snap.idle_scripts().get(&a)?.source;
            self.entries[&a].built.is_none().then(|| snap.blob(source)).flatten().map(|s| Next::Build(a, s))
        })
    }

    /// Takes the build of script `a`'s source.
    pub fn built(&mut self, snap: &WorldSnapshot, a: AssetId, built: Result<Module, String>) {
        let (Some(e), Some(i)) = (self.entries.get_mut(&a), snap.idle_scripts().get(&a)) else { return };
        match built {
            Ok(m) if m.components == i.components && pe_world::script::Kind::of(m.local) == i.kind => e.built = Some(m),
            Ok(_) => e.gave_up = Some("this version of the game reads its data differently".into()),
            Err(why) => e.gave_up = Some(why),
        }
    }

    /// Takes what became of script `a`'s commit: whether it was submitted, and if not, why.
    pub fn sent(&mut self, a: AssetId, sent: Result<(), String>, now: Instant) {
        let Some(e) = self.entries.get_mut(&a) else { return };
        e.from = now + SETTLE;
        match sent {
            Ok(()) => {
                e.sent += 1;
                e.open = Some(now + LOST);
            }
            Err(why) => {
                e.busy += 1;
                if e.busy >= BUSY {
                    e.gave_up = Some(why);
                }
            }
        }
    }

    /// The scripts that wait to be started, each with why it isn't running, in asset order: `may_start` says whether
    /// this machine's member may.
    pub fn not_running(&self, snap: &WorldSnapshot, may_start: bool) -> Vec<Waiting> {
        if snap.scripts_held().is_some() {
            let why = "this domain was opened without its scripts";
            let held = |a: &AssetId| Waiting { script: *a, why: why.to_string(), gave_up: false };
            let scripts = snap.idle_scripts().iter().filter(|(_, i)| i.kind != pe_world::script::Kind::Shader);
            return scripts.map(|(a, _)| held(a)).collect();
        }
        let waiting = |(a, e): (&AssetId, &Entry)| {
            let starting = snap.pending().get(a).is_some_and(|p| p.void.is_none());
            let (why, gave_up) = match &e.gave_up {
                _ if starting => ("it is starting: the players' PCs are building it", false),
                Some(why) => (why.as_str(), true),
                None if !may_start => ("it waits for a player who may change scripts here to start it", false),
                None if e.built.is_none() => ("it is being built", false),
                None => ("it is about to start", false),
            };
            Waiting { script: *a, why: why.to_string(), gave_up }
        };
        self.entries.iter().map(waiting).collect()
    }
}

impl Entry {
    fn new(i: &IdleScript, from: Instant) -> Entry {
        let born = i.ran.map_or(u64::MAX, |r| r.born);
        Entry {
            born,
            source: i.v(),
            built: None,
            from,
            sent: 0,
            open: None,
            voided: 0,
            busy: 0,
            counted: None,
            gave_up: None,
        }
    }
}

/// Why a script whose commits were voided isn't running.
fn voided(kind: VoidKind) -> String {
    match kind {
        VoidKind::Unattested | VoidKind::QuorumUnreachable => {
            format!("the other players' PCs didn't build it, {COMMITS} times")
        }
        _ => format!("the domain refused it {COMMITS} times"),
    }
}

/// Script `a`'s own source again, under its old id (module doc: without a `Register`).
fn commit(a: AssetId, archive: Arc<[u8]>, m: &Module) -> Transaction {
    let archive = bytes::Bytes::copy_from_slice(&archive);
    let op = Op::commit_script(AssetTarget::Existing(a), None, archive, m.ids.0, m.ids.1, m.module, 0);
    Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: Some("Start a saved script".into()),
        preconditions: Vec::new(),
        ops: vec![if m.local { op.as_local() } else { op }],
        blobs: Vec::new(),
    }
}

/// How many of the members `here` who may change anyone's scripts come before `me` in key order; `None` if `me` may not.
/// A guest starts none by itself: theirs come back with the others, or by their page's button.
fn place(snap: &WorldSnapshot, here: &std::collections::BTreeSet<MemberKey>, me: MemberKey) -> Option<u32> {
    let may = |k: MemberKey| snap.permits(k, perm::EDIT | perm::SCRIPT | perm::OTHERS);
    may(me).then(|| here.iter().filter(|&&k| k < me && may(k)).count() as u32)
}

/// Starts the thread (module doc) for member `me`. It reads the snapshots pe-app publishes for pe-api (`shared`) and
/// sends its commits through pe-api's machine lane, since no player made them.
pub fn spawn(
    builder: Arc<Builder>,
    shared: Arc<ApiShared>,
    queue: Arc<EditQueue>,
    me: MemberKey,
) -> io::Result<BuildThread> {
    BuildThread::spawn("pe-starting", builder.thread_stack(), move |stop| {
        run(&shared, me, stop, |archive| builder.build_saved(archive), |tx| send(&queue, tx))
    })
}

/// Submits `tx` and waits for its receipt.
fn send(queue: &EditQueue, tx: Transaction) -> Result<(), String> {
    let ticket = queue.submit_machine(tx).map_err(|_| "this PC had too many changes waiting".to_string())?;
    match queue.receipt(ticket, Instant::now() + SETTLE) {
        Some(Receipt::Submitted { .. }) => Ok(()),
        Some(Receipt::Refused(e)) => Err(format!("it couldn't be sent: {e:?}")),
        Some(Receipt::Unavailable(why)) => Err(why),
        None => Err("it couldn't be sent in time".into()),
    }
}

/// Whether this machine lags behind the domain, or `None` while it should wait: until its world is complete (`was`: it has
/// caught up before, or opened the domain, [`ApiShared::opened_here`]), and for [`SETTLE`] of a lag (`since`), which most
/// don't outlast. After that it goes on with the world it has, as pe-api does for a change: a commit for a script that
/// somebody started meanwhile is refused as `Stale`.
fn lag(since: &mut Option<Instant>, is: bool, was: bool, now: Instant) -> Option<bool> {
    if is {
        *since = None;
        return Some(false);
    }
    let since = *since.get_or_insert(now);
    (was && now >= since + SETTLE).then_some(true)
}

fn run(
    shared: &ApiShared,
    me: MemberKey,
    stop: &AtomicBool,
    build: impl Fn(&[u8]) -> Result<Module, String>,
    send: impl Fn(Transaction) -> Result<(), String>,
) {
    let mut starting = Starting::default();
    let mut said: Vec<Waiting> = Vec::new();
    let mut wait = Duration::ZERO;
    let mut since = None;
    while !stop.load(Ordering::Acquire) {
        // The newest snapshot, `wait` from now: no count is ever past the largest.
        let (_, snap) = shared.wait_newer(u64::MAX, wait);
        wait = LOOK;
        let now = Instant::now();
        let Some(behind) = lag(&mut since, shared.is_caught_up(), shared.was_caught_up(), now) else { continue };
        starting.behind = behind;
        for a in shared.asked_to_start() {
            starting.again(a, now);
        }
        let place = place(&snap, &shared.here(), me);
        starting.look(&snap, place.unwrap_or(0), now);
        let list = starting.not_running(&snap, place.is_some());
        if list != said {
            for w in list.iter().filter(|w| w.gave_up && !said.contains(w)) {
                crate::err!("pe-app: saved script {} doesn't start: {}", crate::builds::short(&w.script), w.why);
            }
            shared.not_started(list.clone());
            said = list;
        }
        match starting.next(&snap, me, place.is_some(), now) {
            None => continue,
            Some(Next::Build(a, source)) => {
                let built = build(&source);
                // A build killed with its session says nothing of the script.
                if stop.load(Ordering::Acquire) {
                    return;
                }
                starting.built(&snap, a, built);
            }
            Some(Next::Send(a, tx)) => starting.sent(a, send(tx), Instant::now()),
        }
        wait = Duration::ZERO;
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{BuildFailure, Class, Frame, Outcome, Reason};
    use pe_world::script::{Ran, pack_source, tag_desc};
    use pe_world::{BlobRef, BlobStore, World};

    use super::*;

    const ASSET: AssetId = [5; 32];

    /// A domain just opened, with one saved script, and its two members (key order: 0, 1).
    struct Fx {
        w: World,
        members: [EntryBuilder; 2],
        keys: [MemberKey; 2],
        v: Hash,
        frame: u64,
    }

    impl Fx {
        fn new(members: usize) -> Fx {
            let keys = TestKeys::new(1, 2);
            let mut order = [0, 1];
            order.sort_by_key(|&i| keys.key(i));
            let mut w = World::new(1, BlobStore::default());
            for &i in &order[..members] {
                w.set_member(keys.key(i), perm::EDITOR);
            }
            let archive = pack_source(&[("src/lib.rs", b"// a saved script\n".as_slice())]).unwrap();
            let source = w.blobs().put(&archive);
            let v = Hash(BlobRef::of(&archive).hash);
            w.set_steps_before(1_000);
            let ran = Some(Ran { born: 7, changed: 9 });
            w.add_idle_script(
                ASSET,
                source,
                pe_world::script::Kind::Shared,
                &[tag_desc(&v)],
                &[],
                ran,
                pe_world::script::Author::LOGIC,
            )
            .unwrap();
            let members = order.map(|i| EntryBuilder::new(&keys, i));
            Fx { w, members, keys: order.map(|i| keys.key(i)), v, frame: 1 }
        }

        fn snap(&self) -> Arc<WorldSnapshot> {
            self.w.snapshot(Frame(self.frame))
        }

        fn module(&self) -> Module {
            let components = vec![tag_desc(&self.v).id()];
            Module { module: Hash([3; 32]), ids: (Hash([1; 32]), Hash([2; 32])), components, local: false }
        }

        fn apply(&mut self, by: usize, tx: &Transaction) -> Outcome {
            let (mut tx, at) = (tx.clone(), Frame(self.frame));
            tx.set_activation(at);
            let e = self.members[by].next(Class::Edit, at, Bytes::from(tx.encode()));
            self.w.apply_edit(at, &e).0
        }

        fn end(&mut self) {
            self.w.end_frame(Frame(self.frame));
            self.frame += 1;
            self.w.set_frame(Frame(self.frame));
        }

        /// Member 1 can't build what waits: it is voided as the frame ends.
        fn fail_it(&mut self) {
            let ids = (Hash([1; 32]), Hash([2; 32]));
            let failed = crate::builds::build_failed(ASSET, self.v, BuildFailure::Local, ids, None);
            assert!(matches!(self.apply(1, &failed), Outcome::Applied { .. }));
            self.end();
            assert!(self.w.pending()[&ASSET].void.is_some());
        }
    }

    /// `s` with the script built, as [`run`] gets there.
    fn build(s: &mut Starting, f: &Fx, now: Instant) {
        match s.next(&f.snap(), f.keys[0], true, now) {
            Some(Next::Build(ASSET, source)) => assert_eq!(BlobRef::of(&source).hash, f.v.0),
            other => panic!("no build: {other:?}"),
        }
        s.built(&f.snap(), ASSET, Ok(f.module()));
    }

    fn due(s: &mut Starting, f: &Fx, now: Instant) -> Option<Transaction> {
        match s.next(&f.snap(), f.keys[0], true, now) {
            Some(Next::Send(ASSET, tx)) => Some(tx),
            None => None,
            other => panic!("{other:?}"),
        }
    }

    fn why(s: &Starting, f: &Fx) -> String {
        s.not_running(&f.snap(), true).into_iter().map(|w| w.why).collect()
    }

    /// A saved script is built, committed under its old id and runs, with the step it first ran at; then nothing is left
    /// to do. One that a commit made here is left to its author.
    #[test]
    fn a_saved_script_is_started_under_its_old_id() {
        let (mut f, mut s, now) = (Fx::new(1), Starting::default(), Instant::now());
        s.look(&f.snap(), 0, now);
        assert_eq!(why(&s, &f), "it is being built");
        build(&mut s, &f, now);
        let tx = due(&mut s, &f, now).expect("alone, at once");
        assert!(matches!(f.apply(0, &tx), Outcome::Applied { .. }));
        s.sent(ASSET, Ok(()), now);
        f.end();
        let row = &f.w.modules()[&ASSET];
        assert_eq!((row.v(), row.born, row.changed), (f.v, 7, 9));
        s.look(&f.snap(), 0, now);
        assert!(
            s.next(&f.snap(), f.keys[0], true, now + SETTLE).is_none() && s.not_running(&f.snap(), true).is_empty()
        );
    }

    /// The second member waits its turn, and sends nothing while the first one's commit waits for builds. If the first
    /// sends nothing, it starts the script itself. The later of two commits changes nothing.
    #[test]
    fn members_take_turns_and_any_of_them_is_enough() {
        let (mut f, mut s, now) = (Fx::new(2), Starting::default(), Instant::now());
        let here = f.keys.into_iter().collect();
        assert_eq!([0, 1].map(|i| place(&f.snap(), &here, f.keys[i])), [Some(0), Some(1)]);
        assert_eq!(place(&f.snap(), &here, MemberKey([0; 32])), None, "one who may not change scripts");
        s.look(&f.snap(), 1, now);
        build(&mut s, &f, now);
        assert!(due(&mut s, &f, now).is_none(), "the first one's turn");
        let tx = due(&mut s, &f, now + STAGGER).expect("its turn");
        assert!(matches!(f.apply(0, &tx), Outcome::Applied { .. }));
        assert!(due(&mut s, &f, now + STAGGER).is_none(), "one waits already");
        assert!(why(&s, &f).starts_with("it is starting"));
        assert!(matches!(f.apply(1, &tx), Outcome::Refused { reason: Reason::Stale { .. }, .. }));
    }

    /// After three voided commits it gives up and says why; asked again, it starts over with the build it has.
    #[test]
    fn it_gives_up_after_three_voided_commits_until_asked() {
        let (mut f, mut s, mut now) = (Fx::new(2), Starting::default(), Instant::now());
        s.look(&f.snap(), 0, now);
        build(&mut s, &f, now);
        for i in 0..COMMITS {
            let tx = due(&mut s, &f, now).unwrap_or_else(|| panic!("try {i}"));
            assert!(matches!(f.apply(0, &tx), Outcome::Applied { .. }));
            s.sent(ASSET, Ok(()), now);
            f.fail_it();
            s.look(&f.snap(), 0, now);
            assert!(due(&mut s, &f, now).is_none(), "it waits before the next");
            now += SETTLE;
            // A look that finds the same voided commit counts it once.
            s.look(&f.snap(), 0, now);
        }
        assert!(due(&mut s, &f, now).is_none());
        assert_eq!(why(&s, &f), "the other players' PCs didn't build it, 3 times");
        s.again(ASSET, now);
        s.look(&f.snap(), 0, now);
        assert!(due(&mut s, &f, now).is_some());
    }

    /// A PC that lags for long starts them all the same, but none before its world is complete. While it lags it sends no
    /// script again until it has seen a commit voided, since one shows later, or for a minute, since a refused one never
    /// does.
    #[test]
    fn a_pc_that_can_t_keep_up_starts_them_too() {
        let (mut f, mut s, mut now) = (Fx::new(2), Starting::default(), Instant::now());
        let mut since = None;
        assert_eq!(lag(&mut since, false, false, now), None);
        assert_eq!(lag(&mut since, false, false, now + SETTLE * 9), None, "its world isn't complete");
        assert_eq!(lag(&mut since, true, true, now), Some(false));
        assert_eq!(lag(&mut since, false, true, now), None, "a short lag passes");
        assert_eq!(lag(&mut since, false, true, now + SETTLE), Some(true));

        s.behind = true;
        s.look(&f.snap(), 0, now);
        build(&mut s, &f, now);
        // The first commit is somebody else's: that it was voided says nothing of the ones from here.
        for from_here in [false, true, true] {
            let tx = due(&mut s, &f, now).unwrap_or_else(|| panic!("due, from here: {from_here}"));
            if from_here {
                s.sent(ASSET, Ok(()), now);
                assert!(due(&mut s, &f, now + SETTLE * 9).is_none(), "sent already");
                assert!(due(&mut s, &f, now + LOST).is_some(), "it was lost, or refused");
                assert_eq!(why(&s, &f), "it is about to start");
            }
            assert!(matches!(f.apply(0, &tx), Outcome::Applied { .. }));
            f.fail_it();
            s.look(&f.snap(), 0, now);
            assert!(due(&mut s, &f, now).is_none(), "it waits before the next");
            now += SETTLE;
        }
        assert_eq!(why(&s, &f), "the other players' PCs didn't build it, 3 times");
    }

    /// A PC that opened its home and hasn't caught up with the present even once builds its scripts all the same: its world has
    /// been complete from the start. Red with an opener waiting as a joiner does.
    #[test]
    fn a_home_that_never_ran_at_full_speed_starts_its_scripts_too() {
        let f = Fx::new(1);
        let (line, rate) = (pe_seams::LineId::origin(), pe_seams::SimRate::DEFAULT);
        let facts = crate::api::Facts { world_name: "My Domain".into(), line, rate, me: Some(f.keys[0]) };
        let shared = crate::api::Ports::new(f.snap(), facts, || {}).shared;
        shared.opened_here();
        assert!(!shared.is_caught_up());
        let (built, builds) = std::sync::mpsc::channel();
        let stop = AtomicBool::new(false);
        let build = move |_: &[u8]| {
            let _ = built.send(());
            Err::<Module, String>("not in this test".into())
        };
        let begun = std::thread::scope(|s| {
            s.spawn(|| run(&shared, f.keys[0], &stop, build, |_| Ok(())));
            let begun = builds.recv_timeout(SETTLE * 12);
            stop.store(true, Ordering::Release);
            begun
        });
        begun.expect("it is being built");
    }

    /// A commit this machine couldn't send isn't one of the three; one sent that never shows is.
    #[test]
    fn a_player_joining_only_delays_it() {
        let (f, mut s, mut now) = (Fx::new(1), Starting::default(), Instant::now());
        s.look(&f.snap(), 0, now);
        build(&mut s, &f, now);
        for _ in 0..2 * COMMITS {
            assert!(due(&mut s, &f, now).is_some());
            s.sent(ASSET, Err("a player is joining".into()), now);
            assert!(due(&mut s, &f, now).is_none());
            now += SETTLE;
        }
        for _ in 0..COMMITS {
            assert!(due(&mut s, &f, now).is_some());
            s.sent(ASSET, Ok(()), now);
            now += SETTLE;
        }
        assert!(due(&mut s, &f, now).is_none());
        assert_eq!(why(&s, &f), "starting it didn't work, 3 times");
    }

    /// Held back, no script is built and each says why; they start once an admin has taken the hold away.
    #[test]
    fn held_back_scripts_start_when_the_hold_goes() {
        use pe_world::components::{Access, ids};
        let (mut f, mut s, now) = (Fx::new(1), Starting::default(), Instant::now());
        let root = pe_seams::ObjectId::from_u128(9);
        f.w.create(root, None, f.keys[0], GENESIS).unwrap();
        f.w.set_access(root, Access::default()).unwrap();
        f.w.set_member(f.keys[0], perm::EDIT | perm::ADMIN);
        f.w.hold_scripts().unwrap();
        s.look(&f.snap(), 0, now);
        assert!(s.next(&f.snap(), f.keys[0], true, now).is_none());
        assert_eq!(why(&s, &f), "this domain was opened without its scripts");
        let tag = f.snap().row_tag_of(root, ids::SCRIPTS_HELD).expect("its row");
        let id = pe_world::edit::Target::Existing(root);
        let off = Op::RemoveRow { id, component: ids::SCRIPTS_HELD, instance: 0, tag };
        let tx = commit(ASSET, f.snap().blob(&f.w.idle_scripts()[&ASSET].source).unwrap(), &f.module());
        assert!(matches!(f.apply(0, &tx), Outcome::Refused { reason: Reason::ScriptsHeld, .. }));
        assert!(matches!(f.apply(0, &Transaction { ops: vec![off], ..tx.clone() }), Outcome::Applied { .. }));
        s.look(&f.snap(), 0, now);
        build(&mut s, &f, now);
        let tx = due(&mut s, &f, now).expect("at once");
        assert!(matches!(f.apply(0, &tx), Outcome::Applied { .. }));
        f.end();
        assert!(f.w.modules().contains_key(&ASSET));
    }

    /// A guest's machine starts nothing by itself, and after a press of theirs only their own script.
    #[test]
    fn a_guest_starts_only_their_own_and_only_when_asked() {
        let (mut f, mut s, now) = (Fx::new(2), Starting::default(), Instant::now());
        f.w.set_member(f.keys[1], perm::EDIT | perm::SCRIPT);
        let here = f.keys.into_iter().collect();
        assert_eq!([0, 1].map(|i| place(&f.snap(), &here, f.keys[i])), [Some(0), None]);
        s.look(&f.snap(), 0, now);
        s.again(ASSET, now);
        assert!(s.next(&f.snap(), f.keys[1], false, now).is_none(), "nobody's, so not theirs");
        let source = f.w.idle_scripts()[&ASSET].source;
        let by = pe_world::script::Author { key: f.keys[1], guest: true };
        let own = pack_source(&[("src/lib.rs", b"// a guest's\n".as_slice())]).unwrap();
        let (own, v) = (f.w.blobs().put(&own), Hash(BlobRef::of(&own).hash));
        assert_ne!(own, source);
        f.w.add_idle_script([6; 32], own, pe_world::script::Kind::Shared, &[tag_desc(&v)], &[], None, by).unwrap();
        s.look(&f.snap(), 0, now);
        assert!(s.next(&f.snap(), f.keys[1], false, now).is_none(), "not asked");
        s.again([6; 32], now);
        assert!(matches!(s.next(&f.snap(), f.keys[1], false, now), Some(Next::Build(a, _)) if a == [6; 32]));
    }

    /// A script removed while it was being built stays removed, and one that doesn't build keeps its data and says why.
    #[test]
    fn a_removed_script_stays_removed_and_a_failed_build_says_why() {
        let (mut f, mut s, now) = (Fx::new(1), Starting::default(), Instant::now());
        s.look(&f.snap(), 0, now);
        s.built(&f.snap(), ASSET, Err("its build here failed: no".into()));
        assert!(s.next(&f.snap(), f.keys[0], true, now + SETTLE).is_none(), "it would fail the same again");
        assert_eq!(why(&s, &f), "its build here failed: no");
        assert_eq!(f.w.idle_scripts().len(), 1);
        s.again(ASSET, now);
        build(&mut s, &f, now);
        let tx = due(&mut s, &f, now).expect("asked");
        let remove = Op::RemoveScript { script: ASSET, base: GENESIS };
        assert!(matches!(f.apply(0, &Transaction { ops: vec![remove], ..tx.clone() }), Outcome::Applied { .. }));
        assert!(matches!(f.apply(0, &tx), Outcome::Refused { .. }), "a commit on its way when it was removed");
        assert!(f.w.idle_scripts().is_empty() && f.w.pending().is_empty());
        s.look(&f.snap(), 0, now);
        assert!(s.next(&f.snap(), f.keys[0], true, now).is_none());
    }
}
