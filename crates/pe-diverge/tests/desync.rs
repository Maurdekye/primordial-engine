//! (M2 F6) What follows a desync (divergence.md 3-5; design note 4.3, the user's ruling U1 (a)), on a stub replica and
//! scripted pair states: the episode, step 1's recheck, step 2's groups (@fable-reviewer's rule, adopted by
//! @coordinator-opus), step 3's self-check, the take, a script this machine can't build, a late action it couldn't
//! apply, and health. pe-app's rows run the same over pe-agree and pe-replica (sim.rs's split and fault rows).

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::{Action, Config, Diverge, Standing};
use pe_seams::{
    Advance, DivergeEvent, DomainId, EntryRef, EntrySource, Frame, FrameClock, FrameView, Hash, HostTime, LineId,
    MemberKey, Outcome, PairState, PairView, PhysicsImage, Recheck, Replica, RerunStatus, RootError, Rung, SignedEntry,
    Tree,
};
use pe_seams::{LeafKey, Mismatch, Node, ObjectId, TreePath};

const NS_PER_FRAME: i64 = 16_666_667;

struct Clock;

impl FrameClock for Clock {
    fn rate_hz(&self) -> u32 {
        60
    }
    fn frame_at(&self, now: HostTime) -> Option<Frame> {
        Some(Frame((now.0 / NS_PER_FRAME) as u64))
    }
    fn host_time_of(&self, frame: Frame) -> HostTime {
        HostTime(frame.0 as i64 * NS_PER_FRAME)
    }
}

#[derive(Default)]
struct Source;

impl EntrySource for Source {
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

/// A replica that answers only what pe-diverge's desync rules ask: the recheck (scripted), the re-run status, and the
/// script modules the world names.
#[derive(Default)]
struct Rep {
    /// `recheck` answers `Ok` when true (and records each frame asked), `NotKept` when false.
    keeps: bool,
    asked: Vec<Frame>,
    status: RerunStatus,
    /// Modules the world names, and those this machine holds.
    named: Vec<Hash>,
    held: Vec<Hash>,
    /// Whether every root has a tree here (a stand-in, for a serve's own checks): none by default.
    trees: bool,
}

/// A held root's stand-in tree: [`Diverge::serve_image`] asks only whether one is there.
struct StubTree(Hash);

impl Tree for StubTree {
    fn root(&self) -> Hash {
        self.0
    }
    fn frame(&self) -> Frame {
        Frame(0)
    }
    fn node(&self, _path: &TreePath) -> Option<Node> {
        None
    }
    fn export(&self, _keys: &[LeafKey]) -> Vec<pe_seams::Record> {
        Vec::new()
    }
    fn object_hashes(&self, _ids: &[ObjectId]) -> Vec<(ObjectId, Option<Hash>)> {
        Vec::new()
    }
    fn verify(&self) -> Result<(), Mismatch> {
        Ok(())
    }
}

impl Rep {
    fn keeping() -> Rep {
        Rep { keeps: true, ..Rep::default() }
    }
    /// The recheck asked last ends, changing my state or not.
    fn recheck_ends(&mut self, changed: bool) {
        let from = *self.asked.last().expect("a recheck was asked");
        self.status.recheck = Some(Recheck { from, done: true, changed, failed: false });
    }
}

impl Replica for Rep {
    fn domain(&self) -> DomainId {
        DomainId(1)
    }
    fn frame(&self) -> Frame {
        Frame(600)
    }
    fn set_budget(&mut self, _simulated: Duration) {}
    fn advance(&mut self, _present: Frame, _source: &mut dyn EntrySource) -> Advance {
        Advance::default()
    }
    fn outcome(&self, _entry: &EntryRef) -> Option<(Frame, Outcome)> {
        None
    }
    fn tree(&self, root: &Hash) -> Option<Box<dyn Tree + '_>> {
        self.trees.then(|| Box::new(StubTree(*root)) as Box<dyn Tree>)
    }
    fn physics_image(&self, _root: &Hash) -> Option<PhysicsImage> {
        None
    }
    fn view(&self) -> Arc<FrameView> {
        unreachable!("pe-diverge reads no view")
    }
    fn recheck(&mut self, from: Frame, _source: &dyn EntrySource) -> Result<(), RootError> {
        if !self.keeps {
            return Err(RootError::NotKept);
        }
        self.asked.push(from);
        self.status.recheck = Some(Recheck { from, ..Recheck::default() });
        Ok(())
    }
    fn rerun_status(&self) -> RerunStatus {
        self.status
    }
    fn module_sources(&self) -> Vec<(Hash, u64)> {
        self.named.iter().map(|m| (*m, 100)).collect()
    }
    fn module(&self, hash: &Hash) -> Option<Bytes> {
        self.held.contains(hash).then(|| Bytes::from_static(b"module"))
    }
}

fn key(i: u8) -> MemberKey {
    MemberKey([i + 1; 32])
}

fn root(i: u8) -> Hash {
    Hash([i + 1; 32])
}

/// The pair of `a` and `b`, the lower key first, in `state`.
fn pair(a: MemberKey, b: MemberKey, state: PairState) -> PairView {
    PairView { a: a.min(b), b: a.max(b), state }
}

/// Desynced since frame 240, last in step at 120; the roots in key order.
fn desynced(a: MemberKey, b: MemberKey) -> PairView {
    let roots = if a < b { [root(0), root(1)] } else { [root(1), root(0)] };
    pair(a, b, PairState::Desynced { since: Frame(240), roots, last_in_step: Some(Frame(120)) })
}

fn in_step(a: MemberKey, b: MemberKey, at: u64) -> PairView {
    pair(a, b, PairState::InStep { at: Frame(at) })
}

/// A member's pe-diverge with `members` present, `me` among them.
struct Me {
    d: Diverge,
    rep: Rep,
    src: Source,
    frame: u64,
    /// Who waits while joining, and for a state at or below which frame, as the driver heard at the last ask ([`Me::asked`]).
    waits: Vec<(MemberKey, Frame)>,
}

impl Me {
    fn new(me: MemberKey, members: &[MemberKey], rep: Rep) -> Me {
        let mut d = Diverge::new(me, Config::default());
        d.set_members(members);
        d.set_line(LineId::origin());
        Me { d, rep, src: Source, frame: 600, waits: Vec::new() }
    }
    fn now(&self) -> HostTime {
        HostTime(self.frame as i64 * NS_PER_FRAME)
    }
    /// One tick as pe-app's loop runs it: pe-diverge's time first, then the pairs.
    fn tick(&mut self, pairs: &[PairView]) -> Vec<Action> {
        self.frame += 1;
        let now = self.now();
        self.d.tick(now, &Clock, &mut self.rep, &mut self.src);
        self.d.on_pairs(pairs, now);
        self.d.actions()
    }
    fn takes(actions: &[Action]) -> Vec<(Vec<MemberKey>, Option<Frame>)> {
        (actions.iter())
            .filter_map(|a| match a {
                Action::TakeWorld { from, at_least } => Some((from.clone(), *at_least)),
                _ => None,
            })
            .collect()
    }
    /// `from` asks me for my world at or below `at`, at least `at_least`: whether the ask surfaced for the driver,
    /// and the refusals I sent at once.
    fn asked(&mut self, from: MemberKey, at: u64, at_least: u64) -> (bool, Vec<pe_diverge::ImageRefusal>) {
        let ask = pe_diverge::msg::Msg::ImageAsk {
            at: pe_diverge::msg::Key::new(LineId::origin(), Frame(at)),
            root: Hash::ZERO,
            at_least: Some(Frame(at_least)),
        };
        let now = self.now();
        self.d
            .receive(from, &ask.encode().expect("encodes"), &mut self.rep, &mut self.src, now, &Clock)
            .expect("taken");
        let out = self.d.tick(now, &Clock, &mut self.rep, &mut self.src);
        let events = self.d.image_events();
        let surfaced =
            events.iter().any(|e| matches!(e, pe_diverge::ImageEvent::Asked { asker, .. } if *asker == from));
        let waits = events.iter().filter_map(|e| match e {
            pe_diverge::ImageEvent::JoinerWaits { asker, at_or_below, .. } => Some((*asker, *at_or_below)),
            _ => None,
        });
        self.waits = waits.collect();
        (surfaced, Self::refusals(&out))
    }
    /// The refusals among messages sent.
    fn refusals(out: &[pe_seams::Outgoing]) -> Vec<pe_diverge::ImageRefusal> {
        (out.iter())
            .filter_map(|o| pe_diverge::msg::Msg::decode(&o.bytes).ok())
            .filter_map(|msg| match msg {
                pe_diverge::msg::Msg::ImageRefused { why, .. } => Some(why),
                _ => None,
            })
            .collect()
    }
    /// The refusals sent since the last tick (a driver's answer goes out at the next one).
    fn sent(&mut self) -> Vec<pe_diverge::ImageRefusal> {
        let now = self.now();
        let out = self.d.tick(now, &Clock, &mut self.rep, &mut self.src);
        Self::refusals(&out)
    }
    /// The driver serves `to`'s surfaced ask a state at `frame`: what was sent (a refusal, or an offer when empty).
    fn serve(&mut self, to: MemberKey, frame: u64) -> Vec<pe_diverge::ImageRefusal> {
        let root = Hash([frame as u8; 32]);
        self.d.serve_image(to, Frame(frame), root, vec![9; 64], Vec::new(), &mut self.rep);
        let now = self.now();
        let out = self.d.tick(now, &Clock, &mut self.rep, &mut self.src);
        Self::refusals(&out)
    }
    fn self_tests(actions: &[Action]) -> usize {
        actions.iter().filter(|a| matches!(a, Action::RunSelfTest { .. })).count()
    }
}

/// Step 1 is always first: a desync with me opens one episode, and the recheck goes from the last frame in step;
/// the health reads `Repairing` while it runs.
#[test]
fn a_desync_opens_an_episode_and_step_1_rechecks_from_the_last_frame_in_step() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    assert_eq!(m.d.open_since(), Some(Frame(240)), "step 1 is due");
    m.tick(&pairs);
    assert_eq!(m.rep.asked, vec![Frame(120)], "from j");
    assert!(m.d.is_repairing() && m.d.open_since() == Some(Frame(240)));
    let ev = m.d.events();
    assert!(ev.iter().any(|e| matches!(e, DivergeEvent::Desynced { peer, at: Frame(240), .. } if *peer == b)));
    assert!(ev.iter().any(|e| matches!(e, DivergeEvent::RungStarted { at: Frame(240), rung: Rung(1) })));
    assert_eq!((m.d.counters().episodes, m.d.counters().rechecks), (1, 1));
}

/// A recheck whose swap changed my state is a passing fault: the pairs have `t_settle` to compare in step, and once
/// they do the cure counts as rung 1. A second report of the same desync starts no second recheck
/// (@engine-architect's condition 3).
#[test]
fn a_recheck_that_changed_my_state_is_a_rung_1_cure_once_the_pair_is_in_step() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.tick(&pairs);
    assert_eq!(m.rep.asked.len(), 1, "one recheck per episode");
    m.rep.recheck_ends(true);
    m.tick(&pairs);
    assert!(m.d.is_repairing(), "settling");
    assert!(m.tick(&[in_step(a, b, 360)]).is_empty());
    let c = m.d.counters();
    assert_eq!((c.cured_by_rung[0], c.episodes_ended, c.rechecks_changed), (1, 1, 1), "{c:?}");
    assert!(m.d.events().iter().any(|e| matches!(e, DivergeEvent::Repaired { rung: Rung(1), .. })));
    assert!(!m.d.is_repairing());
}

/// One against one (n = 2): the recheck changed nothing, so the self-check runs once. Passing, the episode stands for
/// a player's choice with nothing running (health not `Repairing`: @coordinator-opus's ruling (a)), and the bundle is
/// written once; a player's choice then takes the other's world.
#[test]
fn one_against_one_with_the_self_check_passing_stands_until_a_player_chooses() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    let acts = m.tick(&pairs);
    assert_eq!(Me::self_tests(&acts), 1, "the self-check runs: {acts:?}");
    let bundles = acts.iter().filter(|a| matches!(a, Action::WriteBundle(_))).count();
    assert_eq!(bundles, 1);
    m.d.self_test_done(false, m.now());
    assert_eq!(m.d.standing(), Some(&Standing::Choice));
    assert!(!m.d.is_repairing() && m.d.open_since().is_none(), "nothing runs");
    for _ in 0..30 {
        let acts = m.tick(&pairs);
        assert!(acts.is_empty(), "no second self-test, bundle or take: {acts:?}");
    }
    assert!(!m.d.take_world(key(7), m.now()), "only a member I'm desynced with");
    assert!(m.d.take_world(b, m.now()));
    let acts = m.d.actions();
    assert_eq!(Me::takes(&acts), vec![(vec![b], Some(Frame(240)))]);
    assert!(m.d.is_repairing());
}

/// One against one, the self-check failing (a failed physics self-test): this machine takes the other's world, at or
/// above the desync's frame. Taken and in step, the cure counts as rung 2, with a rung-2 bundle naming the source.
#[test]
fn a_failed_self_check_takes_the_other_s_world_a_rung_2_cure() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    m.d.self_test_done(true, m.now());
    assert_eq!(Me::takes(&m.d.actions()), vec![(vec![b], Some(Frame(240)))]);
    m.d.world_taken(Some(b), m.now());
    // A take re-bases nothing in pe-diverge, but a pair that starts again (`Unknown`) keeps the episode.
    m.tick(&[pair(a, b, PairState::Unknown)]);
    assert_eq!(m.d.counters().episodes_ended, 0, "not ended by a pair starting again");
    let acts = m.tick(&[in_step(a, b, 600)]);
    let c = m.d.counters();
    assert_eq!((c.cured_by_rung[1], c.takes, c.self_checks_failed, c.episodes_ended), (1, 1, 1, 1), "{c:?}");
    let rung2: Vec<_> = (acts.iter())
        .filter_map(|a| match a {
            Action::WriteBundle(b) if b.rung == 2 => Some(b.sources.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(rung2, vec![vec![b]], "the rung-2 bundle names its source");
}

/// A take that every member asked failed stands, told; a take that brought no cure within `t_settle` does too.
#[test]
fn a_failed_take_stands() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    m.d.self_test_done(true, m.now());
    m.d.world_taken(None, m.now());
    assert_eq!(m.d.standing(), Some(&Standing::TakeFailed));
    assert_eq!(m.d.counters().takes_failed, 1);
}

/// Step 1 finds no kept state: the take asks for no floor (an image older than the desync's frame is a base for step
/// 1; @fable-reviewer).
#[test]
fn with_no_kept_state_the_take_asks_with_no_floor() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::default());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    let acts = m.tick(&pairs);
    assert_eq!(Me::self_tests(&acts), 1, "{acts:?}");
    m.d.self_test_done(true, m.now());
    assert_eq!(Me::takes(&m.d.actions()), vec![(vec![b], None)]);
}

/// Step 2 at n = 3: I'm desynced with both others, who are in step with each other at or above the desync's frame, so
/// I'm the odd one out and take their world with no prompt and no self-test, those I'm desynced with first.
#[test]
fn at_three_the_odd_one_out_takes_the_others_world_with_no_prompt() {
    let (a, b, c) = (key(0), key(1), key(2));
    let mut m = Me::new(a, &[a, b, c], Rep::keeping());
    let pairs = [desynced(a, b), desynced(a, c), in_step(b, c, 240)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    let acts = m.tick(&pairs);
    assert_eq!(Me::self_tests(&acts), 0);
    assert_eq!(Me::takes(&acts), vec![(vec![b, c], Some(Frame(240)))]);
}

/// At n = 3 from the majority's side: I'm in step with one other and desynced with the third. The third is the odd one
/// out and takes a world; I stand as the majority, and no player here may take the third's world.
#[test]
fn at_three_the_majority_stands_while_the_odd_one_takes() {
    let (a, b, c) = (key(0), key(1), key(2));
    let mut m = Me::new(a, &[a, b, c], Rep::keeping());
    let pairs = [in_step(a, b, 240), desynced(a, c), desynced(b, c)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    let acts = m.tick(&pairs);
    assert!(Me::takes(&acts).is_empty() && Me::self_tests(&acts) == 0, "{acts:?}");
    assert_eq!(m.d.standing(), Some(&Standing::Majority));
    assert!(!m.d.take_world(c, m.now()), "no choice in the single largest group");
}

/// Two against two (n = 4): each side has someone in step with it, but no group is the largest, so nobody takes a
/// world on the groups alone: each member's self-check runs, and passing, all four stand tied, a player's choice open
/// (@fable-reviewer's rows: the note's wording would have had both sides import at once; item 3's split).
#[test]
fn two_against_two_nobody_takes_a_world() {
    let k: Vec<MemberKey> = (0..4).map(key).collect();
    for me in 0..4 {
        let mine = if me < 2 { [0, 1] } else { [2, 3] };
        let pairs: Vec<PairView> = (0..4)
            .flat_map(|i| ((i + 1)..4).map(move |j| (i, j)))
            .map(|(i, j)| {
                let same = (i < 2) == (j < 2);
                if same { in_step(k[i], k[j], 240) } else { desynced(k[i], k[j]) }
            })
            .collect();
        let mut m = Me::new(k[me], &k, Rep::keeping());
        m.tick(&pairs);
        m.tick(&pairs);
        m.rep.recheck_ends(false);
        let acts = m.tick(&pairs);
        assert!(Me::takes(&acts).is_empty(), "member {me} (with {mine:?}) took a world: {acts:?}");
        assert_eq!(Me::self_tests(&acts), 1, "member {me}: the self-check runs");
        m.d.self_test_done(false, m.now());
        assert_eq!(m.d.standing(), Some(&Standing::Tied), "member {me}");
    }
}

/// The k players' pair states at 2 v 2 (`left` the first two), for the rows below.
fn two_v_two(k: &[MemberKey]) -> Vec<PairView> {
    (0..4)
        .flat_map(|i| ((i + 1)..4).map(move |j| (i, j)))
        .map(|(i, j)| if (i < 2) == (j < 2) { in_step(k[i], k[j], 240) } else { desynced(k[i], k[j]) })
        .collect()
}

/// Two against two with one member's self-test failing (@fable-reviewer's item 3): it takes a world from the members
/// it's desynced with; the others stand tied.
#[test]
fn two_against_two_a_failed_self_test_takes_the_other_group_s_world() {
    let k: Vec<MemberKey> = (0..4).map(key).collect();
    let pairs = two_v_two(&k);
    let mut m = Me::new(k[0], &k, Rep::keeping());
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    m.d.self_test_done(true, m.now());
    assert_eq!(Me::takes(&m.d.actions()), vec![(vec![k[2], k[3]], Some(Frame(240)))]);
}

/// Two against three (n = 5): the two are tied or smaller, so each runs its self-check and, passing, stands with the
/// choice open; the three are the single largest group against a group of two, so they stand with no choice: the
/// two's players may take their world (@fable-reviewer's correction to item 3).
#[test]
fn two_against_three_the_two_self_check_and_the_three_stand() {
    let k: Vec<MemberKey> = (0..5).map(key).collect();
    let small = |i: usize| i < 2;
    let pairs: Vec<PairView> = (0..5)
        .flat_map(|i| ((i + 1)..5).map(move |j| (i, j)))
        .map(|(i, j)| if small(i) == small(j) { in_step(k[i], k[j], 240) } else { desynced(k[i], k[j]) })
        .collect();
    for me in [0, 3] {
        let mut m = Me::new(k[me], &k, Rep::keeping());
        m.tick(&pairs);
        m.tick(&pairs);
        m.rep.recheck_ends(false);
        let acts = m.tick(&pairs);
        assert!(Me::takes(&acts).is_empty(), "member {me}: {acts:?}");
        if small(me) {
            assert_eq!(Me::self_tests(&acts), 1, "member {me}");
            m.d.self_test_done(false, m.now());
            assert_eq!(m.d.standing(), Some(&Standing::Tied));
        } else {
            assert_eq!(Me::self_tests(&acts), 0, "member {me}");
            assert_eq!(m.d.standing(), Some(&Standing::Larger));
            assert!(!m.d.take_world(k[0], m.now()));
        }
    }
}

/// My partner's signature at the desync's frame is still in flight (its pair with me reads `Unknown`): I'm not the odd
/// one out while it is (@fable-reviewer's item 4). It comes one period later, in step with me: nobody takes a world.
#[test]
fn at_two_against_two_a_partner_s_late_signature_takes_nothing() {
    let k: Vec<MemberKey> = (0..4).map(key).collect();
    let mut late = two_v_two(&k);
    late.retain(|p| !(p.a == k[0].min(k[1]) && p.b == k[0].max(k[1])));
    late.push(pair(k[0], k[1], PairState::Unknown));
    let mut m = Me::new(k[0], &k, Rep::keeping());
    m.tick(&late);
    m.tick(&late);
    m.rep.recheck_ends(false);
    for _ in 0..60 {
        let acts = m.tick(&late);
        assert!(Me::takes(&acts).is_empty(), "no take while my partner's pair is undecided: {acts:?}");
    }
    // The tick decides before it reads the pairs: the decision on the signature that came shows on the next.
    let mut acts = m.tick(&two_v_two(&k));
    acts.extend(m.tick(&two_v_two(&k)));
    assert!(Me::takes(&acts).is_empty() && Me::self_tests(&acts) == 1, "tied once it came: {acts:?}");
}

/// One alone against two groups of two (n = 5): no single largest group, so it's step 3: the self-check runs, and
/// passing, it stands and is told.
#[test]
fn one_against_two_groups_of_two_is_told_not_taken() {
    let k: Vec<MemberKey> = (0..5).map(key).collect();
    let mut pairs = vec![in_step(k[1], k[2], 240), in_step(k[3], k[4], 240)];
    for i in 1..5 {
        pairs.push(desynced(k[0], k[i]));
    }
    pairs.extend([desynced(k[1], k[3]), desynced(k[1], k[4]), desynced(k[2], k[3]), desynced(k[2], k[4])]);
    let mut m = Me::new(k[0], &k, Rep::keeping());
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    let acts = m.tick(&pairs);
    assert!(Me::takes(&acts).is_empty());
    assert_eq!(Me::self_tests(&acts), 1);
    m.d.self_test_done(false, m.now());
    assert_eq!(m.d.standing(), Some(&Standing::Choice));
}

/// A script module the world activates that this machine couldn't build (or never got) is the build-asymmetry case at
/// any n: no world is taken (it would still activate it), and the notice names the script (@coordinator-opus's
/// ruling, 2026-12-10). At n = 2 (EA's row) and as the odd one out at n = 3 alike.
#[test]
fn a_script_this_machine_couldn_t_build_takes_no_world_and_is_named() {
    let module = Hash([0xab; 32]);
    for n in [2u8, 3] {
        let k: Vec<MemberKey> = (0..n).map(key).collect();
        let mut pairs: Vec<PairView> = (1..usize::from(n)).map(|i| desynced(k[0], k[i])).collect();
        if n == 3 {
            pairs.push(in_step(k[1], k[2], 240));
        }
        let rep = Rep { keeps: true, named: vec![module], held: vec![module], ..Rep::default() };
        let mut m = Me::new(k[0], &k, rep);
        m.d.module_build_failed(module);
        m.tick(&pairs);
        m.tick(&pairs);
        m.rep.recheck_ends(false);
        let acts = m.tick(&pairs);
        assert!(Me::takes(&acts).is_empty() && Me::self_tests(&acts) == 0, "n = {n}: {acts:?}");
        assert_eq!(m.d.standing(), Some(&Standing::Module { module, failed: true }), "n = {n}");
        assert!(!m.d.take_world(k[1], m.now()), "n = {n}: no choice for a script this machine can't run");
        let notes = m.d.notes();
        assert!(notes.iter().any(|t| t.contains("couldn't build script abababab")), "n = {n}: {notes:?}");
    }
    // Never got it: the same.
    let (a, b) = (key(0), key(1));
    let rep = Rep { keeps: true, named: vec![module], ..Rep::default() };
    let mut m = Me::new(a, &[a, b], rep);
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    assert_eq!(m.d.standing(), Some(&Standing::Module { module, failed: false }));
    // It arrives while the episode stands: the episode decides again (@fable-reviewer's item 1), at n = 2 by the
    // self-check.
    m.rep.held.push(module);
    let acts = m.tick(&pairs);
    assert_eq!(Me::self_tests(&acts), 1, "decided again once the script came: {acts:?}");
}

/// A late action this machine couldn't apply turns up while the episode stands for a choice (its re-run's loss
/// reported after the decision): it decides again and takes the other's world with no prompt (@fable-reviewer's item
/// 1; the ruled automatic take at n = 2).
#[test]
fn an_unapplied_action_found_while_standing_takes_a_world() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    m.d.self_test_done(false, m.now());
    assert_eq!(m.d.standing(), Some(&Standing::Choice));
    m.rep.status.unapplied_from = Some(Frame(200));
    let acts = m.tick(&pairs);
    assert_eq!(Me::takes(&acts), vec![(vec![b], Some(Frame(240)))], "{acts:?}");
}

/// A machine that gave up its history (no member had it to give) knows that its world lacks actions. With one other player
/// there is no group to be the odd one out against, and its self-check would pass: it takes the other's world all the
/// same, with no prompt, tries again if that fails, and stops once it's in step.
#[test]
fn a_history_given_up_takes_the_other_s_world_with_two_players() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.d.history_given_up(Frame(240));
    let mut acts = m.tick(&pairs);
    acts.extend(m.tick(&pairs));
    m.rep.recheck_ends(false);
    acts.extend(m.tick(&pairs));
    assert_eq!(Me::takes(&acts), vec![(vec![b], Some(Frame(240)))], "{acts:?}");
    assert_eq!((Me::self_tests(&acts), m.d.counters().self_checks_failed), (0, 1), "{acts:?}");
    // The take fails: it is tried again by itself, for the same reason.
    m.d.world_taken(None, m.now());
    assert_eq!(m.d.standing(), Some(&Standing::TakeFailed));
    let again = (0..40 * 60).any(|_| !Me::takes(&m.tick(&pairs)).is_empty());
    assert!(again, "the failed take wasn't tried again");
    // The world goes in and the pair compares: a later desync is judged anew, by its own self-check.
    m.d.world_taken(Some(b), m.now());
    m.tick(&[in_step(a, b, 900)]);
    assert!(m.d.standing().is_none() && !m.d.taking(), "the episode ended");
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    let acts = m.tick(&pairs);
    assert!(Me::takes(&acts).is_empty(), "the old hole counts no more: {acts:?}");
    assert_eq!(Me::self_tests(&acts), 1, "{acts:?}");
}

/// Given up while the episode already stands for a player's choice: it decides again and takes the other's world.
#[test]
fn a_history_given_up_while_standing_takes_a_world() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    m.d.self_test_done(false, m.now());
    assert_eq!(m.d.standing(), Some(&Standing::Choice));
    m.d.history_given_up(Frame(240));
    let acts = m.tick(&pairs);
    assert_eq!(Me::takes(&acts), vec![(vec![b], Some(Frame(240)))], "{acts:?}");
}

/// An automatic take that failed (the donor busy, the link down) is retried after `t_settle`, doubling, and cures
/// (@fable-reviewer's item 1): no player needs to act.
#[test]
fn a_failed_automatic_take_is_retried_and_cures() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    m.d.self_test_done(true, m.now());
    assert_eq!(Me::takes(&m.d.actions()).len(), 1);
    m.d.world_taken(None, m.now());
    assert_eq!(m.d.standing(), Some(&Standing::TakeFailed));
    let failed_at = m.frame;
    let mut retried = None;
    for _ in 0..2_000 {
        if !Me::takes(&m.tick(&pairs)).is_empty() {
            retried = Some(m.frame - failed_at);
            break;
        }
    }
    let after = retried.expect("the take is retried");
    assert!((600..=660).contains(&after), "after t_settle plus a jitter: {after} frames");
    m.d.world_taken(Some(b), m.now());
    m.tick(&[in_step(a, b, 900)]);
    let c = m.d.counters();
    assert_eq!((c.take_retries, c.takes, c.takes_failed, c.cured_by_rung[1]), (1, 2, 1, 1), "{c:?}");
}

/// While I check myself, my world above the last frame in step may be the wrong one: an ask for it is told not yet, at the
/// ask and at the answer to one that surfaced before. An ask up to that frame surfaces, and so does one once the check
/// has ended.
#[test]
fn a_member_checking_itself_gives_no_world_yet() {
    let not_yet = |r: &[pe_diverge::ImageRefusal]| matches!(r, [pe_diverge::ImageRefusal::NotYet { .. }]);
    let (a, b, c) = (key(0), key(1), key(2));
    let mut m = Me::new(a, &[a, b, c], Rep { trees: true, ..Rep::keeping() });
    let (surfaced, none) = m.asked(c, 300, 240);
    assert!(surfaced && none.is_empty(), "no desync: the driver answers");
    let pairs = [in_step(a, b, 240), desynced(a, c), desynced(b, c)];
    m.tick(&pairs);
    assert!(not_yet(&m.serve(c, 300)), "the check is due");
    m.tick(&pairs);
    let (surfaced, refused) = m.asked(c, 300, 240);
    assert!(!surfaced && not_yet(&refused), "the check runs: {refused:?}");
    let (surfaced, refused) = m.asked(c, 121, 0);
    assert!(!surfaced && not_yet(&refused), "wrong since any frame above the last in step: {refused:?}");
    let (surfaced, none) = m.asked(b, 120, 0);
    assert!(surfaced && none.is_empty(), "the last frame in step: {none:?}");
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    let (surfaced, none) = m.asked(c, 300, 240);
    assert!(surfaced && none.is_empty(), "the check changed nothing: {none:?}");
    assert!(m.serve(c, 300).is_empty(), "served");

    // The physics self-test is a check too (one against one).
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let two = [desynced(a, b)];
    m.tick(&two);
    m.tick(&two);
    m.rep.recheck_ends(false);
    assert_eq!(Me::self_tests(&m.tick(&two)), 1);
    assert!(not_yet(&m.asked(b, 300, 240).1), "the self-test runs");

    // A check that changed my state: an ask that stood is dropped, so no hold begun before answers it, and none is
    // taken until the pairs compare again.
    let mut m = Me::new(a, &[a, b, c], Rep { trees: true, ..Rep::keeping() });
    assert!(m.asked(c, 300, 240).0);
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(true);
    assert!(not_yet(&m.sent()), "the ask that stood");
    assert!(m.serve(c, 300).is_empty() && m.d.counters().images_offered == 0, "the old hold's answer goes nowhere");
    assert!(not_yet(&m.asked(c, 300, 240).1), "settling");
    m.tick(&[in_step(a, b, 360), in_step(a, c, 360), in_step(b, c, 360)]);
    assert!(m.asked(c, 360, 240).0, "in step again");
}

/// Two that check themselves and ask each other are both told not yet, and both checks end all the same.
#[test]
fn two_that_check_themselves_wait_for_no_answer() {
    let (a, b) = (key(0), key(1));
    for (me, other) in [(a, b), (b, a)] {
        let mut m = Me::new(me, &[a, b], Rep::keeping());
        let pairs = [desynced(a, b)];
        m.tick(&pairs);
        m.tick(&pairs);
        let (surfaced, refused) = m.asked(other, 300, 240);
        assert!(!surfaced && matches!(refused[..], [pe_diverge::ImageRefusal::NotYet { .. }]), "{refused:?}");
        m.rep.recheck_ends(true);
        m.tick(&pairs);
        m.tick(&[in_step(a, b, 360)]);
        assert_eq!((m.d.counters().rechecks_changed, m.d.counters().episodes_ended), (1, 1));
    }
}

/// A check that doesn't end keeps an asker waiting for 20 s, then its ask surfaces.
#[test]
fn a_check_that_never_ends_keeps_an_asker_for_20_s() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    let first = m.frame;
    while !m.asked(b, 300, 240).0 {
        assert!(m.frame < first + 25 * 60, "never");
        m.frame += 60;
        m.tick(&pairs);
    }
    assert!((19..=21).contains(&((m.frame - first) / 60)), "{} frames", m.frame - first);
    assert!(m.d.is_repairing(), "the check still runs");
}

/// One desync after another, each with its check: an asker is told not yet for 20 s in all, then its ask surfaces, though
/// a check runs.
#[test]
fn checks_one_after_another_can_t_keep_an_asker_waiting_for_good() {
    let (a, b, c) = (key(0), key(1), key(2));
    let mut m = Me::new(a, &[a, b, c], Rep::keeping());
    let (split, one) = ([desynced(a, b), in_step(a, c, 240)], [in_step(a, b, 360), in_step(a, c, 360)]);
    let first = m.frame;
    loop {
        m.tick(&split);
        m.tick(&split);
        let (surfaced, refused) = m.asked(c, 300, 0);
        let waited = (m.frame - first) / 60;
        if surfaced {
            assert!((19..=22).contains(&waited), "after {waited} s");
            break;
        }
        assert!(
            matches!(refused[..], [pe_diverge::ImageRefusal::NotYet { .. }]) && waited < 25,
            "{waited} s: {refused:?}"
        );
        m.frame += 60;
        m.rep.recheck_ends(true);
        m.tick(&split);
        m.tick(&one);
    }
    assert!(m.d.counters().rechecks > 10, "{:?}", m.d.counters());
}

/// Two members taking from each other at once (both self-tests failing at n = 2, or both players choosing) refuse each
/// other's ask while they take, so neither imports the world it's replacing (@fable-reviewer's item 5).
#[test]
fn a_member_taking_a_world_refuses_an_ask_for_its_own() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    m.d.self_test_done(true, m.now());
    assert!(m.d.taking());
    let ask = pe_diverge::msg::Msg::ImageAsk {
        at: pe_diverge::msg::Key::new(LineId::origin(), Frame(300)),
        root: Hash::ZERO,
        at_least: Some(Frame(240)),
    };
    let now = m.now();
    m.d.receive(b, &ask.encode().expect("encodes"), &mut m.rep, &mut m.src, now, &Clock).expect("taken");
    let out = m.d.tick(now, &Clock, &mut m.rep, &mut m.src);
    let refused = out
        .iter()
        .filter_map(|o| pe_diverge::msg::Msg::decode(&o.bytes).ok())
        .any(|msg| matches!(msg, pe_diverge::msg::Msg::ImageRefused { why: pe_diverge::ImageRefusal::NotHeld, .. }));
    assert!(refused, "the world being replaced isn't served");
}

/// A player who is only joining has no world to swap: asking a member that takes one itself, they are told not yet, longer
/// than the joiner waits with another member left to ask, and their next ask after the take surfaces. Red before: refused
/// `NotHeld`, which ends a join with nobody else to ask.
#[test]
fn a_member_taking_a_world_tells_a_joining_player_not_yet() {
    let (a, b, c) = (key(0), key(1), key(2));
    let mut m = Me::new(a, &[a, b, c], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    m.d.self_test_done(true, m.now());
    assert!(m.d.taking());
    m.d.set_joining([c].into());
    let (surfaced, refused) = m.asked(c, 300, 240);
    assert!(!surfaced, "my world is being replaced");
    assert_eq!(m.waits, vec![(c, Frame(300))], "the driver hears that c waits");
    let [pe_diverge::ImageRefusal::NotYet { retry_after_us }] = refused[..] else { panic!("{refused:?}") };
    assert!(retry_after_us > 5_000_000, "{retry_after_us}");
    assert_eq!(m.asked(b, 300, 240), (false, vec![pe_diverge::ImageRefusal::NotHeld]), "b would swap worlds with me");
    assert_eq!(m.waits, vec![], "b isn't joining");
    m.d.world_taken(None, m.now());
    assert!(!m.d.taking() && m.asked(c, 300, 240).0, "nobody gave one: the driver answers for mine");
}

/// The driver makes this machine's world whole without what it lacked, while a world is being taken for that: the take is
/// over, and the world is given from then on. Nothing counts as cured by it.
#[test]
fn a_world_started_over_ends_the_take_under_way() {
    let (a, b, c) = (key(0), key(1), key(2));
    let mut m = Me::new(a, &[a, b, c], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.d.history_given_up(Frame(240));
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    assert!(m.d.taking() && m.d.knows_a_lack());
    m.d.set_joining([c].into());
    assert!(!m.asked(c, 300, 240).0);
    m.d.started_over(m.now());
    assert!(!m.d.taking() && !m.d.knows_a_lack());
    assert!(m.asked(c, 300, 240).0, "the driver answers for the world as it is now");
    m.tick(&[]);
    assert_eq!(m.d.counters().cured_by_rung, [0; 5]);
}

/// Both press at once (one against one): my take is under way when the other's ask for my world comes, so it's refused,
/// and that member is reported apart (`refused_while_taking`), never among `takers()`, which stays an observed fact.
/// Both takes fail; a retry can be pressed, and it clears the record (@coordinator-opus's ruling, @gnosarium-ux's
/// finding).
#[test]
fn both_pressing_at_once_is_reported_apart_and_a_retry_can_be_pressed() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    m.d.self_test_done(true, m.now());
    let ask = pe_diverge::msg::Msg::ImageAsk {
        at: pe_diverge::msg::Key::new(LineId::origin(), Frame(300)),
        root: Hash::ZERO,
        at_least: Some(Frame(240)),
    };
    let now = m.now();
    m.d.receive(b, &ask.encode().expect("encodes"), &mut m.rep, &mut m.src, now, &Clock).expect("taken");
    assert_eq!(m.d.refused_while_taking(), vec![b]);
    assert!(m.d.takers().is_empty(), "b isn't taking anything");
    assert_eq!(m.d.took_from(), vec![b]);
    m.d.world_taken(None, m.now());
    assert_eq!(m.d.standing(), Some(&Standing::TakeFailed));
    assert_eq!(m.d.refused_while_taking(), vec![b], "kept until the episode decides again");
    assert!(m.d.take_world(b, m.now()), "a retry can be pressed");
    assert!(m.d.refused_while_taking().is_empty() && m.d.takers().is_empty());
}

/// One against one against one, all different: a player here takes A's world, which goes in (in step with A), while
/// B still differs from both. That is no failed take: the episode decides again, now in the larger group against B
/// alone (@fable-reviewer's note).
#[test]
fn a_take_that_went_in_amid_a_three_way_split_decides_again_not_failed() {
    let (me, a, b) = (key(0), key(1), key(2));
    let mut m = Me::new(me, &[me, a, b], Rep::keeping());
    let split = [desynced(me, a), desynced(me, b), desynced(a, b)];
    m.tick(&split);
    m.tick(&split);
    m.rep.recheck_ends(false);
    m.tick(&split);
    m.d.self_test_done(false, m.now());
    assert_eq!(m.d.standing(), Some(&Standing::Choice));
    assert!(m.d.take_world(a, m.now()));
    m.d.world_taken(Some(a), m.now());
    let after = [in_step(me, a, 900), desynced(me, b), desynced(a, b)];
    for _ in 0..700 {
        m.tick(&after);
    }
    assert_eq!(m.d.standing(), Some(&Standing::Majority), "{:?}", m.d.counters());
    assert_eq!(m.d.counters().takes_failed, 0);
}

/// A late action this machine knows it couldn't apply fails its self-check at once, whoever is in step with it: it
/// takes the world of a member it's desynced with (@coordinator-opus's rulings). Its own images at or above that frame
/// are never served, so a group that can't apply an entry never makes the one correct member import its world
/// (condition 3: n = 3, two can't apply, one can). (S1, ruling (c)) The ask surfaces for the driver, whose hold says
/// whether to wait or refuse; a `NotHeld` the driver sends is noted against an asker my take refused, as one at the ask
/// is. (The serve's own refusal of a state at or above the frame is the next rows'.)
#[test]
fn a_late_action_this_machine_couldn_t_apply_takes_a_world_and_serves_none() {
    let (a, b, c) = (key(0), key(1), key(2));
    // b and c couldn't apply it; a could. From b's side: in step with c, desynced with a.
    let mut rep = Rep::keeping();
    rep.status.unapplied_from = Some(Frame(200));
    rep.trees = true;
    let mut m = Me::new(b, &[a, b, c], rep);
    let pairs = [desynced(a, b), desynced(a, c), in_step(b, c, 240)];
    // a asks b for its world at or below 300, at least 240, before b's check, which would tell it not yet: surfaced for
    // the driver, whose hold isn't done until b's take has begun.
    let (surfaced, refused) = m.asked(a, 300, 240);
    assert!(surfaced && refused.is_empty(), "the driver answers it: {refused:?}");
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    let acts = m.tick(&pairs);
    assert_eq!(Me::takes(&acts), vec![(vec![a], Some(Frame(240)))], "{acts:?}");
    assert_eq!(m.d.counters().self_checks_failed, 1);
    assert!(m.d.taking(), "the failed self-check takes a's world");
    // The driver's hold found nothing to serve: a's ask is refused, and noted as refused while b takes.
    m.d.refuse_image(a, pe_diverge::ImageRefusal::NotHeld);
    assert_eq!(m.sent(), vec![pe_diverge::ImageRefusal::NotHeld]);
    assert_eq!(m.d.refused_while_taking(), vec![a], "the driver's NotHeld counts as one at the ask");
    assert_eq!(m.d.counters().images_offered, 0);
}

/// Two members lost the same late action, and their worlds differ from each other too. The third, who did it, is whole, but
/// its pairs with them only read catching up. Each asks the other first, who has no world to give, and then the third.
/// Whoever is only joining isn't asked. Red with only the desynced asked: the two asked each other for good (v0.3.0's full
/// run, on a loaded machine).
#[test]
fn two_that_lack_the_same_action_ask_whoever_is_whole() {
    let (a, b, c, d) = (key(0), key(1), key(2), key(3));
    let mut rep = Rep::keeping();
    rep.status.unapplied_from = Some(Frame(200));
    let mut m = Me::new(b, &[a, b, c, d], rep);
    m.d.set_joining([d].into());
    let behind = |k| pair(b, k, PairState::CatchingUp { last_in_step: Some(Frame(120)) });
    let pairs = [desynced(a, b), behind(c), behind(d)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    let acts = m.tick(&pairs);
    assert_eq!(Me::takes(&acts), vec![(vec![a, c], Some(Frame(240)))], "{acts:?}");
    // It names both while it asks, and then whose world it got.
    assert_eq!(m.d.took_from(), vec![a, c]);
    m.d.world_taken(Some(c), m.now());
    assert_eq!(m.d.took_from(), vec![c]);
}

/// (S1, @fable-reviewer's no-keeper case, ruled by @coordinator-opus; @engine-architect's shape) Entries a machine
/// holds that its world lacks (`lacked_from`: it gave up a history fetch no member could serve) bar only its serving:
/// no self-check fails and no world is taken for them, but no image of its at or above that frame is served. So two
/// members lacking the same history, in step with each other, never make the one complete member, the odd one out at
/// n = 3, import their world (the overwrite). (Ruling (c)) The ask surfaces for the driver, which waits while a fetch
/// is under way and refuses otherwise; the serve refuses a state at or above the frame whatever the driver names, and
/// serves one below it.
#[test]
fn entries_a_world_lacks_refuse_its_images_and_take_nothing() {
    let (a, b, c) = (key(0), key(1), key(2));
    // b and c lack the history from 200; a holds it. From b's side: in step with c, desynced with a.
    let mut rep = Rep::keeping();
    rep.status.lacked_from = Some(Frame(200));
    rep.trees = true;
    let mut m = Me::new(b, &[a, b, c], rep);
    let pairs = [desynced(a, b), desynced(a, c), in_step(b, c, 240)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    let acts = m.tick(&pairs);
    assert!(Me::takes(&acts).is_empty(), "b is in the larger group: it takes no world: {acts:?}");
    assert_eq!(m.d.counters().self_checks_failed, 0, "lacked entries fail no self-check");
    // a, the odd one out, asks b for its world at or below 300, at least 240: surfaced, and a state there is refused.
    let (surfaced, refused) = m.asked(a, 300, 240);
    assert!(surfaced && refused.is_empty(), "the driver answers it: {refused:?}");
    assert_eq!(m.serve(a, 260), vec![pe_diverge::ImageRefusal::NotHeld], "b serves no world lacking entries it holds");
    // c asks with a lower bound below the frame: a state below it is offered.
    let (surfaced, refused) = m.asked(c, 300, 150);
    assert!(surfaced && refused.is_empty(), "{refused:?}");
    assert!(m.serve(c, 180).is_empty(), "a state below what b's world lacks is served");
    assert_eq!(m.d.counters().images_offered, 1);
}

/// S1 finding 3 (@coordinator-opus's ruling (d)): a member whose replica lost a late action's re-run, with no desync of
/// its own (its pairs only "catching up"), serves no world at or above the lost frame: a catch-up asking it for one is
/// refused (by the driver's hold, or at the serve: ruling (c)), so the asker finds a member whose world holds the
/// action, if there is one.
#[test]
fn a_member_with_a_lost_re_run_and_no_episode_serves_no_world_above_it() {
    let (a, b, c) = (key(0), key(1), key(2));
    let mut rep = Rep::keeping();
    rep.status.unapplied_from = Some(Frame(200));
    rep.trees = true;
    let mut m = Me::new(b, &[a, b, c], rep);
    let pairs = [in_step(a, c, 240)];
    m.tick(&pairs);
    assert_eq!(m.d.counters().episodes, 0, "no desync, so no episode: {:?}", m.d.counters());
    let (surfaced, refused) = m.asked(a, 300, 201);
    assert!(surfaced && refused.is_empty(), "the driver answers it: {refused:?}");
    assert_eq!(
        m.serve(a, 260),
        vec![pe_diverge::ImageRefusal::NotHeld],
        "b serves no world lacking the action it lost"
    );
    assert_eq!(m.d.counters().images_offered, 0);
}

/// (S1, @coordinator-opus's ruling (c)) A donor whose world lacks entries it holds (`lacked_from`) while its history
/// fetch is under way would serve within seconds: pe-diverge doesn't refuse the ask itself, since a `NotHeld` makes
/// the asker (a sole donor's joiner) drop this donor for good. The ask surfaces, the driver answers `NotYet`, and the
/// asker's next ask surfaces again at once. Red before: refused `NotHeld` at the ask, nothing surfaced.
#[test]
fn an_ask_above_what_a_world_lacks_surfaces_for_the_driver_to_answer() {
    let (a, b) = (key(0), key(1));
    let mut rep = Rep::keeping();
    rep.status.lacked_from = Some(Frame(200));
    let mut m = Me::new(b, &[a, b], rep);
    m.tick(&[in_step(a, b, 240)]);
    let (surfaced, refused) = m.asked(a, 300, 240);
    assert_eq!(refused, vec![], "not refused at the ask");
    assert!(surfaced, "surfaced for the driver");
    let wait = pe_diverge::ImageRefusal::NotYet { retry_after_us: 6_000_000 };
    m.d.refuse_image(a, wait);
    assert_eq!(m.sent(), vec![wait], "the driver's NotYet reaches a");
    let (surfaced, refused) = m.asked(a, 300, 240);
    assert!(surfaced && refused.is_empty(), "a NotYet leaves no t_peer wait: {refused:?}");
}

/// A pair leaves the episode only once it compares in step again, or its peer leaves the present set (no cure then).
#[test]
fn a_peer_leaving_ends_its_pair_with_no_cure() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(true);
    m.tick(&pairs);
    m.d.set_members(&[a]);
    m.tick(&pairs);
    let c = m.d.counters();
    assert_eq!((c.episodes_ended, c.cured_by_rung[0], c.desyncs_ended), (1, 0, 1), "{c:?}");
}

/// Third parties' pairs open nothing here: only a pair this machine is in does.
#[test]
fn another_pair_s_desync_opens_nothing() {
    let (a, b, c) = (key(0), key(1), key(2));
    let mut m = Me::new(a, &[a, b, c], Rep::keeping());
    for _ in 0..5 {
        assert!(m.tick(&[desynced(b, c), in_step(a, b, 240), in_step(a, c, 240)]).is_empty());
    }
    assert_eq!((m.d.counters().episodes, m.rep.asked.len()), (0, 0));
}

/// D (`k[0]`), desynced with every other member, after its recheck changed nothing: the deciding tick's actions.
fn decide_alone(k: &[MemberKey], others: &[PairView]) -> (Me, Vec<Action>) {
    let mut pairs: Vec<PairView> = (1..k.len()).map(|i| desynced(k[0], k[i])).collect();
    pairs.extend_from_slice(others);
    let mut m = Me::new(k[0], k, Rep::keeping());
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    let acts = m.tick(&pairs);
    (m, acts)
}

/// (The full review's recovery finding 2; the user's pairwise rule) A group needs every
/// pair in step directly. A in step with B and B with C, while A and C are unknown, catching up, desynced, or in step
/// only below the desync, is no group of three: the largest groups are A-B and B-C, tied, so D, alone, runs its
/// self-check and takes no world. Before the fix the walk followed A-B-C and D took their world with no self-check.
#[test]
fn a_chain_of_matches_is_no_group_and_takes_no_world() {
    let k: Vec<MemberKey> = (0..4).map(key).collect();
    let (a, b, c) = (k[1], k[2], k[3]);
    let ac_cases: [(&str, Option<PairView>); 5] = [
        ("absent", None),
        ("unknown", Some(pair(a, c, PairState::Unknown))),
        ("catching up", Some(pair(a, c, PairState::CatchingUp { last_in_step: Some(Frame(120)) }))),
        ("desynced", Some(desynced(a, c))),
        ("in step only below the desync", Some(in_step(a, c, 120))),
    ];
    for (case, ac) in ac_cases {
        let mut others = vec![in_step(a, b, 240), in_step(b, c, 300)];
        others.extend(ac);
        let (m, acts) = decide_alone(&k, &others);
        assert!(Me::takes(&acts).is_empty(), "A-C {case}: no automatic take of A, B and C: {acts:?}");
        assert_eq!(Me::self_tests(&acts), 1, "A-C {case}: alone with no single largest group, the self-check runs");
        assert!(m.d.groups().iter().all(|g| g.len() <= 2), "A-C {case}: {:?}", m.d.groups());
    }
}

/// The control: A-B, B-C and A-C each in step at or above the desync, at three different frames (the pairwise rule
/// allows that), is a group of three, and D takes its world.
#[test]
fn every_pair_in_step_at_its_own_frame_is_a_group() {
    let k: Vec<MemberKey> = (0..4).map(key).collect();
    let (a, b, c) = (k[1], k[2], k[3]);
    let (_, acts) = decide_alone(&k, &[in_step(a, b, 240), in_step(b, c, 360), in_step(a, c, 480)]);
    assert_eq!(Me::takes(&acts), vec![(vec![a, b, c], Some(Frame(240)))]);
    assert_eq!(Me::self_tests(&acts), 0);
}

/// A-B in step, C alone (desynced with both): A-B is the single largest group, and D takes its world.
#[test]
fn a_pair_against_lone_members_is_the_single_largest_group() {
    let k: Vec<MemberKey> = (0..4).map(key).collect();
    let (a, b, c) = (k[1], k[2], k[3]);
    let (_, acts) = decide_alone(&k, &[in_step(a, b, 240), desynced(a, c), desynced(b, c)]);
    assert_eq!(Me::takes(&acts), vec![(vec![a, b], Some(Frame(240)))]);
}

/// A complete A-B-C with E in step with A only: A-B-C is still the single largest group (E isn't in it), so D takes
/// from A, B and C, and not from E. Before the fix the walk counted A-B-C-E as one group of four.
#[test]
fn a_member_in_step_with_one_of_a_group_is_not_in_it() {
    let k: Vec<MemberKey> = (0..5).map(key).collect();
    let (a, b, c, e) = (k[1], k[2], k[3], k[4]);
    let others = [
        in_step(a, b, 240),
        in_step(b, c, 240),
        in_step(a, c, 240),
        in_step(a, e, 240),
        desynced(b, e),
        desynced(c, e),
    ];
    let (m, acts) = decide_alone(&k, &others);
    assert_eq!(Me::takes(&acts), vec![(vec![a, b, c], Some(Frame(240)))]);
    assert_eq!(m.d.groups()[1], vec![a, b, c], "{:?}", m.d.groups());
}

/// A chain A-B-C beside a complete pair E-F: the largest groups are A-B, B-C and E-F, all of two, so no single largest
/// group; the chain isn't dropped to make E-F the largest. D self-checks and takes nothing. Before the fix A-B-C counted
/// as the single largest group of three.
#[test]
fn a_chain_beside_a_pair_leaves_no_single_largest_group() {
    let k: Vec<MemberKey> = (0..6).map(key).collect();
    let (a, b, c, e, f) = (k[1], k[2], k[3], k[4], k[5]);
    let mut others = vec![in_step(a, b, 240), in_step(b, c, 240), desynced(a, c), in_step(e, f, 240)];
    for x in [a, b, c] {
        for y in [e, f] {
            others.push(desynced(x, y));
        }
    }
    let (_, acts) = decide_alone(&k, &others);
    assert!(Me::takes(&acts).is_empty(), "{acts:?}");
    assert_eq!(Me::self_tests(&acts), 1);
}

/// From inside: I'm in step with A, A with B, and I'm desynced with B. Mine is A and me, B's is A and B: tied, so I run
/// my self-check rather than stand as the single largest group of three (before the fix: `Majority`).
#[test]
fn in_step_with_one_who_is_in_step_with_my_peer_is_a_tie() {
    let (me, a, b) = (key(0), key(1), key(2));
    let pairs = [in_step(me, a, 240), in_step(a, b, 240), desynced(me, b)];
    let mut m = Me::new(me, &[me, a, b], Rep::keeping());
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    let acts = m.tick(&pairs);
    assert!(Me::takes(&acts).is_empty(), "{acts:?}");
    assert_eq!(Me::self_tests(&acts), 1, "tied: the self-check runs");
    m.d.self_test_done(false, m.now());
    assert_eq!(m.d.standing(), Some(&Standing::Tied));
}

/// (The full review's recovery finding 3) The recheck ends unchanged on the tick that the others' late signatures put
/// everyone back in step. The tick decides on last tick's view (the odd one out: a take), then the new pairs end the
/// episode: the take is withdrawn before the driver sees it, and no rung 2 is counted. The recheck still counts.
#[test]
fn a_take_decided_on_the_tick_the_episode_ends_is_withdrawn() {
    let (d, a, b) = (key(0), key(1), key(2));
    let mut m = Me::new(d, &[d, a, b], Rep::keeping());
    let split = [desynced(d, a), desynced(d, b), in_step(a, b, 240)];
    m.tick(&split);
    m.tick(&split);
    m.rep.recheck_ends(false);
    let healed = [in_step(d, a, 360), in_step(d, b, 360), in_step(a, b, 360)];
    let acts = m.tick(&healed);
    assert!(Me::takes(&acts).is_empty(), "no obsolete take escapes: {acts:?}");
    let c = m.d.counters();
    assert_eq!((c.episodes_ended, c.takes, c.takes_withdrawn, c.rechecks), (1, 0, 1, 1), "{c:?}");
    assert!(!m.d.taking() && !m.d.take_wanted());
    let ev = m.d.events();
    assert!(!ev.iter().any(|e| matches!(e, DivergeEvent::RungStarted { rung: Rung(2), .. })), "{ev:?}");
    // A later desync still opens a new episode, and decides afresh.
    m.tick(&split);
    m.tick(&split);
    assert_eq!(m.d.counters().episodes, 2);
}

/// The group changes on the deciding tick while a desync persists: D comes back in step with A (so D is no longer
/// alone; A-D against A-B-C is a tie). The take decided on the old view is withdrawn and the next tick decides on the
/// new one: the self-check.
#[test]
fn a_take_whose_group_changed_on_its_deciding_tick_is_withdrawn() {
    let k: Vec<MemberKey> = (0..4).map(key).collect();
    let (d, a, b, c) = (k[0], k[1], k[2], k[3]);
    let abc = [in_step(a, b, 240), in_step(b, c, 240), in_step(a, c, 240)];
    let mut split = vec![desynced(d, a), desynced(d, b), desynced(d, c)];
    split.extend(abc);
    let mut m = Me::new(d, &k, Rep::keeping());
    m.tick(&split);
    m.tick(&split);
    m.rep.recheck_ends(false);
    let mut changed = vec![in_step(d, a, 360), desynced(d, b), desynced(d, c)];
    changed.extend(abc);
    let acts = m.tick(&changed);
    assert!(Me::takes(&acts).is_empty(), "{acts:?}");
    assert_eq!((m.d.counters().takes, m.d.counters().takes_withdrawn), (0, 1));
    let acts = m.tick(&changed);
    assert!(Me::takes(&acts).is_empty(), "{acts:?}");
    assert_eq!(Me::self_tests(&acts), 1, "decided again on the new view: tied, the self-check");
}

/// A take the driver already holds (waiting for its bound) whose group then changes: it reads no longer wanted while
/// pe-diverge still takes, and pe-app's withdrawal decides again with no failed take counted. While the group stands
/// it stays wanted.
#[test]
fn a_waiting_take_whose_group_changed_is_no_longer_wanted() {
    let k: Vec<MemberKey> = (0..4).map(key).collect();
    let (d, a, b, c) = (k[0], k[1], k[2], k[3]);
    let abc = [in_step(a, b, 240), in_step(b, c, 240), in_step(a, c, 240)];
    let mut split = vec![desynced(d, a), desynced(d, b), desynced(d, c)];
    split.extend(abc);
    let (mut m, acts) = decide_alone(&k, &abc);
    assert_eq!(Me::takes(&acts), vec![(vec![a, b, c], Some(Frame(240)))]);
    m.tick(&split);
    assert!(m.d.taking() && m.d.take_wanted(), "the group stands");
    assert!(!m.d.withdraw_take(m.now()), "a wanted take isn't withdrawn");
    let mut changed = vec![in_step(d, a, 360), desynced(d, b), desynced(d, c)];
    changed.extend(abc);
    m.tick(&changed);
    assert!(m.d.taking() && !m.d.take_wanted(), "its reason is gone");
    assert!(m.d.withdraw_take(m.now()));
    assert!(!m.d.taking());
    let acts = m.tick(&changed);
    assert_eq!(Me::self_tests(&acts), 1, "{acts:?}");
    let cn = m.d.counters();
    assert_eq!((cn.takes, cn.takes_withdrawn, cn.takes_failed), (1, 1, 0), "{cn:?}");
}

/// A player's choice is never withdrawn here: pressed while the episode stands, it goes even if the pairs come back in
/// step on the same tick.
#[test]
fn a_player_s_choice_is_not_withdrawn() {
    let (a, b) = (key(0), key(1));
    let mut m = Me::new(a, &[a, b], Rep::keeping());
    let pairs = [desynced(a, b)];
    m.tick(&pairs);
    m.tick(&pairs);
    m.rep.recheck_ends(false);
    m.tick(&pairs);
    m.d.self_test_done(false, m.now());
    assert!(m.d.take_world(b, m.now()));
    let acts = m.tick(&[in_step(a, b, 360)]);
    assert_eq!(Me::takes(&acts), vec![(vec![b], Some(Frame(240)))]);
    assert_eq!(m.d.counters().takes_withdrawn, 0);
}
