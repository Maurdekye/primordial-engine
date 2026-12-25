//! (Regions, step 3d; agreement.md 3b) The members' statements about their parts of a world, through the node: who counts at
//! a frame, what is signed and sent, what is taken, and what is passed on. What they settle is [`crate::statements`]'.
//!
//! Off unless [`super::NodeConfig::state_every`] says otherwise, and then beside the frame signatures.

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use pe_log::ChainKey;
use pe_seams::statement::{
    Asked, Ends, Heard, KeptAside, NewestCopy, Parted, Ranges, Silent, Stated, ToldUnlike, Unlike, With,
};
use pe_seams::{EntryRef, EntrySource, FaultKind, Frame, HostTime, Lane, MemberKey, ObjectId, Outgoing, PeerId};

use super::{Fault, Node, NodeConfig, OUT_NS, QUIET_NS};
use crate::codec::{self, Wire, statement_signing_bytes};
use crate::statements::{Statement, Statements, Taken, Wait};

/// How many statements a member may send at once, its own and those it passes on: all of one who is gone among them.
const BURST: u64 = 512;
/// And one more each this many nanoseconds, 50 a second. With seven others who each state three frames a second, and those
/// twice over while something is arriving, it leaves room for one of them to pass on all of another's.
const REFILL_NS: i64 = 20_000_000;
/// The most pairs of statements kept as proof against their signers.
const MAX_PROOFS: usize = 16;

/// What the node keeps for it.
pub(super) struct Stating {
    pub(super) statements: Statements,
    /// What each member may still send, and since when it is counted.
    budget: BTreeMap<MemberKey, (u64, i64)>,
    proofs: Vec<[Statement; 2]>,
    /// Who is no longer a member.
    gone: BTreeMap<MemberKey, Gone>,
    /// Who was, and at which frame: with the number of their newest statement that was here when this member learned of it. The last [`LEAVES`] of each.
    left_with: BTreeMap<(MemberKey, Frame), u64>,
    /// Whose statements go to the others at the next tick, though they are still a member.
    pub(super) pass_on: BTreeSet<MemberKey>,
    /// (Step 4) Whether those who are silent are gone on without.
    without_silent: bool,
    /// Who was, when the frames were last looked at, each with the last frame at which their statement fitted by then.
    silent: BTreeMap<MemberKey, Frame>,
    /// Whose end, the frame at which it began, and who was sent what they lack of it, up to which number and when.
    sent: BTreeMap<(MemberKey, Frame, MemberKey), (u64, i64)>,
}

struct Gone {
    /// The frame of the action that took them out.
    at: Frame,
    /// When this member learned of it, and whether it has passed on what it holds of theirs.
    since_ns: i64,
    passed: bool,
}

/// How long it takes at most, as a rule, until all have passed on what they hold of somebody who is gone. Whoever answers
/// sooner has to answer again.
const PASSED_ON_NS: i64 = 500_000_000;

/// How long the statement that somebody named as the last one of their part may take, in seconds.
const NAMED_WITHIN_S: f64 = 3.0;

/// How many leaves of one member are remembered.
const LEAVES: usize = 8;

/// How soon whoever still names an older one is sent it again.
const SENT_AGAIN_NS: i64 = 5_000_000_000;

impl Stating {
    pub(super) fn new(cfg: &NodeConfig, me: MemberKey) -> Option<Stating> {
        (cfg.state_every > 0).then(|| Stating {
            statements: Statements::new(me, pe_seams::sig_interval(cfg.state_every, cfg.cut_every(60))),
            budget: BTreeMap::new(),
            proofs: Vec::new(),
            gone: BTreeMap::new(),
            left_with: BTreeMap::new(),
            pass_on: BTreeSet::new(),
            without_silent: false,
            silent: BTreeMap::new(),
            sent: BTreeMap::new(),
        })
    }

    pub(super) fn set_boot(&mut self, boot: u32) {
        self.statements.set_boot(boot);
    }

    /// `every`: the interval at the world's rate.
    pub(super) fn tick(&mut self, every: u64, present: Frame) {
        self.statements.set_every(every);
        self.statements.prune(present);
    }

    /// `who` is a member again.
    pub(super) fn is_back(&mut self, who: &MemberKey) {
        self.gone.remove(who);
    }

    /// `who` is no member any more, by an action at `at`.
    pub(super) fn is_gone(&mut self, who: MemberKey, at: Frame, since_ns: i64) {
        self.gone.insert(who, Gone { at, since_ns, passed: false });
        self.part_ends(who, at);
    }

    /// A part of `who`'s ends at `at`: they are gone, or back from a new game by a `Return`, before which nobody saw them go. What they have stated so far is of that part.
    pub(super) fn part_ends(&mut self, who: MemberKey, at: Frame) {
        // The first time counts, or a leave that is looked at again once they are back would take the new game for the old one.
        let newest = self.statements.newest(&who);
        self.left_with.entry((who, at)).or_insert(newest);
        let all = || (who, Frame(0))..=(who, Frame(u64::MAX));
        while self.left_with.range(all()).count() > LEAVES {
            let first = self.left_with.range(all()).next().map(|(k, _)| *k);
            first.iter().for_each(|k| _ = self.left_with.remove(k));
        }
    }

    /// The highest number that a statement of `who`'s can have that belongs to the part of theirs that ended as they were gone at `begun`.
    fn last_before(&self, who: &MemberKey, begun: Frame) -> u64 {
        self.statements.last_before(who, begun, self.left_with.get(&(*who, begun)).copied())
    }

    /// [`Node::counts_at`].
    fn counts_at(&self, fold: &pe_seams::Membership, frame: Frame) -> Vec<MemberKey> {
        counts_at(&self.gone, self.statements.ends(), fold, frame)
    }

    /// Whether `sender` may send one more now, counting it if so. Before the signature is checked, so a flood costs nothing.
    fn may_send(&mut self, sender: MemberKey, now_ns: i64) -> bool {
        let (left, since) = self.budget.entry(sender).or_insert((BURST, now_ns));
        let more = (now_ns.saturating_sub(*since) / REFILL_NS).max(0);
        *left = left.saturating_add(more as u64).min(BURST);
        // The whole steps used, keeping the rest.
        *since = since.saturating_add(more * REFILL_NS);
        let may = *left > 0;
        *left -= u64::from(may);
        may
    }
}

fn counts_at(
    gone: &BTreeMap<MemberKey, Gone>,
    ends: &Ends,
    fold: &pe_seams::Membership,
    frame: Frame,
) -> Vec<MemberKey> {
    let mut all: BTreeSet<MemberKey> = fold.table_at(frame).into_keys().collect();
    // Whoever went on after an earlier gap may be gone again since.
    let open = |who: &MemberKey| ends.of(who).last().is_none_or(|g| g.again.is_some());
    all.extend(gone.iter().filter(|(who, g)| g.at <= frame && open(who)).map(|(who, _)| *who));
    all.into_iter().filter(|m| ends.counts(m, frame)).collect()
}

impl Node {
    /// Whether `frame` is to be stated, in a world where members state their parts.
    pub fn states_at(&self, frame: Frame) -> bool {
        self.stating.as_ref().is_some_and(|s| s.statements.states(frame, self.sig_present()))
    }

    /// What the others state at `frame` that goes into this member's own statement there.
    pub fn heard_at(&self, frame: Frame) -> Heard {
        self.stating.as_ref().map(|s| s.statements.heard(frame)).unwrap_or_default()
    }

    /// The frames this member has to state again, since the others miss or guess something else there now.
    pub fn to_state_again(&self) -> Vec<Frame> {
        self.stating.as_ref().map(|s| s.statements.outdated()).unwrap_or_default()
    }

    /// Signs and sends this member's statement, made with `heard` ([`Self::heard_at`]) in mind. Nothing goes out if it said
    /// just that already. With it, it promises to stamp nothing below that frame, as its announcements do. Whether it has said
    /// that now: not while it waits for its world or may yet stamp something below it.
    ///
    /// Of whom something is still held back it says so ([`With::not_in_yet`]), whatever the replica has counted.
    pub fn state(&mut self, mut stated: Stated, heard: Heard) -> bool {
        let present = self.sig_present();
        if self.awaiting || !self.cfg.members.contains(&self.me) || stated.frame > self.own_next() {
            return false;
        }
        for w in stated.with.iter_mut().filter(|w| self.holding.is_not_in_yet(&w.member, stated.frame)) {
            w.acts = With::not_in_yet(&self.me);
        }
        let Some(s) = &mut self.stating else { return false };
        let Some(mut own) = s.statements.own(stated, heard, present) else { return true };
        own.sig = self.signer.sign(&statement_signing_bytes(self.cfg.line, &own));
        s.statements.signed(&own);
        self.send_all(Lane::Protocol, &Wire::Statement(own), &[]);
        true
    }

    /// This member's world is another from `from` on: what it stated there isn't what it holds any more, until it states it
    /// again.
    pub fn withdraw_from(&mut self, from: Frame) {
        if let Some(s) = &mut self.stating {
            s.statements.withdraw(from);
        }
    }

    /// Somebody came back whose actions change what was settled from `from` on. What was kept without effect since it had settled goes in.
    pub fn reopen_from(&mut self, from: Frame) {
        if let Some(s) = &mut self.stating {
            self.had_settled = self.had_settled.max(s.statements.settled());
            s.statements.reopen(from);
            self.fill_again();
        }
    }

    /// Everybody who counts at `frame`: its members there, silent or not, but for those whose time ended before it; and
    /// whoever is no member any more and has no end yet (@chunks-reviewer). Without them, a frame after they left would settle
    /// all before it though nobody compared what they said last.
    fn counts_at(&self, frame: Frame) -> Vec<MemberKey> {
        match &self.stating {
            Some(s) => s.counts_at(&self.fold, frame),
            None => self.fold.table_at(frame).into_keys().collect(),
        }
    }

    /// Whether nothing that `who` did at `frame` changes any more what has settled there. Not if the others go on without somebody silent and it is from the last frame on at which
    /// their statement fitted (an action of that frame is in no state they stated): how far their part goes isn't known yet. How long they haven't been heard says nothing: after a tick
    /// of some seconds that is everybody (@chunks-reviewer).
    ///
    /// Once the end of their part is known, it is so after that too (@engine-architect, case 27): all who are left have stated the same without them, with whatever got to them in time.
    /// Never what this member's own earlier game did: that is taken in whenever it comes.
    pub(super) fn has_settled_for_good(&self, who: &MemberKey, frame: Frame) -> bool {
        let Some(s) = self.stating.as_ref().filter(|_| *who != self.me) else { return false };
        !s.statements.ends().counts(who, frame) || s.silent.get(who).is_none_or(|fits| frame < *fits)
    }

    /// Whether that is from after the end of `who`'s part of the world, and from before they had one again.
    pub(super) fn is_past_the_end(&self, who: &MemberKey, frame: Frame) -> bool {
        self.stating.as_ref().is_some_and(|s| !s.statements.ends().counts(who, frame))
    }

    #[cfg(test)]
    pub(crate) fn others_go_on_without(&mut self, who: MemberKey, fits: Frame) {
        self.stating.as_mut().expect("it states").silent.insert(who, fits);
    }

    /// Looks at what changed since the last call: the newest frame settled now, if that is a later one.
    pub fn settle_parts(&mut self, ranges: &dyn Ranges) -> Option<Frame> {
        if self.awaiting {
            return None;
        }
        self.let_the_old_in();
        self.count_those_who_fit();
        let silent = self.silent_now();
        let complete = self.complete_without(&silent)?;
        // Before anything settles without them.
        let fits: BTreeMap<MemberKey, Frame> = self.silent(ranges).into_iter().map(|s| (s.who, s.fits)).collect();
        let Stating { statements, gone, silent: before, .. } = self.stating.as_mut()?;
        if *before != fits {
            *before = fits;
            statements.look_again();
        }
        let (gone, ends) = (&*gone, statements.ends().clone());
        let complete = ends.open_from().map_or(complete, |f| complete.min(Frame(f.0.saturating_sub(1))));
        statements.settle(complete, |f| counts_at(gone, &ends, &self.fold, f), &silent, ranges)
    }

    /// [`Statements::not_known`].
    pub fn not_known(&self) -> Vec<(Frame, ObjectId, Vec<MemberKey>)> {
        let silent = self.silent_now();
        let Some((s, complete)) = self.stating.as_ref().zip(self.complete_without(&silent)) else { return Vec::new() };
        let ends = s.statements.ends();
        let complete = ends.open_from().map_or(complete, |f| complete.min(Frame(f.0.saturating_sub(1))));
        s.statements.not_known(complete, |f| counts_at(&s.gone, ends, &self.fold, f), &silent)
    }

    /// [`Statements::is_ours_to_say`].
    pub fn is_ours_to_say(&self, round: u64) -> Vec<(Frame, ObjectId, Frame)> {
        let silent = self.silent_now();
        let Some((s, complete)) = self.stating.as_ref().zip(self.complete_without(&silent)) else { return Vec::new() };
        let ends = s.statements.ends();
        let complete = ends.open_from().map_or(complete, |f| complete.min(Frame(f.0.saturating_sub(1))));
        s.statements.is_ours_to_say(round, complete, |f| counts_at(&s.gone, ends, &self.fold, f), &silent)
    }

    /// [`Statements::newest_copies`].
    pub fn newest_copies(&self, round: u64) -> Vec<NewestCopy> {
        let silent = self.silent_now();
        let Some((s, complete)) = self.stating.as_ref().zip(self.complete_without(&silent)) else { return Vec::new() };
        let ends = s.statements.ends();
        let complete = ends.open_from().map_or(complete, |f| complete.min(Frame(f.0.saturating_sub(1))));
        s.statements.newest_copies(round, complete, |f| counts_at(&s.gone, ends, &self.fold, f), &silent)
    }

    /// [`Statements::untold`].
    pub fn untold(&self, before: Frame) -> Vec<MemberKey> {
        self.stating.as_ref().map(|s| s.statements.untold(before)).unwrap_or_default()
    }

    /// [`Statements::told_right_to`].
    pub(super) fn told_right_to(&self, who: &MemberKey) -> Option<Frame> {
        self.stating.as_ref()?.statements.told_right_to(who)
    }

    /// (Step 4) The members nothing has come from for a while, neither from themselves nor passed on by another, and those who
    /// are heard again but whose world hasn't been put together with this one's yet ([`super::holding`]). None unless they
    /// are gone on without.
    fn silent_now(&self) -> BTreeSet<MemberKey> {
        if !self.goes_on_without() {
            return BTreeSet::new();
        }
        let silent = |m: &MemberKey| *m != self.me && (self.is_away(m) || self.holding.is_apart(m));
        self.cfg.members.iter().copied().filter(silent).collect()
    }

    pub(super) fn goes_on_without(&self) -> bool {
        self.stating.as_ref().is_some_and(|s| s.without_silent)
    }

    /// Up to which frame all that this side did is here and in effect.
    pub(super) fn own_side_complete(&self) -> Option<Frame> {
        self.complete_without(&self.silent_now())
    }

    /// Whose statements are looked at further back than others' ([`Statements::look_for`]).
    pub(super) fn look_for_fits_of(&mut self, who: BTreeSet<MemberKey>) {
        if let Some(s) = &mut self.stating {
            s.statements.look_for(who);
        }
    }

    /// Whether a statement of `who`'s fits this member's at a frame from `from` on.
    pub(super) fn fits_from(&self, who: &MemberKey, from: Frame) -> bool {
        self.stating.as_ref().is_some_and(|s| s.statements.fits_from(who, from))
    }

    /// Up to where all actions are here, but for those of `silent`.
    fn complete_without(&self, silent: &BTreeSet<MemberKey>) -> Option<Frame> {
        if silent.is_empty() {
            return EntrySource::horizon(self);
        }
        let here = self.cfg.members.iter().filter(|m| !silent.contains(*m));
        let low = here.map(|m| self.member_horizon(m)).min()?;
        Some(self.rejudge_from.map_or(low, |r| low.min(Frame(r.0.saturating_sub(1)))))
    }

    /// Those the others go on without now, each with up to where what they did and computed is known.
    pub fn silent(&self, ranges: &dyn Ranges) -> Vec<Silent> {
        let Some(s) = &self.stating else { return Vec::new() };
        let all = self.silent_now();
        let others: Vec<MemberKey> = all.iter().copied().collect();
        let fits = |who: &MemberKey| {
            let parted = s.statements.parted(who, None, &others, &BTreeSet::new(), s.statements.ends(), ranges);
            // While this member's world is being worked out again it knows of no later frame than what is settled.
            parted.map_or(s.statements.settled().unwrap_or(Frame(0)), |p| p.fits)
        };
        // As it was when they fell silent: what settles since then does without them, and says nothing of theirs.
        let one = |who: &MemberKey| Silent {
            who: *who,
            acts: self.member_horizon(who),
            fits: s.silent.get(who).copied().unwrap_or_else(|| fits(who)),
        };
        all.iter().map(one).collect()
    }

    /// The newest frame at which all parts of the world are known to fit.
    pub fn parts_settled(&self) -> Option<Frame> {
        self.stating.as_ref()?.statements.settled()
    }

    #[cfg(test)]
    pub(crate) fn has_settled(&mut self, upto: Frame) {
        self.stating.as_mut().expect("it states").statements.has_settled(upto);
    }

    /// What `frame` waits for, for the player's display and a field run's log.
    pub fn parts_wait_for(&self, frame: Frame, ranges: &dyn Ranges) -> Vec<Wait> {
        let Some(s) = &self.stating else { return Vec::new() };
        let silent = self.silent_now();
        let complete = self.complete_without(&silent).unwrap_or(Frame(0));
        s.statements.waits(frame, complete, &self.counts_at(frame), &silent, ranges)
    }

    /// The pairs of members who differ though nothing else is left between them: one of the two computes wrongly ([`Statements::apart`]).
    pub fn parts_apart(&self, upto: Frame) -> Vec<(MemberKey, MemberKey)> {
        let Some(s) = &self.stating else { return Vec::new() };
        let mut heard = self.counts_at(upto);
        let silent = self.silent_now();
        heard.retain(|m| !silent.contains(m));
        let mut out = s.statements.apart(upto, &heard);
        // Whoever was apart and has all in that this side did, and nothing of theirs waits here: only their places keep them from
        // being one with this side again, so those have to be put right.
        let differ = self.joined().filter(|m| s.statements.differ_at_last(&self.me, m, upto));
        out.extend(differ.map(|m| (m.min(self.me), m.max(self.me))));
        out
    }

    /// [`pe_seams::statement::Stating::put_together`].
    pub fn put_together(&self, upto: Frame) -> Vec<MemberKey> {
        let Some(s) = &self.stating else { return Vec::new() };
        let same = |m: &MemberKey, from: Frame| s.statements.count_the_same(&self.me, m, from, upto);
        self.joined_since().filter(|(m, from)| same(m, *from)).map(|(m, _)| m).collect()
    }

    /// Whom settling waits for, each with a word for what, at frames below `before`. Empty if it waits for nobody.
    pub fn held_up_by(&self, before: Frame, ranges: &dyn Ranges) -> Vec<(MemberKey, &'static str)> {
        let Some(s) = &self.stating else { return Vec::new() };
        let silent = self.silent_now();
        let complete = self.complete_without(&silent).unwrap_or(Frame(0));
        let Some((f, waits)) = s.statements.held_up(before, complete, |f| self.counts_at(f), &silent, ranges) else {
            return Vec::new();
        };
        let late = self.cfg.members.iter().filter(|m| !silent.contains(*m) && self.member_horizon(m) < f);
        let late: Vec<MemberKey> = late.copied().collect();
        let mut out = BTreeSet::new();
        for w in &waits {
            let (who, what) = w.about();
            out.extend(who.iter().chain(late.iter().filter(|_| *w == Wait::Actions)).map(|m| (*m, what)));
        }
        out.into_iter().collect()
    }

    /// Up to where everything `who` did and computed is known, as far as anybody here can know it: of somebody silent, where what
    /// they may have changed begins; of anybody else, where their actions end.
    pub fn known_until(&self, who: &MemberKey, ranges: &dyn Ranges) -> Frame {
        let silent = self.silent(ranges).into_iter().find(|s| s.who == *who);
        silent.map_or_else(|| self.member_horizon(who), |s| s.from())
    }

    /// Sends the others what this member has of `gone`'s statements, so all of them judge by the same.
    pub fn pass_on_statements_of(&mut self, gone: MemberKey) {
        let Some(s) = &self.stating else { return };
        let all: Vec<Statement> = s.statements.of(&gone).collect();
        for one in all {
            self.send_all(Lane::Protocol, &Wire::Statement(one), &[gone]);
        }
    }

    /// ([`pe_seams::Stating::send_what_lacks`])
    pub(super) fn send_what_they_lack(&mut self, asked: &[Asked]) {
        let (me, now, Some(s)) = (self.me, self.now.0, &mut self.stating) else { return };
        s.sent.retain(|(who, begun, _), _| asked.iter().any(|a| (a.who, a.begun) == (*who, *begun)));
        let mut out = Vec::new();
        for (a, n) in asked.iter().filter_map(|a| Some((a, a.until?))) {
            let last = s.statements.newest(&a.who).min(n);
            for &(to, named) in a.named.iter().filter(|(m, named)| *m != me && *named < last) {
                let (sent, at) = s.sent.entry((a.who, a.begun, to)).or_insert((named, now));
                if now.saturating_sub(*at) >= SENT_AGAIN_NS {
                    *sent = named;
                }
                if *sent < last {
                    let lacks = s.statements.of(&a.who).filter(|x| (*sent + 1..=last).contains(&x.number));
                    out.extend(lacks.map(|x| (to, x)));
                    (*sent, *at) = (last, now);
                }
            }
        }
        for (to, x) in out {
            let bytes = Bytes::from(codec::encode(&Wire::Statement(x)));
            self.out.push(Outgoing { to, lane: Lane::Protocol, bytes });
        }
    }

    /// Whoever is no longer a member is gone for good: what is held of their statements goes to the others, once. So does what is held of somebody who came back by a `Return`.
    /// Every tick.
    pub(super) fn pass_on_the_gone(&mut self) {
        for who in self.stating.as_mut().map(|s| std::mem::take(&mut s.pass_on)).unwrap_or_default() {
            self.pass_on_statements_of(who);
        }
        let Some(s) = &self.stating else { return };
        let due: Vec<MemberKey> = s.gone.iter().filter(|(_, g)| !g.passed).map(|(who, _)| *who).collect();
        for who in due {
            if let Some(g) = self.stating.as_mut().and_then(|s| s.gone.get_mut(&who)) {
                g.passed = true;
            }
            self.pass_on_statements_of(who);
        }
    }

    /// What this member has to say of the ends it is `asked` about, in an entry each: once the others had the time to pass on what
    /// they have, and again if a later statement or action of theirs turns up, or somebody more is silent whom it waits for.
    pub fn gone_to_say(&self, asked: &[Asked], ranges: &dyn Ranges) -> Vec<(MemberKey, Frame, Parted)> {
        let Some(s) = &self.stating else { return Vec::new() };
        if !self.cfg.members.contains(&self.me) {
            return Vec::new();
        }
        let others: Vec<MemberKey> = s.gone.keys().copied().collect();
        let silent = self.silent_now();
        let more = |a: &Asked| a.said.as_ref().is_none_or(|b| !silent.is_subset(&b.silent));
        let due = |a: &&Asked| match a.until {
            // Somebody who is still here: once their last one that counts is. If it doesn't come, by the newest one that is here, and
            // anew with every newer one: they may have named one that never was. Once the end is known nobody is asked about it.
            Some(n) => {
                let newest = s.statements.newest(&a.who);
                let late = self.present.is_some_and(|p| p.0 >= a.begun.0 + self.frames(NAMED_WITHIN_S));
                let newer = a.said.as_ref().is_some_and(|b| b.last < newest.min(n));
                (newest >= n || late) && (more(a) || newer)
            }
            None => {
                let waited = |g: &Gone| self.now.0.saturating_sub(g.since_ns) >= PASSED_ON_NS;
                let last = s.last_before(&a.who, a.begun);
                let newest = (s.statements.newest_up_to(&a.who, last), self.last_act(&a.who, a.begun));
                s.gone.get(&a.who).is_none_or(waited)
                    && (more(a) || a.said.as_ref().is_some_and(|b| (b.last, b.act) != newest))
            }
        };
        let say = |a: &Asked| Some((a.who, a.begun, self.parted_from(&a.who, a.begun, a.until, &others, ranges)?));
        asked.iter().filter(due).filter_map(say).collect()
    }

    /// The newest action of `who`'s, stamped up to `begun`, at which they were gone, that this member holds with all before it in its chain, and that has an effect here: what is
    /// held back goes in for all or for nobody ([`super::holding`]). What they do in a new game since is none of it: they say where they are several times a second until their end
    /// is known, and no two of the others would ever name the same.
    fn last_act(&self, who: &MemberKey, begun: Frame) -> (Frame, u64, EntryRef) {
        if let Some(last) = self.last_of_apart(who, begun) {
            return last.unwrap_or_default();
        }
        let ends = self.pred_head.iter().filter(|(key, _)| key.author == *who);
        // Of a chain whose end was passed over, the last one here.
        let last = |(key, (seq, id)): (&ChainKey, &(u64, EntryRef))| {
            let (mut seq, mut id) = (*seq, *id);
            loop {
                if let Some(s) = self.gaps.ending(key, seq, &id) {
                    (seq, id) = (s.from - 1, s.prev);
                    continue;
                }
                let e = &self.log.get(key, &id)?.entry;
                if e.stamp <= begun {
                    return Some((e.stamp, seq, id));
                }
                (seq, id) = (seq.checked_sub(1)?, e.prev?);
            }
        };
        ends.filter_map(last).max().unwrap_or_default()
    }

    /// What this member says of `gone`, who was taken out at `begun`, once it holds everything of theirs from before that that anybody has, or up to statement `until` if they
    /// named their last one themselves. `others` are gone too. `None` while its own world is being worked out again.
    pub fn parted_from(
        &self,
        gone: &MemberKey,
        begun: Frame,
        until: Option<u64>,
        others: &[MemberKey],
        ranges: &dyn Ranges,
    ) -> Option<Parted> {
        let s = self.stating.as_ref()?;
        let act = if until.is_none() { self.last_act(gone, begun) } else { Default::default() };
        let until = until.unwrap_or_else(|| s.last_before(gone, begun));
        let silent = self.silent_now();
        let parted = s.statements.parted(gone, Some(until), others, &silent, s.statements.ends(), ranges)?;
        // This world was put together with others', with them in it. They had part in it, also if they stated nothing since or nothing has fitted: it begins there, and an end from before that nobody could
        // step any more, so all would lose their part. It is the first frame stated after that, and nobody names one that is still to come.
        let first = self.holding.put_together_at(gone).map_or(Frame(0), |at| s.statements.first_after(at));
        if self.present.is_some_and(|p| p <= first) {
            return None;
        }
        Some(Parted { act, silent, fits: parted.fits.max(first), ..parted })
    }

    /// Where those who are gone don't count, as the world has it from everybody's actions ([`Ends::of_all`]).
    pub fn set_ends(&mut self, ends: Ends) {
        if let Some(s) = &mut self.stating {
            s.statements.set_ends(ends);
        }
    }

    /// Pairs of statements by which somebody told different players different things, each signed by them.
    pub fn stated_twice(&self) -> &[[Statement; 2]] {
        self.stating.as_ref().map_or(&[], |s| &s.proofs)
    }

    /// Another member's statement, from itself or passed on: only of somebody who counts at its frame, within the sender's
    /// budget, and signed. Whoever sent a bad signature is at fault for it.
    pub(super) fn take_statement(&mut self, from: PeerId, s: Statement, at: HostTime) -> Result<(), Fault> {
        let present = self.sig_present();
        let frame = s.stated.frame;
        if s.signer == self.me || self.relaying.is_some() || !self.signs_at(&s.signer, frame) {
            return Ok(());
        }
        let Some(stating) = &mut self.stating else {
            return Err(self.fault(from, None, FaultKind::Protocol, "a statement where none are made".into()));
        };
        if !stating.may_send(from, at.0) {
            return Ok(());
        }
        let keeps = stating.statements.keeps(frame, present) || stating.statements.looks_at(&s.signer, frame);
        if !keeps && s.number <= stating.statements.newest(&s.signer) {
            return Ok(());
        }
        if !self.verifier.verify(&s.signer, &statement_signing_bytes(self.cfg.line, &s), &s.sig) {
            return Err(self.fault(from, None, FaultKind::BadSignature, "a statement".into()));
        }
        // Of one that isn't kept it is still known that it is there, so that all can say they have the same of somebody.
        if !keeps {
            stating.statements.note(s.signer, s.number);
            return Ok(());
        }
        match stating.statements.take(&s, present) {
            // Whoever is gone may have reached nobody else with it.
            Taken::Kept if s.signer == from && stating.gone.contains_key(&from) => {
                self.send_all(Lane::Protocol, &Wire::Statement(s), &[from]);
            }
            Taken::Kept => {
                // On to those who hear its signer only through this member, as its entries and announcements go.
                let to = self.relay_subs.get(&s.signer).filter(|_| s.signer == from);
                let to: Vec<MemberKey> = to.into_iter().flatten().copied().filter(|c| *c != from).collect();
                if !to.is_empty() {
                    let bytes = Bytes::from(codec::encode(&Wire::Statement(s)));
                    let one = |to| Outgoing { to, lane: Lane::Protocol, bytes: bytes.clone() };
                    self.out.extend(to.into_iter().map(one));
                }
            }
            Taken::Twice(both) => {
                let known = stating.proofs.iter().any(|p| p[0].signer == s.signer);
                if !known && stating.proofs.len() < MAX_PROOFS {
                    stating.proofs.push(*both.clone());
                    // Each of the others may have only one of the two.
                    for one in *both {
                        self.send_all(Lane::Protocol, &Wire::Statement(one), &[s.signer, from]);
                    }
                }
            }
            Taken::Old | Taken::OutOfWindow | Taken::TooMuch => {}
        }
        Ok(())
    }
}

/// For the driver, through [`pe_seams::Agreement::stating`].
impl pe_seams::Stating for Node {
    fn me(&self) -> MemberKey {
        self.me
    }

    fn every(&self) -> u64 {
        self.stating.as_ref().map_or(1, |s| s.statements.every())
    }

    fn sends_parts(&self) -> bool {
        self.cfg.parts_only
    }

    fn states_at(&self, frame: Frame) -> bool {
        Node::states_at(self, frame)
    }

    fn counts_at(&self, frame: Frame) -> Vec<MemberKey> {
        Node::counts_at(self, frame)
    }

    fn heard_at(&self, frame: Frame) -> Heard {
        Node::heard_at(self, frame)
    }

    fn to_state_again(&self) -> Vec<Frame> {
        Node::to_state_again(self)
    }

    fn state(&mut self, stated: Stated, heard: Heard) -> bool {
        Node::state(self, stated, heard)
    }

    fn withdraw_from(&mut self, from: Frame) {
        Node::withdraw_from(self, from);
    }

    fn settle_parts(&mut self, ranges: &dyn Ranges) -> Option<Frame> {
        Node::settle_parts(self, ranges)
    }

    fn not_known(&self) -> Vec<(Frame, ObjectId, Vec<MemberKey>)> {
        Node::not_known(self)
    }

    fn is_ours_to_say(&self, round: u64) -> Vec<(Frame, ObjectId, Frame)> {
        Node::is_ours_to_say(self, round)
    }

    fn newest_copies(&self, round: u64) -> Vec<NewestCopy> {
        Node::newest_copies(self, round)
    }

    fn settled(&self) -> Option<Frame> {
        self.parts_settled()
    }

    fn reopen_from(&mut self, from: Frame) {
        Node::reopen_from(self, from);
    }

    fn complete(&self) -> Option<Frame> {
        self.own_side_complete()
    }

    fn silent(&self, ranges: &dyn Ranges) -> Vec<Silent> {
        Node::silent(self, ranges)
    }

    fn quiet(&self) -> Vec<MemberKey> {
        let unheard = self.cfg.members.iter().filter(|m| self.unheard_ns(m) > QUIET_NS);
        // Whoever left, or was removed, says nothing more: what they left is looked for at once.
        let out =
            self.folded_out.iter().filter(|(_, (_, at))| self.now.0.saturating_sub(at.0) < OUT_NS).map(|(m, _)| m);
        unheard.chain(out).copied().filter(|m| *m != self.me).collect()
    }

    fn take_said_anew(&mut self) -> Vec<(Frame, String)> {
        self.stating.as_mut().map(|s| s.statements.take_said_anew()).unwrap_or_default()
    }

    fn take_kept_aside(&mut self) -> Vec<KeptAside> {
        std::mem::take(&mut self.kept_aside).into_values().collect()
    }

    fn held_up_by(&self, before: Frame, ranges: &dyn Ranges) -> Vec<(MemberKey, &'static str)> {
        Node::held_up_by(self, before, ranges)
    }

    fn known_until(&self, who: &MemberKey, ranges: &dyn Ranges) -> Frame {
        Node::known_until(self, who, ranges)
    }

    fn go_on_without(&mut self, on: bool) {
        if let Some(s) = &mut self.stating {
            s.without_silent = on;
        }
    }

    fn unlike(&self, before: Frame) -> Vec<Unlike> {
        self.stating.as_ref().map(|s| s.statements.unlike(before)).unwrap_or_default()
    }

    fn named_since(&self) -> Vec<(MemberKey, Frame)> {
        self.stating.as_ref().map(|s| s.statements.named_since()).unwrap_or_default()
    }

    fn told_unlike(&self, back: u64) -> Vec<ToldUnlike> {
        self.stating.as_ref().map(|s| s.statements.told_unlike(back)).unwrap_or_default()
    }

    fn settled_by(&self) -> Vec<(MemberKey, Frame)> {
        self.stating.as_ref().map(|s| s.statements.settled_by()).unwrap_or_default()
    }

    fn newest_of(&self, who: &MemberKey) -> Option<Frame> {
        self.stating.as_ref()?.statements.newest_frame(who)
    }

    fn not_kept(&self) -> Vec<(MemberKey, u64)> {
        let went = self.stating.iter().flat_map(|s| s.statements.went());
        went.map(|(m, n)| (*m, *n)).collect()
    }

    fn last_number(&self) -> u64 {
        self.stating.as_ref().map_or(0, |s| s.statements.newest(&self.me))
    }

    fn set_ends(&mut self, ends: Ends) {
        Node::set_ends(self, ends);
    }

    fn send_what_lacks(&mut self, asked: &[Asked]) {
        self.send_what_they_lack(asked);
    }

    fn gone_to_say(&self, asked: &[Asked], ranges: &dyn Ranges) -> Vec<(MemberKey, Frame, Parted)> {
        Node::gone_to_say(self, asked, ranges)
    }

    fn apart(&self, upto: Frame) -> Vec<(MemberKey, MemberKey)> {
        self.parts_apart(upto)
    }

    fn put_together(&self, upto: Frame) -> Vec<MemberKey> {
        Node::put_together(self, upto)
    }
}
