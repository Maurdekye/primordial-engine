//! A joiner's world from a signed image (M2 F5 C, on the F6 switch; design note 6.1; api-eng/f5-live-plan.md): once
//! admitted, the joiner asks the member furthest forward for its image at a kept frame b about 10 s back, checks the
//! offer ([`check_offer`]), lets pe-diverge import it at b, reads the member table from the imported world, and starts
//! agreement there (`Agreement::rebase`). A refused ask, a refused offer or a wrong image moves on to the next donor.
//!
//! - **Not yet is not no** (@fable-reviewer, owed before main): an ask unanswered for [`ASK_LIMIT`] moves on (and
//!   comes back: next point); a
//!   donor's `Busy` is waited out and the same donor asked again, up to [`BUSY_TRIES`] times (a wait past
//!   [`ASK_LIMIT`] moves on at once); its `NotPresent` (the
//!   `Admit` not yet in its fold, admit-first's window) is asked again every [`NOT_PRESENT_EVERY`] for up to
//!   [`NOT_PRESENT_FOR`]. Only then is the donor passed over. Times are counted in the joiner's frames.
//! - **A donor far behind or silent is deferred, not waited on** (the session-row flake, @engine-architect): a
//!   `NotYet` whose estimate is past [`ASK_LIMIT`], or a join's or a history fetch's ask unanswered for it, while another
//!   donor is left to ask, defers this one and asks the next at once. A deferred donor isn't given up: once the order is used up, the one
//!   due first is asked again, until `T_join` from its first `NotYet` or silence. A `Busy` past [`ASK_LIMIT`] or
//!   past [`BUSY_TRIES`] still gives the donor up, deliberately: it answered, and its `t_peer` spacing stands behind
//!   it, so asking it again soon would only be told busy again (@engine-architect's Low 1).
//! - **A donor lost partway is asked again too** (a player whose game froze while sending the world): one that went
//!   silent during the download, or let its serve go meanwhile, is deferred like a silent one, so with nobody else to
//!   ask it is asked again at once. Its `T_join` runs from about when it went silent and restarts for nothing, a new
//!   offer included. One that stayed busy or sent bad parts is given up, and so is one whose link dropped.
//!
//! - **The fetch** is pe-diverge's (`Diverge::ask_image` / `accept_offer` / `refuse_offer`, `ImageEvent`,
//!   @diverge-eng).
//!   This module holds no I/O: [`Joiner`] turns pe-diverge's events into what the simulation thread does next
//!   ([`JoinerAct`]), and [`serve`] is the donor's half.
//! - **What to ask for:** `at_or_below` is the donor's own signed next-stamp frame (its head announcement, piece B)
//!   less [`BASE_BACK`], never the joiner's clock. A donor that announced nothing is asked at the joiner's present less
//!   the same, as a last resort. One that has been saying "not yet" for [`ASKED_FOR`] may have started its world over
//!   since, and then has no state from before: from there on it is asked for its newest, [`NEWEST_BACK`] back.
//! - **The checks** bind the image to its donor: the signature is the donor's, for exactly this frame and root, over
//!   the digest of exactly these heads (pe-agree's `sigs::offered`, @fable-reviewer's check), and every head's chain
//!   id derives from its line, author and nonce, so the heads' authors are the chains' real authors (@fable-reviewer,
//!   review of the helpers). A wrong set of heads would leave the joiner catching up for ever; a wrong author would
//!   put a stranger among its kept keys.
//! - **The member table** at b is read from the imported world once its root matched, never from the offer: the
//!   signature covers the frame, the heads' digest and the root, and nothing would cover a separate table
//!   (@fable-reviewer).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_agree::sigs::{FrameSig, OfferRefused, offered};
use pe_diverge::{ImageAt, ImageEvent, ImageRefusal, LostWhy, Nonce};
use pe_seams::{ChainHead, ChainId, Frame, Hash, ImportError, LineId, MemberKey, SigPoint, Verifier};

/// How far back of the donor's present the joiner's base is (design note 6.1): far enough that the donor has kept
/// the state and signs it as settled, near enough that the re-run to the present is short.
pub const BASE_BACK: Duration = Duration::from_secs(10);

/// How far back of its present a joiner asks a donor that has been saying "not yet" for [`ASKED_FOR`]
/// ([`Joiner::at_or_below`]).
pub const NEWEST_BACK: Duration = Duration::from_secs(1);

/// How long an ask may go unanswered before the next donor is asked [I]: pe-diverge puts no limit on an ask, and a
/// donor that went silent or offered above the frame asked sends nothing more (@fable-reviewer).
pub const ASK_LIMIT: Duration = Duration::from_secs(5);

/// How long a `NotYet` starts a holder's `T_join` again for a patient take ([`Joiner::take`]): it is at work, on a re-run that
/// can take minutes. Less than pe-diverge's own limit for a take (`t_take`).
pub const TAKE_PATIENCE: Duration = Duration::from_secs(180);

/// How many offers of one holder a patient take turns down for actions they lack, [`NOT_YET_WAIT`]'s most apart, before it is
/// passed over: this machine's newest may be on their way there.
pub const SHORT_TRIES: u32 = 4;

/// How many `Busy` answers one donor gets waited out before it is passed over [I].
pub const BUSY_TRIES: u32 = 4;

/// How long a donor's `NotPresent` is asked again before it is passed over [I]: the `Admit` is stamped up to the
/// stamp-ahead lead (about 3 s) past the inviter's present, and reaches the donor a link delay later.
pub const NOT_PRESENT_FOR: Duration = Duration::from_secs(5);

/// How often a donor that answered `NotPresent` is asked again [I].
pub const NOT_PRESENT_EVERY: Duration = Duration::from_millis(500);

/// (Fix (a), @engine-architect's ruling) How far above a joiner's `Admit` its image may be, before rounding up to the
/// cut grid: the window `[at_least, at_or_below]` then always holds a grid frame, and the image lands within about a
/// second above the `Admit`, with the joiner's membership and hands in it.
pub const ABOVE_ADMIT: Duration = Duration::from_secs(1);

/// (Fix (a)) A donor's `NotYet` (nothing at or above the joiner's `Admit` within its bound yet) is waited out for this
/// long, its own word clamped to these bounds, uncounted against the other limits (it is progress, not a refusal).
pub const NOT_YET_WAIT: (Duration, Duration) = (Duration::from_millis(100), Duration::from_secs(2));

/// (S1, tier 2 run 49638189118; @engine-architect, @fable-reviewer) What a donor held below an entry its world lacks,
/// or below a lost re-run (`HoldAt::Lacking`), answers while something of its own in flight will bring those entries
/// in: `NotYet` after this long. Not an estimate (a fetch's or a take's end can't be timed): a value deliberately past
/// [`ASK_LIMIT`], so the joiner defers this donor while another is left to ask, and asks it again once the order is
/// used up, until `T_join` from its first `NotYet` ([`Joiner`]). A fetch that then fails answers `NotHeld` next time.
pub const FETCH_WAIT: Duration = Duration::from_secs(6);

/// (S1) What a donor has in flight that brings entries its world lacks in, read at the answer, after the tick's
/// agreement events ([`lacking_answer`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InFlight {
    /// A history fetch, or a world taken, runs and hasn't swapped yet, or a fetch is queued behind one.
    pub fetch: bool,
    /// A lost re-run's catch-up is still trying: a take of it runs, or the next waits out its back-off.
    pub catchup: bool,
}

/// (S1, the settled shape) A donor whose bound can't pass `from` until a swap or a taken world brings the entries in
/// (`HoldAt::Lacking`): `Some(FETCH_WAIT)`, answered `NotYet`, while what brings them in is in flight; `None`,
/// answered `NotHeld`, otherwise. Nothing this machine knows of brings them in then: a fetch given up or failed, an
/// author's later entry above a fetch of theirs that failed (`BelowBase` is raised again only lower). Never an open-ended `NotYet`.
pub fn lacking_answer(why: pe_seams::Lacking, flight: InFlight) -> Option<Duration> {
    let brings = match why {
        // A history fetch's swap, or a world taken, imports what the world lacks.
        pe_seams::Lacking::Entries => flight.fetch,
        // A world taken (the catch-up's), or a history fetch: its job's start clears the lost re-run, and the job
        // re-runs from the image's base (@engine-architect's Low on e1fa90c80).
        pe_seams::Lacking::LostRerun => flight.fetch || flight.catchup,
        // A module counted gone stays gone until an import: a world taken, or a history fetch's swap.
        pe_seams::Lacking::ModuleGone => flight.fetch,
    };
    brings.then_some(FETCH_WAIT)
}

/// Nobody else here may be able to give what a donor's world lacks ([`left_alone`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alone {
    /// Somebody here was heard a moment ago.
    No,
    /// Nobody was, and it isn't sure yet that nobody will be: whoever asks is told to ask again.
    Maybe,
    /// Nobody is left who could.
    Yes,
}

/// A player not heard for this long may be gone, crashed perhaps ([`Alone::Maybe`]).
pub const QUIET_AFTER: Duration = Duration::from_secs(5);
/// Not heard for this long, they count as gone here.
pub const GONE_AFTER: Duration = Duration::from_secs(30);
/// Nor before somebody has been asking for this long: a machine back from a dropout of its own has heard nobody either, and
/// the first to ask may link to it before the others do.
pub const ASKED_FOR: Duration = Duration::from_secs(10);
/// How far apart two asks may be to count as one: whoever joins asks every player who counts as a member, the crashed ones too,
/// and waits [`ASK_LIMIT`] for each before it asks here again. Well below [`GONE_AFTER`]: a machine that was itself cut off
/// between two asks hasn't heard the others for that long either, and mustn't take them for gone (@world-chunks).
pub const ASKS_APART: Duration = Duration::from_secs(20);

/// Whether anybody else could still give what this machine's world lacks. `unheard`: how long each other present player hasn't
/// been heard (`None`: never), those who are only joining aside. `asked`: how long somebody has been asking for this
/// machine's world.
pub fn left_alone(unheard: impl IntoIterator<Item = Option<Duration>>, asked: Duration) -> Alone {
    let least = unheard.into_iter().map(|d| d.unwrap_or(Duration::MAX)).min();
    match least {
        None => Alone::Yes,
        Some(d) if d < QUIET_AFTER => Alone::No,
        Some(d) if d < GONE_AFTER || asked < ASKED_FOR => Alone::Maybe,
        Some(_) => Alone::Yes,
    }
}

/// Why an offer isn't taken ([`check_offer`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferCheck {
    /// For another line than this session's.
    OtherLine,
    /// The frame signature doesn't bind this image to its donor (pe-agree's reason).
    Sig(OfferRefused),
    /// A head's chain id doesn't derive from its line, author and nonce.
    NotTheAuthors(ChainId),
}

/// An offer that passed [`check_offer`]: the frame and heads the joiner's agreement starts from (its table comes from
/// the imported world), and the signature it was offered with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedImage {
    pub donor: MemberKey,
    pub frame: Frame,
    pub root: Hash,
    pub heads: Vec<ChainHead>,
    /// Each head's chain nonce, checked against the chain and its author.
    pub nonces: Vec<(ChainId, Nonce)>,
    pub sig: FrameSig,
}

/// Check `donor`'s offer `at` on line `line` (module doc). The authors first, since `offered`'s digest doesn't cover
/// them.
/// (M2 F6, @fable-reviewer's question 9) The entries `source` holds that the image `c` leaves out though they are
/// stamped below its frame: a world taken from it would lack them for good (its job is fed from the image's frame up).
/// `None` when there are none, or the source can't tell.
/// Not counted: entries on the chains `but` (M3 A8, 1c-4), which a joiner waits for and goes on lacking if the world
/// taken has only others of them.
pub fn lacks_held(
    c: &CheckedImage,
    source: &dyn pe_seams::EntrySource,
    but: &std::collections::BTreeSet<ChainId>,
) -> Option<usize> {
    let past = source.entries_past(&c.heads, c.frame)?;
    Some(past.iter().filter(|(chain, _, _)| !but.contains(chain)).count()).filter(|n| *n > 0)
}

pub fn check_offer(
    line: LineId,
    donor: MemberKey,
    at: &ImageAt,
    verifier: &dyn Verifier,
) -> Result<CheckedImage, OfferCheck> {
    if at.line != line {
        return Err(OfferCheck::OtherLine);
    }
    for (head, nonce) in &at.heads {
        if ChainId::new(line, head.author, *nonce) != head.chain {
            return Err(OfferCheck::NotTheAuthors(head.chain));
        }
    }
    let heads: Vec<ChainHead> = at.heads.iter().map(|(h, _)| *h).collect();
    let nonces = at.heads.iter().map(|(h, n)| (h.chain, *n)).collect();
    let sig = offered(line, &at.sig, donor, at.frame, at.root, &heads, verifier).map_err(OfferCheck::Sig)?;
    Ok(CheckedImage { donor, frame: at.frame, root: at.root, heads, nonces, sig })
}

/// What the simulation thread does next for a join ([`Joiner`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinerAct {
    /// Ask `from` for its image at or below `at_or_below`, and at or above `at_least` (a join's: its `Admit`'s
    /// stamp; `Diverge::ask_image`).
    Ask { from: MemberKey, at_or_below: Frame, at_least: Option<Frame> },
    /// Take `donor`'s offer: pe-diverge pulls and imports it (`Diverge::accept_offer`).
    Accept { donor: MemberKey },
    /// Refuse `donor`'s offer (`Diverge::refuse_offer`).
    Refuse { donor: MemberKey },
    /// The image is in at `frame`: read the member table from the imported world and start agreement there
    /// (`Agreement::rebase`), then tell the inviter (`JoinImported`). `nonces` are the heads' chain nonces, checked:
    /// kept, so this member can serve images of those chains in its turn.
    Rebase { frame: Frame, heads: Vec<ChainHead>, nonces: Vec<(ChainId, Nonce)> },
    /// (Regions, step 2) What lies around this player is in at `frame`, and the rest of the same image still comes: start
    /// there as for `Rebase`, and go on with the fetch ([`crate::entering`]).
    Enter { frame: Frame, heads: Vec<ChainHead>, nonces: Vec<(ChainId, Nonce)> },
    /// (Regions) It is a domain of cells, of which nobody has everything: a join starts with what every part has
    /// ([`crate::part_start`]).
    Parts,
    /// No donor could give this machine the world: the join fails, saying why.
    Failed(String),
}

/// Where a [`Joiner`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinerState {
    /// An ask is out to a donor.
    Asking,
    /// The donor asked said not yet (`Busy`, `NotPresent`): it is asked again at `until` ([`Joiner::tick`]).
    Waiting {
        until: Frame,
    },
    /// An offer passed the checks and pe-diverge imports it.
    Importing,
    /// The image is in ([`JoinerAct::Rebase`] went out).
    Imported,
    Failed,
}

/// A joiner's image fetch, sans I/O (module doc): the donors in the order to try them, each tried once.
#[derive(Clone, Debug)]
pub struct Joiner {
    line: LineId,
    rate_hz: u64,
    order: Vec<MemberKey>,
    tried: usize,
    /// Each donor's signed next-stamp frame, where it announced one.
    next: BTreeMap<MemberKey, Frame>,
    /// A history fetch's frame (design note 6.2, [`Joiner::history`]), or a world taken's ([`Joiner::take`]): every
    /// holder is asked at or below it.
    fixed: Option<Frame>,
    /// Whether a holder silent for [`ASK_LIMIT`], or lost partway, is passed over for good ([`Joiner::take`]), not deferred
    /// and asked again.
    pass_silent: bool,
    /// Whether `fixed` moves up between two asks ([`Joiner::ask_up_to`]): a take's does, a history fetch's never.
    follows: bool,
    /// A patient take ([`Joiner::take`]): until when a `NotYet` starts a holder's `T_join` again.
    patient_until: Option<Frame>,
    /// The offers of each holder a patient take turned down ([`SHORT_TRIES`]).
    short: BTreeMap<MemberKey, u32>,
    /// The members merging an absent player's work ([`Joiner::set_merging`]).
    merging: BTreeSet<MemberKey>,
    /// (Fix (a)) A join's `Admit` stamp, which the image must be at or above, and the cut grid's step in frames
    /// ([`Joiner::start_above`]).
    floor: Option<(Frame, u64)>,
    /// Each donor's first `NotYet`, or the ask its first silence went unanswered, for [`crate::join::T_JOIN`]. Kept
    /// across a deferral, so a donor's `T_join` never restarts when it is asked again. Once it was lost partway, its
    /// `lost` frame.
    not_yet: BTreeMap<MemberKey, Frame>,
    /// About when each donor lost partway first went silent ([`Joiner::lost`]).
    lost: BTreeMap<MemberKey, Frame>,
    /// The donors that have said `NotYet`; `not_yet` also has those that were only silent.
    said_not_yet: BTreeSet<MemberKey>,
    /// Donors deferred by a long `NotYet` ([`Joiner::not_yet`]), each with the frame it is due to be asked again (its
    /// estimate clamped to [`NOT_YET_WAIT`]): still askable, never given up on.
    deferred: Vec<(MemberKey, Frame)>,
    /// (The deferred-donor item) The donors whose ask stands in pe-diverge (`Diverge::ask_image` keeps one per donor
    /// until it offers, refuses or is declined): a deferred donor's offer is taken as the asked donor's would be, and a
    /// donor given up is declined (`JoinerAct::Refuse`), so its offer never sits in pe-diverge's hand.
    standing: BTreeSet<MemberKey>,
    asked: Option<MemberKey>,
    /// The joiner's present as it began, when the donors' next-stamp frames (`next`) were read.
    began: Frame,
    /// When the ask out now went (the joiner's present then), for [`ASK_LIMIT`].
    asked_at: Frame,
    /// Each donor's `Busy` answers so far, and the frame of its first `NotPresent`.
    busy: BTreeMap<MemberKey, u32>,
    not_present: BTreeMap<MemberKey, Frame>,
    taken: Option<CheckedImage>,
    state: JoinerState,
    /// Why each donor tried wasn't used, in order: the join's log, and evidence when a donor sent a wrong image.
    pub refused: Vec<(MemberKey, String)>,
}

impl Joiner {
    /// A joiner on `line` at `rate_hz`, with the donors in the order to try them (`Agreement::donors`), asking the
    /// first now.
    pub fn start(
        line: LineId,
        rate_hz: u64,
        donors: Vec<(MemberKey, Option<Frame>)>,
        present: Frame,
    ) -> (Joiner, Vec<JoinerAct>) {
        Joiner::new(line, rate_hz, donors, None, None, present, BTreeSet::new())
    }

    /// (Fix (a), @engine-architect's ruling) A join whose image must be at or above its `Admit`, stamped at `admit`,
    /// on a cut grid of `cut_every` frames: each donor is asked at or below the later of its next stamp less
    /// [`BASE_BACK`] and the first grid frame [`ABOVE_ADMIT`] past the `Admit`, so the image holds this machine's
    /// membership and hands, and no hole in the inviter's chain lies below them. One of `merging`
    /// ([`Joiner::set_merging`]) is asked for its newest state.
    pub fn start_above(
        line: LineId,
        rate_hz: u64,
        donors: Vec<(MemberKey, Option<Frame>)>,
        admit: Frame,
        cut_every: u64,
        present: Frame,
        merging: BTreeSet<MemberKey>,
    ) -> (Joiner, Vec<JoinerAct>) {
        Joiner::new(line, rate_hz, donors, None, Some((admit, cut_every.max(1))), present, merging)
    }

    fn new(
        line: LineId,
        rate_hz: u64,
        donors: Vec<(MemberKey, Option<Frame>)>,
        fixed: Option<Frame>,
        floor: Option<(Frame, u64)>,
        present: Frame,
        merging: BTreeSet<MemberKey>,
    ) -> (Joiner, Vec<JoinerAct>) {
        let next = donors.iter().filter_map(|(k, f)| f.map(|f| (*k, f))).collect();
        let mut order: Vec<MemberKey> = Vec::new();
        for (k, _) in donors {
            if !order.contains(&k) {
                order.push(k);
            }
        }
        let mut j = Joiner {
            line,
            rate_hz,
            order,
            tried: 0,
            next,
            fixed,
            pass_silent: false,
            follows: false,
            patient_until: None,
            short: BTreeMap::new(),
            merging,
            floor,
            not_yet: BTreeMap::new(),
            lost: BTreeMap::new(),
            said_not_yet: BTreeSet::new(),
            deferred: Vec::new(),
            standing: BTreeSet::new(),
            asked: None,
            began: present,
            asked_at: present,
            busy: BTreeMap::new(),
            not_present: BTreeMap::new(),
            taken: None,
            state: JoinerState::Asking,
            refused: Vec::new(),
        };
        let acts = j.ask_next(present);
        (j, acts)
    }

    /// (M2 F6) A world taken for pe-diverge (a desync's step 2 or 3): `holders` asked in order, each at or below
    /// `bound`, this member's live frame (`Sim`'s `take_bound`), and with `at_least` (the
    /// desync's frame) at or above it. Fetched as a history fetch: its image
    /// becomes a re-run job's base.
    /// A `patient` one asks a silent holder again, as a history fetch does, until `T_join`: for a machine that knows its
    /// world lacks something, a world taken is the only way back, and the others may be busy with the same late actions
    /// for longer than [`ASK_LIMIT`].
    #[allow(clippy::too_many_arguments)]
    pub fn take(
        line: LineId,
        rate_hz: u64,
        holders: Vec<MemberKey>,
        at_least: Option<Frame>,
        cut_every: u64,
        bound: Frame,
        patient: bool,
        present: Frame,
    ) -> (Joiner, Vec<JoinerAct>) {
        let donors = holders.into_iter().map(|k| (k, None)).collect();
        let floor = at_least.map(|f| (f, cut_every.max(1)));
        let (j, acts) = Joiner::new(line, rate_hz, donors, Some(bound), floor, present, BTreeSet::new());
        let until = Frame(present.0.saturating_add(j.frames(TAKE_PATIENCE)));
        (Joiner { pass_silent: !patient, follows: true, patient_until: patient.then_some(until), ..j }, acts)
    }

    /// The newest frame a take may ask for now, for its next ask, whatever it is for: a holder that has just re-run a
    /// stretch can't give a state in it for a while (`NotYet`), but a newer one, and later it keeps none that old. A holder
    /// counts on this: it says `NotYet` where only a newer ask will ever fit. Never lower than before, and the lower bound
    /// stays, so an offer for an earlier ask still fits.
    pub fn ask_up_to(&mut self, bound: Frame) {
        if self.follows {
            self.fixed = self.fixed.map(|f| f.max(bound));
        }
    }

    /// (M2 F5 D; design note 6.2) A history fetch: this member holds an action stamped at `at`, below its base, so
    /// it asks `holders` in order (the action's author first) for an image at or below `at`, with the actions from
    /// there, and re-bases where the image is. The checks and the moves to the next holder are the join's; the ask's
    /// limits count from `present`, this member's present now, never from `at` (@fable-reviewer). A silent holder is asked
    /// again as a join's donor is, until `T_join`: after an absence every holder may be busy with the same late actions'
    /// re-run at once, and a fetch that gives up tells the player that nobody has its history.
    pub fn history(
        line: LineId,
        rate_hz: u64,
        holders: Vec<MemberKey>,
        at: Frame,
        present: Frame,
    ) -> (Joiner, Vec<JoinerAct>) {
        let holders = holders.into_iter().map(|k| (k, None)).collect();
        Joiner::new(line, rate_hz, holders, Some(at), None, present, BTreeSet::new())
    }

    pub fn state(&self) -> JoinerState {
        self.state
    }

    /// The members that say they are merging an absent player's work now ([`crate::merging`]).
    pub fn set_merging(&mut self, who: BTreeSet<MemberKey>) {
        self.merging = who;
    }

    /// The donor asked now, if an ask is out.
    pub fn asked(&self) -> Option<MemberKey> {
        self.asked
    }

    /// The frame to ask `donor` at (module doc).
    fn at_or_below(&self, donor: MemberKey, present: Frame) -> Frame {
        if let Some(at) = self.fixed {
            return at;
        }
        let long = |first: &Frame| present.0 >= first.0.saturating_add(self.frames(ASKED_FOR));
        let long = self.said_not_yet.contains(&donor) && self.not_yet.get(&donor).is_some_and(long);
        let (waited, back) = if long { (present.0.saturating_sub(self.began.0), NEWEST_BACK) } else { (0, BASE_BACK) };
        let from = self.next.get(&donor).map_or(present.0, |next| next.0.saturating_add(waited));
        let bound = from.saturating_sub(self.frames(back));
        match self.floor {
            // At least the first grid frame `ABOVE_ADMIT` past the `Admit`: the window then holds a grid frame.
            // The stamp is a remote member's word (`JoinAdmitted`): near `u64::MAX` the round-up would overflow, and
            // `next_multiple_of` panics on that in every build (@neon-reviewer's High 1). Checked, the bound sticks at
            // the top grid frame, which no donor reaches, so such a join waits out `T_join`.
            Some((admit, grid)) => {
                let grid = grid.max(1);
                let up = admit.0.saturating_add(self.frames(ABOVE_ADMIT));
                let up = up.checked_next_multiple_of(grid).unwrap_or(u64::MAX / grid * grid);
                // (M3 A8, 1c-4) A member that is merging an absent player's work serves its live world, of which it keeps
                // few states back: one asked a few seconds after the `Admit` has none left in that second.
                // It keeps no more than its on-loop window, up to a second, so it is asked for its newest.
                Frame(bound.max(up).max(if self.merging.contains(&donor) { present.0 } else { 0 }))
            }
            None => Frame(bound),
        }
    }

    fn ask_next(&mut self, present: Frame) -> Vec<JoinerAct> {
        self.asked = None;
        self.taken = None;
        let Some(&from) = self.order.get(self.tried) else {
            // The order used up: the deferred donor due first (ties in the order's order) is asked again when due.
            // With every donor deferred, two lagging donors are asked in turn, each about every 4 s: deliberate, since
            // a `NotYet` costs a donor no re-step and neither donor's estimate is trusted (@engine-architect).
            let at = |k: &MemberKey| self.order.iter().position(|o| o == k).unwrap_or(usize::MAX);
            let first = (self.deferred.iter().enumerate()).min_by_key(|(_, (k, due))| (*due, at(k))).map(|(i, _)| i);
            if let Some(i) = first {
                let (k, due) = self.deferred.remove(i);
                if due > present {
                    self.asked = Some(k);
                    self.state = JoinerState::Waiting { until: due };
                    return Vec::new();
                }
                return self.ask(k, present);
            }
            self.state = JoinerState::Failed;
            let why = match self.refused.last() {
                Some((_, why)) => format!("no member could give this machine the world (the last: {why})"),
                None => "no member could give this machine the world".into(),
            };
            return vec![JoinerAct::Failed(why)];
        };
        self.tried += 1;
        self.ask(from, present)
    }

    /// Ask `from` (again).
    fn ask(&mut self, from: MemberKey, present: Frame) -> Vec<JoinerAct> {
        self.standing.insert(from);
        self.asked = Some(from);
        self.asked_at = present;
        self.state = JoinerState::Asking;
        let at_least = self.floor.map(|(admit, _)| admit);
        vec![JoinerAct::Ask { from, at_or_below: self.at_or_below(from, present), at_least }]
    }

    fn frames(&self, d: Duration) -> u64 {
        u64::try_from(d.as_micros().saturating_mul(u128::from(self.rate_hz)).div_ceil(1_000_000)).unwrap_or(u64::MAX)
    }

    /// Each tick: an ask unanswered for [`ASK_LIMIT`] defers a join's donor or a history fetch's holder and asks the next
    /// (or the same again, alone), and passes a world taken's holder over; a wait that is over asks its donor again.
    pub fn tick(&mut self, present: Frame) -> Vec<JoinerAct> {
        let Some(donor) = self.asked else { return Vec::new() };
        match self.state {
            // Silent for ASK_LIMIT: deferred like a far-behind donor, never given up (a donor whose hold job runs long
            // on a loaded machine sends nothing until it ends; the session-row flake). Its next ask is ASK_LIMIT after
            // the last at the soonest: due now, in the same queue. pe-diverge keeps one standing ask per asker, so a
            // re-ask while its hold is pending starts no second job; its ask stands on the joiner's side too, so an
            // offer that comes while another donor is asked is taken (the deferred-donor item). `T_join` from its first
            // silence or `NotYet` gives it up. A history fetch's holders too: with no history this member's world parts from
            // the others', and its player is told that nobody has it (GitHub, 2026-12-22: both holders of a loaded machine
            // silent for 5 s, and the fetch gave up). A world taken still passes a silent holder over: a desync's ladder
            // has its own fallbacks, unless this machine knows its world lacks something (a patient take).
            JoinerState::Asking
                if self.pass_silent && present.0 >= self.asked_at.0.saturating_add(self.frames(ASK_LIMIT)) =>
            {
                self.give_up_on(donor, format!("no answer in {} s", ASK_LIMIT.as_secs()), present)
            }
            JoinerState::Asking if present.0 >= self.asked_at.0.saturating_add(self.frames(ASK_LIMIT)) => {
                let first = *self.not_yet.entry(donor).or_insert(self.asked_at);
                if present.0 >= first.0.saturating_add(self.frames(crate::join::T_JOIN)) {
                    let why = format!("no answer for {} s", crate::join::T_JOIN.as_secs());
                    return self.give_up_on(donor, why, present);
                }
                if self.tried < self.order.len() || !self.deferred.is_empty() {
                    self.deferred.push((donor, present));
                    return self.ask_next(present);
                }
                self.ask(donor, present)
            }
            JoinerState::Waiting { until } if present >= until => self.ask(donor, present),
            _ => Vec::new(),
        }
    }

    /// `donor` said not yet: wait and ask it again, or pass it over once it has said so too often or too long.
    fn not_yet(&mut self, donor: MemberKey, why: ImageRefusal, present: Frame) -> Vec<JoinerAct> {
        let wait = match why {
            ImageRefusal::Busy { retry_after_us } => {
                // The wait is the donor's word, off the wire: one longer than an ask may take moves on at once
                // (@neon-reviewer), as an unanswered ask would.
                let after = Duration::from_micros(retry_after_us);
                if after > ASK_LIMIT {
                    let why = format!("it was busy for {} s, past the ask limit", after.as_secs());
                    return self.give_up_on(donor, why, present);
                }
                let n = self.busy.entry(donor).or_insert(0);
                *n += 1;
                if *n > BUSY_TRIES {
                    return self.give_up_on(donor, format!("it was busy {BUSY_TRIES} times"), present);
                }
                self.frames(after).max(1)
            }
            ImageRefusal::NotPresent => {
                let first = *self.not_present.entry(donor).or_insert(present);
                if present.0 >= first.0.saturating_add(self.frames(NOT_PRESENT_FOR)) {
                    let why = format!("it didn't count this machine as present for {} s", NOT_PRESENT_FOR.as_secs());
                    return self.give_up_on(donor, why, present);
                }
                self.frames(NOT_PRESENT_EVERY).max(1)
            }
            ImageRefusal::InParts if self.floor.is_some() => {
                self.state = JoinerState::Failed;
                let mut acts = self.decline(donor);
                acts.push(JoinerAct::Parts);
                return acts;
            }
            ImageRefusal::NotHeld | ImageRefusal::InParts => {
                return self.give_up_on(donor, format!("it refused: {why:?}"), present);
            }
            // (Fix (a), @engine-architect) Nothing at or above the `Admit` within the donor's bound yet: progress, not
            // a refusal. Waited out as told (clamped), counted against nothing, until `T_join` from the donor's first.
            // A donor that says it is more than ASK_LIMIT from there, while another is left to ask, is deferred and
            // the next asked now (the session-row flake: a member that had just joined, 30 s behind, was waited on
            // while a current one went unasked). Each donor's `T_join` runs from its own first `NotYet` and never
            // restarts, so a join waits at most `T_join` plus the stagger between the donors' first asks.
            ImageRefusal::NotYet { retry_after_us } => {
                self.at_work(donor, present);
                let first = *self.not_yet.entry(donor).or_insert(present);
                if present.0 >= first.0.saturating_add(self.frames(crate::join::T_JOIN)) {
                    let why = format!(
                        "it held nothing past this machine's admission for {} s",
                        crate::join::T_JOIN.as_secs()
                    );
                    return self.give_up_on(donor, why, present);
                }
                let estimate = Duration::from_micros(retry_after_us);
                let wait = self.frames(estimate.clamp(NOT_YET_WAIT.0, NOT_YET_WAIT.1)).max(1);
                if estimate > ASK_LIMIT && (self.tried < self.order.len() || !self.deferred.is_empty()) {
                    self.deferred.push((donor, Frame(present.0.saturating_add(wait))));
                    return self.ask_next(present);
                }
                wait
            }
        };
        self.state = JoinerState::Waiting { until: Frame(present.0.saturating_add(wait)) };
        Vec::new()
    }

    /// The offer just taken from `donor` is refused after all (the embedding's own check, `why`): the next member is
    /// asked.
    pub fn refuse_taken(&mut self, donor: MemberKey, why: String, present: Frame) -> Vec<JoinerAct> {
        self.taken = None;
        self.standing.insert(donor);
        if self.patient_until.is_some() {
            let n = self.short.entry(donor).or_insert(0);
            *n += 1;
            if *n < SHORT_TRIES {
                let mut acts = self.decline(donor);
                self.deferred.push((donor, Frame(present.0.saturating_add(self.frames(NOT_YET_WAIT.1)))));
                acts.extend(self.ask_next(present));
                return acts;
            }
        }
        self.give_up_on(donor, why, present)
    }

    /// `donor` said `NotYet`, however late: for a patient take its `T_join` starts again, until [`TAKE_PATIENCE`] is over.
    fn at_work(&mut self, donor: MemberKey, present: Frame) {
        self.said_not_yet.insert(donor);
        if self.patient_until.is_some_and(|until| present < until) {
            self.not_yet.insert(donor, present);
        }
    }

    /// The offer taken, once its checks passed, until the import ends.
    pub fn taken(&self) -> Option<&CheckedImage> {
        self.taken.as_ref()
    }

    fn give_up_on(&mut self, donor: MemberKey, why: String, present: Frame) -> Vec<JoinerAct> {
        self.refused.push((donor, why));
        let mut acts = self.decline(donor);
        acts.extend(self.ask_next(present));
        acts
    }

    /// `donor`, whose image was coming in, went silent or let its serve go: its game may only have frozen, so it is asked
    /// again, any other donor left first, until `T_join` from about when it went silent.
    fn lost(&mut self, donor: MemberKey, why: LostWhy, present: Frame) -> Vec<JoinerAct> {
        // pe-diverge reports a silence once it has lasted as long as an ask is waited for.
        let since = Frame(present.0.saturating_sub(self.frames(ASK_LIMIT)));
        let first = *self.lost.entry(donor).or_insert(since);
        if present.0 >= first.0.saturating_add(self.frames(crate::join::T_JOIN)) {
            return self.give_up_on(donor, format!("it stopped serving its image: {why}"), present);
        }
        // Not its first `NotYet`, which may be from before a long download.
        self.not_yet.insert(donor, first);
        self.taken = None;
        if self.tried < self.order.len() || !self.deferred.is_empty() {
            self.deferred.push((donor, present));
            return self.ask_next(present);
        }
        self.ask(donor, present)
    }

    /// Decline `donor` in pe-diverge if its ask stands (@engine-architect: every offer put in hand ends in an accept or
    /// a decline, so none blocks a later one).
    fn decline(&mut self, donor: MemberKey) -> Vec<JoinerAct> {
        if self.standing.remove(&donor) { vec![JoinerAct::Refuse { donor }] } else { Vec::new() }
    }

    /// `donor` may hand its offer in now: the donor asked (or waited on), or one deferred, while no offer is taken.
    fn takes_offer_from(&self, donor: MemberKey) -> bool {
        matches!(self.state, JoinerState::Asking | JoinerState::Waiting { .. })
            && (self.asked == Some(donor) || self.deferred.iter().any(|(k, _)| *k == donor))
    }

    /// pe-diverge's event `ev` ([`ImageEvent`]). An offer is taken from the donor asked or waited on, or from one
    /// deferred, whose ask still stands (the deferred-donor item); any other offer is declined. Other events about a
    /// donor not asked now, and the donor side's, are ignored.
    pub fn on_event(&mut self, ev: &ImageEvent, verifier: &dyn Verifier, present: Frame) -> Vec<JoinerAct> {
        match (ev, self.state) {
            (ImageEvent::Offered { donor, at }, _) if self.takes_offer_from(*donor) => {
                let donor = *donor;
                self.standing.remove(&donor);
                match check_offer(self.line, donor, at, verifier) {
                    Ok(c) => {
                        // pe-diverge drops the other asks at the accept.
                        self.standing.clear();
                        self.deferred.retain(|(k, _)| *k != donor);
                        self.asked = Some(donor);
                        self.taken = Some(c);
                        self.state = JoinerState::Importing;
                        vec![JoinerAct::Accept { donor }]
                    }
                    Err(why) => {
                        let why = format!("its offer failed the checks: {why:?}");
                        if self.asked == Some(donor) {
                            let mut acts = vec![JoinerAct::Refuse { donor }];
                            acts.extend(self.give_up_on(donor, why, present));
                            return acts;
                        }
                        // A deferred donor's: it is given up, and the ask out now goes on.
                        self.deferred.retain(|(k, _)| *k != donor);
                        self.refused.push((donor, why));
                        vec![JoinerAct::Refuse { donor }]
                    }
                }
            }
            (ImageEvent::Offered { donor, .. }, _) => {
                self.standing.remove(donor);
                vec![JoinerAct::Refuse { donor: *donor }]
            }
            (ImageEvent::Refused { donor, why }, JoinerState::Asking) if self.asked == Some(*donor) => {
                self.standing.remove(donor);
                self.not_yet(*donor, *why, present)
            }
            // pe-diverge ended that donor's ask: a deferred donor is asked again when due.
            (ImageEvent::Refused { donor, why }, _) => {
                self.standing.remove(donor);
                if matches!(why, ImageRefusal::NotYet { .. }) && self.deferred.iter().any(|(k, _)| k == donor) {
                    self.at_work(*donor, present);
                }
                Vec::new()
            }
            (ImageEvent::Entered { donor, frame }, JoinerState::Importing) if self.asked == Some(*donor) => {
                match self.taken.as_ref().filter(|c| c.frame == *frame) {
                    Some(c) => {
                        vec![JoinerAct::Enter { frame: c.frame, heads: c.heads.clone(), nonces: c.nonces.clone() }]
                    }
                    None => Vec::new(),
                }
            }
            (ImageEvent::Imported { donor, frame, root }, JoinerState::Importing) if self.asked == Some(*donor) => {
                let Some(c) = self.taken.take() else { return Vec::new() };
                if c.frame != *frame || c.root != *root {
                    let why = format!("it imported frame {} with another root than signed", frame.0);
                    return self.give_up_on(*donor, why, present);
                }
                self.state = JoinerState::Imported;
                vec![JoinerAct::Rebase { frame: c.frame, heads: c.heads, nonces: c.nonces }]
            }
            // Silent partway, or its serve gone: asked again ([`Joiner::lost`]). A world taken has its ladder's own
            // fallbacks, as for a silent holder.
            (ImageEvent::Lost { donor, why: why @ (LostWhy::Silent | LostWhy::NotHeld) }, JoinerState::Importing)
                if self.asked == Some(*donor) && !self.pass_silent =>
            {
                self.lost(*donor, *why, present)
            }
            // It stayed busy, or sent parts that failed their proofs: its fault, as a wrong root is (@diverge-eng's
            // bodies, 165b9d1f1).
            (ImageEvent::Lost { donor, why }, JoinerState::Importing) if self.asked == Some(*donor) => {
                self.give_up_on(*donor, format!("it stopped serving its image: {why}"), present)
            }
            (ImageEvent::ImportFailed { donor, error }, JoinerState::Importing) if self.asked == Some(*donor) => {
                match error {
                    ImportError::RootMismatch { got } => {
                        let why = format!("its image's root {got:?} isn't the root it signed");
                        self.give_up_on(*donor, why, present)
                    }
                    other => {
                        self.state = JoinerState::Failed;
                        self.asked = None;
                        vec![JoinerAct::Failed(format!("this machine couldn't import the world ({other:?})"))]
                    }
                }
            }
            _ => Vec::new(),
        }
    }

    /// `key`'s link dropped: it isn't tried, and if it was being asked, or its offer imported, the next donor is.
    pub fn on_link_down(&mut self, key: MemberKey, present: Frame) -> Vec<JoinerAct> {
        if let Some(i) = self.order[self.tried..].iter().position(|k| *k == key) {
            self.order.remove(self.tried + i);
        }
        self.deferred.retain(|(k, _)| *k != key);
        match self.state {
            JoinerState::Asking | JoinerState::Waiting { .. } | JoinerState::Importing if self.asked == Some(key) => {
                self.give_up_on(key, "its link dropped".into(), present)
            }
            _ => self.decline(key),
        }
    }
}

/// What a donor serves ([`serve`]): the frame, the root, its signature (opaque) and the heads with their nonces.
pub type Served = (Frame, Hash, Vec<u8>, Vec<(ChainHead, Nonce)>);

/// The donor's half (module doc): from what the replica holds at or below the frame asked (`Replica::hold_at`), each
/// head's chain nonce (`Agreement::chain_nonce`) and this member's signature for the frame (`Agreement::offer_sig`),
/// what to serve (`Diverge::serve_image`): the frame, the root, the signature and the heads with their nonces. Nothing
/// held, a head whose nonce this member doesn't hold, or no signature is `NotHeld`: an image the joiner can't check
/// isn't worth sending.
pub fn serve(
    held: Option<(Frame, Hash, Vec<ChainHead>)>,
    nonce: impl Fn(ChainId) -> Option<Nonce>,
    sign: impl FnOnce(SigPoint) -> Option<Vec<u8>>,
) -> Result<Served, ImageRefusal> {
    let (frame, root, heads) = held.ok_or(ImageRefusal::NotHeld)?;
    let with: Vec<(ChainHead, Nonce)> =
        heads.iter().map(|h| nonce(h.chain).map(|n| (*h, n))).collect::<Option<_>>().ok_or(ImageRefusal::NotHeld)?;
    let digest = pe_seams::frames::set_digest(heads.iter().map(|h| (h.chain, h.seq, h.entry)));
    let sig = sign(SigPoint { frame, digest, root }).ok_or(ImageRefusal::NotHeld)?;
    Ok((frame, root, sig, with))
}

/// (M2 F6 E) What a donor's finished hold job gave ([`hold_step`]): the frame it held, nothing, or not yet (its bound
/// was below the ask's `at_least`; fix (a)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldDone {
    Held(Frame),
    Nothing,
    NotYet {
        retry_after_frames: u64,
    },
    /// (F5 follow-ups piece 4) The job's answer no longer stands: the state changed under it (`HoldAt::Stale`).
    Stale,
}

/// (M2 F6 E) What a donor does in a tick with the askers waiting on its pending hold ([`hold_step`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldStep {
    /// The job still runs: these askers, whose asks still stand, keep waiting.
    Wait(Vec<MemberKey>),
    /// The job still runs and no ask is left to answer: it is dropped (`Replica::cancel_hold`).
    Cancel,
    /// The job is done. `serve` are answered with its state first, so no new hold releases it before a serve names it.
    /// `refuse` (`NotHeld`) and `not_yet` (`NotYet`, after `retry_after_frames`) are the asks the job's own bounds
    /// cover, which a hold of theirs would answer the same way. Each of `fresh`, an ask the result doesn't settle (the
    /// held frame doesn't fit it, or its bounds are wider than the job's), gets a hold at its own bounds, lowest first.
    Done {
        serve: Vec<MemberKey>,
        refuse: Vec<MemberKey>,
        not_yet: Vec<MemberKey>,
        retry_after_frames: u64,
        fresh: Vec<(MemberKey, Frame, Option<Frame>)>,
    },
}

/// (M2 F6 E, @engine-architect's ruling on the donor's hitch and its precisions) The donor's step for the askers
/// waiting on its pending hold, whose re-step runs off the simulation thread. `done` is what the job gave, `None`
/// while it runs; `job` its own bounds (`at_or_below`, `at_least`); `open` each waiter whose ask still stands
/// (`Diverge::image_ask`) with its bounds now, a newer ask's if it was replaced. A held frame fits an ask at or below
/// its `at_or_below` and at or above its `at_least` (fix (a)). Nothing held, or not yet, settles only the asks the
/// job's bounds cover (a bound no higher, an `at_least` no lower): any other waiter, one that came during the job
/// with wider bounds, gets a hold of its own (@neon-reviewer's High 2), never another asker's refusal.
pub fn hold_step(
    done: Option<HoldDone>,
    job: (Frame, Option<Frame>),
    open: Vec<(MemberKey, Frame, Option<Frame>)>,
) -> HoldStep {
    let covered = |b: Frame, least: Option<Frame>| b <= job.0 && least.unwrap_or(Frame(0)) >= job.1.unwrap_or(Frame(0));
    let (settled, mut fresh): (Vec<_>, Vec<_>) = match done {
        None if open.is_empty() => return HoldStep::Cancel,
        None => return HoldStep::Wait(open.into_iter().map(|(k, _, _)| k).collect()),
        Some(HoldDone::Held(f)) => open.into_iter().partition(|(_, b, least)| *b >= f && least.is_none_or(|l| f >= l)),
        Some(HoldDone::Nothing | HoldDone::NotYet { .. }) => open.into_iter().partition(|(_, b, l)| covered(*b, *l)),
        // (F5 follow-ups piece 4, @design-reviewer's LN2) The state changed under the job (an import): its answer says
        // nothing of what is held now, so every waiter is held again at its own bounds, never refused for it. Bounded:
        // a hold goes stale again only if another import changes the state under it (@engine-architect).
        Some(HoldDone::Stale) => (Vec::new(), open),
    };
    fresh.sort_by_key(|(_, b, _)| *b);
    let keys: Vec<MemberKey> = settled.into_iter().map(|(k, _, _)| k).collect();
    let (mut serve, mut refuse, mut not_yet, mut retry_after_frames) = (Vec::new(), Vec::new(), Vec::new(), 0);
    match done {
        Some(HoldDone::Held(_)) => serve = keys,
        Some(HoldDone::NotYet { retry_after_frames: r }) => (not_yet, retry_after_frames) = (keys, r),
        _ => refuse = keys,
    }
    HoldStep::Done { serve, refuse, not_yet, retry_after_frames, fresh }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_agree::codec::frame_sig_signing_bytes;
    use pe_agree::sigs::encode_offered;
    use pe_net_crypto::identity::{Identity, StrictVerifier};
    use pe_seams::{EntryRef, Signer};

    fn line() -> LineId {
        LineId(Hash([7; 32]))
    }

    fn id(n: u8) -> Identity {
        Identity::from_seed(&[n; 32])
    }

    fn head(author: MemberKey, nonce: u8, seq: u64) -> (ChainHead, Nonce) {
        let nonce = [nonce; 32];
        let chain = ChainId::new(line(), author, nonce);
        (ChainHead { chain, author, seq, entry: EntryRef(Hash([nonce[0] + 100; 32])) }, nonce)
    }

    fn sign(signer: &Identity, point: SigPoint) -> Vec<u8> {
        let mut f = FrameSig {
            signer: signer.key(),
            frame: point.frame,
            digest: point.digest,
            root: point.root,
            revision: 0,
            sig: pe_seams::Signature([0; 64]),
        };
        f.sig = signer.sign(&frame_sig_signing_bytes(line(), &f));
        encode_offered(&f)
    }

    /// The offer at frame 1,200, signed by `signer` over `heads`.
    fn offer(signer: &Identity, heads: Vec<(ChainHead, Nonce)>) -> ImageAt {
        let digest = pe_seams::frames::set_digest(heads.iter().map(|(h, _)| (h.chain, h.seq, h.entry)));
        let (frame, root) = (Frame(1_200), Hash([9; 32]));
        ImageAt { line: line(), frame, root, sig: sign(signer, SigPoint { frame, digest, root }), heads, stands: None }
    }

    /// An image from its donor passes, and its heads are what the joiner's agreement starts from. A head whose chain
    /// id doesn't derive from its author is refused before the signature is read, and so are another member's
    /// signature, another root, other heads and another line.
    #[test]
    fn an_image_is_taken_only_with_its_donors_signature_and_its_chains_real_authors() {
        let (a, b) = (id(1), id(2));
        let heads = vec![head(a.key(), 1, 4), head(b.key(), 2, 9)];
        let good = offer(&a, heads.clone());
        let taken = check_offer(line(), a.key(), &good, &StrictVerifier).expect("the donor's own image");
        assert_eq!((taken.donor, taken.frame), (a.key(), Frame(1_200)));
        assert_eq!(taken.heads, heads.iter().map(|(h, _)| *h).collect::<Vec<_>>());

        // B's chain claimed for A: same chain id and nonce, another author. The digest doesn't cover the author.
        let mut stolen = good.clone();
        stolen.heads[1].0.author = a.key();
        let chain = stolen.heads[1].0.chain;
        assert_eq!(check_offer(line(), a.key(), &stolen, &StrictVerifier), Err(OfferCheck::NotTheAuthors(chain)));

        let theirs = offer(&b, heads.clone());
        let refused = |at: &ImageAt| check_offer(line(), a.key(), at, &StrictVerifier);
        assert_eq!(refused(&theirs), Err(OfferCheck::Sig(OfferRefused::NotTheDonors)), "B's signature as A's");
        let mut other_root = good.clone();
        other_root.root = Hash([8; 32]);
        assert_eq!(refused(&other_root), Err(OfferCheck::Sig(OfferRefused::NotThisImage)));
        let mut moved = good.clone();
        moved.heads[0] = head(a.key(), 1, 5);
        assert_eq!(refused(&moved), Err(OfferCheck::Sig(OfferRefused::NotTheseHeads)));
        let mut elsewhere = good.clone();
        elsewhere.line = LineId(Hash([6; 32]));
        assert_eq!(refused(&elsewhere), Err(OfferCheck::OtherLine));
    }

    /// (M2 F6, @fable-reviewer's question 9) A taker that holds an entry stamped below an offered image's frame which
    /// the image's heads leave out refuses the offer (`lacks_held`, then `refuse_taken`), and asks the next member.
    #[test]
    fn an_offer_lacking_an_entry_held_below_its_frame_is_refused_and_the_next_member_asked() {
        struct Holds(Vec<(pe_seams::ChainId, u64, Frame)>);
        impl pe_seams::EntrySource for Holds {
            fn entries_at(&self, _frame: Frame) -> Option<&[pe_seams::SignedEntry]> {
                Some(&[])
            }
            fn kept_from(&self) -> Frame {
                Frame(0)
            }
            fn take_changed_from(&mut self) -> Option<Frame> {
                None
            }
            fn entries_past(&self, _heads: &[ChainHead], below: Frame) -> Option<Vec<(pe_seams::ChainId, u64, Frame)>> {
                Some(self.0.iter().filter(|e| e.2 < below).copied().collect())
            }
        }
        let (a, b) = (id(1), id(2));
        let v = StrictVerifier;
        let p = Frame(5_000);
        let (mut j, _) = Joiner::start(line(), 60, vec![(a.key(), None), (b.key(), None)], p);
        let at = offer(&a, vec![head(a.key(), 1, 4)]);
        let acts = j.on_event(&ImageEvent::Offered { donor: a.key(), at: at.clone() }, &v, p);
        assert_eq!(acts, vec![JoinerAct::Accept { donor: a.key() }]);
        let taken = j.taken().expect("taken").clone();
        let held = Holds(vec![(head(b.key(), 2, 7).0.chain, 7, Frame(1_100))]);
        assert_eq!(lacks_held(&taken, &held, &BTreeSet::new()), Some(1), "an entry at 1,100 below the image's 1,200");
        assert_eq!(
            lacks_held(&taken, &Holds(vec![(head(b.key(), 2, 7).0.chain, 7, Frame(1_300))]), &BTreeSet::new()),
            None
        );
        let acts = j.refuse_taken(a.key(), "it leaves out an entry held here".into(), p);
        assert_eq!(acts[0], JoinerAct::Refuse { donor: a.key() });
        assert!(
            acts.contains(&JoinerAct::Ask { from: b.key(), at_or_below: Frame(4_400), at_least: None }),
            "{acts:?}"
        );
        assert!(j.taken().is_none());
    }

    /// The joiner asks the first donor at its signed next-stamp frame less 10 s (at 60 Hz: 600 frames), or at its own
    /// present less 10 s when the donor announced nothing; takes a good offer and starts from it once imported.
    #[test]
    fn a_joiner_asks_at_the_donor_s_signed_frame_and_starts_from_a_good_image() {
        let (a, b) = (id(1), id(2));
        let (j, acts) = Joiner::start(line(), 60, vec![(a.key(), Some(Frame(3_000))), (b.key(), None)], Frame(5_000));
        assert_eq!(acts, vec![JoinerAct::Ask { from: a.key(), at_or_below: Frame(2_400), at_least: None }]);
        let mut j = j;
        let at = offer(&a, vec![head(a.key(), 1, 4)]);
        let v = StrictVerifier;
        let other = ImageEvent::Offered { donor: b.key(), at: at.clone() };
        assert_eq!(
            j.on_event(&other, &v, Frame(5_000)),
            vec![JoinerAct::Refuse { donor: b.key() }],
            "never asked: declined"
        );
        let acts = j.on_event(&ImageEvent::Offered { donor: a.key(), at: at.clone() }, &v, Frame(5_000));
        assert_eq!((acts, j.state()), (vec![JoinerAct::Accept { donor: a.key() }], JoinerState::Importing));
        let done = ImageEvent::Imported { donor: a.key(), frame: at.frame, root: at.root };
        let heads = vec![at.heads[0].0];
        // With each head's checked nonce, which the joiner keeps to serve images in its turn (@neon-reviewer).
        let nonces = vec![(at.heads[0].0.chain, at.heads[0].1)];
        let want = JoinerAct::Rebase { frame: Frame(1_200), heads, nonces };
        assert_eq!(j.on_event(&done, &v, Frame(5_010)), vec![want]);
        assert_eq!(j.state(), JoinerState::Imported);
        // A donor with no announcement: the joiner's present less 10 s.
        let (_, acts) = Joiner::start(line(), 60, vec![(b.key(), None)], Frame(5_000));
        assert_eq!(acts, vec![JoinerAct::Ask { from: b.key(), at_or_below: Frame(4_400), at_least: None }]);
    }

    /// Each way a donor fails moves on to the next one, each tried once, and says why: a refused ask, an offer that
    /// fails the checks (refused back), an image whose root isn't the signed one, a donor that stops serving its parts
    /// (pe-diverge's `Lost`), a dropped link. A local import
    /// failure fails the join at once (not the donor's fault), and so does running out of donors.
    #[test]
    fn a_donor_that_fails_is_passed_over_and_the_join_fails_only_when_none_is_left() {
        let (a, b, c, d) = (id(1), id(2), id(3), id(4));
        let v = StrictVerifier;
        let p = Frame(5_000);
        let order = vec![(a.key(), None), (b.key(), None), (c.key(), None), (d.key(), None)];
        let (mut j, _) = Joiner::start(line(), 60, order, p);
        let ask = |k: MemberKey| vec![JoinerAct::Ask { from: k, at_or_below: Frame(4_400), at_least: None }];
        let not_held = ImageEvent::Refused { donor: a.key(), why: ImageRefusal::NotHeld };
        assert_eq!(j.on_event(&not_held, &v, p), ask(b.key()));
        let forged = ImageEvent::Offered { donor: b.key(), at: offer(&a, vec![head(a.key(), 1, 4)]) };
        let mut want = vec![JoinerAct::Refuse { donor: b.key() }];
        want.extend(ask(c.key()));
        assert_eq!(j.on_event(&forged, &v, p), want, "A's image offered as B's");
        let at = offer(&c, vec![head(c.key(), 3, 1)]);
        assert_eq!(
            j.on_event(&ImageEvent::Offered { donor: c.key(), at }, &v, p),
            vec![JoinerAct::Accept { donor: c.key() }]
        );
        let wrong =
            ImageEvent::ImportFailed { donor: c.key(), error: ImportError::RootMismatch { got: Hash([1; 32]) } };
        assert_eq!(j.on_event(&wrong, &v, p), ask(d.key()));
        let acts = j.on_link_down(d.key(), p);
        assert!(
            matches!(&acts[..], [JoinerAct::Refuse { .. }, JoinerAct::Failed(_)]),
            "D's link dropped while asked: declined, and no one is left: {acts:?}"
        );
        assert_eq!(j.state(), JoinerState::Failed);
        let why: Vec<&str> = j.refused.iter().map(|(_, w)| w.as_str()).collect();
        assert_eq!(why.len(), 4, "{why:?}");
        assert!(why[2].contains("isn't the root it signed"), "{why:?}");

        // A donor whose parts fail their checks after its offer was taken is given up, and the next one asked.
        let (mut j, _) = Joiner::start(line(), 60, vec![(a.key(), None), (b.key(), None)], p);
        let at = offer(&a, vec![head(a.key(), 1, 4)]);
        let _ = j.on_event(&ImageEvent::Offered { donor: a.key(), at }, &v, p);
        let lost = ImageEvent::Lost { donor: a.key(), why: LostWhy::BadParts };
        assert_eq!(j.on_event(&lost, &v, p), ask(b.key()));
        assert!(j.refused[0].1.contains("stopped serving"), "{:?}", j.refused);

        let (mut j, _) = Joiner::start(line(), 60, vec![(a.key(), None), (b.key(), None)], p);
        let at = offer(&a, vec![head(a.key(), 1, 4)]);
        let _ = j.on_event(&ImageEvent::Offered { donor: a.key(), at }, &v, p);
        let local = ImageEvent::ImportFailed { donor: a.key(), error: ImportError::NotKept };
        assert!(matches!(&j.on_event(&local, &v, p)[..], [JoinerAct::Failed(_)]), "a local failure: B isn't asked");
        // A member whose link dropped before its turn isn't asked.
        let (mut j, _) = Joiner::start(line(), 60, vec![(a.key(), None), (b.key(), None), (c.key(), None)], p);
        assert_eq!(j.on_link_down(b.key(), p), vec![]);
        assert_eq!(
            j.on_event(&ImageEvent::Refused { donor: a.key(), why: ImageRefusal::NotHeld }, &v, p),
            ask(c.key())
        );
    }

    /// (Fix (a), @engine-architect's rulings) A join's image is at or above its `Admit`: each donor is asked at or
    /// below the later of its next stamp less [`BASE_BACK`] and the first grid frame [`ABOVE_ADMIT`] past the
    /// `Admit`, with the `Admit` as `at_least`. A donor's `NotYet` is waited out as told, clamped to
    /// [`NOT_YET_WAIT`], counted against nothing (not `BUSY_TRIES`), until `T_join` from its first `NotYet`: then the
    /// next donor. A history fetch asks with no `at_least`. At 60 Hz on a grid of 6 frames.
    #[test]
    fn a_join_asks_at_or_above_its_admit_and_waits_out_not_yet_until_t_join() {
        let (a, b) = (id(1), id(2));
        let v = StrictVerifier;
        let (admit, p) = (Frame(2_400), Frame(2_500));
        // A announced its next stamp at 2_500: 2_500 - 600 is below the Admit, so the bound is 2_460, rounded up to
        // the grid (2_460 is on it); B announced none: its bound is p - 600, below too.
        let order = vec![(a.key(), Some(Frame(2_500))), (b.key(), None)];
        let (mut j, acts) = Joiner::start_above(line(), 60, order.clone(), admit, 6, p, BTreeSet::new());
        let ask =
            |k: MemberKey, at: u64| vec![JoinerAct::Ask { from: k, at_or_below: Frame(at), at_least: Some(admit) }];
        assert_eq!(acts, ask(a.key(), 2_460));
        let (_, acts) = Joiner::start_above(line(), 60, order.clone(), Frame(2_401), 6, p, BTreeSet::new());
        assert!(
            matches!(acts[..], [JoinerAct::Ask { at_or_below: Frame(2_466), .. }]),
            "rounded up to the grid: {acts:?}"
        );
        // A donor well past the Admit: its own bound stands.
        let (_, acts) =
            Joiner::start_above(line(), 60, vec![(a.key(), Some(Frame(9_000)))], admit, 6, p, BTreeSet::new());
        assert!(matches!(acts[..], [JoinerAct::Ask { at_or_below: Frame(8_400), .. }]), "{acts:?}");
        // NotYet: waited out as told, clamped to [100 ms, 2 s] (6 to 120 frames), far more often than BUSY_TRIES. An
        // estimate up to ASK_LIMIT waits on A; one past it defers A (the next row).
        let not_yet =
            |us: u64| ImageEvent::Refused { donor: a.key(), why: ImageRefusal::NotYet { retry_after_us: us } };
        let mut at = 2_500;
        for (n, us) in [1u64, 500_000, 5_000_000, 1_000, 300_000, 1, 1, 1].into_iter().enumerate() {
            assert_eq!(j.on_event(&not_yet(us), &v, Frame(at)), vec![], "NotYet {n} waits");
            let wait = match us {
                1 | 1_000 => 6,
                5_000_000 => 120,
                us => us * 60 / 1_000_000,
            };
            assert_eq!(j.state(), JoinerState::Waiting { until: Frame(at + wait) }, "NotYet {n}");
            at += wait;
            assert_eq!(j.tick(Frame(at)), ask(a.key(), 2_460));
        }
        // Past T_join (30 s, 1_800 frames) from A's first NotYet: B. A's bound has moved up by then.
        assert_eq!(j.on_event(&not_yet(1), &v, Frame(2_500 + 1_799)), vec![], "inside T_join");
        assert!(matches!(j.tick(Frame(2_500 + 1_805))[..], [JoinerAct::Ask { from, .. }] if from == a.key()));
        assert_eq!(
            j.on_event(&not_yet(1), &v, Frame(2_500 + 1_805)),
            ask(b.key(), 3_705),
            "past T_join: B, at its own bound now"
        );
        assert!(j.refused[0].1.contains("admission"), "{:?}", j.refused);
        // A history fetch asks with no at_least.
        let (_, acts) = Joiner::history(line(), 60, vec![a.key()], Frame(700), Frame(9_000));
        assert_eq!(acts, vec![JoinerAct::Ask { from: a.key(), at_or_below: Frame(700), at_least: None }]);
    }

    /// Successive swaps can keep a donor's join window unavailable. Short retry estimates must
    /// share one budget so the backup can still serve the join.
    ///
    /// For the first ten seconds the donor is asked for the same state again and again. After that it may have started its
    /// world over, with no state from before, so it is asked for its newest, and still at or above the `Admit`. (Seen in the
    /// whole game: a donor that had let go could never serve whoever it had done so for.) Red with the bound left where it
    /// was, and with it still ten seconds back: a donor that started over late then has nothing before `T_join` is over.
    #[test]
    fn repeated_swap_waits_reach_the_backup_at_the_join_budget() {
        let (a, b) = (id(1), id(2));
        let (admit, start) = (Frame(1_140), Frame(1_300));
        let order = vec![(a.key(), Some(start)), (b.key(), Some(start))];
        let (mut j, mut acts) = Joiner::start_above(line(), 60, order, admit, 6, start, BTreeSet::new());
        let ask = |from| vec![JoinerAct::Ask { from, at_or_below: Frame(1_200), at_least: Some(admit) }];
        let wait = ImageEvent::Refused { donor: a.key(), why: ImageRefusal::NotYet { retry_after_us: 1_000_000 } };
        let mut at = start;
        let newer = |f: u64| vec![JoinerAct::Ask { from: a.key(), at_or_below: Frame(f), at_least: Some(admit) }];
        for n in 0..crate::join::T_JOIN.as_secs() {
            assert_eq!(acts, if n < 10 { ask(a.key()) } else { newer(1_300 - 60 + n * 60) }, "after {n} s");
            assert!(j.on_event(&wait, &StrictVerifier, at).is_empty());
            at.0 += 60;
            acts = j.tick(at);
        }
        assert_eq!(acts, newer(1_300 - 60 + 1_800));
        assert_eq!(j.on_event(&wait, &StrictVerifier, at), ask(b.key()));
        let backup = ImageEvent::Offered { donor: b.key(), at: offer(&b, vec![head(b.key(), 2, 4)]) };
        assert_eq!(j.on_event(&backup, &StrictVerifier, at), vec![JoinerAct::Accept { donor: b.key() }]);
        // One that is only silent has started nothing over as far as anybody knows: it is asked for the same state again.
        let alone = vec![(a.key(), Some(start))];
        let (mut j, acts) = Joiner::start_above(line(), 60, alone, admit, 6, start, BTreeSet::new());
        assert_eq!(acts, ask(a.key()));
        for n in 1..6 {
            assert_eq!(j.tick(Frame(start.0 + n * 300)), ask(a.key()), "silent for {} s", n * 5);
        }
    }

    /// (The session-row flake) A donor that says it is more than ASK_LIMIT from the `Admit` is deferred and the next
    /// asked at once; at ASK_LIMIT it is waited on, as before. Once the order is used up, the deferred donor due first
    /// is waited for and asked again, the two far-behind donors in turn, and a re-asked donor's image is taken.
    #[test]
    fn a_donor_far_behind_is_deferred_the_next_asked_at_once_and_the_deferred_asked_again() {
        let (a, b) = (id(1), id(2));
        let v = StrictVerifier;
        let (admit, p) = (Frame(2_400), Frame(2_500));
        let ask = |k: MemberKey| vec![JoinerAct::Ask { from: k, at_or_below: Frame(2_460), at_least: Some(admit) }];
        let not_yet =
            |k: MemberKey, us: u64| ImageEvent::Refused { donor: k, why: ImageRefusal::NotYet { retry_after_us: us } };
        let order = vec![(a.key(), None), (b.key(), None)];
        // At ASK_LIMIT exactly: waited out on A, clamped to 2 s.
        let (mut j, acts) = Joiner::start_above(line(), 60, order.clone(), admit, 6, p, BTreeSet::new());
        assert_eq!(acts, ask(a.key()));
        assert_eq!(j.on_event(&not_yet(a.key(), 5_000_000), &v, p), vec![]);
        assert_eq!((j.asked(), j.state()), (Some(a.key()), JoinerState::Waiting { until: Frame(2_620) }));
        // Past it, with B left to ask: B now, A deferred (due at 2_620).
        let (mut j, _) = Joiner::start_above(line(), 60, order, admit, 6, p, BTreeSet::new());
        assert_eq!(j.on_event(&not_yet(a.key(), 30_000_000), &v, p), ask(b.key()), "B asked at once");
        // B far behind too (due at 2_630): the order is used up, so A, due first, is waited for and asked again.
        assert_eq!(j.on_event(&not_yet(b.key(), 20_000_000), &v, Frame(2_510)), vec![]);
        assert_eq!((j.asked(), j.state()), (Some(a.key()), JoinerState::Waiting { until: Frame(2_620) }));
        assert_eq!(j.tick(Frame(2_619)), vec![]);
        assert_eq!(j.tick(Frame(2_620)), ask(a.key()));
        // A still far behind: B, due at 2_630, next, so the two are asked in turn, never on a spin.
        assert_eq!(j.on_event(&not_yet(a.key(), 25_000_000), &v, Frame(2_620)), vec![]);
        assert_eq!((j.asked(), j.state()), (Some(b.key()), JoinerState::Waiting { until: Frame(2_630) }));
        assert_eq!(j.tick(Frame(2_630)), ask(b.key()));
        // B, asked again, offers its image: taken.
        let at = offer(&b, vec![head(b.key(), 2, 4)]);
        let acts = j.on_event(&ImageEvent::Offered { donor: b.key(), at }, &v, Frame(2_640));
        assert_eq!(acts, vec![JoinerAct::Accept { donor: b.key() }]);
        assert!(j.refused.is_empty(), "a deferral isn't a refusal: {:?}", j.refused);
    }

    /// (The deferred-donor item) A donor deferred for its silence keeps its ask in pe-diverge, so its offer, when its
    /// hold job ends, is taken while the next donor is asked; and one waited on (asked again later, `Waiting`) is taken
    /// too (@engine-architect's Low 2 on 430fadd17). A deferred donor's offer that fails the checks is declined and
    /// given up, and the ask out now goes on. Red with only the donor asked now taken: each offer is declined.
    #[test]
    fn a_deferred_donor_s_offer_is_taken_while_another_is_asked_or_it_is_waited_on() {
        let (a, b) = (id(1), id(2));
        let v = StrictVerifier;
        let p = Frame(5_000);
        let start = || Joiner::start(line(), 60, vec![(a.key(), None), (b.key(), None)], p).0;
        let ask =
            |k: MemberKey, at: u64| vec![JoinerAct::Ask { from: k, at_or_below: Frame(at - 600), at_least: None }];
        let from =
            |k: &Identity, n: u8| ImageEvent::Offered { donor: k.key(), at: offer(k, vec![head(k.key(), n, 4)]) };
        // A silent for 5 s: deferred, B asked. A's hold ends: its offer is taken, though B is the donor asked.
        let mut j = start();
        assert_eq!(j.tick(Frame(5_300)), ask(b.key(), 5_300));
        assert_eq!(j.on_event(&from(&a, 1), &v, Frame(5_310)), vec![JoinerAct::Accept { donor: a.key() }]);
        assert_eq!((j.asked(), j.state()), (Some(a.key()), JoinerState::Importing));
        assert!(j.refused.is_empty(), "{:?}", j.refused);
        // B silent too: the order used up, A is waited on (due at once) and asked again; B, deferred, offers: taken.
        let mut j = start();
        assert_eq!(j.tick(Frame(5_300)), ask(b.key(), 5_300));
        assert_eq!(j.tick(Frame(5_600)), ask(a.key(), 5_600));
        assert_eq!(j.on_event(&from(&b, 2), &v, Frame(5_610)), vec![JoinerAct::Accept { donor: b.key() }]);
        // A far behind (NotYet past ASK_LIMIT) with B left: B asked, A deferred and waited on later; A's own offer
        // while it is waited on (its earlier ask's hold ended) is taken.
        let mut j = start();
        let far = ImageEvent::Refused { donor: a.key(), why: ImageRefusal::NotYet { retry_after_us: 30_000_000 } };
        assert_eq!(j.on_event(&far, &v, p), ask(b.key(), 5_000));
        let far_b = ImageEvent::Refused { donor: b.key(), why: ImageRefusal::NotYet { retry_after_us: 30_000_000 } };
        assert_eq!(j.on_event(&far_b, &v, Frame(5_010)), vec![]);
        assert!(matches!((j.asked(), j.state()), (Some(k), JoinerState::Waiting { .. }) if k == a.key()));
        assert_eq!(j.on_event(&from(&a, 1), &v, Frame(5_020)), vec![JoinerAct::Accept { donor: a.key() }]);
        // A deferred donor's offer that fails the checks (B's image offered as A's): declined and given up, and B, the
        // donor asked now, is still asked.
        let mut j = start();
        assert_eq!(j.tick(Frame(5_300)), ask(b.key(), 5_300));
        let forged = ImageEvent::Offered { donor: a.key(), at: offer(&b, vec![head(b.key(), 2, 4)]) };
        assert_eq!(j.on_event(&forged, &v, Frame(5_310)), vec![JoinerAct::Refuse { donor: a.key() }]);
        assert_eq!((j.asked(), j.state(), j.refused.len()), (Some(b.key()), JoinerState::Asking, 1));
        assert_eq!(j.on_event(&from(&a, 1), &v, Frame(5_320)), vec![JoinerAct::Refuse { donor: a.key() }], "given up");
    }

    /// (The deferred-donor item, @engine-architect's gap) A donor given up is declined in pe-diverge (`Refuse`), so its
    /// standing ask can't put an offer in hand that blocks the next donor's: after `T_join` of silence, and when its
    /// link drops while deferred. A donor whose ask pe-diverge already ended (a refusal) isn't declined again.
    #[test]
    fn a_donor_given_up_or_lost_while_deferred_is_declined() {
        let (a, b) = (id(1), id(2));
        let p = Frame(5_000);
        let (mut j, _) = Joiner::start(line(), 60, vec![(a.key(), None), (b.key(), None)], p);
        // A silent: deferred, B asked; A's link drops: declined, B still asked.
        assert_eq!(j.tick(Frame(5_300)).len(), 1);
        assert_eq!(j.on_link_down(a.key(), Frame(5_310)), vec![JoinerAct::Refuse { donor: a.key() }]);
        assert_eq!((j.asked(), j.state()), (Some(b.key()), JoinerState::Asking));
        assert_eq!(j.on_link_down(a.key(), Frame(5_320)), vec![], "declined once");
        // B refuses NotHeld: pe-diverge ended its ask, so giving it up declines nothing, and the join fails.
        let no = ImageEvent::Refused { donor: b.key(), why: ImageRefusal::NotHeld };
        assert!(matches!(&j.on_event(&no, &StrictVerifier, Frame(5_330))[..], [JoinerAct::Failed(_)]));
    }

    /// (The session-row flake) A donor silent for ASK_LIMIT (its hold job still running on a loaded machine) is
    /// deferred, not given up, and the next asked at once; once the order is used up it is asked again, no sooner than
    /// ASK_LIMIT after its last ask, and its image is taken.
    #[test]
    fn a_silent_donor_is_deferred_asked_again_later_and_its_image_taken() {
        let (a, b) = (id(1), id(2));
        let v = StrictVerifier;
        let p = Frame(5_000);
        let (mut j, _) = Joiner::start(line(), 60, vec![(a.key(), None), (b.key(), None)], p);
        let ask =
            |k: MemberKey, at: u64| vec![JoinerAct::Ask { from: k, at_or_below: Frame(at - 600), at_least: None }];
        // A silent for 5 s: B now, A deferred.
        assert_eq!(j.tick(Frame(5_299)), vec![]);
        assert_eq!(j.tick(Frame(5_300)), ask(b.key(), 5_300), "B asked at once");
        assert!(j.refused.is_empty(), "a silent donor isn't given up: {:?}", j.refused);
        // B silent too: A, due since 5_300 (5 s after its ask), is asked again now.
        assert_eq!(j.tick(Frame(5_600)), ask(a.key(), 5_600));
        // A's pending hold answers now: its image is taken.
        let at = offer(&a, vec![head(a.key(), 1, 4)]);
        let acts = j.on_event(&ImageEvent::Offered { donor: a.key(), at }, &v, Frame(5_610));
        assert_eq!(acts, vec![JoinerAct::Accept { donor: a.key() }]);
        assert!(j.refused.is_empty(), "{:?}", j.refused);
    }

    /// A donor that goes silent while its image comes in, or lets its serve go, is asked again: at once with nobody else to
    /// ask, else after the next donor. It is given up `T_join` (1_800 frames) after it first went silent, whether it says
    /// nothing more or is lost again and again, and at once if its parts fail their checks or it stays busy. A world
    /// taken passes it over. Red before: the first loss gave it up, and a join with one donor failed.
    #[test]
    fn a_donor_lost_partway_is_asked_again_until_t_join_from_its_silence() {
        let (a, b) = (id(1), id(2));
        let v = StrictVerifier;
        let p = Frame(5_000);
        let ask =
            |k: MemberKey, at: u64| vec![JoinerAct::Ask { from: k, at_or_below: Frame(at - 600), at_least: None }];
        let offered = |d: &Identity| ImageEvent::Offered { donor: d.key(), at: offer(d, vec![head(d.key(), 1, 4)]) };
        let lost = |d: &Identity, why| ImageEvent::Lost { donor: d.key(), why };
        let failed = |acts: &[JoinerAct]| acts.iter().any(|a| matches!(a, JoinerAct::Failed(_)));
        // The only donor, its image coming in since 5_000 and silent since 7_000 or so.
        let start = || {
            let (mut j, _) = Joiner::start(line(), 60, vec![(a.key(), None)], p);
            assert_eq!(j.on_event(&offered(&a), &v, p), vec![JoinerAct::Accept { donor: a.key() }]);
            j
        };
        for why in [LostWhy::Silent, LostWhy::NotHeld] {
            let mut j = start();
            assert_eq!(j.on_event(&lost(&a, why), &v, Frame(7_300)), ask(a.key(), 7_300), "{why:?}: asked again");
            assert!(j.refused.is_empty() && j.taken().is_none(), "{why:?}: {:?}", j.refused);
            // It is back: its new offer is taken.
            assert_eq!(j.on_event(&offered(&a), &v, Frame(7_480)), vec![JoinerAct::Accept { donor: a.key() }]);
        }
        // It never comes back: asked every 5 s, and given up 1_800 frames after it went silent.
        let mut j = start();
        let _ = j.on_event(&lost(&a, LostWhy::Silent), &v, Frame(7_300));
        let end = (7_301..12_000).find(|f| failed(&j.tick(Frame(*f))));
        assert_eq!(end, Some(8_800));
        assert!(j.refused[0].1.contains("no answer for 30 s"), "{:?}", j.refused);
        // It offers and is lost every time: no new offer starts its `T_join` again.
        let mut j = start();
        let mut acts = j.on_event(&lost(&a, LostWhy::NotHeld), &v, Frame(7_300));
        let mut at = 7_300;
        while !failed(&acts) && at < 12_000 {
            let _ = j.on_event(&offered(&a), &v, Frame(at + 10));
            at += 310;
            acts = j.on_event(&lost(&a, LostWhy::Silent), &v, Frame(at));
        }
        assert!((8_800..8_800 + 310).contains(&at), "given up at {at}");
        // Another donor is left: asked first, then the lost one again.
        let (mut j, _) = Joiner::start(line(), 60, vec![(a.key(), None), (b.key(), None)], p);
        let _ = j.on_event(&offered(&a), &v, p);
        assert_eq!(j.on_event(&lost(&a, LostWhy::Silent), &v, Frame(7_300)), ask(b.key(), 7_300));
        assert_eq!(j.tick(Frame(7_600)), ask(a.key(), 7_600), "B is silent: A again");
        // Its fault, or a world taken: given up at once.
        for why in [LostWhy::BadParts, LostWhy::Busy, LostWhy::Dropped] {
            assert!(failed(&start().on_event(&lost(&a, why), &v, Frame(7_300))), "{why:?}");
        }
        let (mut j, _) = Joiner::take(line(), 60, vec![a.key()], None, 60, Frame(9_000), false, Frame(9_000));
        let _ = j.on_event(&offered(&a), &v, Frame(9_000));
        assert!(failed(&j.on_event(&lost(&a, LostWhy::Silent), &v, Frame(9_300))));
    }

    /// (The session-row flake) A deferred donor keeps its first `NotYet` frame, so its `T_join` doesn't restart when
    /// it is asked again; alone, it is waited on as before; a deferred donor whose link drops isn't asked again.
    #[test]
    fn a_deferred_donor_keeps_its_t_join_and_one_whose_link_drops_is_not_asked_again() {
        let (a, b, c) = (id(1), id(2), id(3));
        let v = StrictVerifier;
        let (admit, p) = (Frame(2_400), Frame(2_500));
        let ask = |k: MemberKey| vec![JoinerAct::Ask { from: k, at_or_below: Frame(2_460), at_least: Some(admit) }];
        let not_yet =
            |k: MemberKey, us: u64| ImageEvent::Refused { donor: k, why: ImageRefusal::NotYet { retry_after_us: us } };
        let order = vec![(a.key(), None), (b.key(), None), (c.key(), None)];
        let (mut j, _) = Joiner::start_above(line(), 60, order, admit, 6, p, BTreeSet::new());
        assert_eq!(j.on_event(&not_yet(a.key(), 30_000_000), &v, p), ask(b.key()));
        assert_eq!(j.on_event(&not_yet(b.key(), 30_000_000), &v, p), ask(c.key()));
        // B's link drops while it is deferred: no act now, and it isn't asked again.
        assert_eq!(j.on_link_down(b.key(), p), vec![]);
        // C refuses: A, the one deferred donor left, is waited for (due at 2_620) and asked again.
        let not_held = ImageEvent::Refused { donor: c.key(), why: ImageRefusal::NotHeld };
        assert_eq!(j.on_event(&not_held, &v, Frame(2_510)), vec![]);
        assert_eq!((j.asked(), j.state()), (Some(a.key()), JoinerState::Waiting { until: Frame(2_620) }));
        assert_eq!(j.tick(Frame(2_620)), ask(a.key()));
        // Alone, still far behind, inside T_join (1_800 frames) from its first NotYet at 2_500: waited on (2 s).
        assert_eq!(j.on_event(&not_yet(a.key(), 30_000_000), &v, Frame(4_299)), vec![]);
        assert_eq!(j.state(), JoinerState::Waiting { until: Frame(4_419) });
        // A announced no next stamp, and has said "not yet" for more than 10 s: asked at this machine's present less a second.
        let at = vec![JoinerAct::Ask { from: a.key(), at_or_below: Frame(4_419 - 60), at_least: Some(admit) }];
        assert_eq!(j.tick(Frame(4_419)), at);
        // Past T_join from that first NotYet, not from its revisit: the join fails, with no donor left.
        assert!(matches!(&j.on_event(&not_yet(a.key(), 1), &v, Frame(4_419))[..], [JoinerAct::Failed(_)]));
        let why: Vec<&str> = j.refused.iter().map(|(_, w)| w.as_str()).collect();
        assert!(why.len() == 2 && why[0].contains("NotHeld") && why[1].contains("admission"), "{why:?}");
    }

    /// (S1, @fable-reviewer's table) A donor held below what its world lacks answers `NotYet` after [`FETCH_WAIT`] only
    /// while what brings it in is in flight, and `NotHeld` otherwise: never an open-ended `NotYet`. A take running is a
    /// fetch in flight for lacked entries (@engine-architect); nothing running and no give-up marked (a failed history
    /// job, a world taken's later entry) is `NotHeld`.
    #[test]
    fn a_donor_held_below_what_it_lacks_waits_only_on_what_is_in_flight() {
        use pe_seams::Lacking::{Entries, LostRerun, ModuleGone};
        let none = InFlight::default();
        let fetch = InFlight { fetch: true, ..none };
        let catchup = InFlight { catchup: true, ..none };
        let rows = [
            (Entries, fetch, Some(FETCH_WAIT)),
            (Entries, catchup, None),
            (Entries, none, None),
            (LostRerun, catchup, Some(FETCH_WAIT)),
            (LostRerun, fetch, Some(FETCH_WAIT)),
            (LostRerun, none, None),
            (ModuleGone, fetch, Some(FETCH_WAIT)),
            (ModuleGone, catchup, None),
            (ModuleGone, none, None),
        ];
        for (why, flight, answer) in rows {
            assert_eq!(lacking_answer(why, flight), answer, "{why:?} with {flight:?}");
        }
        // Past the ask limit, so the joiner defers this donor while another is left (`Joiner::not_yet`).
        assert!(FETCH_WAIT > ASK_LIMIT);
    }

    /// A machine whose world lacks something goes on without it only once nobody else can still have it: each other player has
    /// left, or hasn't been heard for half a minute while somebody has been asking for ten seconds. So one that was cut off
    /// itself lets go of nothing: it hears the others again within those ten seconds, whoever asks first.
    #[test]
    fn a_donor_is_left_alone_only_after_everybody_else_has_been_silent_for_long() {
        let s = Duration::from_secs;
        let rows: [(&[Option<Duration>], u64, Alone); 9] = [
            (&[], 0, Alone::Yes),
            (&[Some(s(1))], 60, Alone::No),
            (&[Some(s(12))], 60, Alone::Maybe),
            (&[Some(s(29))], 60, Alone::Maybe),
            (&[Some(s(31))], 60, Alone::Yes),
            (&[Some(s(40))], 0, Alone::Maybe),
            (&[None], 9, Alone::Maybe),
            (&[None, Some(s(31))], 10, Alone::Yes),
            (&[None, Some(s(300)), Some(s(2))], 60, Alone::No),
        ];
        for (unheard, asked, alone) in rows {
            assert_eq!(left_alone(unheard.iter().copied(), s(asked)), alone, "{unheard:?}, asked for {asked} s");
        }
        // Whoever asks waits that long, from the donor's first `NotYet` ([`Joiner`]).
        assert!(GONE_AFTER <= crate::join::T_JOIN && ASKED_FOR < crate::join::T_JOIN);
    }

    /// Not yet is not no (@fable-reviewer): `Busy` is waited out and the same donor asked again, [`BUSY_TRIES`]
    /// times; `NotPresent` is asked again every [`NOT_PRESENT_EVERY`] for [`NOT_PRESENT_FOR`]; an ask with no answer
    /// for [`ASK_LIMIT`] moves on. At 60 Hz: 1 s = 60 frames.
    #[test]
    fn a_donor_that_says_not_yet_is_asked_again_and_a_silent_one_is_passed_over() {
        let (a, b, c) = (id(1), id(2), id(3));
        let v = StrictVerifier;
        let p = Frame(5_000);
        let order = vec![(a.key(), None), (b.key(), None), (c.key(), None)];
        let (mut j, _) = Joiner::start(line(), 60, order, p);
        let ask =
            |k: MemberKey, at: u64| vec![JoinerAct::Ask { from: k, at_or_below: Frame(at - 600), at_least: None }];
        // Busy for 1 s: nothing until then, then A again.
        let busy = ImageEvent::Refused { donor: a.key(), why: ImageRefusal::Busy { retry_after_us: 1_000_000 } };
        assert_eq!(j.on_event(&busy, &v, p), vec![]);
        assert_eq!(j.state(), JoinerState::Waiting { until: Frame(5_060) });
        assert_eq!(j.tick(Frame(5_059)), vec![]);
        assert_eq!(j.tick(Frame(5_060)), ask(a.key(), 5_060));
        for n in 2..=BUSY_TRIES {
            assert_eq!(j.on_event(&busy, &v, Frame(5_060)), vec![], "busy {n}");
            assert_eq!(j.tick(Frame(5_200)), ask(a.key(), 5_200));
        }
        assert_eq!(j.on_event(&busy, &v, Frame(5_200)), ask(b.key(), 5_200), "busy once too often: B");
        // B doesn't count this machine as present yet: asked again every 30 frames, for 300.
        let not_present = ImageEvent::Refused { donor: b.key(), why: ImageRefusal::NotPresent };
        assert_eq!(j.on_event(&not_present, &v, Frame(5_200)), vec![]);
        assert_eq!(j.tick(Frame(5_230)), ask(b.key(), 5_230));
        assert_eq!(j.on_event(&not_present, &v, Frame(5_499)), vec![], "inside the window");
        assert_eq!(j.tick(Frame(5_529)), ask(b.key(), 5_529));
        assert_eq!(j.on_event(&not_present, &v, Frame(5_529)), ask(c.key(), 5_529), "past it: C");
        // C never answers: alone, it is asked again every 5 s, and the join fails 30 s (1_800 frames) after its first
        // unanswered ask went, at 5_529.
        assert_eq!(j.tick(Frame(5_828)), vec![]);
        assert_eq!(j.tick(Frame(5_829)), ask(c.key(), 5_829), "alone and silent: asked again");
        assert_eq!(j.tick(Frame(6_129)), ask(c.key(), 6_129));
        let mut at = 6_129;
        while at + 300 < 5_529 + 1_800 {
            at += 300;
            assert_eq!(j.tick(Frame(at)), ask(c.key(), at), "{at}");
        }
        assert!(matches!(&j.tick(Frame(at + 300))[..], [JoinerAct::Refuse { .. }, JoinerAct::Failed(_)]), "{at}");
        let why: Vec<&str> = j.refused.iter().map(|(_, w)| w.as_str()).collect();
        assert!(
            why[0].contains("busy") && why[1].contains("present") && why[2].contains("no answer for 30 s"),
            "{why:?}"
        );
        // A link that drops while its donor is waited on moves on.
        let (mut j, _) = Joiner::start(line(), 60, vec![(a.key(), None), (b.key(), None)], p);
        assert_eq!(j.on_event(&busy, &v, p), vec![]);
        assert_eq!(j.on_link_down(a.key(), p), ask(b.key(), 5_000));
        // A wait longer than an ask may take, a donor's word off the wire, moves on at once (@neon-reviewer).
        for retry_after_us in [5_000_001, u64::MAX] {
            let (mut j, _) = Joiner::start(line(), 60, vec![(a.key(), None), (b.key(), None)], p);
            let long = ImageEvent::Refused { donor: a.key(), why: ImageRefusal::Busy { retry_after_us } };
            assert_eq!(j.on_event(&long, &v, p), ask(b.key(), 5_000), "{retry_after_us}");
        }
    }

    /// (D) A history fetch asks every holder at the frame of the action below the base, the author first, and moves
    /// on as the join does.
    #[test]
    fn a_history_fetch_asks_each_holder_at_the_action_s_frame() {
        let (a, b) = (id(1), id(2));
        let (mut j, acts) = Joiner::history(line(), 60, vec![b.key(), a.key(), b.key()], Frame(700), Frame(9_000));
        assert_eq!(acts, vec![JoinerAct::Ask { from: b.key(), at_or_below: Frame(700), at_least: None }]);
        let v = StrictVerifier;
        let refused = ImageEvent::Refused { donor: b.key(), why: ImageRefusal::NotHeld };
        assert_eq!(
            j.on_event(&refused, &v, Frame(9_000)),
            vec![JoinerAct::Ask { from: a.key(), at_or_below: Frame(700), at_least: None }]
        );
        let refused = ImageEvent::Refused { donor: a.key(), why: ImageRefusal::NotHeld };
        assert!(matches!(&j.on_event(&refused, &v, Frame(9_000))[..], [JoinerAct::Failed(_)]), "each once");
    }

    /// A history fetch's ask limit counts from this member's present, not from the action's old stamp: ticked in the
    /// same tick as its start, the first holder is still asked, and a single holder that answers gives its image
    /// (@fable-reviewer's finding on the fix round: with the stamp as the start, the first holder was struck at once).
    #[test]
    fn a_history_fetch_s_first_holder_is_still_asked_when_ticked_at_its_start() {
        let a = id(1);
        let v = StrictVerifier;
        let present = Frame(9_000);
        let (mut j, acts) = Joiner::history(line(), 60, vec![a.key()], Frame(1_500), present);
        assert_eq!(acts, vec![JoinerAct::Ask { from: a.key(), at_or_below: Frame(1_500), at_least: None }]);
        assert_eq!(j.tick(present), vec![], "the stamp is 125 s old; the ask was made now");
        assert_eq!(j.tick(Frame(9_299)), vec![], "4.98 s on: still waited for");
        let at = offer(&a, vec![head(a.key(), 1, 4)]);
        let acts = j.on_event(&ImageEvent::Offered { donor: a.key(), at: at.clone() }, &v, Frame(9_299));
        assert_eq!(acts, vec![JoinerAct::Accept { donor: a.key() }]);
        assert_eq!(j.tick(Frame(9_400)), vec![], "importing: no ask limit");
        let done = ImageEvent::Imported { donor: a.key(), frame: at.frame, root: at.root };
        let nonces = vec![(at.heads[0].0.chain, at.heads[0].1)];
        let want = JoinerAct::Rebase { frame: at.frame, heads: vec![at.heads[0].0], nonces };
        assert_eq!(j.on_event(&done, &v, Frame(9_400)), vec![want]);
    }

    /// Every holder of a history busy for longer than an ask waits (each re-runs the same late actions, or the machine is
    /// loaded): they are asked in turn, one's late offer is taken while the other is asked, and only one silent for
    /// `T_join` is given up. A world taken still passes a silent holder over. Red before: each was passed over after 5 s, the
    /// fetch failed, and the player was told that no member holds its history.
    #[test]
    fn a_history_fetch_s_silent_holders_are_asked_again() {
        let (a, b) = (id(1), id(2));
        let v = StrictVerifier;
        let ask = |k| vec![JoinerAct::Ask { from: k, at_or_below: Frame(700), at_least: None }];
        let start = || Joiner::history(line(), 60, vec![b.key(), a.key()], Frame(700), Frame(9_000)).0;
        let mut j = start();
        assert_eq!(j.tick(Frame(9_299)), vec![]);
        assert_eq!(j.tick(Frame(9_300)), ask(a.key()), "5 s: the next one");
        assert_eq!(j.tick(Frame(9_600)), ask(b.key()), "and the first again");
        let at = offer(&a, vec![head(a.key(), 1, 4)]);
        let acts = j.on_event(&ImageEvent::Offered { donor: a.key(), at }, &v, Frame(9_700));
        assert!(acts.contains(&JoinerAct::Accept { donor: a.key() }), "the other's late offer: {acts:?}");
        let mut j = start();
        let end = 9_000 + crate::join::T_JOIN.as_secs() * 60;
        let failed = (9_001..end + 1_200).find(|f| {
            let acts = j.tick(Frame(*f));
            acts.iter().any(|a| matches!(a, JoinerAct::Failed(_)))
        });
        assert!(failed.is_some_and(|f| f >= end), "never answered: given up at {failed:?}, T_join is over at {end}");
        let (mut j, _) = Joiner::take(line(), 60, vec![a.key()], None, 60, Frame(9_000), false, Frame(9_000));
        assert!(matches!(&j.tick(Frame(9_300))[..], [JoinerAct::Refuse { .. }, JoinerAct::Failed(_)]));
    }

    /// A patient take (a machine that knows its world lacks something) asks a silent holder again after `ASK_LIMIT`, takes
    /// an offer that comes while another is asked, and gives a holder up at `T_join`; any other take passes it over at once.
    #[test]
    fn a_patient_take_asks_a_silent_holder_again_and_gives_it_up_at_t_join() {
        let (a, b) = (id(1), id(2));
        let v = StrictVerifier;
        let start = |patient| {
            let holders = vec![b.key(), a.key()];
            Joiner::take(line(), 60, holders, None, 60, Frame(9_000), patient, Frame(9_000)).0
        };
        let asks = |acts: &[JoinerAct], k: MemberKey| matches!(acts, [JoinerAct::Ask { from, .. }] if *from == k);
        let mut j = start(true);
        assert_eq!(j.tick(Frame(9_299)), vec![]);
        assert!(asks(&j.tick(Frame(9_300)), a.key()), "5 s: the next one");
        assert!(j.refused.is_empty(), "nobody is passed over yet: {:?}", j.refused);
        assert!(asks(&j.tick(Frame(9_600)), b.key()), "and the first again");
        let at = offer(&a, vec![head(a.key(), 1, 4)]);
        let acts = j.on_event(&ImageEvent::Offered { donor: a.key(), at }, &v, Frame(9_700));
        assert!(acts.contains(&JoinerAct::Accept { donor: a.key() }), "the other's late offer: {acts:?}");
        let mut j = start(true);
        let end = 9_000 + crate::join::T_JOIN.as_secs() * 60;
        let failed = (9_001..end + 1_200).find(|f| {
            let acts = j.tick(Frame(*f));
            acts.iter().any(|a| matches!(a, JoinerAct::Failed(_)))
        });
        assert!(failed.is_some_and(|f| f >= end), "never answered: given up at {failed:?}, T_join is over at {end}");
        let mut j = start(false);
        let _ = j.tick(Frame(9_300));
        assert_eq!(j.refused.len(), 1, "an ordinary take passes the first over after 5 s: {:?}", j.refused);
    }

    /// A merged world: the holder is at work, says "not yet", and keeps no state as old as the first ask's bound once it's
    /// through. It is asked for the newest one there is by then, and its offer is taken. Red with the bound left as it was: the
    /// holder answers "not held", and the take ends. A silent holder is still passed over after 5 s. A history fetch keeps its
    /// frame: the action it lacks lies there.
    #[test]
    fn a_take_that_follows_is_asked_for_at_the_newest_frame_each_time() {
        let (a, b) = (id(1), id(2));
        let v = StrictVerifier;
        let least = Some(Frame(8_000));
        let start = |holders| Joiner::take(line(), 60, holders, least, 60, Frame(9_000), false, Frame(9_060)).0;
        let ask = |k: &Identity, f| JoinerAct::Ask { from: k.key(), at_or_below: Frame(f), at_least: least };
        let not_yet = ImageEvent::Refused { donor: a.key(), why: ImageRefusal::NotYet { retry_after_us: 2_000_000 } };

        let mut j = start(vec![a.key()]);
        assert_eq!(j.on_event(&not_yet, &v, Frame(9_100)), vec![]);
        j.ask_up_to(Frame(9_160));
        assert_eq!(j.tick(Frame(9_220)), vec![ask(&a, 9_160)], "again, at the newest frame");
        j.ask_up_to(Frame(9_100));
        assert_eq!(j.on_event(&not_yet, &v, Frame(9_250)), vec![]);
        assert_eq!(j.tick(Frame(9_370)), vec![ask(&a, 9_160)], "never lower");
        let at = offer(&a, vec![head(a.key(), 1, 4)]);
        let acts = j.on_event(&ImageEvent::Offered { donor: a.key(), at }, &v, Frame(9_400));
        assert_eq!(acts, vec![JoinerAct::Accept { donor: a.key() }]);

        let mut j = start(vec![a.key(), b.key()]);
        j.ask_up_to(Frame(9_300));
        let acts = j.tick(Frame(9_060 + 300));
        assert_eq!(acts.last(), Some(&ask(&b, 9_300)), "the silent one is passed over: {acts:?}");
        assert_eq!(j.refused.len(), 1);

        let (mut j, _) = Joiner::history(line(), 60, vec![a.key(), b.key()], Frame(700), Frame(9_000));
        j.ask_up_to(Frame(9_300));
        let again = JoinerAct::Ask { from: b.key(), at_or_below: Frame(700), at_least: None };
        assert_eq!(j.tick(Frame(9_300)).last(), Some(&again), "a history fetch keeps its frame");
    }

    /// A take of a machine that knows its world lacks something. A holder silent past 5 s is asked again, at the newest frame
    /// by then, and its late offer is taken. A `NotYet`, late or not, starts its 30 s again, for 3 minutes. An offer turned
    /// down for actions it lacks is asked for again, 4 times in all. Red with the bound left as it was; red with a late
    /// `NotYet` not counted; red with the first such offer ending it.
    #[test]
    fn a_patient_take_goes_on_while_its_holders_are_at_work() {
        let (a, b) = (id(1), id(2));
        let v = StrictVerifier;
        let hz = 60;
        let start = |holders| Joiner::take(line(), hz, holders, None, 60, Frame(9_000), true, Frame(9_000)).0;
        let ask = |k: &Identity, f| JoinerAct::Ask { from: k.key(), at_or_below: Frame(f), at_least: None };
        let failed = |acts: &[JoinerAct]| acts.iter().any(|a| matches!(a, JoinerAct::Failed(_)));
        let not_yet = |k: &Identity| {
            let why = ImageRefusal::NotYet { retry_after_us: 100_000_000 };
            ImageEvent::Refused { donor: k.key(), why }
        };

        let mut j = start(vec![a.key(), b.key()]);
        j.ask_up_to(Frame(9_290));
        assert_eq!(j.tick(Frame(9_300)), vec![ask(&b, 9_290)], "the next one, at the newest frame");
        j.ask_up_to(Frame(8_000));
        assert_eq!(j.tick(Frame(9_600)), vec![ask(&a, 9_290)], "the first again, never lower");
        let at = offer(&b, vec![head(b.key(), 1, 4)]);
        let acts = j.on_event(&ImageEvent::Offered { donor: b.key(), at }, &v, Frame(9_700));
        assert_eq!(acts, vec![JoinerAct::Accept { donor: b.key() }], "the other's late offer");

        // A says "not yet" 6 s after each ask, by when B is asked, and B is silent throughout.
        let mut j = start(vec![a.key(), b.key()]);
        let (mut ended, mut told) = (None, BTreeSet::from([9_000 + 6 * hz]));
        for f in 9_001..9_000 + 400 * hz {
            let mut acts = j.tick(Frame(f));
            if acts.contains(&ask(&a, 9_000)) {
                told.insert(f + 6 * hz);
            }
            if told.remove(&f) {
                acts.extend(j.on_event(&not_yet(&a), &v, Frame(f)));
            }
            if failed(&acts) {
                ended = Some(f - 9_000);
                break;
            }
        }
        let ended = ended.expect("it ends") / hz;
        assert!((180..=230).contains(&ended), "given up after {ended} s");

        let mut j = start(vec![a.key()]);
        let mut f = 9_000;
        for n in 1..=SHORT_TRIES {
            let at = offer(&a, vec![head(a.key(), 1, 4)]);
            let acts = j.on_event(&ImageEvent::Offered { donor: a.key(), at }, &v, Frame(f));
            assert_eq!(acts, vec![JoinerAct::Accept { donor: a.key() }], "offer {n}");
            let acts = j.refuse_taken(a.key(), "it lacks an action".into(), Frame(f));
            assert_eq!(failed(&acts), n == SHORT_TRIES, "offer {n}: {acts:?}");
            f += 2 * hz;
            assert_eq!(j.tick(Frame(f)).contains(&ask(&a, 9_000)), n < SHORT_TRIES, "after offer {n}");
        }
    }

    /// The donor serves what it holds, with each head's nonce and its signature over the frame, the heads' digest
    /// and the root; the joiner's check takes it. Nothing held, a head without its nonce, or no signature: NotHeld.
    #[test]
    fn a_donor_serves_a_checkable_image_or_says_not_held() {
        let a = id(1);
        let (h1, n1) = head(a.key(), 1, 4);
        let held = Some((Frame(1_200), Hash([9; 32]), vec![h1]));
        let nonce = |c: ChainId| (c == h1.chain).then_some(n1);
        let (frame, root, sig, heads) = serve(held.clone(), nonce, |p| Some(sign(&a, p))).expect("served");
        let at = ImageAt { line: line(), frame, root, sig, heads, stands: None };
        assert!(check_offer(line(), a.key(), &at, &StrictVerifier).is_ok(), "the joiner takes what was served");
        assert_eq!(serve(None, nonce, |p| Some(sign(&a, p))), Err(ImageRefusal::NotHeld));
        assert_eq!(serve(held.clone(), |_| None, |p| Some(sign(&a, p))), Err(ImageRefusal::NotHeld));
        assert_eq!(serve(held, nonce, |_| None), Err(ImageRefusal::NotHeld));
    }

    /// (M2 F6 E) A donor's waiters on a pending hold: while the job runs they wait, and with none left the job is
    /// cancelled (the ask withdrawn before completion serves nothing). Done, every ask at or above the held frame is
    /// served first; a second ask that came during the job with a lower bound gets a fresh hold after the serves, so
    /// the first waiter's state is still held when its serve names it (@engine-architect's precision 2). Nothing held,
    /// or not yet, settles only the asks the job's bounds cover; a waiter with wider bounds, which came during the job,
    /// gets a hold of its own, never another asker's `NotHeld` (@neon-reviewer's High 2).
    #[test]
    fn a_donor_s_waiters_wait_are_served_first_get_a_fresh_hold_below_or_are_refused() {
        let (a, b, c) = (MemberKey(id(1).public()), MemberKey(id(2).public()), MemberKey(id(3).public()));
        let done = |serve, refuse, not_yet, retry_after_frames, fresh| HoldStep::Done {
            serve,
            refuse,
            not_yet,
            retry_after_frames,
            fresh,
        };
        let job = (Frame(96), None);
        let held = |f| Some(HoldDone::Held(Frame(f)));
        let two = vec![(a, Frame(96), None), (b, Frame(88), None)];
        assert_eq!(hold_step(None, job, two.clone()), HoldStep::Wait(vec![a, b]));
        assert_eq!(hold_step(None, job, vec![]), HoldStep::Cancel, "every ask went: the job is dropped");
        assert_eq!(
            hold_step(held(90), job, vec![(a, Frame(96), None), (c, Frame(70), None), (b, Frame(88), None)]),
            done(vec![a], vec![], vec![], 0, vec![(c, Frame(70), None), (b, Frame(88), None)]),
            "the fitting ask served first; the asks below the held frame held again, lowest first"
        );
        assert_eq!(
            hold_step(held(90), job, vec![(a, Frame(90), None)]),
            done(vec![a], vec![], vec![], 0, vec![]),
            "an ask at the held frame fits"
        );
        assert_eq!(
            hold_step(Some(HoldDone::Nothing), job, two),
            done(vec![], vec![a, b], vec![], 0, vec![]),
            "nothing held at or below 96: nothing at or below 88 either"
        );
        // (Fix (a)) A join's ask whose `at_least` is above the held frame is asked again at its own bounds.
        assert_eq!(
            hold_step(held(90), job, vec![(a, Frame(96), Some(Frame(92))), (b, Frame(96), Some(Frame(90)))]),
            done(vec![b], vec![], vec![], 0, vec![(a, Frame(96), Some(Frame(92)))]),
            "below a's Admit: held again; at b's: served"
        );
        assert_eq!(
            hold_step(held(90), job, vec![]),
            done(vec![], vec![], vec![], 0, vec![]),
            "a job done after its asks went serves nothing"
        );
        // (@neon-reviewer's High 2) A failed job at (500, None) refuses only what it covers: c's ask at 2460, which
        // came while it ran, is held at its own bound, never refused NotHeld for a's failure.
        let asks = vec![(a, Frame(500), None), (c, Frame(2_460), Some(Frame(2_400))), (b, Frame(480), None)];
        assert_eq!(
            hold_step(Some(HoldDone::Nothing), (Frame(500), None), asks),
            done(vec![], vec![a, b], vec![], 0, vec![(c, Frame(2_460), Some(Frame(2_400)))])
        );
        // Not yet at (2460, 2400): the asks it covers are told NotYet, never NotHeld (@design-reviewer's M1); an ask
        // with a lower `at_least` is held anew.
        let early = (Frame(2_460), Some(Frame(2_400)));
        let asks = vec![
            (a, Frame(2_460), Some(Frame(2_400))),
            (b, Frame(2_400), Some(Frame(2_430))),
            (c, Frame(2_460), Some(Frame(600))),
        ];
        assert_eq!(
            hold_step(Some(HoldDone::NotYet { retry_after_frames: 30 }), early, asks),
            done(vec![], vec![], vec![a, b], 30, vec![(c, Frame(2_460), Some(Frame(600)))])
        );
    }

    /// (F5 follow-ups piece 4, @design-reviewer's LN2) A job the donor's import overtook answers `Stale`: every
    /// waiter, covered by the job's bounds or not, is held again at its own bounds, lowest first, and none is refused
    /// `NotHeld`. Red with `Stale` read as `Nothing`: the covered waiters are refused.
    #[test]
    fn a_hold_job_overtaken_by_an_import_holds_each_waiter_again() {
        let (a, b, c) = (MemberKey(id(1).public()), MemberKey(id(2).public()), MemberKey(id(3).public()));
        let asks = vec![(a, Frame(500), None), (c, Frame(2_460), Some(Frame(2_400))), (b, Frame(480), None)];
        let want = HoldStep::Done {
            serve: vec![],
            refuse: vec![],
            not_yet: vec![],
            retry_after_frames: 0,
            fresh: vec![(b, Frame(480), None), (a, Frame(500), None), (c, Frame(2_460), Some(Frame(2_400)))],
        };
        assert_eq!(hold_step(Some(HoldDone::Stale), (Frame(500), None), asks), want);
        assert_eq!(
            hold_step(Some(HoldDone::Stale), (Frame(500), None), vec![]),
            HoldStep::Done { serve: vec![], refuse: vec![], not_yet: vec![], retry_after_frames: 0, fresh: vec![] },
            "no waiter left: nothing to hold"
        );
    }

    /// (@neon-reviewer's High 1) A `JoinAdmitted` stamp is a remote member's word: one near `u64::MAX` must not panic
    /// the joiner's bound (the grid round-up overflowed `next_multiple_of`, which panics in every build).
    #[test]
    fn a_join_admitted_near_the_top_of_the_frames_does_not_panic() {
        let a = MemberKey(id(1).public());
        for admit in [u64::MAX, u64::MAX - 1, u64::MAX - 60, u64::MAX / 2] {
            for grid in [0, 1, 6, 7] {
                let (mut j, _) =
                    Joiner::start_above(line(), 60, vec![(a, None)], Frame(admit), grid, Frame(100), BTreeSet::new());
                let _ = j.tick(Frame(200));
            }
        }
    }
}
