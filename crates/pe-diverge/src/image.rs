//! M2 F5: a joiner's image at a signed frame, fetched from a member that holds one (divergence.md 4.5c; the joiner's
//! plan, @api-eng's f5-live-plan.md section 3).
//!
//! The joiner side: pe-app asks a donor ([`Diverge::ask_image`]); the donor's answer surfaces as an
//! [`ImageEvent::Offered`] (or [`ImageEvent::Refused`]); pe-app checks the offer (the signature, the digest of the
//! heads, each head's chain nonce) and either accepts it ([`Diverge::accept_offer`]: the image's parts are pulled and
//! imported at the signed frame with [`pe_seams::Replica::import_signed`]) or refuses it ([`Diverge::refuse_offer`]:
//! the next donor is asked). The pull is a whole state's, keyed by the line and the signed frame ([`Key`]), with the
//! donor its only source; it is planned, so it is no divergence: no event, bundle, cure or stop-rule count, and only
//! the image counters count it. It ends as [`ImageEvent::Imported`], [`ImageEvent::ImportFailed`] (the root didn't
//! match, the donor's fault; or a local error) or [`ImageEvent::Lost`] (the donor stopped serving it partway).
//!
//! The donor side: pe-diverge is sans-IO and holds no key, so an ask surfaces as an [`ImageEvent::Asked`] (an asker
//! outside the present set, or one over the serving budget, is refused here first). pe-app finds the frame with
//! [`pe_seams::Replica::hold_at`], adds each head's chain nonce from its agreement log, signs the frame (pe-agree's
//! `sign_on_demand`) and answers with [`Diverge::serve_image`], or with [`Diverge::refuse_image`] when nothing is held.
//! The served root is then servable to the asker under the signed key, as an open serve (4.5a).

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::{ChainHead, Frame, Hash, HostTime, LineId, MemberKey, Pos, Replica};

use crate::desync::Step;
use crate::ladder::Diverge;
use crate::msg::{Key, Msg};

/// A chain's nonce, from its first entry (`ChainId::new(line, author, nonce)`): the joiner checks each head's chain
/// against it.
pub type Nonce = [u8; 32];

/// The longest signature an offer carries (pe-agree's encoded frame signature, opaque here; @api-eng).
pub const MAX_SIG: usize = 512;

/// How long one asker is told to wait for this machine's checks of itself, in all: less than a joiner waits for a donor
/// (pe-app's `T_JOIN`, 30 s), so it gets a world here in the end.
const CHECKING_MOST: std::time::Duration = std::time::Duration::from_secs(20);
/// An asker that hasn't asked for this long starts over.
const CHECKING_FORGET: std::time::Duration = std::time::Duration::from_secs(30);

/// A donor's offer: its image at `frame` on `line`, whose root is `root`, signed (`sig`, opaque bytes: pe-agree's frame
/// signature over the frame, the digest of the heads and the root), with the heads of the set at that frame, each
/// with its chain's nonce.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageAt {
    pub line: LineId,
    pub frame: Frame,
    pub root: Hash,
    pub sig: Vec<u8>,
    pub heads: Vec<(ChainHead, Nonce)>,
    /// (Regions, step 2) Where the asker's body stands in the image, so that it can fetch what lies around that first
    /// ([`Diverge::accept_near`]). Only a hint: whose body isn't there leaves that donor.
    pub stands: Option<Pos>,
}

/// A place is never NaN.
impl Eq for ImageAt {}

/// Why an ask was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageRefusal {
    /// The donor keeps no state at or below the frame asked for.
    NotHeld,
    /// Over the donor's serving budget for this asker: ask again after `retry_after_us`, or ask another donor.
    Busy { retry_after_us: u64 },
    /// The asker isn't in the donor's present set (F6 piece C).
    NotPresent,
    /// (M2 F5, @engine-architect's fix (a)) The donor holds no frame at or above the ask's `at_least` within its bound
    /// yet: its present hasn't passed the joiner's `Admit` by the settled lag. Ask the same donor again after
    /// `retry_after_us`, the donor's estimate of when its bound passes `at_least`. Progress, not a refusal: the joiner
    /// counts it against no per-donor limit until `T_join` of it. A donor waiting on its own history fetch, take or
    /// catch-up to bring in what its world lacks answers it with a fixed wait instead (pe-app's `FETCH_WAIT`), since
    /// that end can't be timed; `T_join` still bounds it.
    NotYet { retry_after_us: u64 },
    /// (Regions) This is a domain of cells: nobody has all of it to give, and whoever joins starts with what every part has
    /// ([`crate::Cells::ask_common`]).
    InParts,
}

/// What the image fetch reports to its driver ([`Diverge::image_events`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageEvent {
    /// Donor side: `asker` wants my image at the newest frame I keep at or below `at_or_below` on `line`.
    /// `at_least`: no image below it is any use to the asker (its `Admit`'s stamp); `None` for a history fetch.
    Asked { asker: MemberKey, line: LineId, at_or_below: Frame, at_least: Option<Frame> },
    /// Donor side: `asker`, who is only joining, asked for a state at or below `at_or_below` and was told `NotYet` here, as this
    /// machine takes a world or checks itself. If nobody is left who could give one, only the driver can end that
    /// ([`Diverge::started_over`]).
    JoinerWaits { asker: MemberKey, line: LineId, at_or_below: Frame },
    /// Joiner side: `donor` offers its image; check it, then accept or refuse it.
    Offered { donor: MemberKey, at: ImageAt },
    /// Joiner side: `donor` refused the ask.
    Refused { donor: MemberKey, why: ImageRefusal },
    /// Joiner side: what `from`, asked with [`Diverge::ask_witness`], signed at that frame, to be checked like an offer; `None`
    /// if it can't say.
    Witness { from: MemberKey, at: Option<ImageAt> },
    /// Joiner side: what lies around my body in the image accepted with [`Diverge::accept_near`] is imported at `frame`, and
    /// the rest is still coming. The pull goes on: it ends with `Imported` or `Lost`.
    Entered { donor: MemberKey, frame: Frame },
    /// Joiner side: the accepted offer was imported; my root at its frame is `root` (the signed one).
    Imported { donor: MemberKey, frame: Frame, root: Hash },
    /// Joiner side: the accepted offer's import failed: the donor's fault when the root didn't match
    /// (`ImportError::RootMismatch`), a local one otherwise.
    ImportFailed { donor: MemberKey, error: pe_seams::ImportError },
    /// Joiner side: the accepted offer's parts stopped coming partway, for `why`. Ask the next donor; one that went
    /// silent or no longer held the root can be asked again.
    Lost { donor: MemberKey, why: LostWhy },
    /// Joiner side: an import accepted only ahead of the live frame ([`Diverge::accept_ahead`]) was dropped before it
    /// went in: the live frame had reached the image's `frame`. Nobody's fault; nothing was imported.
    Overtaken { donor: MemberKey, frame: Frame },
}

/// Why an accepted image's parts stopped coming ([`ImageEvent::Lost`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LostWhy {
    /// Nothing came from the donor for the pull's waits: its game froze, or its link is dark.
    Silent,
    /// The donor no longer held the root: it lets a serve go when the asker's requests, or its own answers, stop for
    /// `t_join_peer`, as after a freeze of its own.
    NotHeld,
    /// The donor answered `Busy` `n_busy_max` times in a row.
    Busy,
    /// Parts failed their proofs, were too large, or left out what the image needs: the donor's fault, as a root
    /// mismatch is.
    BadParts,
    /// The pull was dropped on this side.
    Dropped,
}

impl std::fmt::Display for LostWhy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            LostWhy::Silent => "it went silent",
            LostWhy::NotHeld => "it no longer held it",
            LostWhy::Busy => "it stayed busy",
            LostWhy::BadParts => "parts of it failed their checks",
            LostWhy::Dropped => "the download was dropped",
        })
    }
}

/// The joiner's fetch on one line: the asks that stand, the donor asked last (or whose offer is in hand), its offer
/// once it came, and whether its parts are being pulled (the ladder's `repair` is then this fetch's). After a decline
/// of the donor in hand, `donor` still names it until the next ask or offer; nothing reads it with no offer in hand.
///
/// (The deferred-donor item, @engine-architect's suggestion) An ask stands until its donor offers, refuses, is declined
/// ([`Diverge::refuse_offer`]) or the fetch ends, so a donor pe-app deferred and moved on from can still answer: its
/// offer is taken like the last-asked donor's. One ask per donor, the newest bounds: the asks are bounded by the
/// members asked. Accepting an offer, or a fetch ending (its import over, or a newer ask on another line), drops them
/// all.
#[derive(Clone, Debug)]
pub(crate) struct Fetch {
    pub(crate) donor: MemberKey,
    pub(crate) line: LineId,
    /// Each standing ask's bounds: at or below, at least.
    pub(crate) asks: BTreeMap<MemberKey, (Frame, Option<Frame>)>,
    pub(crate) offer: Option<ImageAt>,
    pub(crate) importing: bool,
    /// Who was asked what they signed at the frame of the image that is coming ([`Diverge::ask_witness`]), and hasn't said yet.
    pub(crate) witnesses: BTreeSet<MemberKey>,
    /// (M2 A4) Accepted as a history fetch ([`Diverge::accept_history`]): the pull ends in a re-run job's base.
    pub(crate) history: bool,
    /// (The slow member's jump) Accepted only ahead of the live frame ([`Diverge::accept_ahead`]): the import is
    /// dropped as [`ImageEvent::Overtaken`] if the live frame reaches the image's frame first.
    pub(crate) ahead: bool,
}

/// What an offer was accepted for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Accept {
    Whole,
    Near,
    Ahead,
    History,
}

/// The image fetch's state ([`Diverge`]'s `images`).
#[derive(Default)]
pub(crate) struct Images {
    pub(crate) joiner: Option<Fetch>,
    /// Donor side: the asks surfaced and not answered yet, by asker: the line, the frame bounds (at or below, at
    /// least), and when it asked (the serve opens then).
    pub(crate) asks: BTreeMap<MemberKey, (LineId, Frame, Option<Frame>, HostTime)>,
    /// Donor side: when each asker's last answered ask was made. Its next one counts only `t_peer` later: each answer
    /// costs the donor a re-step on its live thread (@fable-reviewer).
    pub(crate) answered: BTreeMap<MemberKey, HostTime>,
    /// Donor side: since when, and when last, each asker is told to wait for my checks ([`Diverge::waits_for_check`]).
    checked_for: BTreeMap<MemberKey, (HostTime, HostTime)>,
    pub(crate) events: Vec<ImageEvent>,
}

impl Diverge {
    /// Joiner: ask `from` for its image at the newest frame it keeps at or below `at_or_below` on `line`, and at or
    /// above `at_least` when given (a join's own `Admit` stamp: an image below it would lack this member's membership
    /// and hands, @engine-architect's fix (a); `None` for a history fetch). An offer outside the bounds is stale. The
    /// asks already out on the same line stand beside it (a donor asked again gets these bounds, and its offer in hand,
    /// if any, is dropped); an import's pull, or a fetch on another line, is dropped first.
    pub fn ask_image(
        &mut self,
        from: MemberKey,
        line: LineId,
        at_or_below: Frame,
        at_least: Option<Frame>,
        now: HostTime,
    ) {
        let _ = now;
        match self.images.joiner.as_mut().filter(|f| f.line == line && !f.importing) {
            Some(f) => {
                if f.offer.is_some() && f.donor == from {
                    f.offer = None;
                }
                // An offer in hand from another donor stays: pe-app hasn't read it yet, and takes or declines it.
                if f.offer.is_none() {
                    f.donor = from;
                }
                f.asks.insert(from, (at_or_below, at_least));
            }
            None => {
                self.drop_image_fetch();
                let asks = BTreeMap::from([(from, (at_or_below, at_least))]);
                let fetch = Fetch {
                    donor: from,
                    line,
                    asks,
                    offer: None,
                    importing: false,
                    witnesses: BTreeSet::new(),
                    history: false,
                    ahead: false,
                };
                self.images.joiner = Some(fetch);
            }
        }
        self.send(from, Msg::ImageAsk { at: Key::new(line, at_or_below), root: Hash::ZERO, at_least });
    }

    /// Joiner: accept `donor`'s offer after pe-app's checks; its parts are pulled and imported at the signed frame
    /// (`Replica::import_signed`), reported as [`ImageEvent::Imported`], [`ImageEvent::ImportFailed`] or
    /// [`ImageEvent::Lost`]. Only the offer in hand from `donor`; anything else is ignored. A joiner holds nothing the
    /// ladder could be working on, so whatever it had under way is dropped.
    pub fn accept_offer(&mut self, donor: MemberKey, replica: &mut dyn Replica, now: HostTime) {
        self.accept(donor, replica, now, Accept::Whole);
    }

    /// (Regions, step 2; divergence.md 4.5f) Accept `donor`'s offer as [`Diverge::accept_offer`] does, but fetch and import
    /// what lies around my body first: the live world starts with that ([`ImageEvent::Entered`]) and the rest comes in while
    /// it runs, up to the whole image ([`ImageEvent::Imported`]). As [`Diverge::accept_offer`] where the offer doesn't say
    /// where I stand.
    pub fn accept_near(&mut self, donor: MemberKey, replica: &mut dyn Replica, now: HostTime) {
        self.accept(donor, replica, now, Accept::Near);
    }

    /// (Regions, step 2) Ask `from`, who isn't giving the image that is coming, what they signed at its frame: until somebody
    /// else says the same, its root is only the giver's word, and a pull accepted with [`Diverge::accept_near`] gives the
    /// replica no part of it ([`Diverge::may_enter`]). The ask is a joiner's for an image of that very frame, and the answer
    /// is its offer, of which nothing is fetched. The answer is an [`ImageEvent::Witness`].
    pub fn ask_witness(&mut self, from: MemberKey) {
        let Some(f) = self.images.joiner.as_mut().filter(|f| f.importing && f.donor != from) else { return };
        let Some(at) = f.offer.as_ref().map(|o| Key::new(o.line, o.frame)) else { return };
        f.witnesses.insert(from);
        self.send(from, Msg::ImageAsk { at, root: Hash::ZERO, at_least: Some(at.frame) });
    }

    /// (The slow member's jump; @engine-architect's Low) Accept `donor`'s offer as [`Diverge::accept_offer`] does,
    /// but import it only while the replica's live frame is still below the image's frame. A live frame that reached
    /// it while the parts came in drops the import ([`ImageEvent::Overtaken`]), so a jump never puts the live line
    /// back.
    pub fn accept_ahead(&mut self, donor: MemberKey, replica: &mut dyn Replica, now: HostTime) {
        self.accept(donor, replica, now, Accept::Ahead);
    }

    /// [`Diverge::accept_offer`] and [`Diverge::accept_history`]: the pull of `donor`'s offer, ending in an import or
    /// (`history`) a re-run job's base.
    fn accept(&mut self, donor: MemberKey, replica: &mut dyn Replica, now: HostTime, how: Accept) {
        let (history, ahead) = (how == Accept::History, how == Accept::Ahead);
        let Some(f) = self.images.joiner.as_mut().filter(|f| f.donor == donor && !f.importing) else { return };
        let Some(at) = f.offer.clone() else { return };
        f.importing = true;
        // The other asks are over: an offer from any of them now is stale.
        f.asks.clear();
        f.history = history;
        f.ahead = ahead;
        self.drop_ladder_work();
        let heads = at.heads.iter().map(|(h, _)| *h).collect();
        // (The bundle-only diff) A desync take's image frame: my state there is pinned from now, while my line is
        // still near it, for rung 2's bundle (`Diverge::diff_take`).
        let taking = self.episode.as_ref().is_some_and(|ep| matches!(ep.step, crate::desync::Step::Taking { .. }));
        if history && taking {
            replica.keep_diff_base(Some(at.frame));
            self.diff_pin = Some(at.frame);
        }
        self.start_pull(Key::new(at.line, at.frame), heads, at.root, vec![donor], history, replica, now);
        if how == Accept::Near {
            self.pull_near(at.stands);
        }
        self.ask(now);
    }

    /// (M2 F6) An ask for my world at `frame` refused while I take one myself, from a member I'm desynced with: it was
    /// taking mine (`refused_while_taking`).
    fn note_refused_taker(&mut self, asker: MemberKey, frame: Frame) {
        if self.taking_at_or_below(frame)
            && let Some(ep) = self.episode.as_mut()
            && ep.pairs.contains_key(&asker)
        {
            ep.refused_takers.insert(asker);
        }
    }

    /// (M2 F6) A world is being taken by this machine, for a desync at or below `frame`.
    pub(crate) fn taking_at_or_below(&self, frame: Frame) -> bool {
        self.episode.as_ref().is_some_and(|ep| ep.since <= frame) && self.taking()
    }

    /// This machine checks itself, and `frame` is above the last one in step, so its state there may be the wrong one; or
    /// it was, and the pairs haven't compared again yet.
    fn checking_below(&self, frame: Frame) -> bool {
        self.episode.as_ref().is_some_and(|ep| {
            let checks = matches!(
                ep.step,
                Step::Check | Step::Checking { .. } | Step::Settling { rung: 1, .. } | Step::SelfTest { .. }
            );
            checks && ep.pairs.values().any(|d| d.last_in_step.map_or(frame >= d.since, |j| frame > j))
        })
    }

    /// Whether `asker`, asking for a state up to `frame`, is told to wait for my check. For [`CHECKING_MOST`] in all from
    /// the first time, however many checks run meanwhile: a member that keeps causing desyncs can't keep others from a
    /// world. An ask with no check in its way starts that anew, and so does one after [`CHECKING_FORGET`] with none.
    fn waits_for_check(&mut self, asker: MemberKey, frame: Frame, now: HostTime) -> bool {
        if !self.checking_below(frame) {
            self.images.checked_for.remove(&asker);
            return false;
        }
        let (first, last) = self.images.checked_for.entry(asker).or_insert((now, now));
        if now >= last.plus(CHECKING_FORGET) {
            *first = now;
        }
        *last = now;
        now < first.plus(CHECKING_MOST)
    }

    /// My check changed my state above `frame`: the asks standing for a state there are told not yet. A hold begun on the
    /// state before must answer none of them.
    pub(crate) fn drop_asks_above(&mut self, frame: Frame) {
        let above: Vec<MemberKey> =
            self.images.asks.iter().filter(|(_, (_, bound, ..))| *bound > frame).map(|(k, _)| *k).collect();
        for k in above {
            self.refuse_image(k, self.after_check());
        }
    }

    /// The asks of members gone, dropped as they go (@neon-reviewer's L6): pe-app stops working on them then, so one that
    /// stayed would swallow the ask its player makes after joining again, which would read as a newer one of the same.
    pub(crate) fn forget_asks_of_gone(&mut self) {
        let members = &self.members;
        self.images.asks.retain(|k, _| members.contains(k));
        self.images.checked_for.retain(|k, _| members.contains(k));
    }

    /// What it is told: the longest a check may run, so an asker with another member left to ask goes there at once.
    fn after_check(&self) -> ImageRefusal {
        let retry_after_us = u64::try_from(self.cfg.t_recheck.as_micros()).unwrap_or(u64::MAX);
        ImageRefusal::NotYet { retry_after_us }
    }

    /// Donor: the frame bounds (at or below, at least) of `asker`'s ask that stands unanswered, or `None` once it was
    /// answered or dropped (the asker gone from the members). A newer ask replaces an older one without surfacing
    /// again, so a driver holding an answer for a while reads the bounds here before it serves (@api-eng's donor hold
    /// off the simulation thread): a held frame outside them no longer fits.
    pub fn image_ask(&self, asker: MemberKey) -> Option<(Frame, Option<Frame>)> {
        let ask = self.images.asks.get(&asker).filter(|_| self.members.contains(&asker));
        ask.map(|(_, bound, least, _)| (*bound, *least))
    }

    /// (M2 A4) A member's history fetch: accept `donor`'s offer as [`Diverge::accept_offer`] does, pulling its parts
    /// the same way, but hand the image to the replica as a re-run job's base (`Replica::rerun_from_signed`) instead
    /// of importing it into the live world. [`ImageEvent::Imported`] then means the job is based (pe-app re-bases
    /// agreement there, in the same tick), [`ImageEvent::ImportFailed`] that the image wasn't the signed one, and
    /// [`ImageEvent::Lost`] that the pull failed. The live world stays the replica's while the parts are pulled, so
    /// pe-app keeps stepping it (no import freeze). Only the offer in hand from `donor`.
    pub fn accept_history(&mut self, donor: MemberKey, replica: &mut dyn Replica, now: HostTime) {
        self.accept(donor, replica, now, Accept::History);
    }

    /// Joiner: end the image fetch under way, the pull of an accepted image with it (pe-app's slow-member jump, when
    /// its player quits: no image goes in after the `Leave`). Nothing is reported.
    pub fn cancel_image_fetch(&mut self) {
        self.drop_image_fetch();
    }

    /// Joiner: decline `donor` (its offer failed a check, or pe-app gave it up or lost its link): its offer in hand,
    /// if any, and its standing ask are dropped, and the other asks stand (@engine-architect: every offer put in hand
    /// ends in an accept or this, so none blocks a later one). Nothing during an import.
    pub fn refuse_offer(&mut self, donor: MemberKey) {
        let Some(f) = self.images.joiner.as_mut().filter(|f| !f.importing) else { return };
        f.asks.remove(&donor);
        if f.donor == donor {
            f.offer = None;
        }
        if f.asks.is_empty() && f.offer.is_none() {
            self.images.joiner = None;
        }
    }

    /// Donor: answer `asker` with my image at `frame` (from `Replica::hold_at`), signed by pe-app, with the heads and
    /// their chains' nonces; the image's parts are then served from `replica` as the asker pulls them, under the
    /// signed key, as an open serve from the offer (4.5a). Only an ask surfaced as [`ImageEvent::Asked`] and not
    /// answered yet is answered. A frame outside the ask's bounds (above `at_or_below`, below `at_least`), a root whose
    /// state I don't hold, or a signature longer than [`MAX_SIG`] is refused `NotHeld` instead: the asker couldn't use
    /// it.
    pub fn serve_image(
        &mut self,
        asker: MemberKey,
        frame: Frame,
        root: Hash,
        sig: Vec<u8>,
        heads: Vec<(ChainHead, Nonce)>,
        replica: &mut dyn Replica,
    ) {
        self.serve_image_to(asker, frame, root, sig, heads, None, replica);
    }

    /// [`Diverge::serve_image`], telling the asker where its body stands in it.
    #[allow(clippy::too_many_arguments)]
    pub fn serve_image_to(
        &mut self,
        asker: MemberKey,
        frame: Frame,
        root: Hash,
        sig: Vec<u8>,
        heads: Vec<(ChainHead, Nonce)>,
        stands: Option<Pos>,
        replica: &mut dyn Replica,
    ) {
        let Some((line, bound, least, asked)) = self.images.asks.remove(&asker) else {
            self.counters.stale_replies += 1;
            return;
        };
        // As `on_image_ask`: the check began after the ask surfaced.
        if self.waits_for_check(asker, frame, asked) {
            self.counters.image_refused += 1;
            let why = self.after_check();
            self.send(asker, Msg::ImageRefused { at: Key::new(line, bound), root: Hash::ZERO, why });
            return;
        }
        self.images.answered.insert(asker, asked);
        let below = least.is_some_and(|l| frame < l);
        // What `on_image_ask` refused, checked again at the answer: the ask may have waited for a donor's hold
        // meanwhile (@neon-reviewer's Low).
        let mine = self.taking_at_or_below(frame) || self.unservable.is_some_and(|u| frame >= u);
        if frame > bound || below || mine || sig.len() > MAX_SIG || replica.tree(&root).is_none() {
            self.note_refused_taker(asker, frame);
            self.counters.image_refused += 1;
            let why = ImageRefusal::NotHeld;
            self.send(asker, Msg::ImageRefused { at: Key::new(line, bound), root: Hash::ZERO, why });
            return;
        }
        let key = Key::new(line, frame);
        // A root served again at a later frame (a world at rest) takes the later key, so `open_serve`'s eviction by
        // frame keeps the fresh serve (@neon-reviewer's L5).
        let c = self.servable.entry(root).or_insert(key);
        if c.frame < frame {
            *c = key;
        }
        self.open_serve(asker, root, asked);
        self.name_served(replica, asked);
        self.serve_offered(asker, root);
        self.images.checked_for.remove(&asker);
        self.counters.images_offered += 1;
        self.send(asker, Msg::ImageAt { at: key, root, sig, heads, stands });
    }

    /// Donor: refuse `asker` (nothing held at or below the frame asked, as `Replica::hold_at` answered). Only an ask
    /// surfaced and not answered yet. `NotYet` costs this machine no re-step, so the asker's next ask isn't held to
    /// the `t_peer` spacing an answer is.
    pub fn refuse_image(&mut self, asker: MemberKey, why: ImageRefusal) {
        let Some((line, bound, _, asked)) = self.images.asks.remove(&asker) else { return };
        if !matches!(why, ImageRefusal::NotYet { .. }) {
            self.images.answered.insert(asker, asked);
        }
        if why == ImageRefusal::NotHeld {
            // As a refusal at the ask: a take of mine started since it surfaced is noted against the asker.
            self.note_refused_taker(asker, bound);
        }
        self.counters.image_refused += 1;
        self.send(asker, Msg::ImageRefused { at: Key::new(line, bound), root: Hash::ZERO, why });
    }

    /// The image fetch's events since the last call, oldest first.
    pub fn image_events(&mut self) -> Vec<ImageEvent> {
        std::mem::take(&mut self.images.events)
    }

    /// The pull under way is an accepted image's ([`Diverge::accept_offer`]).
    pub(crate) fn imaging(&self) -> bool {
        self.images.joiner.as_ref().is_some_and(|f| f.importing)
    }

    /// (Regions, step 2) What lies around my body was imported: the fetch goes on.
    pub(crate) fn image_entered(&mut self, frame: Frame) {
        if let Some(f) = &self.images.joiner {
            self.images.events.push(ImageEvent::Entered { donor: f.donor, frame });
        }
    }

    /// (M2 A4) The pull under way is a history fetch's ([`Diverge::accept_history`]).
    pub(crate) fn imaging_history(&self) -> bool {
        self.images.joiner.as_ref().is_some_and(|f| f.importing && f.history)
    }

    /// Donor: an ask on the repair lane. Refused here when the asker isn't present, is over its serving budget, or
    /// had an ask answered less than `t_peer` ago (`Busy`, with the rest of that wait: each answer costs this machine a
    /// re-step on its live thread, so a present member can't stall its frames with asks; @fable-reviewer). Otherwise
    /// surfaced for pe-app, which answers it ([`Diverge::serve_image`], [`Diverge::refuse_image`]). One ask per asker
    /// stands: a newer one before the answer replaces it without surfacing again.
    pub(crate) fn on_image_ask(&mut self, asker: MemberKey, at: Key, at_least: Option<Frame>, now: HostTime) {
        let t_peer = self.cfg.t_peer;
        self.images.answered.retain(|_, t| now < t.plus(t_peer));
        let cooling = self.images.answered.get(&asker).map(|t| t.plus(t_peer).0.saturating_sub(now.0));
        let why = if !self.members.contains(&asker) {
            Some(ImageRefusal::NotPresent)
        } else if self.joining.contains(&asker) && self.taking_at_or_below(at.frame) {
            // Whoever is only joining replaces no world of its own, so waiting harms neither side. Refused, it had to join
            // again, though my world is given once the take is over. A take that nobody is left to answer is ended by the
            // driver, which hears of the ask ([`ImageEvent::JoinerWaits`]).
            Some(self.after_check())
        } else if self.line.is_some_and(|l| l != at.line)
            || at_least.is_some_and(|l| l > at.frame)
            || self.taking_at_or_below(at.frame)
        {
            // While I take a world myself, mine at or above the desync's frame is the one I'm replacing: two members
            // taking from each other at once both fail and stand, rather than swap worlds (@fable-reviewer's item 5).
            // A world lacking something (`unservable`: an action I couldn't apply, F6's condition 3, or an entry I
            // hold, S1's no-keeper guard) is not refused here (S1, @coordinator-opus's ruling (c)): the ask surfaces,
            // and the driver's hold answers it, as only the driver knows whether a fetch, take or catch-up that brings
            // the lack in is under way (wait, `NotYet`) or not (`NotHeld`). [`Self::serve_image`] still refuses any
            // state at or above that frame, whatever the driver names.
            Some(ImageRefusal::NotHeld)
        } else if self.waits_for_check(asker, at.frame, now) {
            // While I check myself, my world above the last frame in step may be the wrong one. Two members that went
            // wrong alike are in step with each other, so the one that is right is the odd one out: if its own check
            // ends first, it would take their world just before they correct it. My check waits for nobody's answer.
            Some(self.after_check())
        } else if let Some(ns) = cooling {
            let retry_after_us = u64::try_from(ns).unwrap_or(0).div_ceil(1000).max(1);
            Some(ImageRefusal::Busy { retry_after_us })
        } else {
            self.serve_wait_us(asker, now).map(|retry_after_us| ImageRefusal::Busy { retry_after_us })
        };
        if let Some(why) = why {
            if why == ImageRefusal::NotHeld {
                self.note_refused_taker(asker, at.frame);
            }
            if matches!(why, ImageRefusal::NotYet { .. }) && self.joining.contains(&asker) {
                self.images.events.push(ImageEvent::JoinerWaits { asker, line: at.line, at_or_below: at.frame });
            }
            self.counters.image_refused += 1;
            self.send(asker, Msg::ImageRefused { at, root: Hash::ZERO, why });
            return;
        }
        if self.images.asks.insert(asker, (at.line, at.frame, at_least, now)).is_none() {
            self.images.events.push(ImageEvent::Asked { asker, line: at.line, at_or_below: at.frame, at_least });
        }
    }

    /// Joiner: an offer on the repair lane. Only from a donor whose ask stands, for the line asked, within that ask's
    /// bounds, and only while no offer is in hand and nothing is imported: anything else is stale. The first such
    /// offer is the one in hand; a later one doesn't replace it (@engine-architect, @diverge-eng: the `Admit` floor
    /// already makes any of them good enough, and a replacement would race pe-app's checks). Such a later offer's ask
    /// is over (its donor won't send again; @diverge-eng's Low): pe-app asks that donor again if it needs it.
    pub(crate) fn on_image_at(&mut self, donor: MemberKey, msg: Msg) {
        let Msg::ImageAt { at: cut, root, sig, heads, stands } = msg else { return };
        if self.witness_said(donor) {
            let at = ImageAt { line: cut.line, frame: cut.frame, root, sig, heads, stands: None };
            self.images.events.push(ImageEvent::Witness { from: donor, at: Some(at) });
            return;
        }
        let fits = |f: &Fetch| {
            f.asks.get(&donor).is_some_and(|(below, least)| cut.frame <= *below && least.is_none_or(|l| cut.frame >= l))
        };
        let Some(f) =
            self.images.joiner.as_mut().filter(|f| f.line == cut.line && fits(f) && f.offer.is_none() && !f.importing)
        else {
            if let Some(f) = self.images.joiner.as_mut().filter(|f| f.line == cut.line && f.offer.is_some()) {
                f.asks.remove(&donor);
            }
            self.counters.stale_replies += 1;
            return;
        };
        let at = ImageAt { line: cut.line, frame: cut.frame, root, sig, heads, stands };
        f.donor = donor;
        f.asks.remove(&donor);
        f.offer = Some(at.clone());
        self.images.events.push(ImageEvent::Offered { donor, at });
    }

    /// Joiner: a refusal on the repair lane, for an ask that stands to that donor: that ask is over, the others stand.
    pub(crate) fn on_image_refused(&mut self, donor: MemberKey, line: LineId, why: ImageRefusal) {
        if self.witness_said(donor) {
            self.images.events.push(ImageEvent::Witness { from: donor, at: None });
            return;
        }
        let stands = |f: &Fetch| f.line == line && f.asks.contains_key(&donor) && !f.importing;
        let Some(f) = self.images.joiner.as_mut().filter(|f| stands(f)) else {
            self.counters.stale_replies += 1;
            return;
        };
        f.asks.remove(&donor);
        if f.asks.is_empty() && f.offer.is_none() {
            self.images.joiner = None;
        }
        self.images.events.push(ImageEvent::Refused { donor, why });
    }

    /// Whether `from` was asked for what it signed and hadn't said.
    fn witness_said(&mut self, from: MemberKey) -> bool {
        self.images.joiner.as_mut().is_some_and(|f| f.importing && f.witnesses.remove(&from))
    }

    /// The accepted image's pull ended: `Imported`, `ImportFailed` or `Lost`. Its repair is dropped by the caller. The
    /// fetch ends with it (its other asks went at the accept): pe-app asks again if it needs another image.
    pub(crate) fn image_ended(&mut self, ev: impl FnOnce(MemberKey) -> ImageEvent) {
        let Some(f) = self.images.joiner.take() else { return };
        let ev = ev(f.donor);
        match &ev {
            ImageEvent::Imported { .. } => self.counters.images_imported += 1,
            ImageEvent::Overtaken { .. } => {}
            _ => self.counters.image_failures += 1,
        }
        self.images.events.push(ev);
    }

    /// A newer ask replaces the fetch under way, and the pull of an accepted image with it.
    fn drop_image_fetch(&mut self) {
        if self.imaging() {
            self.drop_ladder_work();
        }
        self.images.joiner = None;
    }
}
