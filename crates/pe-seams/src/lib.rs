//! Primordial Engine's seams, v0 (docs/refound-plan.md 3.2; the rulings are in `RULINGS.md` beside this crate's
//! manifest).
//!
//! Six seams let every workstream code against the others from the first week, with mocks for any side that is not
//! built yet:
//!
//! | Seam | Module | Implemented by | Used by |
//! |---|---|---|---|
//! | S1 Entries | [`entry`] | (the format itself; signing by pe-net-crypto) | everyone |
//! | S2 Replica | [`replica`] | pe-replica, with pe-world's tree | pe-app, pe-diverge, pe-harness |
//! | S3 Agreement | [`agree`] | pe-agree | pe-app, pe-diverge, pe-harness |
//! | S4 Transport | [`transport`] | pe-net | pe-app, pe-harness |
//! | S5 Frame view | [`view`] | pe-replica (and pe-xr's hands) | pe-render, pe-xr, pe-api |
//! | S6 WorldApi | `world_api` (feature `world-api`) | pe-api | pe-mcp, pe-app |
//!
//! Plus [`trace`], the harness's one trace vocabulary over S3's and pe-diverge's events, and [`time`].
//!
//! **Rules for every seam:**
//! - **Sans-IO:** pe-agree, pe-diverge and pe-net's protocol logic take time and messages as inputs and return
//!   outputs. No sockets, wall clocks or unseeded randomness.
//! - **No panics on a peer's input:** a bad message is an error and an event naming its author.
//! - **Every limit is a duration, never a frame count** ([`time`]); the simulation rate is a world setting,
//!   independent of the display rate.
//! - **Determinism:** nothing here iterates a hash map into an output; ordered collections only.
//!
//! **Versions.** This is v0. Items marked *provisional* in their module's documentation may change in v1, through
//! WS-seams (@engine-architect), which also reviews every seam change. Everything else is fixed for M1.
//!
//! **The id types are pe-core's.** [`ids`] re-exports pe-core's id, hash and position types (WS-world's
//! `world/core-v1`, main 486ecf04), under the same paths (`pe_seams::Hash`, ...). An [`ObjectId`]'s words are private:
//! build one with `ObjectId::from_u128`, and read it with `to_u128`.

pub mod acting;
pub mod agree;
pub mod cubes;
pub mod entry;
pub mod far;
pub mod frames;
pub mod gov;
pub mod holding;
pub mod ids;
pub mod membership;
pub mod noted;
pub mod placed;
pub mod presence;
pub mod replica;
pub mod returning;
pub mod statement;
pub mod table;
pub mod tie;
pub mod time;
pub mod told;
pub mod trace;
pub mod transport;
pub mod trie;
pub mod view;
pub mod view_objects;
pub mod who_needs;

#[cfg(feature = "world-api")]
pub mod world_api;

#[cfg(feature = "test-util")]
pub mod test_util;

pub use agree::{
    AgreeCounts, AgreeEvent, AgreeStats, Agreement, ChainBehind, ChainHead, Cut, CutRef, DiskIo, DiskOp, Fault,
    FaultKind, KnownMembership, LEAVE, LatenessReport, LogNote, MAX_LEAVE_ENDS, NotHeard, Outgoing, Rebased, SelfTest,
    StoreIo, SubmitError, VoidReason, is_leave, leave_ends, leave_payload, quorum,
};
pub use cubes::{Content, CubeNode, Cubes, Near};
pub use entry::{
    Before, Class, DomainId, Entry, EntryError, MAX_PAYLOAD, Signature, SignedEntry, Signer, Verifier, tie_rank,
};
pub use far::{Answer, PlaceIs, WentIn};
pub use frames::{
    CATCHING_UP_PERIODS, OwnFeet, PairState, PairView, SigCounts, SigEvent, SigPoint, common_interval, is_sig_frame,
    set_digest, sig_interval,
};
pub use gov::{
    ADMIT, Admit, BackRequest, GovReport, GovState, MATRIX, MAX_MEMBERS, RELATION, REMOVE, RETURN, RETURN_VERSION,
    ROLE_ADMIN, Remove, RemoveReason, Return, STANDING, VOTER, Voter, lets_in,
};
pub use ids::{
    CellKey, ChainId, EntryRef, Frame, Hash, Hasher, LineId, MemberKey, ORIGIN_ENTRY, ObjectId, Offset, OutOfRange, Pos,
};
pub use membership::{Act, Asked, Given, GivenTo, GovOp, GovPlace, Membership, Opening, gov_place};
pub use pe_core::idmap;
pub use placed::{Placed, all_keys};
pub use replica::{
    Advance, BuildPlace, CellCopy, ChainRead, CutImport, DiffAt, EntrySource, FieldPath, GoesOn, GroupSel, GroupsTaken,
    GuestLimit, HistoryJob, HoldAt, ImportError, Lacking, LateChange, LeafKey, LeftBehind, LiveLine, LookCheck,
    MadeState, MaskCheck, MaskCheckFailed, Mismatch, Needs, Nibbles, Node, NotPutIn, Note, OBJECT_CONTEXT, Outcome,
    PathAt, PhysicsGroup, PhysicsGroups, PhysicsImage, Places, Portion, PortionState, PullBase, Reason, Recheck,
    Record, Replica, RerunJob, RerunStatus, Resim, ResimReport, ResimRouting, ResimRunning, RootDrops, RootError,
    RunnerIdentity, ScriptTook, Sealed, Stage, StartOverRefused, Started, StartedOver, StateMakings, StateToSave, Tree,
    TreeJob, TreePath, Version, WakePlace, WhyLost, module_wait, object_hash,
};
pub use statement::{
    CellIs, Ending, Ends, Gap, Heard, Lack, OpenParts, Part, Parted, Passed, Ranges, SettledParts, SharedCell, Short,
    Silent, SilentPart, Stated, Stating, Unlike, With,
};
pub use table::{
    ADMIN_RIGHTS, ADMIN_ROLE, GUEST_RIGHTS, GUEST_ROLE, GovTable, Held, JOINS_A_HOME_AS, JOINS_AS, JoinsAs, KeptOut,
    MAX_ROLES, MAX_STANDINGS, Member, ROLE_ADMIT, RULES_KEY, Relation, Role, RoleId, Row, STAYS_OPEN, SetMatrix,
    SetStanding, Standing, Verdict, Why,
};
pub use time::{HostTime, SimRate, frames_ceil};
pub use trace::{DivergeEvent, Rung, TraceEvent};
pub use transport::{FrameClock, Lane, LinkState, LinkStats, NetEvent, PeerGame, PeerId, Received, Transport};
pub use trie::Trie;
pub use view::{
    Activation, ActivationKey, ActivationOutcome, Appearance, BREAK_AWAY, BREAK_BACK, Blend, BlobRef, BuildFailure,
    CarriedFile, Custom, Drawn, Effect, EffectCause, EffectKey, EffectKind, Face, FileKind, FrameView, Hand, HandFeed,
    HandInput, HandSource, HeadView, Health, Hit, Holder, Light, LightKind, Maps, Material, MoveFeed, MoveInput,
    ObjectClass, RigPose, RigTransform, Shape, Shows, Sound, SoundClips, SoundGenerator, StepRecord,
    UnlistedCorrections, ViewCounters, ViewFlags, ViewObject, ViewPlaces, VoidedWhy,
};
pub use view_objects::{Differs, Shared, ViewHas, ViewObjects};

/// (Diagnosis, never lands) Clocks for parts of a tick, counted from the start on.
pub mod clocks {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::Instant;

    pub const NAMES: [&str; 41] = ["take", "let_come", "write_known", "own_again", "is_as_here", "sweep", "api_log", "api_snapshot", "api_watch", "api_keep", "api_around", "api_agreed", "api_news", "api_edits", "api_place", "drive_before", "drive_itself", "drive_watch", "drive_cutlog", "w_follow", "w_give_made", "w_wanted", "w_came", "w_old_look", "w_use_older", "w_handed", "w_newer", "w_mend", "w_due", "w_bring", "w_file", "l_drop", "l_lacks", "l_own", "l_guesses", "l_whom", "o_is_old", "o_is_old_in", "r_is_old", "r_is_old_in", "l_start"];
    static NS: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
    static TIMES: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
    /// How many of this player's own changes are open in the log.
    pub static OPEN: AtomicU64 = AtomicU64::new(0);
    /// What holds old states, and how much there is (@api-eng): frames are how many ticks they lie back, `held_by` is the place in
    /// `trim_arrivals`' list (0 ring, 1 derived, 2 re-run states, 3 first, 4 tail, 5 re-run, 6 given, 7 last joining, 8 a copy beside), and
    /// `tail_by` that in `tail`'s (0 pending, 1 follow-up, 2 feeding, 3 module, 4 check, 5 recheck, 6 part, 7 open, 8 comes, 9 back, 99 none).
    pub const HELD: [&str; 14] = ["back_oldest", "held_by", "back_tail", "tail_by", "back_open", "back_horizon", "arrivals", "came_at", "ring", "derived", "given", "waiting", "back_waiting", "waiting_frame"];
    pub static HAS: [AtomicU64; HELD.len()] = [const { AtomicU64::new(0) }; HELD.len()];

    pub fn has(of: usize, n: u64) {
        HAS[of].store(n, Relaxed);
    }

    /// Of all calls of write_known: cells, those without an entry like it, those that lie in another one, and states.
    pub const WROTE: [&str; 4] = ["cells", "left", "inside", "states"];
    pub static HAS_WRITTEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

    pub fn wrote(n: [usize; 4]) {
        HAS_WRITTEN.iter().zip(n).for_each(|(all, n)| _ = all.fetch_add(n as u64, Relaxed));
    }

    fn add(of: usize, from: Instant) {
        NS[of].fetch_add(u64::try_from(from.elapsed().as_nanos()).unwrap_or(0), Relaxed);
        TIMES[of].fetch_add(1, Relaxed);
    }

    /// The time until it goes.
    pub struct Clock(usize, Instant);

    impl Clock {
        pub fn new(of: usize) -> Clock {
            Clock(of, Instant::now())
        }
    }

    impl Drop for Clock {
        fn drop(&mut self) {
            add(self.0, self.1);
        }
    }

    /// The time from one mark to the next.
    pub struct Laps(Instant);

    impl Laps {
        pub fn start() -> Laps {
            Laps(Instant::now())
        }

        pub fn to(&mut self, of: usize) {
            add(of, self.0);
            self.0 = Instant::now();
        }
    }

    /// The name, microseconds and times of each.
    pub fn all() -> impl Iterator<Item = (&'static str, u64, u64)> {
        NAMES.iter().zip(NS.iter().zip(&TIMES)).map(|(name, (ns, n))| (*name, ns.load(Relaxed) / 1000, n.load(Relaxed)))
    }
}
