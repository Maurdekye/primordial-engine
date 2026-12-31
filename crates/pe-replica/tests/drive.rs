//! The S2/S3 glue (src/drive.rs): the frame signatures' pacing. With fakes that log every call; no physics. (M2 F6
//! step 5: the votes and the vote holds went with the vote, and their rows with them. F6's cut retirement, slice 1:
//! the finalize step went too, and its rows with it.)

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockPart;
use pe_replica::{DriveReport, Driver};
use pe_seams::acting::{ActAt, ActPlaces, Acting, ActsOf, ActsThere, AskActs, LEFT};
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::statement::{
    Asked, Ends, Heard, Lack, Parted, Passed, Ranges, Short, Silent, Stated, Stating, ToldUnlike, Unlike,
};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::told::{self, AboutActs, Carries, Said, State, Tells, Told};
use pe_seams::{
    Advance, AgreeCounts, AgreeEvent, AgreeStats, Agreement, CellKey, ChainId, Class, DomainId, Entry, EntryRef,
    EntrySource, Fault, Frame, FrameClock, FrameView, Hash, HostTime, Lane, LineId, MemberKey, Outcome, Outgoing,
    PeerId, PhysicsImage, Pos, Replica, RigTransform, Signature, SignedEntry, SubmitError, Tree, ViewCounters,
};

type Log = Arc<Mutex<Vec<String>>>;

fn note(log: &Log, s: impl Into<String>) {
    log.lock().unwrap().push(s.into());
}

struct Agree {
    log: Log,
    none: Vec<SignedEntry>,
    acts: BTreeMap<Frame, Vec<SignedEntry>>,
    /// How many more frames may be looked at.
    looks: AtomicU64,
    table: Option<Table>,
    post: Option<Post>,
    present: Vec<MemberKey>,
    /// How everybody's membership opened.
    opened: Option<pe_seams::Opening>,
}

/// (Regions, step 3) What goes to the others and what came from them.
#[derive(Default)]
struct Post {
    log: Log,
    came: Vec<told::Heard>,
    /// All that was told, to whomever.
    told: Vec<Told>,
    right_to: Option<u64>,
    lacking: Vec<MemberKey>,
    about: Vec<AboutActs>,
    /// The numbers of the entries it has, of whatever chain, and of those that came and wait.
    has: Vec<u64>,
    waits: Vec<u64>,
    /// Of whom so many were asked for on coming to a place, and from which frames.
    soon: Vec<(MemberKey, u64, (Frame, Frame))>,
}

impl Carries for Post {
    fn tell(&mut self, to: MemberKey, anew: Option<Frame>, told: Vec<Told>) {
        note(&self.log, format!("tell {} {:?} {}", to.0[0], anew.map(|f| f.0), told.len()));
        self.told.extend(told);
    }
    fn reached(&self) -> BTreeSet<MemberKey> {
        [member(2), member(3)].into()
    }
    fn told_right_to(&self, _: &MemberKey) -> Option<Frame> {
        self.right_to.map(Frame)
    }
    fn ask_states(&mut self, of: MemberKey, hashes: &[Hash]) {
        note(&self.log, format!("ask {} {:?}", of.0[0], hashes.iter().map(|h| h.0[0]).collect::<Vec<_>>()));
    }
    fn send_states(&mut self, to: MemberKey, states: Vec<State>) {
        note(&self.log, format!("send {} {}", to.0[0], states.len()));
    }
    fn take_heard(&mut self) -> Vec<told::Heard> {
        std::mem::take(&mut self.came)
    }
    fn untold(&self, _: Frame) -> Vec<MemberKey> {
        self.lacking.clone()
    }
    fn all_told_to(&self) -> Option<Frame> {
        Some(Frame(18))
    }
    fn ask_acts(&mut self, of: MemberKey, a: AskActs) {
        let places = match a.places {
            ActPlaces::Both { wide } => wide.to_string(),
            ActPlaces::In(cells) => format!("in {}", cells.len()),
        };
        note(&self.log, format!("which {} {}-{} {places}", of.0[0], a.from.0, a.to.0));
    }
    fn answer_acts(&mut self, to: MemberKey, there: ActsThere) {
        if there.nr == LEFT {
            let runs: Vec<_> = there.acts.iter().flat_map(|a| a.runs.clone()).collect();
            note(&self.log, format!("left {} {} {runs:?}", to.0[0], there.upto.0));
            return;
        }
        note(&self.log, format!("these {} {} to {}", to.0[0], there.acts.len(), there.upto.0));
    }
    fn take_about_acts(&mut self) -> Vec<AboutActs> {
        std::mem::take(&mut self.about)
    }
    fn has_act(&self, at: &ActAt) -> bool {
        self.has.contains(&at.seq)
    }
    fn let_in_soon(&mut self, of: &MemberKey, most: u64, frames: (Frame, Frame)) {
        self.soon.push((*of, most, frames));
    }
    fn waiting(&self, these: &[ActAt]) -> BTreeSet<ActAt> {
        these.iter().filter(|a| self.waits.contains(&a.seq)).copied().collect()
    }
    fn send_act(&mut self, at: &ActAt, to: &[MemberKey]) {
        note(&self.log, format!("send {} to {:?}", at.seq, to.iter().map(|m| m.0[0]).collect::<Vec<_>>()));
    }
    fn fetch_acts(&mut self, of: MemberKey, first: ActAt, last: u64) {
        note(&self.log, format!("fetch {} {}'s {}-{last}", of.0[0], first.author.0[0], first.seq));
    }
}

/// (Regions, step 3) What a replica has to tell, and which states it lacks.
#[derive(Default)]
struct News {
    log: Log,
    new: Vec<(MemberKey, Vec<Told>)>,
    lacks: Vec<(Hash, Vec<MemberKey>)>,
    since: u64,
    anew: Option<Frame>,
    whom: Vec<(ActAt, Vec<MemberKey>)>,
    undone: Vec<(Frame, ActAt)>,
    undone_is: BTreeMap<ActAt, told::LeftIs>,
    uncaused: Vec<(ActAt, Vec<MemberKey>, Frame)>,
    /// Whether it can say what two compute together.
    both: bool,
    /// The first frame it can still say something of.
    from: u64,
    /// Those of which it doesn't know any more where things were.
    forgot: Vec<u64>,
    /// How often it doesn't begin to count anew when it is to.
    refuses: u32,
    /// Two never had a cell together.
    elsewhere: bool,
    /// What it has only as a copy at a frame.
    copies: BTreeMap<u64, Vec<pe_seams::ObjectId>>,
}

impl Passed for News {
    fn told(&self, _: &MemberKey, _: Frame) -> Short {
        Short::default()
    }
    fn acts(&self, _: &MemberKey, _: Frame) -> Short {
        Short::default()
    }
    fn got(&self, _: &MemberKey, _: Frame) -> Short {
        Short::default()
    }
    fn both(&self, _: &MemberKey, _: Frame) -> Option<Vec<pe_seams::ObjectId>> {
        self.both.then(Vec::new)
    }
    fn left_out(&self, at: Frame) -> Vec<pe_seams::ObjectId> {
        self.copies.get(&at.0).cloned().unwrap_or_default()
    }
    fn from(&self) -> Frame {
        Frame(self.from)
    }
    fn forgot(&self, at: Frame) -> bool {
        self.forgot.contains(&at.0)
    }
}

impl Tells for News {
    fn tell_as(&mut self, me: MemberKey, every: u64) {
        assert_eq!((me.0[0], every), (1, 18));
    }
    fn to_tell(&mut self) -> Vec<(MemberKey, Vec<Told>)> {
        std::mem::take(&mut self.new)
    }
    fn to_send(&mut self) -> Vec<(ActAt, Vec<MemberKey>)> {
        std::mem::take(&mut self.whom)
    }
    fn left_undone(&self, who: &MemberKey, from: Frame) -> Vec<(Frame, ActAt)> {
        self.undone.iter().filter(|(f, a)| *f >= from && a.author == *who).copied().collect()
    }
    fn left_undone_is(&self, who: &MemberKey, from: Frame) -> BTreeMap<ActAt, told::LeftIs> {
        self.left_undone(who, from).into_iter().filter_map(|(_, a)| Some((a, *self.undone_is.get(&a)?))).collect()
    }
    fn needed_by(&self, _: &MemberKey, _: &AskActs) -> BTreeSet<(ChainId, u64)> {
        BTreeSet::new()
    }
    fn passed_anew(&mut self) -> Option<Frame> {
        self.anew.take()
    }
    fn tell_guessed(&mut self, who: MemberKey, at: Frame, things: &[pe_seams::ObjectId]) {
        note(&self.log, format!("guessed {} {} {}", who.0[0], at.0, things.len()));
    }
    fn named_since(&mut self, _: MemberKey, _: Frame) {}
    fn told_since(&self, _: &MemberKey) -> Frame {
        Frame(self.since)
    }
    fn begin_anew(&mut self, _: MemberKey) -> Option<Frame> {
        let refuses = self.refuses > 0;
        self.refuses = self.refuses.saturating_sub(1);
        (!refuses).then_some(Frame(7))
    }
    fn tell_again(&self, _: &MemberKey, from: Frame) -> Vec<Told> {
        vec![a_told(from.0); 3]
    }
    fn hear(&mut self, teller: MemberKey, _: Option<Frame>, told: Vec<Told>) -> usize {
        note(&self.log, format!("hear {} {}", teller.0[0], told.len()));
        1
    }
    fn hear_states(&mut self, states: Vec<State>) -> usize {
        note(&self.log, format!("states {}", states.len()));
        0
    }
    fn hear_waiting(&mut self) -> usize {
        0
    }
    fn uncaused(&self) -> Vec<(ActAt, Vec<MemberKey>, Frame)> {
        self.uncaused.clone()
    }
    fn wanted(&self) -> Vec<(Hash, Vec<MemberKey>)> {
        self.lacks.clone()
    }
    fn states_told(&self, hashes: &[Hash]) -> Vec<State> {
        let one = |_: &Hash| State { at: Frame(1), what: pe_seams::ObjectId::from_u128(1), bytes: [][..].into() };
        hashes.iter().map(one).collect()
    }
    fn both_had(&self, _: Frame, _: &MemberKey, _: &CellKey) -> bool {
        !self.elsewhere
    }
    fn others_with(&self, _: &CellKey) -> Vec<MemberKey> {
        Vec::new()
    }
}

fn a_told(at: u64) -> Told {
    let said = Some(Said { hash: Hash::ZERO, open: false, large: false });
    Told { at: Frame(at), what: pe_seams::ObjectId::from_u128(1), said, state: None, leap: None, apart: false }
}

/// (Regions, step 3d) Where statements go. It takes them only for frames up to `upto`.
#[derive(Default)]
struct Table {
    log: Log,
    upto: u64,
    again: Vec<Frame>,
    gone: Vec<(MemberKey, Frame, Parted)>,
    unlike: Vec<Unlike>,
    settled: Option<Frame>,
    /// What is settled isn't stated any more, unless somebody is looked for.
    settles: bool,
    looks: bool,
    parts: bool,
    quiet: Vec<MemberKey>,
    told_unlike: Vec<ToldUnlike>,
    /// This member counts from there on.
    since: u64,
    /// It has something to settle.
    fits: Option<Frame>,
    /// Before it every action is here that was sent.
    complete: Option<Frame>,
    silent: Vec<Silent>,
}

impl Stating for Table {
    fn me(&self) -> MemberKey {
        MemberKey([1; 32])
    }
    fn every(&self) -> u64 {
        18
    }
    fn sends_parts(&self) -> bool {
        self.parts
    }
    fn states_at(&self, frame: Frame) -> bool {
        let settled = self.settles && self.settled.is_some_and(|s| frame <= s);
        frame.0.is_multiple_of(18) && (!settled || self.looks)
    }
    fn counts_at(&self, f: Frame) -> Vec<MemberKey> {
        let me = (f.0 >= self.since).then_some(MemberKey([1; 32]));
        me.into_iter().chain([MemberKey([2; 32])]).collect()
    }
    fn heard_at(&self, _: Frame) -> Heard {
        Heard::default()
    }
    fn to_state_again(&self) -> Vec<Frame> {
        self.again.clone()
    }
    fn state(&mut self, stated: Stated, _: Heard) -> bool {
        let takes = stated.frame.0 <= self.upto;
        if takes {
            let of = (stated.frame.0, stated.actions.0[0], stated.common.0[0], stated.with.len());
            let from = if stated.from > Frame(0) { format!(" from {}", stated.from.0) } else { String::new() };
            note(&self.log, format!("state {of:?}{from}"));
            self.again.retain(|f| *f != stated.frame);
        }
        takes
    }
    fn withdraw_from(&mut self, from: Frame) {
        note(&self.log, format!("withdraw {}", from.0));
    }
    fn settle_parts(&mut self, _: &dyn Ranges) -> Option<Frame> {
        self.fits
    }
    fn reopen_from(&mut self, from: Frame) {
        note(&self.log, format!("reopen {}", from.0));
        self.settled = self.settled.map(|s| s.min(Frame((from.0 - 1) / 18 * 18)));
    }
    fn named_since(&self) -> Vec<(MemberKey, Frame)> {
        Vec::new()
    }
    fn complete(&self) -> Option<Frame> {
        self.complete
    }
    fn silent(&self, _: &dyn Ranges) -> Vec<Silent> {
        self.silent.clone()
    }
    fn quiet(&self) -> Vec<MemberKey> {
        self.quiet.clone()
    }
    fn told_unlike(&self, back: u64) -> Vec<ToldUnlike> {
        assert!(back >= 1_800, "half a minute");
        self.told_unlike.clone()
    }
    fn held_up_by(&self, _: Frame, _: &dyn Ranges) -> Vec<(MemberKey, &'static str)> {
        Vec::new()
    }
    fn known_until(&self, _: &MemberKey, _: &dyn Ranges) -> Frame {
        Frame(0)
    }
    fn go_on_without(&mut self, _: bool) {}
    fn set_ends(&mut self, _: Ends) {}
    fn gone_to_say(&self, _: &[Asked], _: &dyn Ranges) -> Vec<(MemberKey, Frame, Parted)> {
        self.gone.clone()
    }
    fn settled(&self) -> Option<Frame> {
        self.settled
    }
    fn unlike(&self, before: Frame) -> Vec<Unlike> {
        self.unlike.iter().filter(|u| u.now < before).copied().collect()
    }
    fn last_number(&self) -> u64 {
        0
    }
    fn apart(&self, _: Frame) -> Vec<(MemberKey, MemberKey)> {
        Vec::new()
    }
}

impl EntrySource for Agree {
    fn entries_at(&self, f: Frame) -> Option<&[SignedEntry]> {
        assert!(self.looks.fetch_sub(1, Ordering::Relaxed) > 0, "too many frames are looked at");
        Some(self.acts.get(&f).unwrap_or(&self.none))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

impl Agreement for Agree {
    fn stating(&mut self) -> Option<&mut dyn Stating> {
        self.table.as_mut().map(|t| t as &mut dyn Stating)
    }
    fn carries(&mut self) -> Option<&mut dyn Carries> {
        self.post.as_mut().map(|t| t as &mut dyn Carries)
    }
    fn sign_frame(&mut self, point: pe_seams::SigPoint) {
        note(&self.log, format!("agree.sign_frame {}", point.frame.0));
    }
    fn line(&self) -> LineId {
        LineId::default()
    }
    fn submit(&mut self, entry: Entry) -> Result<SignedEntry, SubmitError> {
        note(&self.log, "agree.submit");
        Ok(SignedEntry { entry, sig: Signature([0; 64]) })
    }
    fn receive(&mut self, _: PeerId, lane: Lane, _: &[u8], _: HostTime) -> Result<(), Fault> {
        note(&self.log, format!("agree.receive {lane:?}"));
        Ok(())
    }
    fn tick(&mut self, _: HostTime, _: &dyn FrameClock) -> Vec<Outgoing> {
        note(&self.log, "agree.tick");
        Vec::new()
    }
    fn present(&self) -> Vec<MemberKey> {
        self.present.clone()
    }
    fn membership_of(&self, _: MemberKey) -> Option<pe_seams::KnownMembership> {
        Some(pe_seams::KnownMembership { opened: self.opened, next: Frame(0) })
    }
    fn present_rev(&self) -> u64 {
        0
    }
    fn counts(&self) -> AgreeCounts {
        AgreeCounts::default()
    }
    fn stats(&self) -> AgreeStats {
        AgreeStats::default()
    }
    fn events(&mut self) -> Vec<AgreeEvent> {
        note(&self.log, "agree.events");
        Vec::new()
    }
}

/// A replica that has simulated every frame below the last `present` it was advanced to.
struct Rep {
    log: Log,
    present: u64,
    view: Arc<FrameView>,
    /// (M2 F1) The frame signatures due, oldest first: `sig_points_due` hands out the first `max`.
    due: VecDeque<pe_seams::SigPoint>,
    /// What it can state: the first byte of each frame's root.
    parts: BTreeMap<u64, u8>,
    news: Option<News>,
    asked: Vec<Asked>,
    ends: bool,
    /// Up to where others have part in it.
    gaps: Ends,
    /// An action that came late: the next step goes back to there.
    changed: Option<Frame>,
    /// From where on what was stepped again beside the game goes in with the next step.
    corrected: Option<Frame>,
    /// Since when everybody is a member in it.
    since: Frame,
}

impl Replica for Rep {
    fn tells(&mut self) -> Option<&mut dyn Tells> {
        self.news.as_mut().map(|n| n as &mut dyn Tells)
    }
    fn passed(&self) -> Option<&dyn Passed> {
        self.news.as_ref().map(|n| n as &dyn Passed)
    }
    fn in_parts(&self) -> bool {
        !self.parts.is_empty()
    }
    fn parts_held(&self) -> Vec<(Frame, Hash)> {
        self.parts.iter().map(|(f, r)| (Frame(*f), Hash([*r; 32]))).collect()
    }
    fn go_on_without(&mut self, silent: &[Silent]) {
        for s in silent {
            note(&self.log, format!("without {} from {}", s.who.0[0], s.from().0));
        }
    }
    fn member_since(&self, _: &MemberKey) -> Option<Frame> {
        Some(self.since)
    }
    fn part_ends(&self, me: &MemberKey) -> bool {
        assert_eq!(*me, member(1));
        self.ends
    }
    fn asked_of(&self, _: &MemberKey) -> Vec<Asked> {
        self.asked.clone()
    }
    fn ends(&self) -> Ends {
        self.gaps.clone()
    }
    fn part_at(&self, frame: Frame) -> Option<(Hash, Arc<dyn pe_seams::Part>)> {
        let root = Hash([*self.parts.get(&frame.0)?; 32]);
        Some((Hash([frame.0 as u8; 32]), Arc::new(MockPart(root))))
    }
    fn sig_points_due(&mut self, _: Option<Frame>, max: usize, _: &dyn EntrySource) -> Vec<pe_seams::SigPoint> {
        let n = max.min(self.due.len());
        let points: Vec<_> = self.due.drain(..n).collect();
        for p in &points {
            note(&self.log, format!("replica.sig_points_due {}", p.frame.0));
        }
        points
    }
    fn domain(&self) -> DomainId {
        DomainId(0)
    }
    fn frame(&self) -> Frame {
        Frame(self.present)
    }
    fn set_budget(&mut self, _: Duration) {}
    fn advance(&mut self, present: Frame, _: &mut dyn EntrySource) -> Advance {
        note(&self.log, format!("replica.advance {}", present.0));
        let stepped = present.0.saturating_sub(self.present);
        self.present = self.present.max(present.0);
        let (changed_from, corrected_from) = (self.changed.take(), self.corrected.take());
        Advance { stepped, caught_up: true, changed_from, corrected_from, ..Advance::default() }
    }
    fn outcome(&self, _: &EntryRef) -> Option<(Frame, Outcome)> {
        None
    }
    fn tree(&self, _: &Hash) -> Option<Box<dyn Tree + '_>> {
        None
    }
    fn physics_image(&self, _: &Hash) -> Option<PhysicsImage> {
        None
    }
    fn view(&self) -> Arc<FrameView> {
        self.view.clone()
    }
}

struct Node {
    log: Log,
    agree: Agree,
    replica: Rep,
    driver: Driver,
}

fn node() -> Node {
    let log: Log = Arc::default();
    let view = Arc::new(FrameView {
        frame: Frame(0),
        domain: DomainId(0),
        sim_time: HostTime(0),
        final_frame: None,
        health: pe_seams::Health::Agreed,
        local_rig: RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
        objects: Default::default(),
        effects: Vec::new(),
        retracted: Vec::new(),
        counters: ViewCounters::default(),
        changes: Vec::new(),
        activations: Vec::new(),
        activations_retracted: Vec::new(),
        hits: Vec::new(),
        hits_from: None,
        unlisted_corrections: None,
        heads: Vec::new(),
        places: None,
    });
    Node {
        agree: Agree {
            log: log.clone(),
            none: Vec::new(),
            acts: BTreeMap::new(),
            looks: AtomicU64::new(u64::MAX),
            table: None,
            post: None,
            present: Vec::new(),
            opened: None,
        },
        replica: Rep {
            log: log.clone(),
            present: 0,
            view,
            due: VecDeque::new(),
            parts: BTreeMap::new(),
            news: None,
            asked: Vec::new(),
            ends: false,
            gaps: Ends::default(),
            changed: None,
            corrected: None,
            since: Frame(0),
        },
        driver: Driver::new(),
        log,
    }
}

impl Node {
    fn tick(&mut self, present: u64) -> DriveReport {
        self.log.lock().unwrap().clear();
        self.driver.drive(&mut self.replica, &mut self.agree, Frame(present))
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

/// M2 F1: after `advance`, the replica's next frame signature due goes to S3's `sign_frame`, one at a
/// time and at most `SIGNS_PER_SECOND` a second at the rate in force, so a backlog (a re-run's, a settle's) is spread
/// out within the receivers' signature budget (@fable-reviewer's F1b Low and F1c M1): every 20 frames at 60 Hz, every
/// 40 at 120 Hz.
#[test]
fn frame_signatures_are_signed_after_finalize_three_a_second_at_the_rate_in_force() {
    for (rate, gap) in [(None, 20), (Some(60), 20), (Some(120), 40), (Some(30), 10)] {
        let mut n = node();
        if let Some(hz) = rate {
            n.driver.set_rate(hz);
        }
        assert_eq!(gap, pe_replica::drive::sign_gap(rate.unwrap_or(60)));
        let point = |f: u64| pe_seams::SigPoint { frame: Frame(f), digest: Hash([f as u8; 32]), root: Hash([1; 32]) };
        n.replica.due = (1..=3).map(|i| point(120 * i)).collect();
        let r = n.tick(8);
        assert_eq!(n.log(), ["replica.advance 8", "replica.sig_points_due 120", "agree.sign_frame 120"]);
        assert_eq!(r.signed, Some(point(120)));
        for present in 9..8 + gap {
            assert_eq!(n.tick(present).signed, None, "{rate:?}: at {present}, within {gap} frames");
        }
        assert_eq!(n.tick(8 + gap).signed, Some(point(240)));
        assert_eq!(n.tick(8 + 2 * gap).signed, Some(point(360)));
        assert_eq!(n.tick(8 + 3 * gap).signed, None, "nothing left due");
    }
}

/// (Regions, step 3d) In a world of parts each frame it holds is stated once, two in a tick at most, and no frame is signed. A
/// frame whose world is another now, or that isn't held any more, is withdrawn with all above it, and each is stated
/// again as soon as it is held; so is one that the others see otherwise now. One that couldn't be stated yet stays due. Red
/// with only the frame that changed stated again, and with a refused one counted as stated.
#[test]
fn it_states_what_it_holds_and_again_when_that_changes() {
    let mut n = node();
    n.agree.table = Some(Table { log: n.log.clone(), upto: 1_000, again: Vec::new(), ..Table::default() });
    n.replica.due = [pe_seams::SigPoint { frame: Frame(18), digest: Hash::ZERO, root: Hash::ZERO }].into();
    n.replica.parts = [(18, 1), (36, 2), (54, 3), (60, 9)].into();
    let mut tick = 0;
    let mut said = |n: &mut Node| {
        tick += 1;
        assert_eq!(n.tick(tick).signed, None);
        n.log()
            .into_iter()
            .filter(|l| l.starts_with("state") || l.starts_with("withdraw") || l.starts_with("agree"))
            .collect::<Vec<_>>()
    };
    assert_eq!(said(&mut n), ["state (18, 18, 1, 1)", "state (36, 36, 2, 1)"], "60 is none of those frames");
    assert_eq!(said(&mut n), ["state (54, 54, 3, 1)"]);
    assert!(said(&mut n).is_empty(), "nothing has changed");
    // Each gets only the actions that concern them: then nothing is said of all of them together.
    n.agree.table.as_mut().expect("there").parts = true;
    n.replica.parts.insert(54, 4);
    assert_eq!(said(&mut n), ["withdraw 54", "state (54, 0, 4, 1)"]);
    n.agree.table.as_mut().expect("there").parts = false;
    n.replica.parts.insert(54, 3);
    assert_eq!(said(&mut n), ["withdraw 54", "state (54, 54, 3, 1)"]);
    // Everybody has all of the world again: its root is signed, and nothing stated.
    let mut whole = node();
    whole.agree.table = Some(Table { log: whole.log.clone(), upto: 1_000, again: Vec::new(), ..Table::default() });
    whole.replica.due = n.replica.due.clone();
    whole.replica.due.push_back(pe_seams::SigPoint { frame: Frame(120), digest: Hash::ZERO, root: Hash::ZERO });
    assert_eq!(whole.tick(1).signed.map(|p| p.frame), Some(Frame(120)));
    // A late entry: nothing from 36 on is held, then 36 and 54 as they are now, of which 54 hasn't changed.
    n.replica.parts = [(18, 1)].into();
    assert_eq!(said(&mut n), ["withdraw 36"]);
    n.replica.parts = [(18, 1), (36, 5), (54, 3)].into();
    assert_eq!(said(&mut n), ["state (36, 36, 5, 1)", "state (54, 54, 3, 1)"]);
    n.replica.parts.insert(36, 6);
    assert_eq!(said(&mut n), ["withdraw 36", "state (36, 36, 6, 1)", "state (54, 54, 3, 1)"]);
    // The others lack something else at 18 now.
    n.agree.table.as_mut().expect("there").again = vec![Frame(18)];
    assert_eq!(said(&mut n), ["state (18, 18, 1, 1)"]);
    // And again at once: that is gathered for a quarter of a second, and stated when it is asked for next.
    n.agree.table.as_mut().expect("there").again = vec![Frame(18)];
    let next = (1..=15).map(|_| said(&mut n)).position(|s| !s.is_empty());
    assert_eq!(next, Some(14), "15 frames after the last time");
    // Frame 72 can't be stated yet. What is no longer kept isn't withdrawn.
    n.agree.table.as_mut().expect("there").upto = 60;
    n.replica.parts = [(54, 3), (72, 7)].into();
    assert!(said(&mut n).is_empty());
    n.agree.table.as_mut().expect("there").upto = 72;
    assert_eq!(said(&mut n), ["state (72, 72, 7, 1)"]);
    // It is too slow, and its part ends with that. A late entry still changes that one. Red with nothing stated then, or all.
    n.agree.table.as_mut().expect("there").upto = 1_000;
    n.replica.ends = true;
    n.replica.parts = [(54, 3), (72, 7), (90, 8)].into();
    assert!(said(&mut n).is_empty());
    n.replica.parts = [(54, 3), (72, 9), (90, 8)].into();
    assert_eq!(said(&mut n), ["withdraw 72", "state (72, 72, 9, 1)"]);
    assert!(said(&mut n).is_empty());
    // It has gone on.
    n.replica.ends = false;
    assert_eq!(said(&mut n), ["state (90, 90, 8, 1)"]);
    // Too slow once more, it says so before its own world has come to that word. Then its world is another one, begun later than its
    // last frame or not: nothing of that is stated, nor of the old one withdrawn, until it goes on in it.
    n.driver.end_part(true);
    n.replica.parts = [(72, 9), (90, 8), (108, 10)].into();
    assert!(said(&mut n).is_empty());
    n.driver.went_over();
    n.replica.parts = [(90, 20), (108, 21)].into();
    assert!(said(&mut n).is_empty());
    n.driver.end_part(false);
    n.replica.parts = [(108, 21), (126, 22)].into();
    assert_eq!(said(&mut n), ["state (108, 108, 21, 1)", "state (126, 126, 22, 1)"]);
}

fn member(n: u8) -> MemberKey {
    MemberKey([n; 32])
}

/// A node in a world of parts that tells and hears, with one frame it could state.
fn telling() -> Node {
    let mut n = node();
    n.agree.table = Some(Table { log: n.log.clone(), upto: 1_000, again: Vec::new(), ..Table::default() });
    n.agree.post = Some(Post { log: n.log.clone(), ..Post::default() });
    n.replica.news = Some(News { log: n.log.clone(), ..News::default() });
    n.replica.parts = [(18, 1)].into();
    n
}

/// (Regions, step 3) What came in reaches the replica before it advances, so that it is stepped with it; what is to be told goes
/// out after. Nothing is stated as long as the replica can't say what two compute together.
#[test]
fn what_others_tell_goes_in_before_the_step_and_what_they_have_to_know_out_after() {
    let mut n = telling();
    let post = n.agree.post.as_mut().expect("there");
    post.came = vec![
        told::Heard::Told { teller: member(2), anew: None, told: vec![a_told(3); 2] },
        told::Heard::Asked { by: member(3), hashes: vec![Hash::ZERO] },
        told::Heard::States(vec![]),
    ];
    n.replica.news.as_mut().expect("there").new = vec![(member(2), vec![a_told(4)])];
    n.tick(20);
    assert_eq!(n.log(), ["hear 2 2", "send 3 1", "states 0", "replica.advance 20", "tell 2 None 1"]);
    assert_eq!(n.driver.told_refused(), 1);
    n.tick(21);
    assert_eq!(n.log(), ["replica.advance 21"], "each once");
    // Where everybody has everything, nothing of it is asked.
    n.replica.parts.clear();
    n.replica.news.as_mut().expect("there").new = vec![(member(2), vec![a_told(4)])];
    n.tick(22);
    assert_eq!(n.log(), ["replica.advance 22"]);
}

/// (Regions, step 3) A state that was only named is asked for after 150 ms, and every half second somebody else is asked, until it
/// comes. Red with the same one asked each time: the one who is to send it may be the one who can't.
#[test]
fn a_state_that_does_not_come_is_asked_of_one_after_the_other() {
    let mut n = telling();
    n.driver.set_rate(100);
    n.replica.news.as_mut().expect("there").lacks = vec![(Hash([7; 32]), vec![member(2), member(3)])];
    let mut asked = Vec::new();
    for f in 100..=290 {
        n.tick(f);
        asked.extend(n.log().into_iter().filter(|l| l.starts_with("ask")).map(|l| (f, l)));
        if f == 220 {
            n.replica.news.as_mut().expect("there").lacks.clear();
        }
    }
    assert_eq!(asked, [(115, "ask 2 [7]".into()), (165, "ask 3 [7]".into()), (215, "ask 2 [7]".to_string())]);
}

/// What is told of `what` at `at`, with a state of so many bytes that begins with `nr`.
fn told_of(at: u64, what: u128, nr: u8, bytes: usize) -> Told {
    let said = Some(Said { hash: Hash([nr; 32]), open: false, large: false });
    let state = Some(vec![nr; bytes].into());
    Told { at: Frame(at), what: pe_seams::ObjectId::from_u128(what), said, state, leap: None, apart: false }
}

/// (Regions, step 3) While the line is full, what is told waits here, and of one group at one frame only the last word goes out once there is
/// room. Each frame's goes by itself, the oldest first: what a box touched on its way isn't left out. Red with all of it given to the
/// line at once, as it was: there it goes before every action, and four players at a pile were told minutes late.
#[test]
fn while_the_line_is_full_what_is_told_waits_and_only_the_last_word_goes() {
    let mut n = telling();
    let new = |n: &mut Node, told| n.replica.news.as_mut().expect("there").new = vec![(member(2), told)];
    let out = |n: &mut Node| -> Vec<_> {
        let told = std::mem::take(&mut n.agree.post.as_mut().expect("there").told);
        told.iter().map(|t| (t.at.0, t.what.to_u128(), t.state.as_ref().map_or(0, |s| s[0]))).collect()
    };
    n.driver.set_room([(member(2), 0)].into());
    for nr in 1..=5 {
        new(&mut n, vec![told_of(30, 7, nr, 1_000)]);
        n.tick(31 + u64::from(nr));
    }
    new(&mut n, vec![told_of(29, 9, 6, 1_000), told_of(31, 7, 8, 1_000)]);
    n.tick(37);
    assert_eq!(out(&mut n), []);
    // The room is for two of them: one that is larger than what is left still goes, or it never would.
    n.driver.set_room([(member(2), 1_200)].into());
    n.tick(38);
    assert_eq!(out(&mut n), [(29, 9, 6), (30, 7, 5)]);
    n.tick(39);
    assert_eq!(out(&mut n), [], "what was given out is used up until it is said anew how much there is");
    n.driver.set_room([(member(2), 1)].into());
    n.tick(40);
    assert_eq!(out(&mut n), [(31, 7, 8)]);
    n.driver.set_room([(member(2), 1_000_000)].into());
    n.tick(41);
    assert_eq!(out(&mut n), [], "each once");
    // What went already and is told otherwise goes again.
    new(&mut n, vec![told_of(30, 7, 9, 10)]);
    n.tick(42);
    assert_eq!(out(&mut n), [(30, 7, 9)]);
    // Somebody nobody hears directly is told over everybody's line: so much as the fullest has room for.
    n.driver.set_room([(member(2), 1_000), (member(3), 0)].into());
    n.replica.news.as_mut().expect("there").new = vec![(member(4), vec![told_of(50, 7, 1, 10)])];
    n.tick(43);
    assert_eq!(out(&mut n), []);
    n.driver.set_room([(member(2), 1_000), (member(3), 1)].into());
    n.tick(44);
    assert_eq!(out(&mut n), [(50, 7, 1)]);
}

/// (@engine-architect, `l45-1195a`) Somebody has guessed something for ten stated frames, and all ten answers wait for the line. The newest goes, and the older ones on the same thing are let go: each would have them
/// step again from there, a bit further back each time. So they step back once. What is guessed otherwise goes too, and so does that something isn't so after all. What counts goes before all of them, the oldest first,
/// for a frame fits only once all told of the ones before it is there. Red with the oldest answer first, as it was, and with the older ones sent after the newest: ten steps back each.
#[test]
fn of_what_somebody_guesses_the_newest_answer_goes_and_no_older_one_after_it() {
    let mut n = telling();
    let answer = |at: u64, what, nr| Told { apart: true, ..told_of(at, what, nr, 1_000) };
    let go = |n: &mut Node, f: u64, room: u64| -> Vec<(u64, u128, bool)> {
        n.driver.set_room([(member(2), room)].into());
        n.tick(f);
        let told = std::mem::take(&mut n.agree.post.as_mut().expect("there").told);
        told.iter().map(|t| (t.at.0, t.what.to_u128(), t.apart)).collect()
    };
    let new = |n: &mut Node, all| n.replica.news.as_mut().expect("there").new = vec![(member(2), all)];
    let not_so = Told { said: None, state: None, ..answer(25, 7, 1) };
    let all = (1..=10).map(|k| answer(10 * k, 7, 1)).chain([told_of(50, 9, 2, 1_000), told_of(20, 9, 2, 1_000)]);
    new(&mut n, all.chain([answer(30, 8, 1), not_so]).collect());
    assert_eq!(go(&mut n, 101, 0), []);
    let mut each = Vec::new();
    for f in 102..=117 {
        each.extend(go(&mut n, f, 1));
    }
    // Each answer that is older than what they are at has them step again from there.
    let steps = each.iter().filter(|(_, what, apart)| *what == 7 && *apart).count();
    assert_eq!(
        (steps, &each[..2]),
        (2, &[(20, 9, false), (50, 9, false)][..]),
        "one answer, and what isn't so: {each:?}"
    );
    assert_eq!(each[2..], [(100, 7, true), (30, 8, true), (25, 7, true)]);
    // With room for all they go at once: that is one step back.
    new(&mut n, (12..=14).map(|k| answer(10 * k, 7, 1)).collect());
    assert_eq!(go(&mut n, 141, 1_000_000), [(140, 7, true), (130, 7, true), (120, 7, true)]);
    // A word that counts still takes the place of an answer on the same thing.
    new(&mut n, vec![answer(150, 7, 1), told_of(150, 7, 3, 10)]);
    assert_eq!(go(&mut n, 151, 0), []);
    assert_eq!(go(&mut n, 152, 1_000_000), [(150, 7, false)]);
}

/// (@chunks-reviewer) They state a frame every 20 ticks and guess it at each, and only every third of these answers finds room. Each one that goes is of the frame they stated last, so they step back 20 ticks and no
/// further, and have a frame in common with the others all the while. Red with the oldest first: then each has them step back further than the one before, 400 ticks in the end.
#[test]
fn whoever_goes_on_guessing_is_told_of_the_frame_they_stated_last() {
    let mut n = telling();
    let mut far = Vec::new();
    for f in 100..=700_u64 {
        if f.is_multiple_of(20) {
            let answer = Told { apart: true, ..told_of(f - 1, 7, 1, 1_000) };
            n.replica.news.as_mut().expect("there").new = vec![(member(2), vec![answer])];
        }
        n.driver.set_room([(member(2), u64::from(f.is_multiple_of(60)))].into());
        n.tick(f);
        let told = std::mem::take(&mut n.agree.post.as_mut().expect("there").told);
        far.extend(told.iter().map(|t| f - t.at.0));
    }
    assert_eq!(far, vec![1; 10], "how far back each has them step");
}

/// The log is told what was let go: how much, and the largest of it.
#[test]
fn how_much_was_let_go_is_said() {
    let mut n = telling();
    n.driver.set_room([(member(2), 1)].into());
    let all = [(10, 100), (20, 900), (30, 50)].map(|(at, bytes)| Told { apart: true, ..told_of(at, 7, 1, bytes) });
    n.replica.news.as_mut().expect("there").new = vec![(member(2), all.to_vec())];
    let gone = n.tick(40).let_go.expect("two of them");
    assert_eq!((gone.who, gone.from, gone.to, gone.words), (member(2), Frame(10), Frame(20), 2));
    assert_eq!((gone.bytes, gone.largest.0), (1_000 + 2 * 128, 900 + 128));
    assert_eq!(n.tick(41).let_go, None);
}

/// (@chunks-reviewer, @engine-architect) What is told of a frame that has settled goes out too: it is in the hash over what the two told each other as soon as it is made, and an answer
/// to a guess is only made once its frame has settled. Only what is from before one of the two came back counts for nothing. That doesn't go, and the log is told, every few seconds
/// at most. Red with all left out up to the last settled frame: nothing settled any more after that.
#[test]
fn what_is_told_of_a_settled_frame_goes_out_too() {
    let mut n = telling();
    let out = |n: &mut Node| -> Vec<_> {
        let told = std::mem::take(&mut n.agree.post.as_mut().expect("there").told);
        told.iter().map(|t| (t.at.0, t.what.to_u128())).collect()
    };
    let new = |n: &mut Node, told| n.replica.news.as_mut().expect("there").new = vec![(member(2), told)];
    assert_eq!(Carries::all_told_to(n.agree.post.as_ref().expect("there")), Some(Frame(18)));
    n.driver.set_room([(member(2), 1_000_000)].into());
    new(&mut n, vec![told_of(10, 7, 1, 10), told_of(18, 7, 2, 10), told_of(30, 7, 3, 10)]);
    assert_eq!(n.tick(40).untold, None);
    assert_eq!(out(&mut n), [(10, 7), (18, 7), (30, 7)]);
    // Also what had to wait for room.
    n.driver.set_room([(member(2), 0)].into());
    new(&mut n, vec![told_of(11, 7, 1, 10)]);
    n.tick(41);
    assert_eq!(out(&mut n), []);
    n.driver.set_room([(member(2), 1_000_000)].into());
    n.tick(42);
    assert_eq!(out(&mut n), [(11, 7)]);
    // One of the two came back at frame 20.
    n.replica.news.as_mut().expect("there").since = 20;
    let untold = |at: u64, words| Some(pe_replica::drive::Untold { who: member(2), at: Frame(at), words });
    new(&mut n, vec![told_of(12, 7, 1, 10), told_of(13, 7, 1, 10), told_of(20, 7, 1, 10)]);
    assert_eq!((n.tick(43).untold, out(&mut n)), (untold(12, 2), vec![(20, 7)]));
    new(&mut n, vec![told_of(14, 7, 1, 10)]);
    assert_eq!((n.tick(44).untold, out(&mut n)), (None, vec![]), "not each time");
    new(&mut n, vec![told_of(15, 7, 1, 10)]);
    assert_eq!(n.tick(45).untold, None);
    assert_eq!(n.tick(1_000).untold, untold(14, 2), "nor is any forgotten");
}

/// (Regions, step 3) A state that somebody asks for again and again while the line is full goes to them once. Red with one sent for each time
/// they asked: they ask every half second, and each made it take longer.
#[test]
fn a_state_asked_for_again_while_it_waits_goes_once() {
    let mut n = telling();
    n.driver.set_room([(member(3), 0)].into());
    for f in 20..=25 {
        let asked = told::Heard::Asked { by: member(3), hashes: vec![Hash::ZERO] };
        n.agree.post.as_mut().expect("there").came = vec![asked];
        n.tick(f);
    }
    let sent = |n: &mut Node| n.log().into_iter().filter(|l| l.starts_with("send")).collect::<Vec<_>>();
    assert!(sent(&mut n).is_empty());
    n.driver.set_room([(member(3), 1_000)].into());
    n.tick(26);
    assert_eq!(sent(&mut n), ["send 3 1"]);
}

/// (@engine-architect, @chunks-reviewer) Two who haven't had the same of what they told each other for 15 seconds, though both go on stating, count it anew. Not if they agreed once in
/// between, nor while neither states anything new, nor if they always agree a second before, as on a slow line. If one of them isn't heard or something still waits here for the other, it is put off for that moment, and the time runs on, however often
/// that happens; so it is while the replica can't begin. If they still differ after that, it begins once more after as long again. Red with it begun at once, with each of these left out, and with the time beginning
/// again whenever something waits or the replica can't.
#[test]
fn two_whose_words_have_parted_for_long_count_them_anew() {
    let mut n = telling();
    let unlike = |at: u64| ToldUnlike {
        who: member(2),
        at: Frame(at),
        told: true,
        got: false,
        acts: false,
        fits: Some(Frame(900)),
    };
    let tick = |n: &mut Node, f: u64, unlike: Option<ToldUnlike>| {
        n.agree.table.as_mut().expect("there").told_unlike = unlike.into_iter().collect();
        n.tick(f).begun_anew.into_iter().map(|b| (b.with, b.from.0, b.first.at.0)).collect::<Vec<_>>()
    };
    let long = 900;
    let mut from = 1_000_u64;
    // Undisturbed, and once more; then each of what keeps it from beginning.
    for how in ["", "", "agreed", "nothing new", "slow", "quiet", "waits", "busy", ""] {
        let mut begun = Vec::new();
        for f in from..=from + long + 1 {
            let of = if how == "nothing new" { from } else { f / 18 * 18 };
            let same = how == "agreed" && f == from + 500;
            // For one tick every five seconds, the last time just when it would begin.
            let now = f > from && (f - from).is_multiple_of(300);
            let there = how == "quiet" && now;
            n.agree.table.as_mut().expect("there").quiet = there.then(|| member(2)).into_iter().collect();
            if how == "waits" && now {
                n.driver.set_room([(member(2), 0)].into());
                n.replica.news.as_mut().expect("there").new = vec![(member(2), vec![told_of(f, 7, 1, 10)])];
            } else {
                n.driver.set_room([(member(2), 1_000_000)].into());
            }
            let mut now = unlike(of);
            if how == "slow" {
                now.fits = Some(Frame(of - 60));
            }
            n.replica.news.as_mut().expect("there").refuses = u32::from(how == "busy" && f == from + long);
            begun.extend(tick(&mut n, f, (!same).then_some(now)).into_iter().map(|b| (f, b)));
        }
        let at = match how {
            "" => Some(from + long),
            "quiet" | "waits" | "busy" => Some(from + long + 1),
            _ => None,
        };
        let want: Vec<_> = at.into_iter().map(|f| (f, (member(2), 7, from / 18 * 18))).collect();
        assert_eq!(begun, want, "{how:?} from {from}");
        // They agree in between.
        assert_eq!(tick(&mut n, from + long + 2, None), []);
        from += long + 3;
    }
    // It doesn't help, so it begins again.
    let begun: Vec<u64> =
        (from..=from + 2 * long + 1).filter(|f| !tick(&mut n, *f, Some(unlike(f / 18 * 18))).is_empty()).collect();
    assert_eq!(begun, [from + long, from + 2 * long + 1]);
}

/// (@engine-architect) One of the two is two minutes behind when it counts anew, and nothing settles meanwhile. For two minutes the newest frame that both have stated is one from before that,
/// where they still differ. It doesn't begin once more until they get there, and only if they differ there too. Red with it begun again every 15 seconds: it would always be two minutes away.
#[test]
fn what_two_told_counts_anew_only_once_though_one_is_far_behind() {
    const BEHIND: u64 = 120 * 60;
    let mut n = telling();
    let begun = |n: &mut Node, frames: std::ops::Range<u64>| -> Vec<u64> {
        let mut all = Vec::new();
        for f in frames {
            let at = Frame((f - BEHIND) / 18 * 18);
            let unlike = ToldUnlike { who: member(2), at, told: true, got: true, acts: false, fits: Some(Frame(90)) };
            n.agree.table.as_mut().expect("there").told_unlike = vec![unlike];
            if !n.tick(f).begun_anew.is_empty() {
                // As the replica has it: from now on.
                n.replica.news.as_mut().expect("there").since = f;
                all.push(f);
            }
        }
        all
    };
    assert_eq!(begun(&mut n, 10_000..18_000), [10_900]);
    let there = (10_900 + BEHIND).next_multiple_of(18);
    assert_eq!(begun(&mut n, 18_000..19_100), [there + 900]);
}

/// (Regions, step 3) Whoever lacks something because it still waits here isn't told all of it again. And of what they are told again they get
/// the names, from the last frame on up to which they had all: they ask for the states they lack.
#[test]
fn what_is_told_again_begins_where_they_had_all_and_never_while_some_waits() {
    let mut n = telling();
    n.driver.set_rate(100);
    n.driver.set_room([(member(3), 0)].into());
    let post = n.agree.post.as_mut().expect("there");
    (post.lacking, post.right_to) = (vec![member(3)], Some(180));
    n.replica.news.as_mut().expect("there").new = vec![(member(3), vec![told_of(190, 1, 1, 10)])];
    let tells = |n: &mut Node| n.log().into_iter().filter(|l| l.starts_with("tell")).collect::<Vec<_>>();
    n.tick(200);
    assert!(tells(&mut n).is_empty());
    n.driver.set_room([(member(3), 10_000)].into());
    n.tick(201);
    assert_eq!(tells(&mut n), ["tell 3 None 1"]);
    n.tick(299);
    assert!(tells(&mut n).is_empty(), "it is on its way");
    n.tick(300);
    assert_eq!(tells(&mut n), ["tell 3 Some(181) 3"]);
}

/// (Regions, step 3) Whoever states that they lack some of what they were told is told all of it from the last frame that fits
/// on, at once and then ever more rarely. If one of the two was gone for a while, only what came after that. Red with it told
/// again at every tick.
#[test]
fn whoever_lacks_some_of_it_is_told_all_of_it_again_ever_more_rarely() {
    let mut n = telling();
    n.driver.set_rate(100);
    n.agree.post.as_mut().expect("there").lacking = vec![member(3)];
    let mut told = Vec::new();
    for f in 200..=2_000 {
        n.replica.news.as_mut().expect("there").since = if f < 1_000 { 0 } else { 950 };
        n.tick(f);
        told.extend(n.log().into_iter().filter(|l| l.starts_with("tell")).map(|l| (f, l)));
    }
    // Not only from the last settled frame on, which is 18: one of a frame before that may have been told since, and got lost.
    let from = [(200, 0), (400, 0), (800, 0), (1_600, 950)];
    assert_eq!(told, from.map(|(f, from)| (f, format!("tell 3 Some({from}) 3"))));
}

/// (Regions, step 3) What this member told or heard of a frame it has stated is other now, though its world is as it was: all from
/// there on is stated anew, once. Nothing for a frame it hasn't stated yet.
#[test]
fn what_is_told_or_heard_late_is_stated_again() {
    let mut n = telling();
    n.replica.parts = [(18, 1), (36, 2), (54, 3)].into();
    n.replica.news.as_mut().expect("news").both = true;
    let said = |n: &mut Node, anew: Option<u64>| {
        n.replica.news.as_mut().expect("news").anew = anew.map(Frame);
        n.tick(1);
        n.log().into_iter().filter(|l| l.starts_with("state (") || l.starts_with("withdraw")).collect::<Vec<_>>()
    };
    let mut first = said(&mut n, None);
    first.extend(said(&mut n, None));
    assert_eq!(first, ["state (18, 18, 1, 1)", "state (36, 36, 2, 1)", "state (54, 54, 3, 1)"]);
    assert_eq!(said(&mut n, Some(30)), ["withdraw 30", "state (36, 36, 2, 1)", "state (54, 54, 3, 1)"]);
    assert!(said(&mut n, None).is_empty(), "once");
    assert!(said(&mut n, Some(55)).is_empty(), "of no frame it has stated");
}

/// What this member had only as a copy at a frame, and so left out of what it stated, has come for real, though its world is as it was: that frame alone is stated anew, once. The same if something has
/// become a copy. Not a frame of which it doesn't know any more where things were. Red with only the state's root looked at: nothing settled past such a frame for ten seconds.
#[test]
fn what_was_left_out_as_a_copy_is_stated_once_it_is_none_any_more() {
    let mut n = telling();
    n.replica.parts = [(18, 1), (36, 2), (54, 3)].into();
    let news = |n: &mut Node, at: u64, copies: &[u128]| {
        let is = copies.iter().map(|x| pe_seams::ObjectId::from_u128(*x)).collect();
        n.replica.news.as_mut().expect("news").copies.insert(at, is);
    };
    n.replica.news.as_mut().expect("news").both = true;
    news(&mut n, 36, &[7]);
    let said = |n: &mut Node| {
        n.tick(1);
        n.log().into_iter().filter(|l| l.starts_with("state (") || l.starts_with("withdraw")).collect::<Vec<_>>()
    };
    let mut first = said(&mut n);
    first.extend(said(&mut n));
    assert_eq!(first, ["state (18, 18, 1, 1)", "state (36, 36, 2, 1)", "state (54, 54, 3, 1)"]);
    assert!(said(&mut n).is_empty(), "nothing has changed");
    news(&mut n, 36, &[]);
    assert_eq!(said(&mut n), ["state (36, 36, 2, 1)"]);
    assert!(said(&mut n).is_empty(), "once");
    news(&mut n, 18, &[8, 9]);
    assert_eq!(said(&mut n), ["state (18, 18, 1, 1)"]);
    assert!(said(&mut n).is_empty(), "once");
    n.replica.news.as_mut().expect("news").forgot = vec![18];
    news(&mut n, 18, &[]);
    assert!(said(&mut n).is_empty(), "it doesn't know any more where things were then");
}

/// Somebody was too far behind for too long and can't say any more where things were at some frames. One of them they have stated, and the
/// others see it otherwise now: the next statement says that it can't be put right. One they haven't is left out. The later ones are stated all the same, and say from where
/// on this one can still say anything, going by the first alone: nobody has a word of the other. Nor is it said of a frame that holds
/// as it was stated. Red with the later ones waiting for it, with every forgotten frame named, with the later ones
/// named along with the one, and with an older one still stated after that.
#[test]
fn what_can_t_be_said_any_more_is_left_out_and_the_rest_is_stated() {
    let mut n = telling();
    n.replica.parts = [(18, 1), (36, 2), (54, 3)].into();
    n.replica.news.as_mut().expect("news").both = true;
    let said = |n: &mut Node| {
        n.tick(1);
        n.log().into_iter().filter(|l| l.starts_with("state (") || l.starts_with("withdraw")).collect::<Vec<_>>()
    };
    (0..2).for_each(|_| drop(said(&mut n)));
    assert!(said(&mut n).is_empty());
    n.replica.news.as_mut().expect("news").forgot = vec![18, 36];
    n.replica.parts.insert(72, 6);
    assert_eq!(said(&mut n), ["state (72, 72, 6, 1)"], "what was said of the two still holds");
    n.replica.parts.remove(&72);
    assert_eq!(said(&mut n), ["withdraw 72"]);
    // The others see 18 otherwise. All three are forgotten, but what was said of the later two still holds.
    n.replica.news.as_mut().expect("news").forgot = vec![18, 36, 54];
    n.agree.table.as_mut().expect("there").again = vec![Frame(18)];
    assert!(said(&mut n).is_empty(), "there is nothing new to say it with");
    n.replica.parts.insert(72, 6);
    assert_eq!(said(&mut n), ["state (72, 72, 6, 1) from 19"]);
    assert!(said(&mut n).is_empty(), "once");
    // They are stepped again, so it would know of all three: but 18 isn't stated any more.
    n.replica.news.as_mut().expect("news").forgot = vec![];
    n.replica.parts.insert(18, 9);
    let again = ["withdraw 18", "state (36, 36, 2, 1) from 19", "state (54, 54, 3, 1) from 19"];
    assert_eq!(said(&mut n), again);
    assert_eq!(said(&mut n), ["state (72, 72, 6, 1) from 19"]);
    assert!(said(&mut n).is_empty());
    n.replica.news.as_mut().expect("news").forgot = vec![18, 90];
    n.replica.parts.extend([(90, 4), (108, 5)]);
    assert_eq!(said(&mut n), ["state (108, 108, 5, 1) from 19"]);
    assert!(said(&mut n).is_empty());
    let f = n.driver.forgotten();
    assert_eq!((f.owed, f.left_out), (Some(Frame(18)), 1));
    // Something was told of a frame that it has stated and doesn't keep any more: no word on it can be put right.
    n.replica.news.as_mut().expect("news").forgot = vec![18, 36, 54, 90];
    n.replica.parts = [(108, 5)].into();
    assert!(said(&mut n).is_empty());
    n.replica.news.as_mut().expect("news").anew = Some(Frame(50));
    assert_eq!(said(&mut n), ["withdraw 50", "state (108, 108, 5, 1) from 55"]);
}

/// (Case 46, `l46-1070b`) What was stated of a frame can't be put right any more, so nothing before it is stated either, but for every tenth frame that is: those can still be put right, and without them whoever
/// steps for long again and again has no frame in common with the others. Red with none of them stated.
#[test]
fn every_tenth_frame_is_stated_though_a_later_one_can_t_be_put_right() {
    let mut n = telling();
    n.replica.parts = [(162, 1), (180, 2), (198, 3)].into();
    n.replica.news.as_mut().expect("news").both = true;
    let said = |n: &mut Node| {
        n.tick(1);
        n.log().into_iter().filter(|l| l.starts_with("state (") || l.starts_with("withdraw")).collect::<Vec<_>>()
    };
    (0..2).for_each(|_| drop(said(&mut n)));
    assert!(said(&mut n).is_empty());
    // It is all stepped again, and of 198 nobody knows afterwards where things were.
    let news = n.replica.news.as_mut().expect("news");
    (news.forgot, news.anew) = (vec![198], Some(Frame(150)));
    n.replica.parts = [(216, 4)].into();
    assert_eq!(said(&mut n), ["withdraw 150", "state (216, 216, 4, 1) from 199"]);
    assert_eq!(n.driver.forgotten().owed, Some(Frame(198)));
    // Then both of the earlier ones are there, as they are now. 162 isn't a tenth one.
    n.replica.parts = [(162, 5), (180, 6), (216, 4)].into();
    assert_eq!(said(&mut n), ["state (180, 180, 6, 1) from 180"]);
    assert!(said(&mut n).is_empty(), "once");
    // Nor is one stated of which nobody knows that any more.
    n.replica.news.as_mut().expect("news").forgot = vec![180, 198];
    n.replica.parts.insert(180, 7);
    assert_eq!(said(&mut n), ["withdraw 180", "state (216, 216, 4, 1) from 199"]);
}

/// (@shader-reviewer) One alone on their side settles a frame in the very tick in which they state it. What they said of it stays, while
/// somebody is looked for who is back and otherwise. If something was told of it since, it is stated anew, after any newer frame, as
/// long as it can still be said. Red with what is settled taken for no longer held, and with nothing settled stated.
#[test]
fn what_is_settled_stays_as_it_was_said_and_is_said_anew_for_whoever_is_back() {
    for looks in [true, false] {
        let mut n = telling();
        n.replica.parts = [(18, 1), (36, 2)].into();
        n.replica.news.as_mut().expect("news").both = true;
        let table = |n: &mut Node, settled: u64| {
            let t = n.agree.table.as_mut().expect("there");
            (t.settles, t.looks, t.settled) = (true, looks, Some(Frame(settled)));
        };
        let said = |n: &mut Node, anew: Option<u64>| {
            n.replica.news.as_mut().expect("news").anew = anew.map(Frame);
            n.tick(1);
            n.log().into_iter().filter(|l| l.starts_with("state (") || l.starts_with("withdraw")).collect::<Vec<_>>()
        };
        assert_eq!(said(&mut n, None), ["state (18, 18, 1, 1)", "state (36, 36, 2, 1)"]);
        table(&mut n, 36);
        assert!(said(&mut n, None).is_empty(), "{looks}: nothing newer is held");
        // A word for a settled frame: with nothing newer, and with a frame that isn't settled.
        let anew = said(&mut n, Some(30));
        assert_eq!(anew, if looks { vec!["withdraw 30", "state (36, 36, 2, 1)"] } else { vec![] }, "{looks}");
        n.replica.parts.insert(54, 3);
        assert_eq!(said(&mut n, None), ["state (54, 54, 3, 1)"], "{looks}");
        let anew = said(&mut n, Some(30));
        let both = vec!["withdraw 30", "state (54, 54, 3, 1)", "state (36, 36, 2, 1)"];
        assert_eq!(anew, if looks { both } else { vec!["withdraw 30", "state (54, 54, 3, 1)"] }, "{looks}");
        // What was told up to there is no longer known frame by frame.
        n.replica.news.as_mut().expect("news").from = 40;
        assert_eq!(said(&mut n, Some(30)), ["withdraw 30", "state (54, 54, 3, 1)"], "{looks}");
        assert!(said(&mut n, None).is_empty(), "{looks}");
    }
}

/// (@shader-reviewer) A late action from before three settled frames, and with it what was told of them is other too. All three are open
/// again and taken back at once, though only two are stated in a tick: else the old statement of the third would still be there, and
/// settle it with the others' old ones. Red with what is opened not taken back.
#[test]
fn what_is_opened_again_is_taken_back_at_once() {
    let mut n = telling();
    n.replica.parts = [(18, 1), (36, 2), (54, 3)].into();
    n.replica.news.as_mut().expect("news").both = true;
    let said = |n: &mut Node| {
        n.tick(1);
        let of = |l: &String| ["state (", "withdraw", "reopen"].iter().any(|w| l.starts_with(w));
        n.log().into_iter().filter(of).collect::<Vec<_>>()
    };
    (0..2).for_each(|_| drop(said(&mut n)));
    let t = n.agree.table.as_mut().expect("there");
    (t.settles, t.looks, t.settled) = (true, true, Some(Frame(54)));
    assert!(said(&mut n).is_empty());
    n.replica.news.as_mut().expect("news").anew = Some(Frame(11));
    n.replica.changed = Some(Frame(10));
    let again = ["withdraw 11", "reopen 11", "withdraw 11", "state (18, 18, 1, 1)", "state (36, 36, 2, 1)"];
    assert_eq!(said(&mut n), again);
    assert_eq!(said(&mut n), ["state (54, 54, 3, 1)"]);
}

/// (`l46-1175d`, @engine-architect) Three frames have settled, and a round that was stepped again from before them goes in. Whoever counts at all of them has them settle again, and whoever counts only from the second on has
/// that one and the third; the others settled the first without them. Whoever counts at none leaves all three as they are. An action that comes late has all of them settle again as ever. Red with a round going back as far as
/// it was stepped.
#[test]
fn a_round_goes_no_further_back_than_this_member_counts() {
    for (since, late, back) in
        [(0, false, Some(11)), (36, false, Some(36)), (60, false, None), (60, true, Some(11)), (18, false, Some(11))]
    {
        let mut n = node();
        let (log, settled) = (n.log.clone(), Some(Frame(54)));
        n.agree.table = Some(Table { log, upto: 1_000, settles: true, settled, since, ..Table::default() });
        n.replica.parts = [(18, 1), (36, 2), (54, 3)].into();
        *(if late { &mut n.replica.changed } else { &mut n.replica.corrected }) = Some(Frame(10));
        let r = n.tick(100);
        let reopened: Vec<String> = n.log().into_iter().filter(|l| l.starts_with("reopen")).collect();
        assert_eq!(reopened, back.map(|f| format!("reopen {f}")).into_iter().collect::<Vec<_>>(), "since {since}");
        assert_eq!(r.settles_anew.is_some(), back.is_some(), "since {since}");
    }
}

/// (@chunks-reviewer) What settled before this member counted stayed so as a round went in. Then their statements and somebody else's differ in the actions for three seconds: something of what stayed aside was for them after
/// all, and all since the round's first frame settles again, once. Not if they differ in something else, for a shorter time, or once a frame has settled at which this member counts. Red with nothing looked at after the round.
#[test]
fn what_stayed_settled_settles_again_if_the_actions_differ() {
    let unlike = |acts| vec![Unlike { with: member(2), fitted: None, now: Frame(72), acts }];
    // From which tick on they differ in what, until when; and in which one it is set back.
    for (from, until, acts, counts_in, back) in [
        (140, 1_000, true, None, vec![320]),
        (140, 1_000, false, None, vec![]),
        (140, 310, true, None, vec![]),
        (140, 1_000, true, Some(200), vec![]),
    ] {
        let mut n = node();
        let (log, settled) = (n.log.clone(), Some(Frame(54)));
        n.agree.table = Some(Table { log, upto: 1_000, settles: true, settled, since: 60, ..Table::default() });
        n.replica.parts = [(18, 1), (36, 2), (54, 3)].into();
        n.replica.corrected = Some(Frame(10));
        let mut seen = Vec::new();
        for f in 100..600 {
            let t = n.agree.table.as_mut().expect("there");
            t.unlike = if (from..until).contains(&f) { unlike(acts) } else { Vec::new() };
            if counts_in == Some(f) {
                t.settled = Some(Frame(72));
            }
            n.tick(f);
            seen.extend(n.log().iter().any(|l| l == "reopen 11").then_some(f));
        }
        assert_eq!(
            seen, back,
            "from {from} until {until}, in the actions: {acts}, one of theirs settles: {counts_in:?}"
        );
    }
}

/// (Regions, step 5) Whom the replica names for one of its player's own actions is told to agreement in the same tick, once.
#[test]
fn whom_an_action_goes_to_is_passed_on_at_once() {
    let mut n = telling();
    let at = ActAt { author: member(1), chain: ChainId(Hash([7; 32])), seq: 12 };
    n.replica.news.as_mut().expect("news").whom = vec![(at, vec![member(3), member(2)])];
    let said = |n: &mut Node, present: u64| {
        n.tick(present);
        n.log().into_iter().filter(|l| l.starts_with("replica.advance") || l.starts_with("send")).collect::<Vec<_>>()
    };
    assert_eq!(said(&mut n, 30), ["replica.advance 30", "send 12 to [3, 2]"]);
    assert_eq!(said(&mut n, 31), ["replica.advance 31"]);
}

/// (Regions, step 5) Two whose statements haven't fitted for a second ask each other which actions there are, ever more rarely,
/// until they fit. What is new in the answer is asked of whoever has it, then of its author, until it is here or doesn't
/// matter any more. What nobody asked for is no answer.
#[test]
fn whoever_does_not_fit_is_asked_which_actions_there_are() {
    let mut n = telling();
    let unlike = Unlike { with: member(2), fitted: Some(Frame(36)), now: Frame(90), acts: true };
    n.agree.table.as_mut().expect("a table").unlike = vec![unlike];
    let said = |n: &mut Node, present: u64| {
        n.tick(present);
        let mine = |l: &String| ["which", "these", "fetch"].iter().any(|w| l.starts_with(w));
        n.log().into_iter().filter(mine).collect::<Vec<_>>()
    };
    let none: Vec<String> = Vec::new();
    // A second is 60 frames.
    assert_eq!(said(&mut n, 150), none, "it may be on its way");
    let asked: Vec<u64> = (151..600).filter(|f| said(&mut n, *f) == ["which 2 36-90 false"]).collect();
    assert_eq!(asked, [151, 271, 511], "two seconds, then four");

    let post = |n: &mut Node, what: AboutActs| n.agree.post.as_mut().expect("a post").about.push(what);
    let chain = ChainId(Hash([7; 32]));
    let acts = |runs: &[(u64, u64)]| vec![ActsOf { author: member(3), chain, runs: runs.to_vec() }];
    n.agree.post.as_mut().expect("a post").has = vec![5];
    let there = |runs: &[(u64, u64)]| ActsThere { nr: 0, upto: Frame(90), acts: acts(runs) };
    post(&mut n, AboutActs::Answered { by: member(4), there: there(&[(20, 30)]) });
    post(&mut n, AboutActs::Answered { by: member(2), there: there(&[(3, 7), (9, 9)]) });
    assert_eq!(said(&mut n, 600), ["fetch 2 3's 3-4", "fetch 2 3's 6-7", "fetch 2 3's 9-9"]);
    assert_eq!(said(&mut n, 629), none);
    n.agree.post.as_mut().expect("a post").has = vec![3, 4, 5, 6];
    assert_eq!(said(&mut n, 630), ["fetch 3 3's 7-7", "fetch 3 3's 9-9"]);
    // Settled without them, and they fit.
    let table = n.agree.table.as_mut().expect("a table");
    (table.settled, table.unlike) = (Some(Frame(91)), Vec::new());
    assert!((631..1_500).all(|f| said(&mut n, f).is_empty()));
    let c = n.driver.lacked();
    assert_eq!((c.named, c.unlike, c.came, c.asked), (0, 5, 3, 3));

    let ask = AskActs { nr: 0, from: Frame(0), to: Frame(9), places: ActPlaces::Both { wide: false } };
    post(&mut n, AboutActs::Asked { by: member(4), ask });
    assert_eq!(said(&mut n, 1_500), ["these 4 0 to 0"]);
    n.agree.table.as_mut().expect("a table").unlike = vec![Unlike { acts: false, ..unlike }];
    assert_eq!(said(&mut n, 1_501), ["which 2 36-90 true"], "the cells beside too");
}

/// (Regions) An answer holds only so many entries: whoever gave some is asked for the rest a tenth of a second later, however many
/// answers it takes, and for what they have of another chain too. Once they give no more, it is asked for ever more rarely again,
/// of each in turn. Red with every ask twice as long after the last one though some of it came: then 700 entries took a minute, with
/// the world stepped again after each, and what wasn't here by then was let go of.
#[test]
fn whoever_gives_some_of_what_is_missing_is_asked_for_the_rest_soon() {
    let mut n = telling();
    let unlike = Unlike { with: member(2), fitted: Some(Frame(36)), now: Frame(90), acts: true };
    n.agree.table.as_mut().expect("a table").unlike = vec![unlike];
    let acts = vec![ActsOf { author: member(3), chain: ChainId(Hash([7; 32])), runs: vec![(1, 700), (2_001, 2_002)] }];
    let there = ActsThere { nr: 0, upto: Frame(90), acts };
    n.tick(151);
    n.log();
    n.agree.post.as_mut().expect("a post").about.push(AboutActs::Answered { by: member(2), there });
    // Each ask is answered three frames later, with a hundred entries.
    let (mut asks, mut due, mut given) = (Vec::new(), None, 0);
    for f in 152..700 {
        if due == Some(f) && given < 700 {
            given += 100;
            n.agree.post.as_mut().expect("a post").has = (1..=given).collect();
        }
        n.tick(f);
        let fetched: Vec<String> = n.log().into_iter().filter(|l| l.starts_with("fetch")).collect();
        if let Some(first) = fetched.first() {
            asks.push((f, first.clone()));
            due = Some(f + 3);
        }
    }
    let of = |who: u8, first: u64, last: u64| format!("fetch {who} 3's {first}-{last}");
    let mut want: Vec<(u64, String)> =
        (0..7).map(|i| (152 + 9 * i, of(2, 100 * i + 1, (100 * i + 256).min(700)))).collect();
    // All of the first run is here. Of the others nothing comes: half a second, one, two, and four.
    let rest = [(215, 2), (245, 3), (305, 2), (425, 3), (665, 2)];
    want.extend(rest.map(|(f, who)| (f, of(who, 2_001, 2_002))));
    assert_eq!(asks, want);
    let c = n.driver.lacked();
    assert_eq!((c.unlike, c.came, c.given_up), (702, 700, 0));
}

/// (Regions) Two may differ long after the last frame that fits, and one answer holds only so many frames. So whoever asks goes on
/// from where it ended until all is read, and what is missing late is found too. Red with every question from the last frame that fits:
/// then only the first answer ever came, and what lay after it was never found.
#[test]
fn whoever_does_not_fit_is_asked_on_until_all_is_read() {
    let mut n = telling();
    let unlike = Unlike { with: member(2), fitted: Some(Frame(36)), now: Frame(6_000), acts: true };
    n.agree.table.as_mut().expect("a table").unlike = vec![unlike];
    let (mut asks, mut due, mut read) = (Vec::new(), None, 36);
    for f in 6_061..6_190 {
        if due == Some(f) {
            read = (read + 1_000).min(6_000);
            // The one that is missing is in the last part.
            let acts = vec![ActsOf { author: member(3), chain: ChainId(Hash([7; 32])), runs: vec![(9, 9)] }];
            let there = ActsThere { nr: 0, upto: Frame(read), acts: if read == 6_000 { acts } else { Vec::new() } };
            n.agree.post.as_mut().expect("a post").about.push(AboutActs::Answered { by: member(2), there });
        }
        n.tick(f);
        for l in n.log().into_iter().filter(|l| l.starts_with("which") || l.starts_with("fetch")) {
            due = l.starts_with("which").then_some(f + 2);
            asks.push((f, l));
        }
        if read == 6_000 && f == 6_111 {
            assert!(n.driver.still_asks().contains(&member(2)), "what they named isn't here");
            n.agree.post.as_mut().expect("a post").has = vec![9];
        }
        if f == 6_112 {
            assert!(n.driver.still_asks().is_empty(), "all is read, and here");
        }
    }
    let which = |f: u64, from: u64| (f, format!("which 2 {from}-6000 false"));
    let mut want: Vec<(u64, String)> = (0..6).map(|i| which(6_061 + 8 * i, 36 + 1_000 * i)).collect();
    want.push((6_103, "fetch 2 3's 9-9".to_owned()));
    want.push(which(6_181, 36));
    assert_eq!(asks, want);
}

/// (Regions, step 5; @engine-architect) As long as somebody hasn't said which actions they have, or what they named isn't here, it isn't
/// clear that one of the two computed wrongly. It is once they were asked in vain three times, also if there is a new gap by then.
/// Another gap is asked about soon. Red with an answer that ends before the frame asked about taken for the whole.
#[test]
fn whoever_was_asked_and_has_not_answered_is_waited_for() {
    let mut n = telling();
    let unlike = |from, now| Unlike { with: member(2), fitted: Some(Frame(from)), now: Frame(now), acts: false };
    let set = |n: &mut Node, u: Vec<Unlike>| n.agree.table.as_mut().expect("a table").unlike = u;
    let waits = |n: &Node| n.driver.still_asks().into_iter().map(|m| m.0[0]).collect::<Vec<_>>();
    let asked = |n: &mut Node, present: u64| {
        n.tick(present);
        n.log().iter().any(|l| l.starts_with("which"))
    };
    let answer = |n: &mut Node, upto: u64, runs: &[(u64, u64)]| {
        let acts = vec![ActsOf { author: member(3), chain: ChainId(Hash([7; 32])), runs: runs.to_vec() }];
        let there = ActsThere { nr: 0, upto: Frame(upto), acts };
        n.agree.post.as_mut().expect("a post").about.push(AboutActs::Answered { by: member(2), there });
    };
    set(&mut n, vec![unlike(36, 90)]);
    assert!(asked(&mut n, 200));
    assert_eq!(waits(&n), [2]);
    answer(&mut n, 72, &[]);
    assert!(!asked(&mut n, 201));
    assert_eq!(waits(&n), [2], "it ends too early");
    answer(&mut n, 90, &[(3, 3)]);
    assert!(!asked(&mut n, 202));
    assert_eq!(waits(&n), [2], "one is on its way");
    n.agree.post.as_mut().expect("a post").has = vec![3];
    assert!(!asked(&mut n, 203));
    assert!(waits(&n).is_empty(), "all is here, so it isn't that");
    // The next question about the same changes nothing, and none comes again before its time.
    let times: Vec<u64> = (204..700).filter(|f| asked(&mut n, *f)).collect();
    assert_eq!(times, [320, 560]);
    assert!(waits(&n).is_empty());
    // They fit, and then don't again. Nobody answers: two seconds, four, and eight.
    set(&mut n, Vec::new());
    assert!(!asked(&mut n, 700));
    set(&mut n, vec![unlike(108, 180)]);
    let first = (701..1_100).find(|f| asked(&mut n, *f));
    assert_eq!((first, waits(&n)), (Some(821), vec![2]), "not only in eight seconds");
    let until = (822..3_000).find(|f| {
        asked(&mut n, *f);
        waits(&n).is_empty()
    });
    assert_eq!(until, Some(821 + 120 + 240 + 480));
    // Another gap without having fitted throughout: it is asked about, and not waited for.
    set(&mut n, vec![unlike(126, 198)]);
    assert_eq!((1_662..1_900).find(|f| asked(&mut n, *f)), Some(1_782));
    assert!(waits(&n).is_empty());
    // They fit: from then on it counts anew.
    set(&mut n, Vec::new());
    assert!(!asked(&mut n, 1_783));
    set(&mut n, vec![unlike(200, 300)]);
    let at = (1_784..1_990).find(|f| asked(&mut n, *f)).expect("asked");
    assert_eq!(waits(&n), [2]);
    // An answer that comes once there is another gap, which they weren't asked about yet, says nothing of that one (@chunks-reviewer).
    set(&mut n, vec![unlike(150, 300)]);
    assert!(!asked(&mut n, at + 1));
    answer(&mut n, 300, &[]);
    assert!(!asked(&mut n, at + 2));
    assert_eq!(waits(&n), [2]);
    set(&mut n, Vec::new());
    asked(&mut n, 2_000);
    assert!(waits(&n).is_empty());
}

/// (Regions, step 5) Whoever gets a cell asks its giver what was done there before they are there themselves, and again until the
/// answer reaches that frame: the giver may have to wait for the last of it too. What comes for another question is no answer.
#[test]
fn what_was_done_in_a_cell_before_one_is_there_is_asked_for_to_the_end() {
    let mut n = telling();
    let said = |n: &mut Node, present: u64| {
        n.tick(present);
        let mine = |l: &String| ["which", "fetch"].iter().any(|w| l.starts_with(w));
        n.log().into_iter().filter(mine).collect::<Vec<_>>()
    };
    let none: Vec<String> = Vec::new();
    let answer = |n: &mut Node, nr: u32, upto: u64, seq: u64| {
        let acts = vec![ActsOf { author: member(3), chain: ChainId(Hash([7; 32])), runs: vec![(seq, seq)] }];
        let there = ActsThere { nr, upto: Frame(upto), acts };
        n.agree.post.as_mut().expect("a post").about.push(AboutActs::Answered { by: member(2), there });
    };
    let cell = |x| Lack { cell: CellKey { level: -5, c: [x, 0, 0] }, within: true };
    n.driver.cells_came_in(member(2), [cell(0), cell(1)], Frame(40), Frame(90));
    n.driver.cells_came_in(member(2), [cell(2)], Frame(90), Frame(90));
    assert_eq!(said(&mut n, 150), ["which 2 40-90 in 2"], "of the others nothing can be missing");
    answer(&mut n, 1, 70, 3);
    answer(&mut n, 8, 90, 30);
    assert_eq!(said(&mut n, 151), ["fetch 2 3's 3-3"]);
    n.agree.post.as_mut().expect("a post").has = vec![3];
    // A tenth of a second, then half a second without an answer.
    assert!((152..157).all(|f| said(&mut n, f).is_empty()));
    assert_eq!(said(&mut n, 157), ["which 2 70-90 in 2"], "from where the answer ended");
    assert!((158..187).all(|f| said(&mut n, f).is_empty()));
    answer(&mut n, 1, 70, 3);
    assert_eq!(said(&mut n, 187), ["which 2 70-90 in 2"], "an answer that gets no further changes nothing");
    answer(&mut n, 1, 90, 4);
    assert_eq!(said(&mut n, 188), ["fetch 2 3's 4-4"], "what came last");
    n.agree.post.as_mut().expect("a post").has = vec![3, 4];
    assert!((189..1_500).all(|f| said(&mut n, f).is_empty()));
    assert_eq!(said(&mut n, 1_500), none);
    let c = n.driver.lacked();
    assert_eq!((c.before, c.unlike, c.came, c.asked), (2, 0, 2, 3));
}

/// Everything of a node that has a post, for the tests of what somebody still waits for.
struct Asks(Node);

impl Asks {
    /// All actions from before frame 200 are here that were sent, and `there` are present.
    fn new(there: &[u8]) -> Asks {
        let mut n = telling();
        n.agree.table.as_mut().expect("a table").complete = Some(Frame(200));
        n.agree.present = there.iter().map(|m| member(*m)).collect();
        Asks(n)
    }
    fn place(x: i128) -> Lack {
        Lack { cell: CellKey { level: -5, c: [x, 0, 0] }, within: true }
    }
    fn about(&mut self, what: AboutActs) {
        self.0.agree.post.as_mut().expect("a post").about.push(what);
    }
    /// `by` answers the first question about cells that came in.
    fn answer(&mut self, by: u8, upto: u64, acts: &[(ActAt, u64)]) {
        let acts = acts.iter().map(|(a, last)| ActsOf { author: a.author, chain: a.chain, runs: vec![(a.seq, *last)] });
        let there = ActsThere { nr: 1, upto: Frame(upto), acts: acts.collect() };
        self.about(AboutActs::Answered { by: member(by), there });
    }
    /// What was done in the place `x` from frame 40 on and before 90 is asked by `by`: up to where the answer names all.
    fn asked(&mut self, present: u64, by: u8, x: i128) -> u64 {
        self.asked_of(present, by, x, (40, 90))
    }
    fn asked_of(&mut self, present: u64, by: u8, x: i128, (from, to): (u64, u64)) -> u64 {
        let ask = AskActs { nr: 5, from: Frame(from), to: Frame(to), places: ActPlaces::In(vec![Asks::place(x)]) };
        self.about(AboutActs::Asked { by: member(by), ask });
        let said = self.tick(present);
        let these = said.iter().find_map(|l| l.strip_prefix(&format!("these {by} "))).expect("an answer");
        these.split(" to ").nth(1).expect("a frame").parse().expect("a number")
    }
    fn tick(&mut self, present: u64) -> Vec<String> {
        self.0.tick(present);
        let mine = |l: &String| ["which", "these", "fetch"].iter().any(|w| l.starts_with(w));
        self.0.log().into_iter().filter(mine).collect()
    }
    /// These are here from now on.
    fn has(&mut self, all: &[SignedEntry]) {
        self.0.agree.post.as_mut().expect("a post").has = all.iter().map(|e| e.entry.seq).collect();
        self.0.agree.acts.clear();
        for e in all {
            self.0.agree.acts.entry(e.entry.stamp).or_default().push(e.clone());
        }
        self.0.replica.changed = Some(Frame(1));
    }
}

/// (`1343p4`) Somebody comes to two players, and what the two did there came in part, but waits for its author's limit. That is neither asked for again nor given up, however long it waits: only the rest is. What waits
/// no more and still isn't here, since there was no room for it, is asked for as ever. Red with what waits asked for again.
#[test]
fn what_came_and_waits_is_not_asked_for_again() {
    let at = |author: u8, seq| ActAt { author: member(author), chain: ChainId(Hash([author; 32])), seq };
    let mut a = Asks::new(&[1, 2, 3]);
    a.0.driver.cells_came_in(member(2), [Asks::place(0)], Frame(40), Frame(90));
    assert_eq!(a.tick(150), ["which 2 40-90 in 1"]);
    a.answer(2, 90, &[(at(2, 1), 9), (at(3, 11), 19)]);
    assert_eq!(a.tick(151), ["fetch 2 2's 1-9", "fetch 2 3's 11-19"]);
    a.0.agree.post.as_mut().expect("a post").waits = (1..=9).chain(11..=14).collect();
    let said: Vec<(u64, String)> = (152..4_000).flat_map(|f| a.tick(f).into_iter().map(move |l| (f, l))).collect();
    let again = said.iter().filter(|(_, l)| l.starts_with("fetch")).collect::<Vec<_>>();
    assert!(!again.is_empty() && again.iter().all(|(_, l)| l.ends_with(" 3's 15-19")), "{again:?}");
    assert_eq!(a.0.driver.lacked().given_up, 5, "only what never came");
    // Two of them found no room, and all others are in.
    let post = a.0.agree.post.as_mut().expect("a post");
    (post.has, post.waits) = ((1..=7).chain(11..=14).collect(), Vec::new());
    let said: Vec<String> = (4_000..4_040).flat_map(|f| a.tick(f)).collect();
    assert_eq!(said.first().map(String::as_str), Some("fetch 2 2's 8-9"), "{said:?}");
    a.0.agree.post.as_mut().expect("a post").has.extend(8..=9);
    assert!((4_040..6_000).all(|f| a.tick(f).is_empty()));
}

/// (@chunks-reviewer) What somebody named is looked for only for ten seconds. If it came by then and waits for its author's limit, it is still looked for, until it is in. What never came is given up. Red with only what is due asked about.
#[test]
fn what_was_named_and_waits_is_still_looked_for_after_its_time() {
    let at = |author: u8, seq| ActAt { author: member(author), chain: ChainId(Hash([author; 32])), seq };
    let mut a = Asks::new(&[1, 2, 3]);
    a.0.driver.acts_named(member(2), at(2, 1), 9);
    a.0.driver.acts_named(member(2), at(3, 11), 19);
    assert_eq!(a.tick(150), ["fetch 2 2's 1-9", "fetch 2 3's 11-19"]);
    a.0.agree.post.as_mut().expect("a post").waits = (1..=9).collect();
    let looks = |a: &Asks| [2, 3].map(|m| a.0.driver.acts_open(&member(m), &at(m, 1).chain));
    assert!((151..740).all(|f| {
        a.tick(f);
        looks(&a) == [true, true]
    }));
    // Twenty seconds in all, and its time was over after ten.
    (740..1_350).for_each(|f| drop(a.tick(f)));
    assert_eq!(looks(&a), [true, false]);
    a.0.agree.post.as_mut().expect("a post").has = (1..=9).collect();
    a.tick(1_350);
    assert_eq!(looks(&a), [false, false]);
    assert_eq!(a.0.driver.lacked().given_up, 9, "only what never came");
}

/// (`1343p4`) Only what somebody asks for on coming to a place is let in sooner, for each author as much as is new, once, and from those frames. Not what is asked for since two don't fit.
#[test]
fn what_is_asked_for_on_coming_to_a_place_is_let_in_soon() {
    let at = |author: u8, seq| ActAt { author: member(author), chain: ChainId(Hash([author; 32])), seq };
    let mut a = Asks::new(&[1, 2, 3]);
    a.0.driver.cells_came_in(member(2), [Asks::place(0)], Frame(40), Frame(90));
    let unlike = Unlike { with: member(2), fitted: Some(Frame(36)), now: Frame(90), acts: true };
    a.0.agree.table.as_mut().expect("a table").unlike = vec![unlike];
    a.tick(151);
    let acts = vec![ActsOf { author: member(3), chain: ChainId(Hash([3; 32])), runs: vec![(30, 39)] }];
    a.about(AboutActs::Answered { by: member(2), there: ActsThere { nr: 0, upto: Frame(90), acts } });
    assert_eq!(a.tick(152), ["fetch 2 3's 30-39"], "it tests nothing");
    let soon = |a: &mut Asks| std::mem::take(&mut a.0.agree.post.as_mut().expect("a post").soon);
    assert!(soon(&mut a).is_empty(), "nobody came anywhere for that");
    a.0.agree.post.as_mut().expect("a post").has = vec![3];
    let acts = [(at(2, 1), 9), (at(3, 11), 19)];
    a.answer(2, 70, &acts);
    a.tick(153);
    let of = |m, n, from| (member(m), n, (Frame(from), Frame(90)));
    assert_eq!(soon(&mut a), [of(2, 8, 40), of(3, 9, 40)]);
    a.answer(2, 90, &[(at(2, 1), 12), (at(3, 11), 19)]);
    a.tick(154);
    assert_eq!(soon(&mut a), [of(2, 3, 70)], "what was asked for before is no news");
}

/// (Case 19: B lacked seven actions of W for eight seconds) A and B come to a place at the same time. A asks W what was done there, and B asks A, who is still waiting for some of it. A's answer names all only up
/// to there, so B goes on asking from there. Red with an answer that says it is complete to the end: B closes its question, and nobody misses the rest.
#[test]
fn whoever_still_waits_for_actions_says_so_to_whoever_asks() {
    let keys = TestKeys::new(4, 1);
    let mut b = EntryBuilder::new(&keys, 0);
    let all: Vec<SignedEntry> = (1..=40).map(|n| b.next(Class::Input, Frame(40 + n), Bytes::from(vec![9]))).collect();
    let first = ActAt { author: keys.key(0), chain: all[0].entry.chain, seq: 1 };
    let mut a = Asks::new(&[1, 2, 3]);
    a.has(&all[..10]);
    a.0.driver.cells_came_in(member(3), [Asks::place(0)], Frame(40), Frame(90));
    assert_eq!(a.tick(150), ["which 3 40-90 in 1"]);
    assert_eq!(a.asked(151, 2, 0), 40, "nobody has said yet what there is");
    assert_eq!(a.asked(152, 2, 7), 90, "elsewhere nothing is missing");
    a.answer(3, 90, &[(first, 40)]);
    assert_eq!(a.tick(153), ["fetch 3 ".to_owned() + &format!("{}'s 11-40", first.author.0[0])]);
    assert_eq!(a.asked(154, 2, 0), 50, "the tenth is of frame 50, and the eleventh may be too");
    assert_eq!(a.asked(155, 3, 0), 90, "they named it, so they have it");
    // Some of it is here, and then all.
    a.has(&all[..30]);
    a.tick(156);
    assert_eq!(a.asked(157, 2, 0), 70);
    a.has(&all);
    a.tick(158);
    assert_eq!(a.asked(159, 2, 0), 90);
}

/// (@chunks-reviewer) Two who never fitted ask from the first frame on, and a changed game asks up to the last number there is, while something is still waited for here. No more frames are looked at than an
/// answer is about, and it says as much as one to a short question. Red with every frame of the question looked at: that stops the game.
#[test]
fn however_much_is_asked_for_an_answer_looks_at_few_frames() {
    let keys = TestKeys::new(4, 1);
    let mut b = EntryBuilder::new(&keys, 0);
    let all: Vec<SignedEntry> = (1..=40).map(|n| b.next(Class::Input, Frame(40 + n), Bytes::from(vec![9]))).collect();
    let first = ActAt { author: keys.key(0), chain: all[0].entry.chain, seq: 1 };
    let mut a = Asks::new(&[1, 2, 3]);
    a.has(&all[..10]);
    a.0.driver.cells_came_in(member(3), [Asks::place(0)], Frame(40), Frame(90));
    a.tick(150);
    a.answer(3, 90, &[(first, 40)]);
    a.tick(153);
    let short = a.asked_of(154, 2, 0, (0, 90));
    assert_eq!(short, 50);
    for (n, to) in [216_000, u64::MAX].into_iter().enumerate() {
        a.0.agree.looks = AtomicU64::new(10_000);
        assert_eq!(a.asked_of(155 + n as u64, 2, 0, (0, to)), short, "to {to}");
    }
    // Nothing lies there.
    a.0.agree.looks = AtomicU64::new(10_000);
    a.asked_of(157, 2, 0, (u64::MAX - 1, u64::MAX));
}

/// Two came to a place, each asks the other, and nobody else has it. Neither can say that they know all. After a few times the question is closed, and then the answer to the other one names all there is. As long as
/// somebody hasn't answered, it stays open. Red with a question that ends only when all is known: then both ask until all is settled.
#[test]
fn two_who_wait_for_each_other_do_not_wait_for_good() {
    let (mut a, mut quiet) = (Asks::new(&[1, 2]), Asks::new(&[1, 2]));
    let mut asked = Vec::new();
    for x in [&mut a, &mut quiet] {
        x.0.driver.cells_came_in(member(2), [Asks::place(0)], Frame(40), Frame(90));
    }
    for f in 201..500 {
        quiet.tick(f);
        if a.tick(f) == ["which 2 40-90 in 1"] {
            asked.push(f);
            a.answer(2, 40, &[]);
        }
    }
    assert_eq!(asked, [201, 231, 291]);
    assert_eq!([&a, &quiet].map(|x| x.0.driver.lacked().unsure), [1, 0]);
    assert_eq!([a.asked(500, 2, 0), quiet.asked(500, 2, 0)], [90, 40]);
}

/// Somebody named an action, and is gone with its author. The others are asked for it, and once nobody has given it, it is looked for no more and named for the log, and nobody else waits because of it. Red with only
/// those asked who are gone.
#[test]
fn what_only_somebody_had_who_is_gone_is_given_up() {
    let mut a = Asks::new(&[1, 2, 3, 4]);
    a.0.driver.cells_came_in(member(2), [Asks::place(0)], Frame(40), Frame(90));
    a.tick(201);
    let what = ActAt { author: member(3), chain: ChainId(Hash([7; 32])), seq: 5 };
    a.answer(2, 90, &[(what, 5)]);
    assert_eq!(a.tick(202), ["fetch 2 3's 5-5"]);
    assert_eq!(a.asked(203, 4, 0), 40);
    a.0.agree.present = vec![member(1), member(4)];
    let asked: Vec<String> = (204..6_000).flat_map(|f| a.tick(f)).collect();
    assert_eq!(asked, vec!["fetch 4 3's 5-5"; 8]);
    assert_eq!((a.0.driver.acts_given_up(), a.0.driver.lacked().given_up), (vec![what], 1));
    assert!(a.0.driver.acts_given_up().is_empty(), "each once");
    assert_eq!(a.asked(6_000, 4, 0), 90);
}

/// Two put together what each side did apart, and one names actions of somebody who is gone by their numbers. Whoever names them is asked, then the others, each in half a second, whatever is settled. What comes is no longer
/// looked for, and after ten seconds nothing is, however often the same is named again. Red with the ones named again looked for anew, and with only whoever named them asked.
#[test]
fn what_somebody_names_by_its_number_is_looked_for_for_a_while() {
    let mut a = Asks::new(&[1, 2, 4]);
    a.0.agree.table.as_mut().expect("a table").settled = Some(Frame(5_000));
    let (author, chain) = (member(3), ChainId(Hash([7; 32])));
    let first = ActAt { author, chain, seq: 236 };
    assert!(!a.0.driver.acts_open(&author, &chain));
    let mut asked = Vec::new();
    for f in 6_000..8_000 {
        if f % 60 == 0 {
            a.0.driver.acts_named(member(2), first, 238);
        }
        if f == 6_000 {
            assert!(a.0.driver.acts_open(&author, &chain), "from the first moment on");
        }
        if f == 6_040 {
            a.0.agree.post.as_mut().expect("a post").has = vec![236, 237];
        }
        asked.extend(a.tick(f).into_iter().map(|l| (f, l)));
        assert_eq!(a.0.driver.acts_open(&author, &chain), f < 6_600, "at {f}");
    }
    let of = |f: u64, who: u8, from: u64| (f, format!("fetch {who} 3's {from}-238"));
    let want = [of(6_000, 2, 236), of(6_030, 4, 236)];
    assert_eq!(asked[..2], want);
    assert!(asked[2..].iter().all(|(f, l)| *f < 6_600 && l.ends_with(" 3's 238-238")), "{asked:?}");
    assert!([2, 4].iter().all(|m| asked[2..].iter().any(|(_, l)| l.starts_with(&format!("fetch {m} ")))));
    assert_eq!(a.0.driver.acts_given_up(), [ActAt { seq: 238, ..first }]);
    // Nobody else is here.
    let mut alone = Asks::new(&[1]);
    alone.0.driver.acts_named(member(2), first, 238);
    alone.tick(300);
    assert!(!alone.0.driver.acts_open(&author, &chain));
}

/// Whoever answered didn't know of an action. A later one in that place names it, stamped when this member wasn't there yet, but after the state of the place that came. So it is asked for though the question is
/// closed. Red with every gap from before one was there taken for the business of others. What may be older than the state isn't asked for: it is in there.
#[test]
fn a_gap_since_the_state_that_came_is_noticed() {
    let keys = TestKeys::new(4, 1);
    let at = |x: f64| Pos::ORIGIN.checked_add(pe_seams::Offset([x, 1.0, 1.0])).expect("in range");
    let (centres, cell) =
        (Centres::of(at(16.0), ORDINARY).expect("a place"), at(16.0).cell(ORDINARY).expect("a level"));
    let mut b = EntryBuilder::new(&keys, 0);
    let mut acting = Acting::default();
    let goes = pe_world::Input::Present { centres: centres.clone(), jumps: true, angle: None }.encode();
    let mut all = vec![b.next(Class::Input, Frame(41), Bytes::from(goes))];
    for f in [50, 55, 60] {
        let places = acting.before(&centres, [cell]).expect("near");
        let e = b.next_at(Class::Input, Frame(f), Bytes::from(vec![9]), places);
        acting.take(&centres, (e.seq, e.stamp), &e.places);
        all.push(b.sign(e));
    }
    all.remove(2);
    for (since, asks) in [(40, true), (50, true), (52, false)] {
        let mut a = Asks::new(&[1, 2, 3]);
        a.0.replica.news.as_mut().expect("news").elsewhere = true;
        a.0.driver.cells_came_in(member(2), [Lack { cell, within: true }], Frame(since), Frame(90));
        a.tick(201);
        a.answer(2, 90, &[]);
        assert!(a.tick(202).is_empty(), "the question is closed");
        a.has(&all);
        // Its author isn't here any more.
        let fetch = format!("fetch 2 {}'s 3-3", keys.key(0).0[0]);
        assert_eq!(a.tick(203), if asks { vec![fetch] } else { vec![] }, "since {since}");
    }
}

/// (Regions, step 5) Once nobody hears from somebody, the others are told which actions of theirs are here and lack something, from ten
/// seconds before what is settled on: at once when there is a new one, and ever more rarely again, since somebody may have had no
/// link just then. Whoever is told so asks for those they don't have, settled or not.
#[test]
fn what_somebody_left_is_said_to_the_others_and_asked_for() {
    let mut n = telling();
    n.agree.present = (1..=4).map(member).collect();
    let chain = ChainId(Hash([7; 32]));
    let at = |f, seq| (Frame(f), ActAt { author: member(3), chain, seq });
    n.replica.news.as_mut().expect("news").undone = vec![at(30, 4), at(700, 5), at(705, 6), at(705, 8)];
    fn table(n: &mut Node) -> &mut Table {
        n.agree.table.as_mut().expect("a table")
    }
    table(&mut n).settled = Some(Frame(720));
    let said = |n: &mut Node, present: u64| {
        n.tick(present);
        let mine = |l: &String| ["left", "fetch"].iter().any(|w| l.starts_with(w));
        n.log().into_iter().filter(mine).collect::<Vec<_>>()
    };
    let none: Vec<String> = Vec::new();
    assert_eq!(said(&mut n, 800), none, "they are heard from");
    table(&mut n).quiet = vec![member(3)];
    assert_eq!(said(&mut n, 801), ["left 2 701 [(5, 6), (8, 8)]", "left 4 701 [(5, 6), (8, 8)]"]);
    n.replica.news.as_mut().expect("news").undone.push(at(710, 9));
    assert!((802..816).all(|f| said(&mut n, f).is_empty()), "not looked at with every tick");
    let all = ["left 2 701 [(5, 6), (8, 9)]", "left 4 701 [(5, 6), (8, 9)]"];
    assert_eq!(said(&mut n, 816), all);
    // Half a second, a second and two, each at the first look after it.
    let again: Vec<u64> = (817..1_030).filter(|f| said(&mut n, *f) == all).collect();
    assert_eq!(again, [846, 906, 1_026]);
    // Heard from again, and gone again, with another one.
    table(&mut n).quiet = Vec::new();
    assert!((1_030..1_041).all(|f| said(&mut n, f).is_empty()));
    table(&mut n).quiet = vec![member(3), member(4)];
    assert_eq!(said(&mut n, 1_041), all[..1]);
    n.replica.news.as_mut().expect("news").undone.clear();

    n.agree.post.as_mut().expect("a post").has = vec![20];
    let hear = |n: &mut Node, upto: u64, run: (u64, u64)| {
        let acts = vec![ActsOf { author: member(3), chain, runs: vec![run] }];
        let there = ActsThere { nr: LEFT, upto: Frame(upto), acts };
        n.agree.post.as_mut().expect("a post").about.push(AboutActs::Answered { by: member(2), there });
    };
    hear(&mut n, 701, (20, 21));
    hear(&mut n, 750, (25, 25));
    assert_eq!(said(&mut n, 1_042), ["fetch 2 3's 21-21", "fetch 2 3's 25-25"]);
    n.agree.post.as_mut().expect("a post").has = vec![20, 21, 25];
    assert!((1_043..1_500).all(|f| said(&mut n, f).is_empty()));
    let c = n.driver.lacked();
    assert_eq!((c.left, c.left_late, c.came, c.unlike, c.given_up), (2, 1, 2, 0, 0));
}

/// (Case 45, `l45-1123a`) Somebody left, and what they did with their own body lacked it here. The others are told what they did with things, and not how they moved: that went with the visit. It goes by whether that
/// visit is over: whoever isn't heard, or has returned to the part they had, still has their body, and so has whoever was let in again what they did since. If they took something along in that visit, all of it is
/// told, also if that was longer ago than what is told begins. Red with all told, with nothing told of how anybody moved, without a look at what they took along, and with a look only at what is told.
#[test]
fn how_somebody_moved_themselves_in_a_visit_that_is_over_is_told_to_nobody() {
    let let_in = EntryBuilder::new(&TestKeys::new(1, 1), 0).next(Class::Protocol, Frame(702), Bytes::new());
    let opened = |by_return| Some(pe_seams::Opening { at: pe_seams::gov_place(&let_in), by_return });
    let [old, new] = [7, 8].map(|n| ChainId(Hash([n; 32])));
    let at = |f, chain, seq| (Frame(f), ActAt { author: member(3), chain, seq });
    let moves = told::LeftIs { kind: "Move", moves_themselves: true, takes_along: false };
    let pushes = told::LeftIs { kind: "Push", ..told::LeftIs::default() };
    let grabs = told::LeftIs { kind: "Grab", takes_along: true, ..told::LeftIs::default() };
    let all = [5, 10, 15, 30];
    for (there, opened, third, said, left_out) in [
        (true, None, pushes, &all[..], 0),
        (true, opened(true), pushes, &all[..], 0),
        (true, opened(false), pushes, &[15, 30][..], 2),
        (false, opened(false), pushes, &[15][..], 3),
        (true, opened(false), grabs, &all[..], 0),
        (false, opened(false), grabs, &[5, 10, 15][..], 1),
    ] {
        let mut n = telling();
        n.agree.present = (1..=4).filter(|m| there || *m != 3).map(member).collect();
        n.agree.opened = opened;
        let undone = vec![at(695, old, 5), at(696, old, 10), at(697, old, 15), at(710, new, 30)];
        let is = [moves, moves, third, moves];
        let news = n.replica.news.as_mut().expect("news");
        news.undone_is = undone.iter().map(|(_, a)| *a).zip(is).collect();
        news.undone = undone;
        let table = n.agree.table.as_mut().expect("a table");
        (table.settled, table.quiet) = (Some(Frame(720)), vec![member(3)]);
        n.tick(800);
        let log: Vec<String> = n.log().into_iter().filter(|l| l.starts_with("left 2")).collect();
        let is_said = |seq: &u64| log.iter().any(|l| l.contains(&format!("({seq}, {seq})")));
        let what = format!("there {there}, {opened:?}, {}: {log:?}", third.kind);
        assert_eq!(all.iter().copied().filter(is_said).collect::<Vec<_>>(), said, "{what}");
        let told = n.driver.left_said();
        assert_eq!(
            told.iter().map(|t| (t.who, t.left_out)).collect::<Vec<_>>(),
            [(Some(member(3)), left_out)],
            "{what}"
        );
        assert_eq!(told[0].kinds.values().sum::<usize>(), said.len(), "{what}");
    }
    // They took hold of something long before that.
    let mut n = telling();
    n.agree.present = [1, 2, 4].map(member).to_vec();
    let news = n.replica.news.as_mut().expect("news");
    news.undone = vec![at(50, old, 2), at(695, old, 5), at(710, new, 30)];
    news.undone_is = news.undone.iter().map(|(_, a)| *a).zip([grabs, moves, moves]).collect();
    let table = n.agree.table.as_mut().expect("a table");
    (table.settled, table.quiet) = (Some(Frame(720)), vec![member(3)]);
    n.tick(800);
    let log: Vec<String> = n.log().into_iter().filter(|l| l.starts_with("left 2")).collect();
    assert_eq!(log, ["left 2 696 [(5, 5)]"], "all that is told of the visit in which they did");

    // Only their moves: nobody is told anything, and the log says so once.
    let mut n = telling();
    n.agree.present = [1, 2, 4].map(member).to_vec();
    let news = n.replica.news.as_mut().expect("news");
    news.undone = vec![at(695, old, 5)];
    news.undone_is = [(news.undone[0].1, moves)].into();
    let table = n.agree.table.as_mut().expect("a table");
    (table.settled, table.quiet) = (Some(Frame(720)), vec![member(3)]);
    let mut told = Vec::new();
    for f in 800..900 {
        n.tick(f);
        assert!(!n.log().iter().any(|l| l.starts_with("left")));
        told.extend(n.driver.left_said());
    }
    assert_eq!(told.iter().map(|t| (t.left_out, t.frames)).collect::<Vec<_>>(), [(1, None)]);
}

/// (Regions, step 5) Nobody asked for what somebody says that another one left, and it may be made up. It is taken only of
/// somebody who isn't heard from here either, and only so much of it is open for each who says so, however many messages it comes
/// in. What nobody has is asked for a few times and no more, though nothing settles.
#[test]
fn nobody_fills_the_list_of_what_is_missing_with_what_there_never_was() {
    let mut n = telling();
    n.agree.present = (1..=4).map(member).collect();
    let table = n.agree.table.as_mut().expect("a table");
    (table.settled, table.quiet) = (Some(Frame(720)), vec![member(3)]);
    let says = |n: &mut Node, by: u8, of: u8, run: (u64, u64)| {
        let acts = vec![ActsOf { author: member(of), chain: ChainId(Hash([7; 32])), runs: vec![run] }];
        let there = ActsThere { nr: LEFT, upto: Frame(900), acts };
        n.agree.post.as_mut().expect("a post").about.push(AboutActs::Answered { by: member(by), there });
    };
    let asked = |n: &mut Node, present: u64| {
        n.tick(present);
        n.log().into_iter().filter(|l| l.starts_with("fetch")).collect::<Vec<_>>()
    };
    says(&mut n, 2, 4, (1, 5));
    assert_eq!(asked(&mut n, 800), Vec::<String>::new(), "that one is heard from");
    says(&mut n, 2, 3, (1, 700));
    says(&mut n, 2, 3, (701, 4_000));
    says(&mut n, 2, 3, (5_000, 5_001));
    says(&mut n, 4, 3, (6_000, 6_001));
    let runs = ["1-256", "257-512", "513-768", "769-1024"].map(|r| format!("fetch 2 3's {r}"));
    let fourth = "fetch 4 3's 6000-6001".to_owned();
    assert_eq!(asked(&mut n, 801), [&runs[..], std::slice::from_ref(&fourth)].concat());
    // Once some of it is here, there is room for others.
    n.agree.post.as_mut().expect("a post").has = (1..=1_024).collect();
    assert!(asked(&mut n, 802).is_empty());
    says(&mut n, 2, 3, (5_000, 5_001));
    assert_eq!(asked(&mut n, 803), ["fetch 2 3's 5000-5001"]);
    // In turn of whoever said so and of its author.
    let theirs = |l: &String| l.ends_with("6000-6001");
    let times: Vec<(u64, bool)> =
        (804..9_000).filter_map(|f| asked(&mut n, f).into_iter().find(theirs).map(|l| (f, l == fourth))).collect();
    let want =
        [(831, false), (891, true), (1_011, false), (1_251, true), (1_731, false), (2_691, true), (3_651, false)];
    assert_eq!(times, want);
    let c = n.driver.lacked();
    assert_eq!((c.left, c.came, c.given_up), (1_028, 1_024, 4));
}

/// (Regions, step 3d) What is to be said of an end goes out once, again if there is something new to say, and again if the world
/// hasn't got it after three seconds. Another end of the same member is another matter.
#[test]
fn what_it_says_of_somebody_who_is_gone_goes_out_once() {
    let mut n = node();
    let two = MemberKey([2; 32]);
    let says = |begun, fits, last| {
        let (fits, settled, act) = (Frame(fits), Frame(0), Default::default());
        (
            two,
            Frame(begun),
            Parted { fits, settled, last, act, reckons_with: [].into(), silent: [].into(), word: Default::default() },
        )
    };
    n.agree.table =
        Some(Table { log: n.log.clone(), upto: 0, again: Vec::new(), gone: vec![says(90, 18, 4)], ..Table::default() });
    n.replica.parts = [(18, 1)].into();
    let asked = |begun| Asked {
        who: two,
        begun: Frame(begun),
        until: None,
        said: None,
        named: Vec::new(),
        by: None,
        late: false,
    };
    n.replica.asked = vec![asked(90), asked(95)];
    let mut tick = |f, gone: Vec<_>| {
        n.agree.table.as_mut().expect("there").gone = gone;
        n.tick(f).gone
    };
    assert_eq!(tick(100, vec![says(90, 18, 4)]), [says(90, 18, 4)]);
    assert_eq!(tick(101, vec![says(90, 36, 4)]), [], "it only fits for longer");
    assert_eq!(tick(102, vec![says(90, 36, 5), says(95, 36, 5)]), [says(90, 36, 5), says(95, 36, 5)]);
    assert_eq!(tick(281, vec![says(90, 36, 5)]), []);
    assert_eq!(tick(282, vec![says(90, 36, 5)]), [says(90, 36, 5)]);
}

/// (Case 45, @chunks-reviewer) As long as this member has to say how somebody ended, and it isn't known yet, nothing settles here, whatever would fit: the end may be put below what settled after
/// its own word, and then nobody can step that again. Once it is known, only what it has of their places is asked for, and that holds nothing up. Red with everything settled that fits.
#[test]
fn nothing_settles_while_an_end_is_open_that_this_member_has_a_say_in() {
    let mut n = node();
    n.agree.table = Some(Table { log: n.log.clone(), fits: Some(Frame(36)), ..Table::default() });
    n.replica.parts = [(18, 1)].into();
    let asked = |late| Asked {
        who: MemberKey([2; 32]),
        begun: Frame(90),
        until: None,
        said: None,
        named: Vec::new(),
        by: None,
        late,
    };
    assert_eq!(n.tick(100).settled, Some(Frame(36)));
    for (f, asks, settles) in [(101, vec![asked(false)], false), (102, vec![asked(true)], true), (103, vec![], true)] {
        n.replica.asked = asks;
        assert_eq!(n.tick(f).settled.is_some(), settles, "{f}");
    }
    // Whoever came after it began has no say in it.
    n.replica.gaps = Ends::default().with_open(Some(Frame(90)));
    assert_eq!(n.tick(104).settled, None);
    n.replica.gaps = Ends::default();
    assert_eq!(n.tick(105).settled, Some(Frame(36)));
}

/// (Case 45, @chunks-reviewer) An end becomes known below what had settled here, and in the same tick it is stepped again from there: the log says up to where it had settled before that. Red with a
/// look after what had settled has gone back.
#[test]
fn an_end_that_is_too_low_shows_though_it_goes_back_in_the_same_tick() {
    use pe_seams::statement::Gap;
    let mut n = node();
    let two = MemberKey([2; 32]);
    n.agree.table = Some(Table { log: n.log.clone(), settled: Some(Frame(180)), ..Table::default() });
    n.replica.parts = [(18, 1)].into();
    assert_eq!(n.tick(200).ends_too_low, []);
    n.replica.gaps = [(two, Gap { begun: Frame(190), last: Frame(90), again: None })].into_iter().collect();
    n.replica.changed = Some(Frame(90));
    let r = n.tick(201);
    assert!(r.settles_anew.is_some(), "it goes back: else it tests nothing");
    assert_eq!(r.ends_too_low, [(two, Frame(90), Frame(180))]);
    assert_eq!(n.tick(202).ends_too_low, []);
}

/// (Case 45, `l45-1116b`) Somebody has left and is let in again, and nobody hears them while they load. The live world has them as in their visit before, since what came late isn't in yet: they aren't
/// passed on as silent, or it would step again from what had settled. Once their visit is in it they are, and so is whoever returned to their old part, or was there from the start. Red with everybody
/// silent passed on.
#[test]
fn whoever_is_in_the_world_only_as_before_they_left_is_not_silent_there() {
    let mut n = node();
    let silent = vec![Silent { who: member(2), acts: Frame(90), fits: Frame(89) }];
    n.agree.table = Some(Table { log: n.log.clone(), silent, ..Table::default() });
    n.replica.parts = [(18, 1)].into();
    let let_in = EntryBuilder::new(&TestKeys::new(1, 1), 0).next(Class::Protocol, Frame(90), Bytes::new());
    let opened = |by_return| Some(pe_seams::Opening { at: pe_seams::gov_place(&let_in), by_return });
    for (f, opened, since, silent) in [
        (100, opened(false), 2, false),
        (101, opened(false), 90, true),
        (102, opened(true), 2, true),
        (103, None, 2, true),
        (104, opened(false), 2, false),
    ] {
        (n.agree.opened, n.replica.since) = (opened, Frame(since));
        n.tick(f);
        assert_eq!(n.log().contains(&"without 2 from 90".to_string()), silent, "{f}");
    }
}
