//! The genesis record of an M1 session, in one of two forms:
//! - **Alone** (app.md 4, "Joining from a cut"): the opener (A) builds the world for itself alone when it opens, and
//!   the record names A only. A later joiner takes the record from A's welcome for the line and the settings, checks
//!   it ([`Genesis::check_joining`]) and imports the world's state at the cut that admits it; it never rebuilds it.
//! - **The M1 interim's two members** (@coordinator-opus), until B can import a cut: A builds the world
//!   when B's reply to the invite arrives, and sends this record in the welcome (pe-net's `agree` bytes,
//!   @shader-lang's net.rs). B checks that it names exactly itself and the invite's key ([`Genesis::check`]),
//!   rebuilds the world from it, and starts only if its root is the record's.
//!
//! - **What it carries:** the format and the engine build id (the bytes of pe-net's `Hello::build`); the member keys
//!   (A alone, or the interim's two), sorted, with their roles; pe-agree's consensus settings as `NodeConfig::consensus_hash` (@world-chunks);
//!   the world's rate, cut interval and gravity; the preset, its version and its arguments, seed and origin included;
//!   the epoch (frame 0's session time, as pe-net's `StartFirstMember` takes it); and the frame-0 world root.
//! - **The line** is pe-world's `preset::genesis_line` of the record's bytes without the root ([`Genesis::line`];
//!   world-model.md 2.4). A record A didn't send gives B another line, so no signature of A's verifies on B (pe-agree
//!   signs the line into entries, votes and proposals). The root can't be hashed into it: the world's config and its
//!   objects' ids carry the line.
//! - **A fresh nonce from the OS** is in those bytes ([`fresh_nonce`]), so two sessions with the same seed, members and
//!   settings never share a line, ids or signatures, and one session's signed entries can't replay into another
//!   (@world-model's reviewers' Low). B checks nothing about it beyond the line and the root it feeds.
//! - **What the root does not cover** (the cut interval, the epoch) the line still does: net.rs compares the welcome's
//!   line and epoch with the record's.
//! - **Admission** goes through `World::admit`, the function a join entry calls (pe-world's `preset::m1_session`).
//! - **Roles decide permissions** ([`Role::perms`]): every member is admitted `ADMIN | EDITOR | AGENT`, the opener and
//!   the joiner alike. Whoever comes in later has the role the domain's table gives them, which starts as the user chose
//!   (`Genesis::table`; app.md 4, "Which role a player gets"). `AGENT` because M1's slice edits through an agent on either machine. The bits are in
//!   the root, not in the record: every build that passes the build check maps roles the same way.
//! - **pe-agree's governance table is the world's** (app.md 4): `genesis_gov` is `GovState::genesis` over every
//!   record member with its role's bits ([`Genesis::node_config`]), so the table that decides who may admit holds
//!   the bits the world's member table holds (@world-chunks 3c44d34d). The root covers them, so they need no field
//!   of their own and no place in the consensus hash.
//! - **Two roots.** The world's as built (pe-world's frame-0 root, pinned on Windows and Linux by pe-world's golden
//!   test), and the replica's at frame 0, after it writes its physics into the world: what the first cut's votes
//!   build on. B compares both, so if constructing the replica differed between the machines, B refuses at the
//!   welcome, naming it, instead of stalling at the first cut (@design-reviewer's Low 3).
//! - **The frame clock** must run at the record's rate ([`GenesisError::ClockRate`]). The clock speaks host time, so
//!   the epoch can't be compared through it: net.rs makes the clock from the record's epoch and refuses an epoch in
//!   the past or too far ahead (@shader-lang, @coordinator-opus).
//! - **pe-agree's settings are checked on both machines** (@coordinator-opus, the first two-machine
//!   run's gate): `agree` is this build's [`consensus_hash`], the `NodeConfig::consensus_hash` of the configuration
//!   [`Genesis::start`] runs. B's [`Genesis::check`] refuses a record for other settings before building anything,
//!   and each machine's `start` compares the configuration it runs with the record's, so a member whose settings
//!   differ is refused by name ([`GenesisError::Agree`]) instead of refusing the other's entries, votes or cuts later.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::time::Duration;

use pe_agree::NodeConfig;
use pe_physics::PileRows;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, ScriptRunner};
use pe_seams::agree::{Cut, CutRef};
use pe_seams::{DomainId, Frame, FrameClock, Hash, LineId, MemberKey, Pos, Replica, SimRate};
use pe_world::preset::{self, Session};
use pe_world::{BlobStore, World, perm};

use crate::fault::FaultWorld;

/// The record's format: a change to its fields or their encoding bumps it. Format 4: the domain id. Format 5: a
/// session of a home that was opened in part names the home's file instead of the two roots.
pub const FORMAT: u16 = 5;
/// The largest delay a record may carry, ms: a second, far past any headset's lead [I].
pub const MAX_DISPLAY_DELAY_MS: u32 = 1_000;
/// The largest per-world input delay, in frames (the user's cap, 2026-11-29: "no higher than 5 frames").
pub const MAX_INPUT_DELAY_FRAMES: u8 = 5;
/// The presets a record may name, and their versions: a change to what `preset::m1_session` builds for one bumps it.
/// M1's ball pit, and the friend test's flat plane (pe-world `preset::plane_on`), whose record carries no balls. Pit
/// 2: a `World settings` root carries an `Access` row at LAN and VPN, so a pit can be joined by address (11-30).
pub const PRESET: &str = "m1-ball-pit";
pub const PRESET_VERSION: u32 = 2;
pub const PLANE: &str = "plane";
/// 2: each member gets a player body (world-model.md 8.2, locomotion L2), so a version-1 build can't join a version-2
/// world, nor the other way round. 3: a `World settings` root carries the world's `Limits` row (world-model.md
/// 7.1, the friend test 11-27). 4: the movement test course (pe-world `preset::course`) and the 64 m floor. 5: the
/// heavy templates (`preset::HEAVY`, 11-27, which came without a bump) and the mid-weight ones (`preset::MID`, after the
/// 11-27 test): new template objects, so a version-4 build's genesis differs (@chunks-reviewer on efedf41d). 6: the
/// `Access` row starts at LAN and VPN, not Closed (join by address only, the user's 2a, 11-29).
pub const PLANE_VERSION: u32 = 6;
/// A home domain (pe-world `preset::home`; My Domain, design domain-eng d1): its scenery, then the content the opener
/// starts it from, which the frame-0 root covers. Its record carries no balls. 2: the settings root carries an
/// `Access` row at LAN and VPN (join by address only, 11-29).
pub const HOME: &str = "home";
pub const HOME_VERSION: u32 = 2;
/// The tower-and-cannon game (pe-world `preset::tower_on`, the user's second test world). Its record carries no balls.
/// 2: the settings root carries an `Access` row at LAN and VPN (join by address only, 11-29). 3: the base starts
/// empty, since each round's world logic copies its tower there (tower step C, 11-30).
pub const TOWER: &str = "tower";
pub const TOWER_VERSION: u32 = 3;
/// The physics-based player's test world (pe-world `preset::gym`): the plane with things to lift, its players
/// physics-based. Its record carries no balls.
pub const GYM: &str = "gym";
pub const GYM_VERSION: u32 = 1;
/// The city at twilight (pe-world `preset::mercaz`). Its record carries no balls.
pub const MERCAZ: &str = "mercaz";
pub const MERCAZ_VERSION: u32 = 1;
/// Bounds a record keeps: `decode` refuses bytes past them, and `ball_pit` refuses values past them, so a record A
/// sends is one B can read.
const MAX_BUILD: usize = 256;
const MAX_MEMBERS: usize = 16;
const MAX_NAME: usize = 64;

/// A member's part in starting the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// A: built the world and printed the invite.
    Opener,
    /// B: replied to the invite.
    Joiner,
}

impl Role {
    /// The permission bits a member with this role is admitted with (module doc): both roles are admins who may edit
    /// and act through an agent, the user's default for a session.
    pub fn perms(self) -> u32 {
        match self {
            Role::Opener | Role::Joiner => perm::ADMIN | perm::EDITOR | perm::AGENT,
        }
    }
}

/// The preset the world is built from, and its arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub name: String,
    pub version: u32,
    pub seed: u64,
    pub balls: u32,
    /// The pit's floor top and the domain's physics origin.
    pub origin: Pos,
}

/// The genesis record (module doc).
#[derive(Clone, Debug, PartialEq)]
pub struct Genesis {
    pub format: u16,
    /// Fresh from the OS for each session ([`fresh_nonce`]).
    pub nonce: [u8; 32],
    /// (Remembered domains; format 4) The lasting id of the world this session is of: a saved domain's own (a
    /// home's `domain.toml`), kept by its forks and timelines, or fresh for a world that starts here ([`fresh_domain`]).
    /// The line covers it, so no member can be told another. A name, not a proof: anyone can write a record naming
    /// any id; only who signs a card for it says whose session it is (browse.rs).
    pub domain: [u8; 16],
    /// The engine build id: the same bytes as pe-net's `Hello::build`.
    pub build: Vec<u8>,
    /// Sorted by key: the opener alone, or in the interim one opener and one joiner.
    pub members: Vec<(MemberKey, Role)>,
    /// pe-agree's `NodeConfig::consensus_hash` of the configuration the members run: [`consensus_hash`].
    pub agree: Hash,
    pub rate: SimRate,
    /// pe-agree's cut interval, this build's consensus setting ([`settings`]), in whole milliseconds. The line covers
    /// it; the replica's cut grid comes from the settings themselves ([`replica_config`]), and `start` checks the two
    /// agree.
    pub cut_interval_ms: u32,
    /// B's delay (app.md 3; the user's: "one per session"): how much of each member's
    /// display lead the shown present doesn't cover, in whole milliseconds, at most [`MAX_DISPLAY_DELAY_MS`]. The
    /// opener chooses it (`--display-delay`, 0 by default) and every member runs it. Format 2.
    pub display_delay_ms: u32,
    /// The world's input delay (app.md 3.2; the user's rulings of 2026-11-29, per world): how many frames ahead
    /// of its shown present every member stamps its own entries, the same on every action, at most
    /// [`MAX_INPUT_DELAY_FRAMES`]. The opener chooses it (`--input-delay`, 0 by default) and every member runs it.
    /// Format 3.
    pub input_delay_frames: u8,
    pub gravity: [f32; 3],
    pub preset: Preset,
    /// Frame 0's session time, in nanoseconds (pe-net's `StartFirstMember`).
    pub epoch_ns: i64,
    /// The frame-0 world's root as built: pe-world's `root_hash` of `preset::m1_session`'s world, before a replica is
    /// made over it.
    pub root: Hash,
    /// The replica's root at frame 0: the same world after the replica writes its physics into it.
    pub replica_root: Hash,
    /// (Regions) The home was opened in part: the hash of all that was in its file (pe-world's
    /// `savelog::by_place::ByPlace::whole_hash`). Nobody has worked out a root of the whole, so both roots are zero. A joiner looks at
    /// neither, and a replay needs the whole home.
    pub part_of: Option<Hash>,
    /// A home's content (preset `home`), which the frame-0 root covers: the opener's, so its frame-0 world can be built
    /// again (a replay). Not in the record's bytes: a joiner never builds the world, it imports it at a cut.
    pub home: Option<Arc<pe_world::content::Content>>,
    /// (The Private item) Who may join a home, and its invited list, from its `domain.toml`, which the frame-0 root
    /// covers too; beside the record as `home` is.
    pub home_access: Option<pe_world::preset::HomeAccess>,
    /// What of `home` this build's world refused, left out of the frame-0 world: for the opener to say; beside the
    /// record as `home` is.
    pub home_left: pe_world::content::Placed,
}

/// What A chooses; the record follows from it ([`Genesis::ball_pit`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Params {
    /// [`fresh_nonce`], once per session.
    pub nonce: [u8; 32],
    /// The world's lasting id ([`Genesis::domain`]).
    pub domain: [u8; 16],
    pub build: Vec<u8>,
    pub opener: MemberKey,
    /// The interim's second member, named at genesis; `None` opens the world alone (app.md 4, "Joining from a cut").
    pub joiner: Option<MemberKey>,
    pub rate: SimRate,
    /// B's delay for the whole session, in whole milliseconds ([`Genesis::display_delay_ms`]).
    pub display_delay_ms: u32,
    /// The world's input delay in frames ([`Genesis::input_delay_frames`]).
    pub input_delay_frames: u8,
    pub gravity: [f32; 3],
    pub seed: u64,
    /// The world: the ball pit with its ball count, or the plane.
    pub preset: preset::Preset,
    pub origin: Pos,
    pub epoch_ns: i64,
    /// The content a home starts from (preset `home`; `None`: an empty home). Other presets ignore it.
    pub home: Option<Arc<pe_world::content::Content>>,
    /// (The Private item) Who may join a home, and its invited list (`None`: anyone, no list). Other presets ignore it.
    pub home_access: Option<pe_world::preset::HomeAccess>,
}

/// Why a record is refused, naming the field.
#[derive(Clone, Debug, PartialEq)]
pub enum GenesisError {
    /// The bytes are not a record: what was wrong with them.
    Decode(&'static str),
    Format {
        record: u16,
        mine: u16,
    },
    Build {
        record: Vec<u8>,
        mine: Vec<u8>,
    },
    /// The members are not what the record must name (the interim's: exactly this machine, the joiner, and the
    /// invite's key, the opener; any record's: at least one, sorted and distinct): what was wrong.
    Members(&'static str),
    /// The world's governance members are not the record's, the members pe-agree's configuration names: 6.2a's
    /// voter snapshot takes the voters from the world, so in M1, where every member votes, the two must be one set.
    Governance {
        world: Vec<MemberKey>,
        agree: Vec<MemberKey>,
    },
    Preset {
        name: String,
        version: u32,
    },
    Agree {
        record: Hash,
        mine: Hash,
    },
    /// The rebuilt world's root is not the record's: some setting or argument the root covers differs.
    Root {
        built: Hash,
        record: Hash,
    },
    /// The rebuilt world's root is the record's, but the replica's frame-0 root is not: constructing the replica (its
    /// physics) differs between the two machines.
    ReplicaRoot {
        built: Hash,
        record: Hash,
    },
    /// A value past the record's bound: `field`'s length, and the bound.
    TooLong {
        field: &'static str,
        len: usize,
        max: usize,
    },
    /// The frame clock runs at another rate than the record's.
    ClockRate {
        clock: u32,
        record: u32,
    },
    /// The world or the replica could not be built.
    World(String),
}

impl fmt::Display for GenesisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GenesisError::Decode(what) => write!(f, "not a genesis record: {what}"),
            GenesisError::Format { record, mine } => write!(f, "record format {record}, this build reads {mine}"),
            GenesisError::Build { .. } => write!(f, "another engine build than this one"),
            GenesisError::Members(what) => write!(f, "members: {what}"),
            GenesisError::Governance { .. } => write!(f, "the world's governance members are not agreement's"),
            GenesisError::Preset { name, version } => write!(f, "unknown preset {name:?} version {version}"),
            GenesisError::Agree { .. } => write!(f, "other pe-agree settings than this machine's"),
            GenesisError::Root { built, record } => {
                write!(f, "the rebuilt world's root {built} is not the record's {record}")
            }
            GenesisError::ReplicaRoot { built, record } => write!(
                f,
                "the world matches the record, but the replica's frame-0 root {built} is not the record's {record}: \
                 its physics differs between the machines"
            ),
            GenesisError::TooLong { field, len, max } => {
                write!(f, "the {field} is {len} long, past the record's bound of {max}")
            }
            GenesisError::ClockRate { clock, record } => {
                write!(f, "the frame clock runs at {clock} Hz, the record at {record} Hz")
            }
            GenesisError::World(why) => write!(f, "the world could not be built: {why}"),
        }
    }
}

impl Genesis {
    /// A's side: builds the frame-0 world from `params`, takes its root and the replica's, and returns the record, A's
    /// replica (with `params.opener` as the local member) and pe-agree's node configuration. The record names A alone
    /// unless `params.joiner` names the interim's second member. Refuses a value past the record's bounds
    /// ([`GenesisError::TooLong`]) and a clock at another rate. net.rs may change the configuration's local settings
    /// (the cut lag, fetch retry, retention, relay), never one every member must share (`frame_tolerance_s`, the rate
    /// budget, `Timing`): `agree` describes those.
    pub fn ball_pit(
        params: &Params,
        clock: Arc<dyn FrameClock>,
        runner: Box<dyn ScriptRunner>,
    ) -> Result<(Genesis, Box<dyn Replica>, NodeConfig), GenesisError> {
        let (genesis, replica, node) = Self::ball_pit_concrete(params, clock, runner)?;
        Ok((genesis, Box::new(replica), node))
    }

    /// [`Genesis::ball_pit`] with A's replica unboxed, so a row can read its root at the genesis cut
    /// (`ReplicaImpl::root_of_cut`; the trait's cut root went in F6's cut retirement, 2026-12-17).
    pub(crate) fn ball_pit_concrete(
        params: &Params,
        clock: Arc<dyn FrameClock>,
        runner: Box<dyn ScriptRunner>,
    ) -> Result<(Genesis, ReplicaImpl<FaultWorld>, NodeConfig), GenesisError> {
        if params.joiner == Some(params.opener) {
            return Err(GenesisError::Members("the two keys are the same"));
        }
        let cut_interval_ms = interval_ms(&settings())?;
        let mut members = vec![(params.opener, Role::Opener)];
        members.extend(params.joiner.map(|j| (j, Role::Joiner)));
        members.sort_by_key(|m| m.0);
        let mut genesis = Genesis {
            format: FORMAT,
            nonce: params.nonce,
            domain: params.domain,
            build: params.build.clone(),
            members,
            agree: consensus_hash(),
            rate: params.rate,
            cut_interval_ms,
            display_delay_ms: params.display_delay_ms,
            input_delay_frames: params.input_delay_frames,
            gravity: params.gravity,
            preset: match params.preset {
                preset::Preset::BallPit { balls } => Preset {
                    name: PRESET.into(),
                    version: PRESET_VERSION,
                    seed: params.seed,
                    balls: u32::try_from(balls).unwrap_or(u32::MAX),
                    origin: params.origin,
                },
                preset::Preset::Plane => Preset {
                    name: PLANE.into(),
                    version: PLANE_VERSION,
                    seed: params.seed,
                    balls: 0,
                    origin: params.origin,
                },
                preset::Preset::Home => Preset {
                    name: HOME.into(),
                    version: HOME_VERSION,
                    seed: params.seed,
                    balls: 0,
                    origin: params.origin,
                },
                preset::Preset::Tower => Preset {
                    name: TOWER.into(),
                    version: TOWER_VERSION,
                    seed: params.seed,
                    balls: 0,
                    origin: params.origin,
                },
                preset::Preset::Gym => Preset {
                    name: GYM.into(),
                    version: GYM_VERSION,
                    seed: params.seed,
                    balls: 0,
                    origin: params.origin,
                },
                preset::Preset::Mercaz => Preset {
                    name: MERCAZ.into(),
                    version: MERCAZ_VERSION,
                    seed: params.seed,
                    balls: 0,
                    origin: params.origin,
                },
            },
            epoch_ns: params.epoch_ns,
            root: Hash([0; 32]),
            replica_root: Hash([0; 32]),
            part_of: params.home.as_ref().and_then(|c| c.part.as_ref()).map(|p| p.file),
            home: params.home.clone(),
            home_access: params.home_access.clone(),
            home_left: Default::default(),
        };
        genesis.bounds()?;
        let world;
        (world, genesis.home_left) = genesis.world_and_left()?;
        if genesis.part_of.is_none() {
            genesis.root = world.root_hash(DomainId(0));
        }
        let (replica, node, replica_root) = genesis.start(world, Some(params.opener), clock, runner)?;
        genesis.replica_root = replica_root;
        Ok((genesis, replica, node))
    }

    /// The interim's B, before it builds anything: [`Genesis::check_joining`]'s checks, and a record naming exactly
    /// this machine (`me`) as the joiner and the invite's key (`opener`) as the opener.
    pub fn check(&self, me: MemberKey, opener: MemberKey, build: &[u8]) -> Result<(), GenesisError> {
        self.check_record(build)?;
        match self.members.as_slice() {
            [a, b] if a.0 < b.0 => {
                let role_of = |k: MemberKey| [a, b].into_iter().find(|m| m.0 == k).map(|m| m.1);
                if role_of(me) != Some(Role::Joiner) {
                    return Err(GenesisError::Members("this machine is not the joiner"));
                }
                if role_of(opener) != Some(Role::Opener) {
                    return Err(GenesisError::Members("the opener is not the invite's key"));
                }
            }
            [_, _] => return Err(GenesisError::Members("not sorted by key, or one key twice")),
            _ => return Err(GenesisError::Members("not exactly two")),
        }
        self.check_agree()
    }

    /// A joiner's checks on the record its welcome carries, before it says it is ready (app.md 4, "Joining from a
    /// cut"): a record of this format, from this engine build (`build`), for a preset this build makes, with genesis
    /// members sorted and distinct, and with the pe-agree settings this machine runs ([`consensus_hash`]). Who the
    /// members are now isn't the record's to say: the welcome's list, which the invite pins, is (net.rs).
    pub fn check_joining(&self, build: &[u8]) -> Result<(), GenesisError> {
        self.check_record(build)?;
        if self.members.is_empty() {
            return Err(GenesisError::Members("none"));
        }
        if !self.members.windows(2).all(|w| w[0].0 < w[1].0) {
            return Err(GenesisError::Members("not sorted by key, or one key twice"));
        }
        self.check_agree()
    }

    /// The format, the build and the preset: what every reader of a record checks first.
    fn check_record(&self, build: &[u8]) -> Result<(), GenesisError> {
        if self.format != FORMAT {
            return Err(GenesisError::Format { record: self.format, mine: FORMAT });
        }
        if self.build != build {
            return Err(GenesisError::Build { record: self.build.clone(), mine: build.to_vec() });
        }
        self.preset()?;
        Ok(())
    }

    /// The world the record's preset names: the ball pit (`m1-ball-pit`) or the plane (`plane`, with no balls), at this build's versions.
    /// Any other name, version, or a plane with balls, is an unknown preset.
    pub fn preset(&self) -> Result<preset::Preset, GenesisError> {
        let p = &self.preset;
        match (p.name.as_str(), p.version) {
            (PRESET, PRESET_VERSION) => Ok(preset::Preset::BallPit { balls: p.balls as usize }),
            (PLANE, PLANE_VERSION) if p.balls == 0 => Ok(preset::Preset::Plane),
            (HOME, HOME_VERSION) if p.balls == 0 => Ok(preset::Preset::Home),
            (TOWER, TOWER_VERSION) if p.balls == 0 => Ok(preset::Preset::Tower),
            (GYM, GYM_VERSION) if p.balls == 0 => Ok(preset::Preset::Gym),
            (MERCAZ, MERCAZ_VERSION) if p.balls == 0 => Ok(preset::Preset::Mercaz),
            _ => Err(GenesisError::Preset { name: p.name.clone(), version: p.version }),
        }
    }

    /// The record's pe-agree settings are this machine's.
    fn check_agree(&self) -> Result<(), GenesisError> {
        let mine = consensus_hash();
        if self.agree != mine {
            return Err(GenesisError::Agree { record: self.agree, mine });
        }
        Ok(())
    }

    /// The player who created the session: its `Opener`, or the first member by key if none is (a record `check`
    /// refuses). The domain's default name comes from it ([`crate::net::domain_label`]).
    pub fn creator(&self) -> MemberKey {
        self.members.iter().find(|m| m.1 == Role::Opener).or(self.members.first()).map_or(MemberKey([0; 32]), |m| m.0)
    }

    /// The members' keys, in key order: pe-agree's genesis members.
    pub fn keys(&self) -> Vec<MemberKey> {
        self.members.iter().map(|m| m.0).collect()
    }

    /// pe-agree's configuration of the session the record starts: its line, its members, its genesis cut, and as
    /// `genesis_gov` every member with its role's bits (module doc), with this build's settings. A joiner hands it to
    /// `Node::join`, which keeps the line and the settings and takes the rest from its start record.
    ///
    /// # Panics
    ///
    /// As [`Genesis::line`].
    pub fn node_config(&self) -> NodeConfig {
        let mut node = node_config(self.line(), self.keys(), self.genesis_cut());
        node.genesis_gov = pe_seams::GovState::genesis(self.members.iter().map(|&(k, role)| (k, role.perms())));
        node.genesis_table = self.table();
        node
    }

    /// What the table of roles starts with beside the members (guest rights): a player's home is stricter with an admin's friends.
    /// Any other world has a `home_access` only for its range, the built-ins too. The world and pe-agree both start from it; a joiner takes
    /// the table from its cut.
    fn table(&self) -> pe_seams::GovTable {
        let home =
            self.home_access.as_ref().is_some_and(|a| !a.only_range) && self.preset() == Ok(preset::Preset::Home);
        pe_seams::GovTable::joining_as(if home { pe_seams::JOINS_A_HOME_AS } else { pe_seams::JOINS_AS })
    }

    /// B's side: rebuilds the frame-0 world from the record, refuses it unless its root and then the replica's are the
    /// record's, and returns B's replica (with `me` as the local member) and pe-agree's node configuration, which net.rs
    /// changes only as [`Genesis::ball_pit`] says. Call [`Genesis::check`] first.
    pub fn build(
        &self,
        me: MemberKey,
        clock: Arc<dyn FrameClock>,
        runner: Box<dyn ScriptRunner>,
    ) -> Result<(Box<dyn Replica>, NodeConfig), GenesisError> {
        let (replica, node) = self.build_concrete(me, clock, runner)?;
        Ok((Box::new(replica), node))
    }

    /// [`Genesis::build`] with B's replica unboxed, as [`Genesis::ball_pit_concrete`].
    pub(crate) fn build_concrete(
        &self,
        me: MemberKey,
        clock: Arc<dyn FrameClock>,
        runner: Box<dyn ScriptRunner>,
    ) -> Result<(ReplicaImpl<FaultWorld>, NodeConfig), GenesisError> {
        if !self.members.iter().any(|m| m.0 == me) {
            return Err(GenesisError::Members("this machine is not one of them"));
        }
        let world = self.world()?;
        let built = world.root_hash(DomainId(0));
        if built != self.root {
            return Err(GenesisError::Root { built, record: self.root });
        }
        let (replica, node, built) = self.start(world, Some(me), clock, runner)?;
        if built != self.replica_root {
            return Err(GenesisError::ReplicaRoot { built, record: self.replica_root });
        }
        Ok((replica, node))
    }

    /// `--check-replay`'s replica (crate::replay): the record's frame-0 world, refused unless its root and then the
    /// replica's are the record's, as [`Genesis::build`] does, but with no local member. A replay computes the agreed
    /// state, never the author's own prediction of its commit (logic.md 6.2a option (i)), which a replica whose local
    /// member made the commit runs until the commit is attested.
    pub fn replay_replica(
        &self,
        clock: Arc<dyn FrameClock>,
        runner: Box<dyn ScriptRunner>,
    ) -> Result<Box<dyn Replica>, GenesisError> {
        if self.part_of.is_some() {
            return Err(GenesisError::World("the home was opened in part, and a replay needs all of it".into()));
        }
        let world = self.world()?;
        let built = world.root_hash(DomainId(0));
        if built != self.root {
            return Err(GenesisError::Root { built, record: self.root });
        }
        let (replica, _, built) = self.start(world, None, clock, runner)?;
        if built != self.replica_root {
            return Err(GenesisError::ReplicaRoot { built, record: self.replica_root });
        }
        Ok(Box::new(replica))
    }

    /// A joiner's replica (app.md 4, "B's state at E"): empty, a bare world at the record's rate on this build's cut
    /// grid, with `me` local and `runner` running its scripts. pe-diverge's join imports E's whole state into it, and
    /// nothing steps it before (replica.md 6.2, "Joining"). Refuses a clock at another rate than the record's.
    pub fn empty_replica(
        &self,
        me: MemberKey,
        clock: Arc<dyn FrameClock>,
        runner: Box<dyn ScriptRunner>,
    ) -> Result<Box<dyn Replica>, GenesisError> {
        if clock.rate_hz() != self.rate.hz() {
            return Err(GenesisError::ClockRate { clock: clock.rate_hz(), record: self.rate.hz() });
        }
        let mut world = World::new(0, BlobStore::default());
        world.set_rate(self.rate);
        let mut config = replica_config(&self.node_config(), self.rate, clock);
        config.local = Some(me);
        let replica = ReplicaImpl::new(FaultWorld::armed(PeWorld::new(world, DomainId(0))), config)
            .map_err(|e| GenesisError::World(format!("{e:?}")))?
            .with_runner(runner);
        let replica = crate::world::probed(crate::world::with_reruns(replica));
        Ok(Box::new(replica))
    }

    /// The session's line: pe-world's `genesis_line` of the record's bytes without the roots (module doc).
    ///
    /// # Panics
    ///
    /// If a field is past the record's bounds, which [`Genesis::ball_pit`] and [`Genesis::decode`] refuse.
    pub fn line(&self) -> LineId {
        preset::genesis_line(&self.encode_params())
    }

    /// pe-agree's genesis cut: the line's first, at frame 0, with no heads.
    pub fn genesis_cut(&self) -> Cut {
        Cut { at: CutRef { line: self.line(), height: 0, frame: Frame(0) }, heads: Vec::new() }
    }

    /// The record's bytes: its parameters, then `0 ‖ the two roots`, or `1 ‖ the hash of the home's file`.
    ///
    /// # Panics
    ///
    /// As [`Genesis::line`].
    pub fn encode(&self) -> Vec<u8> {
        let mut b = self.encode_params();
        match &self.part_of {
            None => {
                b.push(0);
                b.extend_from_slice(&self.root.0);
                b.extend_from_slice(&self.replica_root.0);
            }
            Some(file) => {
                b.push(1);
                b.extend_from_slice(&file.0);
            }
        }
        b
    }

    /// The record in `bytes`, all of them. It checks the encoding and the values' ranges, not who the members are:
    /// that is [`Genesis::check`].
    pub fn decode(bytes: &[u8]) -> Result<Genesis, GenesisError> {
        let mut r = Reader(bytes);
        let format = r.u16()?;
        if format != FORMAT {
            return Err(GenesisError::Format { record: format, mine: FORMAT });
        }
        let nonce = r.array()?;
        let domain = r.array()?;
        let build_len = r.u16()? as usize;
        let build = r.bytes(build_len, MAX_BUILD, "build id too long")?.to_vec();
        let count = r.u8()? as usize;
        if count > MAX_MEMBERS {
            return Err(GenesisError::Decode("too many members"));
        }
        let mut members = Vec::with_capacity(count);
        for _ in 0..count {
            let key = MemberKey(r.array()?);
            let role = match r.u8()? {
                0 => Role::Opener,
                1 => Role::Joiner,
                _ => return Err(GenesisError::Decode("unknown role")),
            };
            members.push((key, role));
        }
        let agree = Hash(r.array()?);
        let rate = SimRate::new(r.u32()?).ok_or(GenesisError::Decode("rate out of range"))?;
        let cut_interval_ms = r.u32()?;
        if cut_interval_ms == 0 {
            return Err(GenesisError::Decode("cut interval of zero"));
        }
        let display_delay_ms = r.u32()?;
        if display_delay_ms > MAX_DISPLAY_DELAY_MS {
            return Err(GenesisError::Decode("display delay out of range"));
        }
        let input_delay_frames = r.u8()?;
        if input_delay_frames > MAX_INPUT_DELAY_FRAMES {
            return Err(GenesisError::Decode("input delay out of range"));
        }
        let gravity = [f32::from_bits(r.u32()?), f32::from_bits(r.u32()?), f32::from_bits(r.u32()?)];
        if !gravity.iter().all(|g| g.is_finite()) {
            return Err(GenesisError::Decode("gravity not finite"));
        }
        let name_len = r.u8()? as usize;
        let name = std::str::from_utf8(r.bytes(name_len, MAX_NAME, "preset name too long")?)
            .map_err(|_| GenesisError::Decode("preset name not UTF-8"))?
            .to_owned();
        let version = r.u32()?;
        let seed = r.u64()?;
        let balls = r.u32()?;
        let (origin, used) = Pos::decode(r.0).map_err(|_| GenesisError::Decode("origin"))?;
        r.0 = &r.0[used..];
        let epoch_ns = r.u64()? as i64;
        let (root, replica_root, part_of) = match r.u8()? {
            0 => (Hash(r.array()?), Hash(r.array()?), None),
            1 => (Hash::ZERO, Hash::ZERO, Some(Hash(r.array()?))),
            _ => return Err(GenesisError::Decode("unknown kind of start")),
        };
        if !r.0.is_empty() {
            return Err(GenesisError::Decode("trailing bytes"));
        }
        let preset = Preset { name, version, seed, balls, origin };
        Ok(Genesis {
            format,
            nonce,
            domain,
            build,
            members,
            agree,
            rate,
            cut_interval_ms,
            display_delay_ms,
            input_delay_frames,
            gravity,
            preset,
            epoch_ns,
            root,
            replica_root,
            part_of,
            home: None,
            home_access: None,
            home_left: Default::default(),
        })
    }

    /// Refuses a value past the record's bounds: the ones `decode` refuses, so nothing is ever cut to fit.
    fn bounds(&self) -> Result<(), GenesisError> {
        for (field, len, max) in [
            ("build id", self.build.len(), MAX_BUILD),
            ("member list", self.members.len(), MAX_MEMBERS),
            ("preset name", self.preset.name.len(), MAX_NAME),
        ] {
            if len > max {
                return Err(GenesisError::TooLong { field, len, max });
            }
        }
        if self.display_delay_ms > MAX_DISPLAY_DELAY_MS {
            return Err(GenesisError::TooLong {
                field: "display delay (ms)",
                len: self.display_delay_ms as usize,
                max: MAX_DISPLAY_DELAY_MS as usize,
            });
        }
        if self.input_delay_frames > MAX_INPUT_DELAY_FRAMES {
            return Err(GenesisError::TooLong {
                field: "input delay (frames)",
                len: self.input_delay_frames as usize,
                max: MAX_INPUT_DELAY_FRAMES as usize,
            });
        }
        Ok(())
    }

    fn encode_params(&self) -> Vec<u8> {
        if let Err(e) = self.bounds() {
            panic!("a genesis record past its bounds ({e}): ball_pit and decode refuse them");
        }
        let mut b = Vec::new();
        b.extend_from_slice(&self.format.to_le_bytes());
        b.extend_from_slice(&self.nonce);
        b.extend_from_slice(&self.domain);
        b.extend_from_slice(&(self.build.len() as u16).to_le_bytes());
        b.extend_from_slice(&self.build);
        b.push(self.members.len() as u8);
        for (key, role) in &self.members {
            b.extend_from_slice(&key.0);
            b.push(match role {
                Role::Opener => 0,
                Role::Joiner => 1,
            });
        }
        b.extend_from_slice(&self.agree.0);
        b.extend_from_slice(&self.rate.hz().to_le_bytes());
        b.extend_from_slice(&self.cut_interval_ms.to_le_bytes());
        b.extend_from_slice(&self.display_delay_ms.to_le_bytes());
        b.push(self.input_delay_frames);
        for g in self.gravity {
            b.extend_from_slice(&g.to_bits().to_le_bytes());
        }
        b.push(self.preset.name.len() as u8);
        b.extend_from_slice(self.preset.name.as_bytes());
        b.extend_from_slice(&self.preset.version.to_le_bytes());
        b.extend_from_slice(&self.preset.seed.to_le_bytes());
        b.extend_from_slice(&self.preset.balls.to_le_bytes());
        self.preset.origin.encode(&mut b);
        b.extend_from_slice(&self.epoch_ns.to_le_bytes());
        b
    }

    /// The frame-0 world the record describes, on its line.
    fn world(&self) -> Result<World, GenesisError> {
        self.world_and_left().map(|(w, _)| w)
    }

    /// [`Genesis::world`], with what of the home's content it left out.
    fn world_and_left(&self) -> Result<(World, pe_world::content::Placed), GenesisError> {
        let session = Session {
            seed: self.preset.seed,
            origin: self.preset.origin,
            preset: self.preset()?,
            line: self.line(),
            rate: self.rate,
            gravity: self.gravity,
            agree: self.agree.0.to_vec(),
            members: self.members.iter().map(|&(key, role)| (key, role.perms())).collect(),
        };
        let (mut w, left) =
            preset::m1_session_home(&session, BlobStore::default(), self.home.as_deref(), self.home_access.as_ref())
                .map_err(|e| GenesisError::World(format!("{e:?}")))?;
        w.set_gov(self.table().opened(Frame(0), self.members.iter().map(|&(key, role)| (key, role.perms()))));
        Ok((w, left))
    }

    /// The replica over `world` with `me` local (none for a replay) and `runner` running its scripts, its root at frame
    /// 0, and pe-agree's configuration ([`node_config`]). Refuses a clock at another rate than the record's, and a
    /// configuration whose consensus hash isn't the record's `agree`: on A that can't happen, since A's record takes
    /// `agree` from the same function; on B it holds even if [`Genesis::check`] was skipped.
    fn start(
        &self,
        world: World,
        me: Option<MemberKey>,
        clock: Arc<dyn FrameClock>,
        runner: Box<dyn ScriptRunner>,
    ) -> Result<(ReplicaImpl<FaultWorld>, NodeConfig, Hash), GenesisError> {
        if clock.rate_hz() != self.rate.hz() {
            return Err(GenesisError::ClockRate { clock: clock.rate_hz(), record: self.rate.hz() });
        }
        let keys = self.keys();
        // The world's governance members are agreement's, the voters: 6.2a's voter snapshot takes them from the world,
        // and in M1 every member votes, so it is checked, never assumed (@design-reviewer,
        // @coordinator-opus). Both lists are in key order.
        let snapshot = world.snapshot(Frame(0));
        let governance: Vec<MemberKey> = snapshot.members().map(|(k, _)| k).collect();
        if governance != keys {
            return Err(GenesisError::Governance { world: governance, agree: keys });
        }
        let node = self.node_config();
        let mine = node.consensus_hash();
        if mine != self.agree {
            return Err(GenesisError::Agree { record: self.agree, mine });
        }
        let settings_ms = interval_ms(&node)?;
        if settings_ms != self.cut_interval_ms {
            return Err(GenesisError::World(format!(
                "the record's cut interval, {} ms, isn't its consensus settings' {settings_ms} ms",
                self.cut_interval_ms
            )));
        }
        let mut config = replica_config(&node, self.rate, clock);
        config.local = me;
        // A saved home's piles, as they were ([`Genesis::replay_replica`]'s too: frame 0 is one state).
        let piles = self.home.as_deref().map(|c| preset::home::content_piles(self.line(), self.preset.seed, c));
        // What was called back or taken away while its place wasn't loaded has just gone ([`pe_world::content::Content::late`]). The rest of
        // such a pile starts awake, and nothing is wrong with the file.
        let there = |p: &pe_world::piles::Rows| p.members.iter().chain(&p.on).all(|x| world.store().exists(*x));
        let row = |p: pe_world::piles::Rows| PileRows { members: p.members, statics: p.on, bytes: p.bytes };
        let piles: Vec<PileRows> = piles.into_iter().flatten().filter(there).map(row).collect();
        let replica = ReplicaImpl::opened(FaultWorld::armed(PeWorld::new(world, DomainId(0))), config, &piles)
            .map_err(|e| GenesisError::World(format!("{e:?}")))?
            .with_runner(runner);
        if let (n @ 1.., Some(why)) = replica.refused_piles() {
            crate::err!(
                "home: {n} of {} piles didn't fit their things and start awake; the first: {why:?}",
                piles.len()
            );
        }
        let replica = crate::world::probed(crate::world::with_reruns(replica));
        let root = match self.part_of {
            Some(_) => Hash::ZERO,
            None => replica.live_root(Frame(0)).ok_or_else(|| GenesisError::World("no root at frame 0".into()))?,
        };
        Ok((replica, node, root))
    }
}

/// The `agree` hash this build writes into a record and expects in one: pe-agree's `NodeConfig::consensus_hash` of
/// the configuration [`Genesis::start`] runs. That hash leaves out the line, the members and the genesis cut (the
/// record carries them, and the line derives from the record, `agree` included), so it is taken here from a
/// configuration with placeholders for them, before a line exists; `start` compares it with the real one.
pub fn consensus_hash() -> Hash {
    settings().consensus_hash()
}

/// This build's consensus settings (pe-agree's defaults), with placeholders for the line, the members and the genesis
/// cut, which [`consensus_hash`] leaves out: the source of a record's `agree` and cut interval, and of a solo world's
/// cut grid (world.rs).
pub(crate) fn settings() -> NodeConfig {
    let line = LineId(Hash([0; 32]));
    let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
    node_config(line, Vec::new(), genesis)
}

/// The replica's settings at `rate` on `node`'s cut grid. `cut_every` is `NodeConfig::cut_every`, the frames between
/// cuts that pe-agree's voters require (they refuse a cut off the grid), so the replica's live roots and keyframes
/// sit on the cuts' frames and serve every vote without re-stepping (@world-chunks's cut grid). `ReplicaConfig::new`
/// rounds the interval up instead, which differs wherever it isn't a whole number of frames: 0.1 s is 7.2 frames at
/// 72 Hz, a grid of 7 for pe-agree and 8 for the rounding up.
/// Its physics worlds step on [`physics_workers`] threads.
pub(crate) fn replica_config(node: &NodeConfig, rate: SimRate, clock: Arc<dyn FrameClock>) -> ReplicaConfig {
    let mut config = ReplicaConfig::new(rate, Duration::from_secs_f64(node.cut_interval_s), clock);
    config.cut_every = node.cut_every(rate.hz());
    // (M2 F1) Signature frames: pe-agree's interval, rounded to this grid by both (note 4d).
    config.sig_every = node.sig_every;
    config.state_every = node.state_every;
    config.physics = config.physics.with_workers(physics_workers());
    config.skip_replay_roots = skip_replay_roots();
    // Only signature frames' roots are used (M2 F6), so a session's live line takes no other.
    config.skip_unsigned_roots = skip_replay_roots();
    match kept_view() {
        KeptView::On => {}
        KeptView::Off => config.keep_view = false,
        KeptView::Checked => config.check_kept_view = true,
    }
    // A merge restores at a final cut up to the merge window back (S7 row 4b): the replica keeps final cuts that far.
    config.kept.window = (node.merge_window_s.max(0.0) * f64::from(rate.hz())).ceil() as u64;
    config
}

/// The physics worker threads of every replica this process opens from now on: 1 (serial, the default) unless main
/// sets it from `PE_PHYSICS_WORKERS` (the re-solve ladder's E2 trial; docs/parallel-physics.md). A local setting: the
/// worker count is the one physics setting that changes no result (pe-physics `PhysicsConfig::workers`), so members
/// may run different counts.
static PHYSICS_WORKERS: AtomicI32 = AtomicI32::new(1);

/// Set [`physics_workers`], clamped to 1..=32 (pe-physics's range); returns the count set.
pub fn set_physics_workers(n: i32) -> i32 {
    let n = n.clamp(1, 32);
    PHYSICS_WORKERS.store(n, Ordering::Relaxed);
    n
}

/// The physics worker threads new replicas step with ([`set_physics_workers`]).
pub fn physics_workers() -> i32 {
    PHYSICS_WORKERS.load(Ordering::Relaxed)
}

/// Whether replicas opened from now on skip the cut roots nobody signs: a re-step's (pe-replica's
/// `ReplicaConfig::skip_replay_roots`, E3) and the live line's (`ReplicaConfig::skip_unsigned_roots`). On unless main
/// reads `PE_SKIP_REPLAY_ROOTS=0`, a switch for trouble and for measuring them against their absence. Local: it changes
/// no root.
static SKIP_REPLAY_ROOTS: AtomicBool = AtomicBool::new(true);

/// Set [`skip_replay_roots`].
pub fn set_skip_replay_roots(on: bool) {
    SKIP_REPLAY_ROOTS.store(on, Ordering::Relaxed);
}

/// Whether new replicas leave re-steps' grid roots to votes ([`set_skip_replay_roots`]).
pub fn skip_replay_roots() -> bool {
    SKIP_REPLAY_ROOTS.load(Ordering::Relaxed)
}

/// How replicas opened from now on make a view's list of objects (`ReplicaConfig::keep_view`): what a player sees is the
/// same at each. On unless main reads `PE_KEPT_VIEW`: `0`, for trouble (every object built at every frame, as before),
/// or `check`, which compares each list with one built anew and ends the process at a difference. This crate's own
/// tests check, in release too, where the long ones run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum KeptView {
    On,
    Off,
    Checked,
}

static KEPT_VIEW: AtomicU8 = AtomicU8::new((if cfg!(test) { KeptView::Checked } else { KeptView::On }) as u8);

/// Set [`kept_view`].
pub fn set_kept_view(to: KeptView) {
    KEPT_VIEW.store(to as u8, Ordering::Relaxed);
}

/// How new replicas make a view's list ([`set_kept_view`]).
pub fn kept_view() -> KeptView {
    match KEPT_VIEW.load(Ordering::Relaxed) {
        x if x == KeptView::Off as u8 => KeptView::Off,
        x if x == KeptView::Checked as u8 => KeptView::Checked,
        _ => KeptView::On,
    }
}

/// A configuration's cut interval in whole milliseconds, as a record carries it: at least 1 and within `u32`.
fn interval_ms(node: &NodeConfig) -> Result<u32, GenesisError> {
    let ms = (node.cut_interval_s * 1000.0).round();
    if (1.0..=u32::MAX as f64).contains(&ms) {
        Ok(ms as u32)
    } else {
        Err(GenesisError::World("the cut interval is out of range".into()))
    }
}

/// pe-agree's configuration of a session: every setting the members must share is this build's, pe-agree's
/// defaults but one. net.rs may change only the local ones ([`Genesis::ball_pit`]), which `consensus_hash` leaves out,
/// and today changes none. One function for [`consensus_hash`] and [`Genesis::start`], so the hash a record carries and
/// the configuration a machine runs can't drift apart.
///
/// The one: the silence tally is off (`silence_s` infinite, which pe-agree reads as "never removes"). The user ruled
/// that a silent machine is never dropped (11-29, Q2 b), after accepting the 30 s removal on 11-27; the later ruling
/// stands (@coordinator-opus). Players are told instead ([`crate::responding`]). `silence_s` is in the consensus hash,
/// so a build with the tally on and one with it off refuse each other.
///
/// Its pe-world settings come from [`world_node`].
fn node_config(line: LineId, members: Vec<MemberKey>, genesis: Cut) -> NodeConfig {
    let mut c = world_node(line, members, genesis);
    c.silence_s = f64::INFINITY;
    c.state_every = parts_every(states_parts(), &c);
    c.parts_only = PARTS_ONLY.load(Ordering::Relaxed);
    c
}

/// (Regions) How often members state their parts of a domain with a range: as often as they would sign a whole one.
fn parts_every(on: bool, c: &NodeConfig) -> u64 {
    if on { c.sig_every } else { 0 }
}

/// (Regions) Whether the games that this process plays state their parts where a domain has a range, without which nobody can give
/// anybody a place, or join there. Off until main sets it, as every game that somebody plays does (`regions_on` there). A consensus setting: a domain's record
/// says nothing of a range, so everybody in it has to run with the same, and a game that doesn't is refused by name.
static STATES_PARTS: AtomicBool = AtomicBool::new(false);

/// Set [`states_parts`], before any session is made.
pub fn set_states_parts(on: bool) {
    STATES_PARTS.store(on, Ordering::Relaxed);
    pe_api::names::offer_range(on);
}

/// (Regions) What a new domain starts with, in cells: [`Reach::NEAR`](pe_seams::presence::Reach::NEAR), also a small one (the user's
/// default); 0, all of it, in a game that states no parts.
pub fn new_range() -> u32 {
    range_of_new(states_parts())
}

pub(crate) fn range_of_new(parts: bool) -> u32 {
    match pe_seams::presence::Reach::NEAR {
        pe_seams::presence::Reach::Cells(n) if parts => n.into(),
        _ => 0,
    }
}

/// (Regions, step 5) Whether members then also send each other only what concerns the other. Only with this is whoever comes back after a
/// dropout held back, and both sides' work put together ([`NodeConfig::parts_only`]). Without it the others go on without whoever is silent
/// all the same, and what that one did meanwhile then goes in below what is settled, action by action: neither the way from before
/// regions nor this one, so nothing about coming back is to be tried that way. Off until main sets it, as every game that somebody plays does; a consensus
/// setting too.
static PARTS_ONLY: AtomicBool = AtomicBool::new(false);

/// Set [`PARTS_ONLY`], and with it [`states_parts`], before any session is made.
pub fn set_parts_only() {
    set_states_parts(true);
    PARTS_ONLY.store(true, Ordering::Relaxed);
}

/// [`set_parts_only`].
pub fn parts_only() -> bool {
    PARTS_ONLY.load(Ordering::Relaxed)
}

/// [`set_states_parts`].
pub fn states_parts() -> bool {
    STATES_PARTS.load(Ordering::Relaxed)
}

/// pe-agree's defaults for a node over pe-world: every pe-app construction starts here, never at `NodeConfig::new`.
/// pe-agree's member filter (M2 F4b) judges an entry at its place in the world's apply order, so it takes pe-world's
/// phase rule: hand, move, body-hand and finger inputs apply in their frame's first phase, grabs and pushes after.
/// `NodeConfig::new`'s default ("every Input is first") is pe-replica's mock world's rule, and would judge a grab or
/// push in a kick's frame differently from pe-world (@engine-architect, F4b review Low 1).
pub(crate) fn world_node(line: LineId, members: Vec<MemberKey>, genesis: Cut) -> NodeConfig {
    let mut c = NodeConfig::new(line, members, genesis);
    // (Row 5's tick budget) Received entries are taken in at most about 4 ms a tick; a burst waits for later ticks.
    c.ingest_budget_ns = pe_agree::INGEST_BUDGET_NS;
    c.first_phase = world_first_phase;
    c
}

/// pe-world's apply phase for pe-agree's member filter: a hand input (phase 0) applies first in its frame.
fn world_first_phase(e: &pe_seams::SignedEntry) -> bool {
    pe_world::input_phase(e) == 0
}

/// (Remembered domains) A fresh domain id from the operating system's randomness, for a world that starts here: a new
/// save (a home's first `domain.toml`, or one written before ids) or a session of a preset. A fork or a timeline of a
/// saved world keeps the world's id instead.
pub fn fresh_domain() -> Result<[u8; 16], GenesisError> {
    let mut id = [0; 16];
    getrandom::fill(&mut id).map_err(|_| GenesisError::World("no randomness from the OS".into()))?;
    Ok(id)
}

/// A fresh session nonce from the operating system's randomness (getrandom, the source pe-net-crypto uses).
pub fn fresh_nonce() -> Result<[u8; 32], GenesisError> {
    let mut nonce = [0; 32];
    getrandom::fill(&mut nonce).map_err(|_| GenesisError::World("no randomness from the OS".into()))?;
    Ok(nonce)
}

/// A cursor over a record's bytes.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize, max: usize, too_long: &'static str) -> Result<&'a [u8], GenesisError> {
        if n > max {
            return Err(GenesisError::Decode(too_long));
        }
        if self.0.len() < n {
            return Err(GenesisError::Decode("cut short"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], GenesisError> {
        let b = self.bytes(N, N, "cut short")?;
        Ok(b.try_into().expect("N bytes"))
    }
    fn u8(&mut self) -> Result<u8, GenesisError> {
        Ok(self.array::<1>()?[0])
    }
    fn u16(&mut self) -> Result<u16, GenesisError> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    fn u32(&mut self) -> Result<u32, GenesisError> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    fn u64(&mut self) -> Result<u64, GenesisError> {
        Ok(u64::from_le_bytes(self.array()?))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::clock::LocalClock;
    use pe_replica::logic::LogicRunner;
    use pe_seams::HostTime;

    const A: MemberKey = MemberKey([0xa1; 32]);
    const B: MemberKey = MemberKey([0x0b; 32]);
    const BUILD: &[u8] = b"pe test build";

    /// Every pe-agree node pe-app builds runs over pe-world, so it starts at [`world_node`] and takes pe-world's
    /// phase rule for the member filter. The guard: the only `NodeConfig::new` in pe-app's sources, tests and examples
    /// is `world_node`'s own. Red: a construction at `NodeConfig::new` (the mock world's rule; F4b review Low 1).
    #[test]
    fn every_pe_app_node_starts_at_world_node() {
        fn scan(dir: &std::path::Path, found: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).expect("a source folder") {
                let p = e.expect("an entry").path();
                if p.is_dir() {
                    scan(&p, found);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).expect("a source file");
                    let pattern = ["NodeConfig", "::new("].concat();
                    for (i, line) in text.lines().enumerate() {
                        if line.contains(&pattern) {
                            found.push(format!("{}:{}", p.display(), i + 1));
                        }
                    }
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut found = Vec::new();
        for dir in ["src", "tests", "examples"] {
            scan(&root.join(dir), &mut found);
        }
        assert_eq!(found.len(), 1, "build pe-app's nodes with genesis::world_node: {found:?}");
        assert!(found[0].replace('\\', "/").contains("src/genesis.rs:"), "{found:?}");
    }

    fn clock() -> Arc<dyn FrameClock> {
        Arc::new(LocalClock::new(HostTime(0), SimRate::DEFAULT))
    }

    /// pe-logic's runner, as the binary hands it to each replica it builds.
    fn runner() -> Box<dyn ScriptRunner> {
        let (settings, run) = crate::net::runner_settings();
        Box::new(LogicRunner::new(settings, run).expect("a runner"))
    }

    fn params() -> Params {
        Params {
            nonce: [5; 32],
            domain: [6; 16],
            build: BUILD.to_vec(),
            opener: A,
            joiner: Some(B),
            rate: SimRate::DEFAULT,
            display_delay_ms: 0,
            input_delay_frames: 0,
            gravity: pe_world::GRAVITY,
            seed: 11,
            preset: preset::Preset::BallPit { balls: 24 },
            origin: Pos::ORIGIN,
            epoch_ns: 2_000_000_000,
            home: None,
            home_access: None,
        }
    }

    /// A session's record.
    pub fn a_record() -> Genesis {
        Genesis::ball_pit_concrete(&params(), clock(), runner()).expect("a genesis").0
    }

    /// B rebuilds A's frame-0 world from the record alone: the same root, the same line and pe-agree configuration,
    /// and each machine's own member marked local. The record survives its bytes.
    #[test]
    fn the_second_machine_rebuilds_the_first_machine_s_world_from_the_record() {
        let (g, mut a, node_a) = Genesis::ball_pit_concrete(&params(), clock(), runner()).expect("A's genesis");
        assert_eq!(g.members, vec![(B, Role::Joiner), (A, Role::Opener)], "sorted by key, with roles");
        let bytes = g.encode();
        let got = Genesis::decode(&bytes).expect("a record");
        assert_eq!(got, g);
        got.check(B, A, BUILD).expect("B's check");
        let (mut b, node_b) = got.build_concrete(B, clock(), runner()).expect("B's genesis");
        let source = crate::standin::SoloAgreement::new(g.line());
        let ra = a.root_of_cut(&g.genesis_cut(), &source).expect("A's root at frame 0");
        let rb = b.root_of_cut(&g.genesis_cut(), &source).expect("B's root at frame 0");
        // The record's root is the world's as built; constructing a replica writes into it (its physics), the same on
        // both machines, and the record's replica root is each one's root at the genesis cut.
        assert_eq!((ra, rb), (g.replica_root, g.replica_root), "both replicas start from the record's state");
        assert_ne!(g.replica_root, g.root, "the replica's physics is in its root");
        let world = got.world().expect("the record's world");
        let snap = world.snapshot(world.frame());
        assert_eq!(
            (snap.perms(A), snap.perms(B)),
            (Some(perm::ADMIN | perm::EDITOR | perm::AGENT), Some(perm::ADMIN | perm::EDITOR | perm::AGENT)),
            "both members are admins with agent powers, the user's default for a session"
        );
        assert_eq!((node_b.line, node_b.members.clone()), (node_a.line, node_a.members.clone()));
        assert_eq!((node_a.line, node_a.members.clone()), (g.line(), vec![B, A]));
        assert_eq!(node_a.genesis.at, CutRef { line: g.line(), height: 0, frame: Frame(0) });
        let mine = |r: &dyn Replica, k| r.view().objects.iter().filter(|o| o.hand_of.is_some_and(|h| h.0 == k)).count();
        assert_eq!((mine(&a, A), mine(&b, B)), (2, 2), "both members' hands are in both worlds");
    }

    /// The friend test's plane (`--preset plane`): the record names `plane` v1 with no balls, B rebuilds the same
    /// world from it (the joiner's own flag never reaches `join_at_cut`), and a record naming the plane with balls, or
    /// another version, is an unknown preset.
    #[test]
    fn a_plane_record_rebuilds_the_plane_and_a_plane_with_balls_is_refused() {
        let p = Params { preset: preset::Preset::Plane, ..params() };
        let (g, mut a, _) = Genesis::ball_pit_concrete(&p, clock(), runner()).expect("A's genesis");
        assert_eq!((g.preset.name.as_str(), g.preset.version, g.preset.balls), (PLANE, PLANE_VERSION, 0));
        let got = Genesis::decode(&g.encode()).expect("a record");
        assert_eq!(got.preset(), Ok(preset::Preset::Plane));
        got.check(B, A, BUILD).expect("B's check");
        let (mut b, _) = got.build_concrete(B, clock(), runner()).expect("B's genesis");
        let source = crate::standin::SoloAgreement::new(g.line());
        let ra = a.root_of_cut(&g.genesis_cut(), &source).expect("A's root");
        let rb = b.root_of_cut(&g.genesis_cut(), &source).expect("B's root");
        assert_eq!((ra, rb), (g.replica_root, g.replica_root));
        let world = got.world().expect("the plane");
        assert!(preset::find(&world, preset::plane_names::TEMPLATES).is_some());
        let pit = Genesis::ball_pit(&params(), clock(), runner()).expect("the pit").0;
        assert_ne!(pit.root, g.root);
        for bad in [|r: &mut Genesis| r.preset.balls = 8, |r: &mut Genesis| r.preset.version += 1] {
            let mut r = got.clone();
            bad(&mut r);
            assert!(matches!(r.preset(), Err(GenesisError::Preset { .. })), "{:?}", r.preset);
        }
    }

    /// A opens alone (app.md 4, "Joining from a cut"): the record names A only, with its role, and A's world, replica
    /// and pe-agree configuration hold A alone. pe-agree's governance table is the world's member table: the same
    /// bits. A joiner's check takes the record; the interim's, which wants two members, refuses it.
    #[test]
    fn a_world_opened_alone_names_the_opener_only() {
        let alone = Params { joiner: None, ..params() };
        let (g, a, node) = Genesis::ball_pit(&alone, clock(), runner()).expect("A's genesis alone");
        assert_eq!(g.members, vec![(A, Role::Opener)]);
        let all = perm::ADMIN | perm::EDITOR | perm::AGENT;
        let world = g.world().expect("the record's world");
        let snap = world.snapshot(world.frame());
        assert_eq!(snap.members().collect::<Vec<_>>(), vec![(A, all)], "the world's member table");
        assert_eq!(node.genesis_gov.roles().collect::<Vec<_>>(), vec![(A, all)], "agreement's, the same bits");
        assert_eq!((node.line, node.members.clone()), (g.line(), vec![A]));
        let hands = a.view().objects.iter().filter(|o| o.hand_of.is_some_and(|h| h.0 == A)).count();
        assert_eq!(hands, 2, "A's two hands");
        let home = Params { preset: preset::Preset::Home, home_access: Some(Default::default()), ..alone.clone() };
        let (home, _, at_home) = Genesis::ball_pit(&home, clock(), runner()).expect("a home");
        // Another world with a range of its own is no home.
        let ranged = pe_world::preset::HomeAccess { range: 2, ..Default::default() };
        let ranged = Params { home_access: Some(ranged), ..alone.clone() };
        let (g, _, node) = Genesis::ball_pit(&ranged, clock(), runner()).expect("with a range");
        use pe_seams::presence::Reach;
        assert!(g.world().expect("its world").sim_range() == Reach::NEAR);
        // The built-ins have the home's preset and a range, and are nobody's home.
        let built = pe_world::preset::HomeAccess { range: 2, only_range: true, ..Default::default() };
        let built = Params { preset: preset::Preset::Home, home_access: Some(built), ..alone.clone() };
        let (built, _, at_built) = Genesis::ball_pit(&built, clock(), runner()).expect("the built-ins");
        let before = Params { preset: preset::Preset::Home, home_access: None, ..alone.clone() };
        let before = Genesis::ball_pit(&before, clock(), runner()).expect("without a range").0;
        let [now, was] = [&built, &before].map(|g| g.world().expect("its world"));
        assert_eq!((now.sim_range(), was.sim_range()), (Reach::NEAR, Reach::Everything));
        assert_eq!((now.who(), now.invited()), (was.who(), was.invited()), "who may join stays as it was");
        // A confidant of an admin, a friend of one, another player's friend, a stranger (the user, 2026-12-23).
        for (g, node, wanted) in
            [(&g, &node, [0, 0, 1, 1]), (&home, &at_home, [0, 1, 1, 1]), (&built, &at_built, [0, 0, 1, 1])]
        {
            let world = g.world().expect("its world");
            let joins = pe_seams::Row::ALL.map(|row| world.snapshot(world.frame()).gov().cell(row));
            let agreed = pe_seams::Row::ALL.map(|row| node.genesis_table.cell(row));
            assert_eq!((joins, agreed), (wanted, wanted), "who comes in as what, in both tables");
        }
        let got = Genesis::decode(&g.encode()).expect("a record");
        // Its range isn't in the record: whoever joins has that from a signed state.
        assert_eq!(got, Genesis { home_access: None, ..g.clone() });
        got.check_joining(BUILD).expect("a joiner's check");
        assert_eq!(got.check(B, A, BUILD), Err(GenesisError::Members("not exactly two")), "the interim's");
        let (two, _, _) = Genesis::ball_pit(&params(), clock(), runner()).expect("the interim's genesis");
        assert_ne!(two.line(), g.line(), "the members are in the line");
    }

    /// (Regions) In a home whose file gives it a range the limits go by cell from the end of its first frame on. In one without, they are for
    /// all of it. That it is so in the game of whoever opens it and in a joiner's, a whole game in `sim.rs` shows. Red as it was: nothing switched them on.
    #[test]
    fn a_home_with_a_range_limits_each_cell() {
        for (file, by_cell) in [("range = 1", true), ("", false)] {
            let home_access = Some(crate::home::Settings::decode(file).access());
            let p = Params { joiner: None, preset: preset::Preset::Home, home_access, ..params() };
            let (g, ..) = Genesis::ball_pit(&p, clock(), runner()).expect("a home");
            let mut world = g.world().expect("its world");
            world.end_frame(world.frame());
            assert_eq!(world.limits_by_cell(), by_cell, "{file:?}");
        }
    }

    /// A joiner's check of the record refuses one field altered, naming it, before anything is built.
    #[test]
    fn a_joiner_s_check_refuses_a_record_naming_what_differs() {
        let (g, _, _) = Genesis::ball_pit(&Params { joiner: None, ..params() }, clock(), runner()).expect("alone");
        let refused = |change: &dyn Fn(&mut Genesis)| {
            let mut altered = g.clone();
            change(&mut altered);
            Genesis::decode(&altered.encode()).expect("still a record").check_joining(BUILD)
        };
        assert!(matches!(refused(&|r| r.build = b"another build".to_vec()), Err(GenesisError::Build { .. })));
        assert!(matches!(refused(&|r| r.preset.version += 1), Err(GenesisError::Preset { .. })));
        assert!(matches!(refused(&|r| r.agree = Hash([8; 32])), Err(GenesisError::Agree { .. })));
        assert_eq!(refused(&|r| r.members.clear()), Err(GenesisError::Members("none")));
        assert_eq!(
            refused(&|r| r.members.push((A, Role::Joiner))),
            Err(GenesisError::Members("not sorted by key, or one key twice"))
        );
        let mut format = g.encode();
        format[0] ^= 1;
        assert!(matches!(Genesis::decode(&format), Err(GenesisError::Format { .. })));
    }

    /// The line is the record without its roots: they don't move it, every parameter does.
    #[test]
    fn the_line_is_the_hash_of_the_record_without_its_root() {
        let (g, _, _) = Genesis::ball_pit(&params(), clock(), runner()).expect("A's genesis");
        let bytes = g.encode();
        // Before the roots, a byte says that they come.
        let want = preset::genesis_line(&bytes[..bytes.len() - 65]);
        assert_eq!(g.line(), want);
        let mut other = g.clone();
        other.root = Hash([1; 32]);
        other.replica_root = Hash([2; 32]);
        assert_eq!(other.line(), g.line(), "the roots are not in the line");
        let mut other = g.clone();
        other.cut_interval_ms += 1;
        assert_ne!(other.line(), g.line(), "the cut interval, which the root doesn't cover, is in the line");
        let mut other = g.clone();
        other.epoch_ns += 1;
        assert_ne!(other.line(), g.line(), "so is the epoch");
        let mut other = g.clone();
        other.display_delay_ms += 1;
        assert_ne!(other.line(), g.line(), "and B's delay, which the root doesn't cover either");
        let mut other = g.clone();
        other.nonce[0] ^= 1;
        assert_ne!(other.line(), g.line(), "and the nonce, so two sessions never share a line");
        // (Remembered domains) And the domain id, so no member can be told another; it round-trips with the record.
        let mut other = g.clone();
        other.domain[0] ^= 1;
        assert_ne!(other.line(), g.line(), "and the domain id");
        assert_eq!(Genesis::decode(&g.encode()).map(|d| d.domain), Ok(params().domain));
    }

    /// At 72 Hz, pe-agree's 0.1 s grid is 7 frames (7.2, rounded), where `ReplicaConfig::new`'s rounding up gives 8.
    /// The replica takes its roots on the cuts' grid, solo and in a session, so every cut a voter accepts lands on a
    /// live root (@world-chunks's cut grid).
    #[test]
    fn the_replica_s_cut_grid_is_pe_agree_s_at_72_hz() {
        let node = settings();
        let rate = SimRate::new(72).expect("72 Hz is a supported rate");
        assert_eq!(node.cut_every(72), 7, "0.1 s at 72 Hz is 7.2 frames");
        assert_eq!(replica_config(&node, rate, clock()).cut_every, node.cut_every(72));
        // And a session's live line takes only the roots its members sign (replica.md 5.3).
        assert!(replica_config(&node, rate, clock()).skip_unsigned_roots);
        let rounded_up = ReplicaConfig::new(rate, Duration::from_secs_f64(node.cut_interval_s), clock()).cut_every;
        assert_eq!(rounded_up, 8, "the rule replica_config replaces");
    }

    /// B's delay is the session's (app.md 3; the user's "one per session"): the opener's choice, carried by
    /// the record to every member, decoded as it was encoded, and refused past [`MAX_DISPLAY_DELAY_MS`] both ways.
    #[test]
    fn the_record_carries_the_session_s_display_delay_within_its_bound() {
        let (g, _, _) =
            Genesis::ball_pit(&Params { display_delay_ms: 20, ..params() }, clock(), runner()).expect("A's");
        assert_eq!(g.display_delay_ms, 20);
        assert_eq!(Genesis::decode(&g.encode()).expect("decoded").display_delay_ms, 20);
        let (zero, _, _) = Genesis::ball_pit(&params(), clock(), runner()).expect("the default");
        assert_eq!(zero.display_delay_ms, 0, "0 unless the opener chooses one");
        let too_long = Params { display_delay_ms: MAX_DISPLAY_DELAY_MS + 1, ..params() };
        assert!(matches!(
            Genesis::ball_pit(&too_long, clock(), runner()).map(|_| ()),
            Err(GenesisError::TooLong { field: "display delay (ms)", .. })
        ));
        // Decode refuses one past the bound: patch the field in the bytes (after the cut interval).
        let mut bytes = g.encode();
        let at = bytes.windows(4).position(|w| w == 20u32.to_le_bytes()).expect("the delay's bytes");
        bytes[at..at + 4].copy_from_slice(&(MAX_DISPLAY_DELAY_MS + 1).to_le_bytes());
        assert!(matches!(Genesis::decode(&bytes), Err(GenesisError::Decode("display delay out of range"))));
    }

    #[test]
    fn the_record_carries_the_world_s_input_delay_within_its_bound() {
        let (g, _, _) =
            Genesis::ball_pit(&Params { display_delay_ms: 20, input_delay_frames: 3, ..params() }, clock(), runner())
                .expect("A's");
        assert_eq!(g.input_delay_frames, 3);
        assert_eq!(Genesis::decode(&g.encode()).expect("decoded").input_delay_frames, 3);
        let (zero, _, _) = Genesis::ball_pit(&params(), clock(), runner()).expect("A's");
        assert_eq!(zero.input_delay_frames, 0, "0 unless the opener chooses one");
        let too_long = Params { input_delay_frames: MAX_INPUT_DELAY_FRAMES + 1, ..params() };
        assert!(matches!(
            Genesis::ball_pit(&too_long, clock(), runner()).map(|_| ()),
            Err(GenesisError::TooLong { field: "input delay (frames)", .. })
        ));
        // Decode refuses one past the bound: the byte after the display delay's.
        let mut bytes = g.encode();
        let at = bytes.windows(5).position(|w| w == [20, 0, 0, 0, 3]).expect("the delays' bytes") + 4;
        bytes[at] = MAX_INPUT_DELAY_FRAMES + 1;
        assert!(matches!(Genesis::decode(&bytes), Err(GenesisError::Decode("input delay out of range"))));
    }

    /// `PE_PHYSICS_WORKERS`'s setting reaches the physics configuration of every replica opened after it, within
    /// pe-physics's range (the re-solve ladder's E2 trial). Reset to the default after, since it is process-wide; the
    /// worker count changes no result, so a test that runs meanwhile is unaffected.
    #[test]
    fn the_physics_worker_setting_reaches_every_new_replica_config() {
        let config = || replica_config(&settings(), SimRate::DEFAULT, clock()).physics.workers;
        assert_eq!((set_physics_workers(3), config()), (3, 3));
        assert_eq!((set_physics_workers(0), set_physics_workers(99)), (1, 32), "clamped to 1..=32");
        assert_eq!(set_physics_workers(1), 1);
        assert_eq!(config(), 1);
    }

    /// A record's cut interval is this build's consensus setting, and `start` refuses a record whose interval isn't
    /// the one its `agree` hash stands for: the line covers the interval, and the grid comes from the settings.
    #[test]
    fn the_record_s_cut_interval_is_the_settings_and_start_refuses_another() {
        let (g, _, _) = Genesis::ball_pit(&params(), clock(), runner()).expect("A's genesis");
        assert_eq!(g.cut_interval_ms, 100, "pe-agree's 0.1 s");
        let mut other = g.clone();
        other.cut_interval_ms += 1;
        let world = other.world().expect("the record's world");
        match other.start(world, Some(A), clock(), runner()) {
            Err(GenesisError::World(m)) => assert!(m.contains("cut interval"), "{m}"),
            r => panic!("expected the cut interval refused, got {:?}", r.map(|_| ())),
        }
    }

    /// A record with one field altered is refused, naming the field, or, for what the root covers, both roots
    /// (@coordinator-opus).
    #[test]
    fn a_record_with_one_field_altered_is_refused_naming_it() {
        let (g, _, _) = Genesis::ball_pit(&params(), clock(), runner()).expect("A's genesis");
        let refused = |change: &dyn Fn(&mut Genesis)| {
            let mut altered = g.clone();
            change(&mut altered);
            let altered = Genesis::decode(&altered.encode()).expect("still a record");
            altered.check(B, A, BUILD).and_then(|()| altered.build(B, clock(), runner()).map(|_| ()))
        };
        assert!(matches!(refused(&|r| r.build = b"another build".to_vec()), Err(GenesisError::Build { .. })));
        assert!(matches!(refused(&|r| r.preset.version += 1), Err(GenesisError::Preset { .. })));
        assert!(matches!(refused(&|r| r.agree = Hash([8; 32])), Err(GenesisError::Agree { .. })));
        // Keys that keep the list sorted: one below both members' keys, one above.
        let (low, high) = (MemberKey([0x01; 32]), MemberKey([0xcc; 32]));
        assert_eq!(refused(&|r| r.members[0].0 = low), Err(GenesisError::Members("this machine is not the joiner")));
        assert_eq!(
            refused(&|r| r.members = vec![(B, Role::Joiner), (high, Role::Opener)]),
            Err(GenesisError::Members("the opener is not the invite's key"))
        );
        assert_eq!(
            refused(&|r| r.members.reverse()),
            Err(GenesisError::Members("not sorted by key, or one key twice"))
        );
        assert_eq!(refused(&|r| r.members.truncate(1)), Err(GenesisError::Members("not exactly two")));
        for (what, change) in [
            ("seed", &(|r: &mut Genesis| r.preset.seed += 1) as &dyn Fn(&mut Genesis)),
            ("balls", &|r: &mut Genesis| r.preset.balls += 1),
            ("gravity", &|r: &mut Genesis| r.gravity[1] = -3.0),
            ("rate", &|r: &mut Genesis| r.rate = SimRate::new(90).expect("90 Hz")),
            ("root", &|r: &mut Genesis| r.root = Hash([3; 32])),
            ("nonce", &|r: &mut Genesis| r.nonce[0] ^= 1),
        ] {
            assert!(matches!(refused(change), Err(GenesisError::Root { .. })), "{what}: the roots differ");
        }
        // The world as built matches, the replica's start doesn't: named apart from the world's root.
        assert!(matches!(refused(&|r| r.replica_root = Hash([4; 32])), Err(GenesisError::ReplicaRoot { .. })));
        let mut format = g.encode();
        format[0] ^= 1;
        assert!(matches!(Genesis::decode(&format), Err(GenesisError::Format { .. })));
    }

    /// The record names the pe-agree settings both machines run: A's record carries the consensus hash of the
    /// configuration A starts, and B starts one with the same hash (gate item 1, @coordinator-opus).
    #[test]
    fn the_record_names_the_consensus_settings_both_machines_run() {
        let (g, _, node_a) = Genesis::ball_pit(&params(), clock(), runner()).expect("A's genesis");
        assert_eq!(g.agree, node_a.consensus_hash(), "A's record names the settings A runs");
        assert_eq!(g.agree, consensus_hash(), "this build's hash");
        let g = Genesis::decode(&g.encode()).expect("a record");
        g.check(B, A, BUILD).expect("B's check");
        let (_, node_b) = g.build(B, clock(), runner()).expect("B's world");
        assert_eq!(node_b.consensus_hash(), g.agree, "and the settings B runs");
    }

    /// (Regions) A game with regions on states its parts as often as it would sign, and is another build to one without: neither can be in
    /// a domain in which the other one states nothing. Off, the settings are those of before. Red as it was: no game ever stated a part,
    /// and nobody could join a domain with a range (@harness-eng).
    #[test]
    fn with_regions_on_everybody_states_their_part() {
        let mut c = settings();
        assert_eq!((c.state_every, parts_every(false, &c)), (0, 0), "off by default");
        let off = c.consensus_hash();
        c.state_every = parts_every(true, &c);
        assert!(c.state_every == c.sig_every && c.state_every > 0);
        let stated = c.consensus_hash();
        assert!(stated != off && !c.parts_only, "that alone still sends everybody everything");
        c.parts_only = true;
        assert!(c.consensus_hash() != stated, "nor can those two be in one domain");
    }

    /// Each machine's start compares the configuration it runs with the record's, `check` or not: a record for other
    /// settings, its world right for its own line, is refused there, naming both hashes.
    #[test]
    fn a_record_for_other_consensus_settings_is_refused_at_start() {
        let (g, _, _) = Genesis::ball_pit(&params(), clock(), runner()).expect("A's genesis");
        let mut other = g.clone();
        other.agree = Hash([8; 32]);
        let world = other.world().expect("its world");
        let refused = other.start(world, Some(B), clock(), runner()).map(|_| ()).expect_err("other settings");
        assert_eq!(refused, GenesisError::Agree { record: Hash([8; 32]), mine: consensus_hash() });
    }

    /// The world's governance members are agreement's, checked at start (@design-reviewer): a record
    /// whose members aren't those of the world it is started with is refused, naming both lists.
    #[test]
    fn a_world_whose_governance_members_are_not_agreement_s_is_refused() {
        let (g, _, _) = Genesis::ball_pit(&params(), clock(), runner()).expect("A's genesis");
        let world = g.world().expect("its world");
        let c = MemberKey([0xcc; 32]);
        let mut other = g.clone();
        other.members = vec![(B, Role::Joiner), (c, Role::Opener)];
        let refused = other.start(world, Some(B), clock(), runner()).map(|_| ()).expect_err("other members");
        assert_eq!(refused, GenesisError::Governance { world: vec![B, A], agree: vec![B, c] });
    }

    /// A value past the record's bounds is refused, never cut to fit (@chunks-reviewer's L2).
    #[test]
    fn a_value_past_the_record_s_bounds_is_refused() {
        let mut p = params();
        p.build = vec![b'x'; MAX_BUILD + 1];
        assert_eq!(
            Genesis::ball_pit(&p, clock(), runner()).map(|_| ()),
            Err(GenesisError::TooLong { field: "build id", len: MAX_BUILD + 1, max: MAX_BUILD })
        );
        p.build = vec![b'x'; MAX_BUILD];
        let (g, _, _) = Genesis::ball_pit(&p, clock(), runner()).expect("a build id at the bound");
        assert_eq!(Genesis::decode(&g.encode()).expect("a record"), g);
    }

    /// A record made by hand past its bounds never encodes: no line over cut bytes.
    #[test]
    #[should_panic(expected = "past its bounds")]
    fn a_record_past_its_bounds_does_not_encode() {
        let (mut g, _, _) = Genesis::ball_pit(&params(), clock(), runner()).expect("A's genesis");
        g.preset.name = "x".repeat(MAX_NAME + 1);
        g.encode();
    }

    /// The frame clock must run at the record's rate, on either machine (@design-reviewer's Low 2).
    #[test]
    fn a_clock_at_another_rate_is_refused() {
        let fast: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), SimRate::new(90).expect("90 Hz")));
        let refused = Err(GenesisError::ClockRate { clock: 90, record: SimRate::DEFAULT.hz() });
        assert_eq!(Genesis::ball_pit(&params(), fast.clone(), runner()).map(|_| ()), refused);
        let (g, _, _) = Genesis::ball_pit(&params(), clock(), runner()).expect("A's genesis");
        assert_eq!(g.build(B, fast, runner()).map(|_| ()), refused);
    }

    /// Each session's nonce is fresh: two draws differ.
    #[test]
    fn each_session_gets_a_fresh_nonce() {
        assert_ne!(fresh_nonce().expect("the OS's randomness"), fresh_nonce().expect("the OS's randomness"));
    }

    /// Bytes that are not a whole record are refused, never a panic: cut short at every length, or with a byte more.
    #[test]
    fn bytes_that_are_not_a_record_are_refused() {
        let (g, _, _) = Genesis::ball_pit(&params(), clock(), runner()).expect("A's genesis");
        let bytes = g.encode();
        for n in 0..bytes.len() {
            assert!(Genesis::decode(&bytes[..n]).is_err(), "cut at {n}");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(Genesis::decode(&longer), Err(GenesisError::Decode("trailing bytes")));
    }
}
