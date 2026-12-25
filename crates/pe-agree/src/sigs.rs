//! Frame signatures (M2 F1; @fable-reviewer's design note "frame signatures replace the vote", draft 4c, sections 2
//! and 4; S3 v1.26, [`pe_seams::frames`]).
//!
//! Every [`Sigs::every`]th frame each member signs its own state's root there, with the state's set digest, and sends
//! the signature to every other member. This module keeps the signatures it holds and compares them pair by pair.
//! It runs beside the vote in F1 and changes no behaviour. It knows nothing of the vote (core.rs, cuts.rs, epoch.rs),
//! so F6 can remove those without touching it.
//!
//! - **Kept** per signer and frame, per digest: the root under the highest revision seen. At most [`MAX_DIGESTS`]
//!   digests per signer and frame (the lowest revision goes first), only for frames on the signature grid, from
//!   [`WINDOW_SIGS`] signature frames behind this member's present to [`AHEAD_SIGS`] ahead (@fable-reviewer's A2).
//!   A sender's signatures are charged to its own budget ([`SIG_BURST`], one more each [`SIG_REFILL_NS`]); past it
//!   they are ignored. Signatures are not actions, so ignoring one drops nothing a player did.
//! - **Revisions.** A higher revision replaces the root for its frame and digest (a corrected signature, note 4.3).
//!   Two roots under one revision are [`SigEvent::Misbehaviour`]: shown, the first kept, nothing else changed. A
//!   member's revisions are `boot << 32 | n`, `boot` a counter its driver keeps durable and raises at each start
//!   ([`crate::Node::set_sig_boot`]), so a restart never reuses one (note 2.3, engine-architect's L5).
//! - **Pairs** (note 4.1). At each frame both members of a pair signed, a digest they share decides: equal roots under
//!   every shared digest put the pair in step there, a differing one desyncs it. A pair's state follows the newest
//!   frame it compared; a match below that is a [`SigEvent::Late`] and leaves it alone, and a desync clears only on a
//!   later frame in step (@fable-reviewer's A3). Frames with no shared digest for [`CATCHING_UP_PERIODS`] signature
//!   periods make a pair that isn't desynced "catching up". Every pair is kept, a third party's too.
//! - **Members** (F1): the members of this member's current epoch sign; F4 makes it "a member at frame k".

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::{CATCHING_UP_PERIODS, Frame, Hash, MemberKey, PairState, PairView, SigEvent, SigPoint, Signature};

/// Signature frames kept behind this member's present (@fable-reviewer's A2: 300, about 10 minutes at N = 120 and
/// 60 Hz, counted in frames so it means the same at any speed).
pub const WINDOW_SIGS: u64 = 300;
/// Signature frames accepted ahead of this member's present: another member may be a few seconds ahead.
pub const AHEAD_SIGS: u64 = 10;
/// The most digests kept per signer and frame.
pub const MAX_DIGESTS: usize = 8;
/// A sender's signature budget: this many at once.
pub const SIG_BURST: u64 = 32;
/// A sender's signature budget: one more each this many nanoseconds (4 a second: an honest member signs a frame
/// about every 2 s, plus a re-run's and the settled re-signs).
pub const SIG_REFILL_NS: i64 = 250_000_000;
/// The most on-demand signatures remembered for reuse ([`Sigs::on_demand`]).
pub const MAX_ON_DEMAND: usize = 64;
/// The most events held for [`Sigs::take_events`]; past it the newest are dropped and counted
/// ([`Sigs::events_dropped`]), so a member raising events faster than the driver drains them can't grow memory.
pub const MAX_EVENTS: usize = 1024;

/// A frame signature on the wire (`Wire::FrameSig`): its signer's root and set digest at `frame`, under `revision`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameSig {
    pub signer: MemberKey,
    pub frame: Frame,
    pub digest: Hash,
    pub root: Hash,
    pub revision: u64,
    pub sig: Signature,
}

impl FrameSig {
    pub fn point(&self) -> SigPoint {
        SigPoint { frame: self.frame, digest: self.digest, root: self.root }
    }
}

/// The most bytes an offered frame signature may take ([`offered`]): an encoded one is under 200.
pub const MAX_OFFERED_BYTES: usize = 512;

/// (M2 F5 C and D, agreed with @diverge-eng) A frame signature on its own, as a donor offers it with a state image
/// signed on demand ([`crate::Node::sign_on_demand`]). pe-diverge carries these bytes without reading them, since it
/// knows nothing of pe-agree; the joiner checks them with [`offered`].
pub fn encode_offered(f: &FrameSig) -> Vec<u8> {
    crate::codec::encode(&crate::codec::Wire::FrameSig(f.clone()))
}

/// Why an offered frame signature isn't taken ([`offered`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferRefused {
    /// Not a frame signature, too long, or malformed.
    Malformed,
    /// Signed by someone other than the member that offered the image.
    NotTheDonors,
    /// For another frame or root than the image offered.
    NotThisImage,
    /// Its set digest isn't the digest of the chain heads sent with the image (or they name a chain twice).
    NotTheseHeads,
    /// Its signature doesn't check against the signer's key for this line.
    BadSignature,
}

/// (M2 F5 C and D) The frame signature a donor offered with its state image at `frame` with root `root` and the chain
/// heads `heads`: decoded, and taken only if `donor` signed exactly that frame and root for this line, and its set
/// digest is that of `heads` (@fable-reviewer's check: otherwise the heads, the joiner's digest base, would be
/// unchecked, and a wrong set would leave it catching up for ever, never shown as desynced).
pub fn offered(
    line: pe_seams::LineId,
    bytes: &[u8],
    donor: MemberKey,
    frame: Frame,
    root: Hash,
    heads: &[pe_seams::ChainHead],
    verifier: &dyn pe_seams::Verifier,
) -> Result<FrameSig, OfferRefused> {
    if bytes.len() > MAX_OFFERED_BYTES {
        return Err(OfferRefused::Malformed);
    }
    let Ok(crate::codec::Wire::FrameSig(f)) = crate::codec::decode(bytes) else {
        return Err(OfferRefused::Malformed);
    };
    if f.signer != donor {
        return Err(OfferRefused::NotTheDonors);
    }
    if f.frame != frame || f.root != root {
        return Err(OfferRefused::NotThisImage);
    }
    // One head per chain, checked before `set_digest`, which assumes it: the heads come from the donor.
    let chains: std::collections::BTreeSet<_> = heads.iter().map(|c| c.chain).collect();
    if chains.len() != heads.len() {
        return Err(OfferRefused::NotTheseHeads);
    }
    if f.digest != pe_seams::frames::set_digest(heads.iter().map(|c| (c.chain, c.seq, c.entry))) {
        return Err(OfferRefused::NotTheseHeads);
    }
    if !verifier.verify(&f.signer, &crate::codec::frame_sig_signing_bytes(line, &f), &f.sig) {
        return Err(OfferRefused::BadSignature);
    }
    Ok(f)
}

#[derive(Clone, Copy, Debug)]
struct Held {
    root: Hash,
    revision: u64,
}

#[derive(Clone, Copy, Debug)]
struct Pair {
    state: PairState,
    /// The newest frame compared (a shared digest), or past the present a give-up came at ([`Sigs::mark_given_up`]).
    newest: Option<Frame>,
    /// The newest frame both signed with one set digest. A give-up doesn't move it.
    alike: Option<Frame>,
    /// The first frame both signed.
    first: Frame,
    last_in_step: Option<Frame>,
}

/// What [`Sigs::take`] did with a signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// Kept (a new digest or a higher revision), and compared.
    Kept,
    /// Already held, or a lower revision: nothing changed.
    Same,
    /// Two roots under one revision: [`SigEvent::Misbehaviour`] raised, the first kept.
    Misbehaviour,
    /// Off the signature grid or outside the window: not kept.
    OutOfWindow,
}

/// The frame signatures this member holds, and the pair states ([module docs](self)).
#[derive(Debug)]
pub struct Sigs {
    every: u64,
    held: BTreeMap<(Frame, MemberKey), BTreeMap<Hash, Held>>,
    pairs: BTreeMap<(MemberKey, MemberKey), Pair>,
    events: Vec<SigEvent>,
    budget: BTreeMap<MemberKey, (u64, i64)>,
    boot: u32,
    signed: u32,
    events_dropped: u64,
    /// Own signatures refused for a frame off the grid (`AgreeStats::sig_own_off_grid`).
    own_off_grid: u64,
    /// On-demand signatures by (frame, digest): the root and revision signed, for reuse.
    on_demand: BTreeMap<(Frame, Hash), (Hash, u64)>,
    /// (M2 F6, [`Sigs::give_up_pairs_of`]) The member that gave up its history for good, the hole's low frame, and
    /// this member's present when it gave up: every pair with it stays desynced from the hole, whatever compares in
    /// step below the present it gave up at, until a re-base ([`Sigs::restart_pairs_of`]) clears it
    /// (@engine-architect's M1 on fe479d130).
    gave_up: Option<(MemberKey, Frame, Frame)>,
}

impl Sigs {
    /// Signatures every `every` frames (at least 1).
    pub fn new(every: u64) -> Sigs {
        Sigs {
            every: every.max(1),
            held: BTreeMap::new(),
            pairs: BTreeMap::new(),
            events: Vec::new(),
            budget: BTreeMap::new(),
            boot: 0,
            signed: 0,
            events_dropped: 0,
            own_off_grid: 0,
            on_demand: BTreeMap::new(),
            gave_up: None,
        }
    }

    /// The signature interval in frames.
    pub fn every(&self) -> u64 {
        self.every
    }

    /// The interval in force (design note 2.1, 4d: `sig_every` rounded to the cut grid at the world's rate), taken
    /// again when the rate changes. Signature frames are absolute multiples of it: a held signature for a frame off the
    /// new grid simply ages out, and one arriving for such a frame after the change is no longer taken.
    pub fn set_every(&mut self, every: u64) {
        self.every = every.max(1);
    }

    /// The durable start counter this member's revisions carry.
    pub fn set_boot(&mut self, boot: u32) {
        self.boot = boot;
    }

    /// Whether `frame` is a signature frame.
    pub fn on_grid(&self, frame: Frame) -> bool {
        frame.0.is_multiple_of(self.every)
    }

    /// Whether `frame` is one this member keeps signatures for, with its present at `present`.
    pub fn in_window(&self, frame: Frame, present: Frame) -> bool {
        let lo = present.0.saturating_sub(WINDOW_SIGS * self.every);
        let hi = present.0.saturating_add(AHEAD_SIGS * self.every);
        self.on_grid(frame) && frame.0 >= lo && frame.0 <= hi
    }

    /// This member (`me`) signs `point`: the revision to sign it under, or `None` when it already holds the same frame,
    /// digest and root of its own, or the frame is off the grid. Kept and compared as any signature.
    pub fn own(&mut self, me: MemberKey, point: SigPoint) -> Option<u64> {
        if !self.on_grid(point.frame) {
            self.own_off_grid += 1;
            return None;
        }
        let same =
            self.held.get(&(point.frame, me)).and_then(|d| d.get(&point.digest)).is_some_and(|h| h.root == point.root);
        if same {
            return None;
        }
        self.signed = self.signed.wrapping_add(1);
        let revision = (u64::from(self.boot) << 32) | u64::from(self.signed);
        self.insert(me, point, revision);
        Some(revision)
    }

    /// What `signer` signed last at each of the last `n` signature frames below `below` held here, newest first.
    pub fn newest_of(&self, signer: MemberKey, below: Frame, n: usize) -> Vec<SigPoint> {
        let signed = self.held.range(..(below, MemberKey([0; 32]))).rev().filter(|((_, by), _)| *by == signer);
        let last = signed.filter_map(|((frame, _), roots)| {
            let (digest, held) = roots.iter().max_by_key(|(_, h)| h.revision)?;
            Some(SigPoint { frame: *frame, digest: *digest, root: held.root })
        });
        last.take(n).collect()
    }

    /// Own signatures refused for a frame off the grid in force (L3: after a rate change, until the replica follows it).
    pub fn own_off_grid(&self) -> u64 {
        self.own_off_grid
    }

    /// (@api-eng's first call, for F5's donor) The revision to sign `point` under for one asker, off the grid or on
    /// it, kept out of the shared signatures and the pairs: `(revision, true)` for a new signature, or the revision of
    /// the one already given for the same frame, digest and root, `(revision, false)`, so a donor serving many joiners
    /// signs each state once. A different root for a frame and digest given before takes a higher revision. At most
    /// [`MAX_ON_DEMAND`] are remembered, the oldest frames forgotten first.
    pub fn on_demand(&mut self, point: SigPoint) -> (u64, bool) {
        let key = (point.frame, point.digest);
        if let Some(&(root, revision)) = self.on_demand.get(&key)
            && root == point.root
        {
            return (revision, false);
        }
        self.signed = self.signed.wrapping_add(1);
        let revision = (u64::from(self.boot) << 32) | u64::from(self.signed);
        self.on_demand.insert(key, (point.root, revision));
        while self.on_demand.len() > MAX_ON_DEMAND {
            self.on_demand.pop_first();
        }
        (revision, true)
    }

    /// Take another member's signature, already charged to its sender's budget ([`Sigs::charge`]) and checked as signed
    /// by `s.signer`, a member, which sent it. `present`: this member's present frame.
    pub fn take(&mut self, s: &FrameSig, present: Frame) -> Taken {
        if !self.in_window(s.frame, present) {
            return Taken::OutOfWindow;
        }
        self.insert(s.signer, s.point(), s.revision)
    }

    /// Whether `sender` may send one more signature now, charging it if so: its budget, refilled by host time. Called
    /// before the signature is checked.
    pub fn charge(&mut self, sender: MemberKey, now_ns: i64) -> bool {
        let (tokens, last) = self.budget.entry(sender).or_insert((SIG_BURST, now_ns));
        let refill = (now_ns.saturating_sub(*last) / SIG_REFILL_NS).max(0);
        if refill > 0 {
            *tokens = (*tokens + refill as u64).min(SIG_BURST);
            // The whole periods used, keeping the remainder (@fable-reviewer's Low).
            *last = last.saturating_add(refill * SIG_REFILL_NS);
        }
        if *tokens == 0 {
            return false;
        }
        *tokens -= 1;
        true
    }

    fn insert(&mut self, signer: MemberKey, p: SigPoint, revision: u64) -> Taken {
        let digests = self.held.entry((p.frame, signer)).or_default();
        match digests.get_mut(&p.digest) {
            Some(h) if revision > h.revision => {
                *h = Held { root: p.root, revision };
            }
            Some(h) if revision == h.revision && h.root != p.root => {
                let roots = [h.root, p.root];
                let e = SigEvent::Misbehaviour { signer, frame: p.frame, digest: p.digest, revision, roots };
                self.event(e);
                return Taken::Misbehaviour;
            }
            Some(_) => return Taken::Same,
            None => {
                if digests.len() >= MAX_DIGESTS {
                    let (&low, lowest) = digests.iter().min_by_key(|(_, h)| h.revision).expect("a full map");
                    if lowest.revision >= revision {
                        return Taken::Same;
                    }
                    digests.remove(&low);
                }
                digests.insert(p.digest, Held { root: p.root, revision });
            }
        }
        self.compare(signer, p.frame);
        Taken::Kept
    }

    /// Compare `signer` at `frame` with every other signer of that frame.
    fn compare(&mut self, signer: MemberKey, frame: Frame) {
        let others: Vec<MemberKey> = self
            .held
            .range((frame, MemberKey([0; 32]))..=(frame, MemberKey([0xff; 32])))
            .map(|((_, k), _)| *k)
            .filter(|k| *k != signer)
            .collect();
        for other in others {
            let (a, b) = if signer < other { (signer, other) } else { (other, signer) };
            self.evaluate(a, b, frame);
        }
    }

    fn evaluate(&mut self, a: MemberKey, b: MemberKey, frame: Frame) {
        let (Some(da), Some(db)) = (self.held.get(&(frame, a)), self.held.get(&(frame, b))) else { return };
        let mut shared = false;
        let mut differ = None;
        for (digest, ha) in da {
            if let Some(hb) = db.get(digest) {
                shared = true;
                if ha.root != hb.root && differ.is_none() {
                    differ = Some([ha.root, hb.root]);
                }
            }
        }
        let every = self.every;
        let pair = self.pairs.entry((a, b)).or_insert(Pair {
            state: PairState::Unknown,
            newest: None,
            alike: None,
            first: frame,
            last_in_step: None,
        });
        let before = pair.state;
        if shared {
            pair.alike = pair.alike.max(Some(frame));
        }
        if !shared {
            let base = pair.newest.unwrap_or(pair.first);
            let behind = frame.0 >= base.0.saturating_add(CATCHING_UP_PERIODS * every);
            if behind && matches!(pair.state, PairState::Unknown | PairState::InStep { .. }) {
                pair.state = PairState::CatchingUp { last_in_step: pair.last_in_step };
            }
        } else if pair.newest.is_some_and(|n| frame < n) {
            let e = SigEvent::Late { a, b, frame, in_step: differ.is_none() };
            self.event(e);
            return;
        } else {
            pair.newest = Some(frame);
            match differ {
                None => {
                    pair.state = PairState::InStep { at: frame };
                    pair.last_in_step = Some(frame);
                }
                Some(roots) => {
                    if !matches!(pair.state, PairState::Desynced { .. }) {
                        let last_in_step = pair.last_in_step;
                        pair.state = PairState::Desynced { since: frame, roots, last_in_step };
                    }
                }
            }
        }
        // A frame in step below the hole says nothing of the frames from it: a given-up pair stays desynced
        // (a late signature of the giver's below the hole, or a pair rebuilt from the held signatures).
        if let Some((me, since, _)) = self.gave_up
            && (a == me || b == me)
            && frame < since
            && !matches!(pair.state, PairState::Desynced { .. })
        {
            pair.state = PairState::Desynced { since, roots: [Hash([0; 32]); 2], last_in_step: pair.last_in_step };
        }
        if pair.state != before {
            let e = SigEvent::Pair(PairView { a, b, state: pair.state });
            self.event(e);
        }
    }

    fn event(&mut self, e: SigEvent) {
        if self.events.len() < MAX_EVENTS {
            self.events.push(e);
        } else {
            self.events_dropped += 1;
        }
    }

    /// The newest frame `a` and `b` both signed with one set digest: each held the same entries through it then,
    /// whatever their roots.
    pub fn same_set_through(&self, a: MemberKey, b: MemberKey) -> Option<Frame> {
        self.pairs.get(&if a < b { (a, b) } else { (b, a) })?.alike
    }

    /// The newest frame `signer` signed, of the signatures still in the window.
    pub fn newest_signed(&self, signer: MemberKey) -> Option<Frame> {
        self.held.keys().rev().find(|(_, k)| *k == signer).map(|(f, _)| *f)
    }

    /// Events dropped past [`MAX_EVENTS`].
    pub fn events_dropped(&self) -> u64 {
        self.events_dropped
    }

    /// (M2 F6, membership by the fold) Drop each held signature of a frame its signer isn't a member at
    /// (`member(signer, frame)`): a key kicked at s keeps its signatures at and below s, which still count, and loses
    /// those above. A pair goes once one of its keys is neither in `present` nor holds a signature still in the window,
    /// so a kicked key's pairs end at s and go with its last signature; a kick undone takes its signatures again and
    /// the pairs come back. Another member's signature for a frame the key wasn't a member at pairs with nothing
    /// (@fable-reviewer's follow-up 2 on F1a).
    /// A pair already compared at a frame whose signature goes (the kick held after it) is compared again from the
    /// signatures left, so no pair keeps a state from above s.
    pub fn retain_by(&mut self, present: &[MemberKey], member: impl Fn(&MemberKey, Frame) -> bool) {
        let mut lost: BTreeMap<MemberKey, Frame> = BTreeMap::new();
        self.held.retain(|(f, signer), _| {
            let keep = member(signer, *f);
            if !keep {
                let low = lost.entry(*signer).or_insert(*f);
                *low = (*low).min(*f);
            }
            keep
        });
        let redo: Vec<(MemberKey, MemberKey)> = (self.pairs.iter())
            .filter(|((a, b), p)| {
                let hit = |k: &MemberKey| lost.get(k).is_some_and(|low| p.newest.is_some_and(|n| n >= *low));
                hit(a) || hit(b)
            })
            .map(|(k, _)| *k)
            .collect();
        for (a, b) in redo {
            self.pairs.remove(&(a, b));
            let frames: Vec<Frame> = (self.held.keys())
                .filter(|(_, k)| *k == a)
                .map(|(f, _)| *f)
                .filter(|f| self.held.contains_key(&(*f, b)))
                .collect();
            for f in frames {
                self.evaluate(a, b, f);
            }
            // (@engine-architect's M1 on fe479d130) The give-up isn't in the held signatures: it is put back, unless
            // the pair has since cleared the normal way, in step at a frame past the present it gave up at.
            if let Some((me, since, at)) = self.gave_up
                && (a == me || b == me)
                && self.pairs.get(&(a, b)).is_none_or(|p| p.last_in_step.is_none_or(|f| f <= at))
            {
                self.mark_given_up((a, b), since, at);
            }
        }
        let signing: BTreeSet<MemberKey> = self.held.keys().map(|(_, k)| *k).collect();
        let live = |k: &MemberKey| present.contains(k) || signing.contains(k);
        self.pairs.retain(|(a, b), _| live(a) && live(b));
    }

    /// (M2 F6, `Node::rebase`; @neon-reviewer's finding 2 on F5's live join) This member's world was replaced from
    /// `base`: every pair with `me` in it starts again (`Unknown`, compared afresh from `base`), and its own held
    /// signatures and on-demand ones, which were of the replaced world, go. Other members' pairs are untouched.
    pub fn restart_pairs_of(&mut self, me: MemberKey, base: Frame) {
        if self.gave_up.is_some_and(|(m, _, _)| m == me) {
            self.gave_up = None;
        }
        for ((a, b), p) in self.pairs.iter_mut() {
            if *a == me || *b == me {
                *p = Pair { state: PairState::Unknown, newest: None, alike: None, first: base, last_in_step: None };
            }
        }
        self.held.retain(|(_, signer), _| *signer != me);
        self.on_demand.clear();
    }

    /// (M2 F6, [`pe_seams::Agreement::give_up_hole`]) `me` gave up on its history from `since` for good, at this
    /// member's present `at`: its pair with each of `others` goes `Desynced` from `since`, with no roots compared (all
    /// zero), unless already desynced. Each change is a [`SigEvent::Pair`]. A later frame in step clears it as any
    /// desync clears, and "later" is past `at`: the pair's newest compared frame is raised past `at`, so a signature of
    /// a frame at or below it that is compared only after the give-up (a slow member's own, or one sent late) is a
    /// [`SigEvent::Late`] and leaves it alone. Without that, whether the give-up stood depended on whether such a frame
    /// was compared before or after it.
    pub fn give_up_pairs_of(&mut self, me: MemberKey, others: &[MemberKey], since: Frame, at: Frame) {
        let (since, at) = match self.gave_up {
            Some((m, s, a)) if m == me => (s.min(since), a.max(at)),
            _ => (since, at),
        };
        self.gave_up = Some((me, since, at));
        for &k in others.iter().filter(|k| **k != me) {
            let key = if me < k { (me, k) } else { (k, me) };
            self.mark_given_up(key, since, at);
        }
    }

    /// Pair `key` desynced from `since` with no roots compared, unless already desynced, and compared through `at` (a
    /// frame in step at or below it is late); a Pair event if it changed.
    fn mark_given_up(&mut self, key: (MemberKey, MemberKey), since: Frame, at: Frame) {
        let pair = self.pairs.entry(key).or_insert(Pair {
            state: PairState::Unknown,
            newest: None,
            alike: None,
            first: since,
            last_in_step: None,
        });
        // Past `at`, so a frame at it is late too (`evaluate` takes only frames at or past `newest`).
        let past = Frame(at.0.saturating_add(1));
        pair.newest = Some(pair.newest.map_or(past, |n| n.max(past)));
        if matches!(pair.state, PairState::Desynced { .. }) {
            return;
        }
        let last_in_step = pair.last_in_step;
        pair.state = PairState::Desynced { since, roots: [Hash([0; 32]); 2], last_in_step };
        let e = SigEvent::Pair(PairView { a: key.0, b: key.1, state: pair.state });
        self.event(e);
    }

    /// Forget signatures of frames behind the window, with this member's present at `present`.
    pub fn prune(&mut self, present: Frame) {
        let lo = Frame(present.0.saturating_sub(WINDOW_SIGS * self.every));
        self.held = self.held.split_off(&(lo, MemberKey([0; 32])));
    }

    /// Every pair compared, the lower key first, ascending.
    pub fn pair_states(&self) -> Vec<PairView> {
        self.pairs.iter().map(|(&(a, b), p)| PairView { a, b, state: p.state }).collect()
    }

    /// The events since the last call.
    pub fn take_events(&mut self) -> Vec<SigEvent> {
        std::mem::take(&mut self.events)
    }

    /// How many digests are held for `signer` at `frame` (tests and stats).
    pub fn digests_held(&self, signer: MemberKey, frame: Frame) -> usize {
        self.held.get(&(frame, signer)).map_or(0, BTreeMap::len)
    }

    /// How many (signer, frame) slots are held.
    pub fn slots(&self) -> usize {
        self.held.len()
    }
}
