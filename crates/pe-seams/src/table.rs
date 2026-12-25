//! The agreed table of roles: who is a member with which role, which roles there are, which one a newcomer gets, and what an
//! admin chose for one player.
//!
//! - **One table for everybody who needs it:** the membership fold steps it, the world holds it as part of its state, and a
//!   joiner takes it over with the world it starts from.
//! - **One rule:** [`GovTable::judge`] alone says what an action does at its place, and [`GovTable::step`] carries it out on
//!   the table. The fold and the world both use them, so the two can't differ. It reads the table and the action alone: no
//!   world, no app, no keys. What an action carries that is signed by somebody else is checked where every entry's
//!   signature is, as it comes in.
//! - **A player holds the role itself,** by its id, so a change of a role's rights reaches everyone who has it at once.
//!   Rights an admin switched for one player alone ([`Held::own`]) go before the role's. Which of two roles is the higher is
//!   the list's order; rights are never compared.
//! - **Admin** ([`ADMIN_ROLE`]) is always first in the list, always has every right, and is the only role with
//!   [`ROLE_ADMIN`]. **Guest** ([`GUEST_ROLE`]) is always there; its rights and its place can be changed.
//! - **Who comes in** gets, in this order: nothing if an admin keeps them out; the role an admin names for them; the one an
//!   admin chose for them before; the matrix' for what they are to whoever lets them in ([`Row`]). A changed cell counts for
//!   whoever comes in, or is reported, afterwards.
//! - **`named`** ([`Standing::named`]) marks a player who held [`ROLE_ADMIN`] or [`ROLE_ADMIT`] here before. Their claim
//!   without the right does nothing, since they may only have learnt late that they lost it. So does one that carries the
//!   entry which gave its author the right ([`crate::gov::with_proof`]), signed by somebody who held it here: that entry may
//!   count for nothing since, and its reader can't have known. Anyone else's is forged and takes its author out.
//! - **Rows of players who aren't here** stay, so somebody finds the same role when they come back. At most
//!   [`MAX_STANDINGS`]: past that a new choice is refused, while a removal in the same entry still happens.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::gov::{MAX_MEMBERS, ROLE_ADMIN};
use crate::ids::{Frame, MemberKey};
use crate::membership::{Act, GivenTo, GovOp};

/// A role's id. Admin and Guest have fixed ones; whoever makes another picks its id.
pub type RoleId = u32;
pub const ADMIN_ROLE: RoleId = 0;
pub const GUEST_ROLE: RoleId = 1;

/// The right to let players in, with what the matrix gives them: pe-world's `perm::ADMIT`.
pub const ROLE_ADMIT: u32 = 1 << 4;
/// What Admin holds: [`ROLE_ADMIN`], which stands for every right, and beside it each one there is, for whoever reads them
/// one by one.
pub const ADMIN_RIGHTS: u32 = ROLE_ADMIN | 0x1f;
/// What Guest starts with: pe-world's `perm::EDIT` and `perm::SCRIPT`.
pub const GUEST_RIGHTS: u32 = 1 | (1 << 3);

pub const MAX_ROLES: usize = 16;
/// The most rows of [`Standing`]s; those that only mark a present player as [`Standing::named`] may go past it.
pub const MAX_STANDINGS: usize = 256;
/// The longest name of a role, in bytes.
pub const MAX_ROLE_NAME: usize = 32;

/// Rights that let their holder make a claim over somebody else ([`GovTable::judge`]).
pub(crate) const CLAIMS: u32 = ROLE_ADMIN | ROLE_ADMIT;

/// A role somebody holds, with the rights an admin switched for them alone, if any: all of them, in place of the role's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Held {
    pub role: RoleId,
    pub own: Option<u32>,
}

impl Held {
    pub const ADMIN: Held = Held { role: ADMIN_ROLE, own: None };
    pub const GUEST: Held = Held { role: GUEST_ROLE, own: None };

    /// Exactly `rights`: as an admin's or a guest's, with switches where they aren't what every admin has.
    pub fn of_rights(rights: u32) -> Held {
        let role = if rights & ROLE_ADMIN != 0 { ADMIN_ROLE } else { GUEST_ROLE };
        Held { role, own: (rights != ADMIN_RIGHTS).then_some(rights) }
    }
}

/// A present player's row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Member {
    pub held: Held,
    /// The frame at which this membership opened: of its `Admit` or `Return`, or the table's first.
    pub since: Frame,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Role {
    pub id: RoleId,
    /// For the menu; empty for Admin and Guest until somebody names them.
    pub name: String,
    pub rights: u32,
}

/// What a player is to whoever says so.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Relation {
    #[default]
    Stranger = 0,
    /// On their friends list, or invited by them.
    Friend = 1,
    Confidant = 2,
}

impl Relation {
    pub fn from_byte(b: u8) -> Option<Relation> {
        [Relation::Stranger, Relation::Friend, Relation::Confidant].into_iter().find(|r| *r as u8 == b)
    }
}

/// A row of the matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Row {
    ConfidantOfAdmin = 0,
    FriendOfAdmin = 1,
    FriendOfPlayer = 2,
    Stranger = 3,
}

impl Row {
    pub const ALL: [Row; 4] = [Row::ConfidantOfAdmin, Row::FriendOfAdmin, Row::FriendOfPlayer, Row::Stranger];

    pub fn from_byte(b: u8) -> Option<Row> {
        Row::ALL.get(usize::from(b)).copied()
    }

    /// The row for what somebody is to a present player. Who isn't an admin counts for one row alone, whatever they say.
    pub fn of(relation: Relation, by_admin: bool) -> Row {
        match relation {
            _ if !by_admin => Row::FriendOfPlayer,
            Relation::Confidant => Row::ConfidantOfAdmin,
            Relation::Friend => Row::FriendOfAdmin,
            Relation::Stranger => Row::Stranger,
        }
    }
}

/// The role each [`Row`] gives, in [`Row::ALL`]'s order.
pub type JoinsAs = [RoleId; 4];
/// What a player's home starts with (the user, 2026-12-23): only a confidant of an admin comes in as one.
pub const JOINS_A_HOME_AS: JoinsAs = [ADMIN_ROLE, GUEST_ROLE, GUEST_ROLE, GUEST_ROLE];
/// What every other domain starts with: so does a friend of an admin, or who was invited by one.
pub const JOINS_AS: JoinsAs = [ADMIN_ROLE, ADMIN_ROLE, GUEST_ROLE, GUEST_ROLE];

/// Whether nobody can let a player in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum KeptOut {
    #[default]
    No = 0,
    UntilClosed = 1,
    ForGood = 2,
}

impl KeptOut {
    pub fn from_byte(b: u8) -> Option<KeptOut> {
        [KeptOut::No, KeptOut::UntilClosed, KeptOut::ForGood].into_iter().find(|k| *k as u8 == b)
    }
}

/// What is known of one player here, present or not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Standing {
    /// The role an admin chose for them. It goes before the matrix.
    pub chosen: Option<Held>,
    pub kept_out: KeptOut,
    /// `chosen` and `kept_out` are kept with the domain.
    pub saved: bool,
    /// They held [`ROLE_ADMIN`] or [`ROLE_ADMIT`] here before (module doc).
    pub named: bool,
}

impl Standing {
    /// Nothing an admin decided.
    fn undecided(&self) -> bool {
        self.chosen.is_none() && self.kept_out == KeptOut::No
    }
}

/// An admin's decision about one player: what is `None` stays as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetStanding {
    pub key: MemberKey,
    pub chosen: Option<Held>,
    pub kept_out: Option<KeptOut>,
    pub saved: Option<bool>,
    /// As [`crate::gov::GovReport::gives`], for `chosen`.
    pub gives: bool,
}

impl SetStanding {
    /// One that decides nothing yet.
    pub fn about(key: MemberKey) -> SetStanding {
        SetStanding { key, chosen: None, kept_out: None, saved: None, gives: false }
    }
}

/// An admin's change of the matrix or of the roles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetMatrix {
    /// Who comes in by `row` gets `role`.
    Cell {
        row: Row,
        role: RoleId,
    },
    Rights {
        role: RoleId,
        rights: u32,
    },
    /// The role moves to `place` in the order, 1 being the highest under Admin.
    Place {
        role: RoleId,
        place: u8,
    },
    Name {
        role: RoleId,
        name: String,
    },
    /// A new role, at the end of the order.
    New {
        role: RoleId,
        name: String,
        rights: u32,
    },
    Drop {
        role: RoleId,
    },
    /// How many seconds the domain stays open while no admin is reached, within [`STAYS_OPEN`].
    StaysOpen {
        secs: u16,
    },
}

/// The bounds of [`SetMatrix::StaysOpen`], in seconds, and what a domain starts with (the user's 30 s).
pub const STAYS_OPEN: std::ops::RangeInclusive<u16> = 5..=3_600;
pub const STAYS_OPEN_AT_FIRST: u16 = 30;

/// The roles and the matrix: they change seldom, so the tables of many frames share them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Rules {
    /// In order, the highest first; Admin is always at 0.
    roles: Vec<Role>,
    /// By [`Row`].
    matrix: JoinsAs,
    /// [`GovTable::stays_open`].
    stays_open: u16,
}

impl Default for Rules {
    /// Everybody comes in as an admin: a domain says otherwise at its genesis ([`GovTable::joining_as`]).
    fn default() -> Rules {
        let role = |id, rights| Role { id, name: String::new(), rights };
        let roles = vec![role(ADMIN_ROLE, ADMIN_RIGHTS), role(GUEST_ROLE, GUEST_RIGHTS)];
        Rules { roles, matrix: [ADMIN_ROLE; 4], stays_open: STAYS_OPEN_AT_FIRST }
    }
}

/// The agreed table (module doc).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct GovTable {
    members: BTreeMap<MemberKey, Member>,
    rules: Arc<Rules>,
    standings: Arc<BTreeMap<MemberKey, Standing>>,
}

/// What an action does at its place ([`GovTable::judge`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The table stays as it is.
    Nothing(Why),
    /// An `Admit` of a member: the table stays. The world gives them the hands they lack, if any (`World::admission`).
    Present { key: MemberKey },
    /// `key` becomes a member with `rights`.
    Opens { key: MemberKey, rights: u32 },
    /// `key`'s membership closes and opens again at once, with what it holds.
    Reopens { key: MemberKey, rights: u32 },
    /// `key` is no member any more. `for_cause`: by a kick, a split or being kept out, not by a leave or a departure.
    Closes { key: MemberKey, for_cause: bool },
    /// `key` was to be kept out, but there is no room for another row: it is no member any more, for cause, and can be let in
    /// again.
    ClosesNotKept { key: MemberKey },
    /// A forged claim: the claim does nothing, and its author is no member any more, for cause.
    Forged,
    /// A claim without the right, whose author proves that they were given it: the claim does nothing, and they are known to have
    /// held one from here on ([`Standing::named`]).
    Proven,
    /// The member `key` has another role from here on, with `rights`.
    Role { key: MemberKey, rights: u32 },
    /// Only what is kept about `key` changed.
    Row { key: MemberKey },
    /// The matrix or the roles changed, and with a role's rights those of everyone who has it.
    Rules,
}

impl Verdict {
    /// Whether what it asks for came about, or its author went for it.
    pub fn has_effect(&self) -> bool {
        !matches!(self, Verdict::Nothing(_) | Verdict::Present { .. } | Verdict::Proven)
    }

    /// Whether the table isn't as it was before.
    pub fn changes_table(&self) -> bool {
        self.has_effect() || *self == Verdict::Proven
    }

    /// The key it takes out, `author` being whose action it is.
    pub fn closes(&self, author: MemberKey) -> Option<MemberKey> {
        match self {
            Verdict::Closes { key, .. } | Verdict::ClosesNotKept { key } => Some(*key),
            Verdict::Forged => Some(author),
            _ => None,
        }
    }

    /// The key whose membership it opens.
    pub fn opens(&self) -> Option<MemberKey> {
        match self {
            Verdict::Opens { key, .. } | Verdict::Reopens { key, .. } => Some(*key),
            _ => None,
        }
    }
}

/// Why an action does nothing ([`Verdict::Nothing`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Its author is no member at its place, or it is one nobody may write so (about their own key, or about Admin).
    NotAllowed,
    /// Its author hasn't the right for it (any more), but is no forger: [`Standing::named`].
    NoRight,
    /// The session is full.
    Full,
    /// An admin keeps the key out.
    KeptOut,
    /// The player's own request to come back is about a membership that isn't theirs any more, or not yet, or it has run
    /// out.
    Stale,
    /// It names a role that isn't there.
    NoRole,
    /// The key it names is no member there.
    NoMember,
    /// An admin's departure of a key that is out already: nothing is wrong with it.
    GoneAlready,
    /// No admin would be left.
    LastAdmin,
    /// There is no room for another role, or for what is kept about another player.
    ListFull,
    /// The role is held, chosen for somebody, or in the matrix.
    InUse,
    /// An admin chose this player's role, so nobody's relation changes it.
    Chosen,
    /// It is so already.
    NoChange,
}

impl GovTable {
    /// A table of members since `since` with exactly these rights, where whoever comes in is an admin. A key with none is
    /// no member.
    pub fn of_rights(since: Frame, members: impl IntoIterator<Item = (MemberKey, u32)>) -> GovTable {
        let row = |(k, r): (MemberKey, u32)| (k, Member { held: Held::of_rights(r), since });
        let members = members.into_iter().filter(|(_, r)| *r != 0).map(row).collect();
        let mut t = GovTable { members, ..GovTable::default() };
        t.mark_named();
        t
    }

    /// A table without members in which nobody changed anything, with `matrix` for whoever comes in: what a domain opens with
    /// ([`GovTable::opened`]).
    pub fn joining_as(matrix: JoinsAs) -> GovTable {
        let mut t = GovTable::default();
        if t.rules.matrix != matrix && matrix.iter().all(|r| t.place(*r).is_some()) {
            Arc::make_mut(&mut t.rules).matrix = matrix;
        }
        t
    }

    /// This table, which a domain opens with, once `members` are in with exactly these rights, whatever it says of them: nobody
    /// is locked out of a domain they open. For a genesis.
    pub fn opened(&self, since: Frame, members: impl IntoIterator<Item = (MemberKey, u32)>) -> GovTable {
        let mut t = GovTable { rules: Arc::clone(&self.rules), ..GovTable::of_rights(since, members) };
        for (k, s) in self.standings.iter().filter(|(k, _)| !t.members.contains_key(k)) {
            Arc::make_mut(&mut t.standings).insert(*k, *s);
        }
        t
    }

    /// Gives `key` exactly these rights, or with none takes it out, whatever anybody may do here: for a genesis, and what an
    /// app writes before anyone plays. A member keeps the frame it came in at; a new one has `since`.
    pub fn set_rights(&mut self, key: MemberKey, rights: u32, since: Frame) {
        if rights == 0 {
            self.members.remove(&key);
            return;
        }
        let since = self.members.get(&key).map_or(since, |m| m.since);
        self.members.insert(key, Member { held: Held::of_rights(rights), since });
        self.mark_named();
    }

    /// Everything about `keys` becomes what `from` has, whether they are members included; with `rules`, so do the roles and
    /// the matrix, first and whatever anybody here holds. Whoever is left with a role that isn't there then, or that gives
    /// other rights than it gave them, has exactly the rights they had as their own; so has one taken over while the roles
    /// stay. With everything that differs named, this table becomes `from`.
    pub fn take(&mut self, from: &GovTable, keys: &BTreeSet<MemberKey>, rules: bool) {
        let was = self.clone();
        if rules {
            self.rules = Arc::clone(&from.rules);
        }
        let others = was.members.keys().chain(was.standings.keys()).copied().filter(|k| rules && !keys.contains(k));
        for (of, key) in keys.iter().map(|k| (from, *k)).chain(others.map(|k| (&was, k)).collect::<Vec<_>>()) {
            let fit = |h: Held| {
                let rights = of.rights_of(&h);
                if self.can_be_held(&h) && self.rights_of(&h) == rights { h } else { Held::of_rights(rights) }
            };
            let member = of.members.get(&key).map(|m| Member { held: fit(m.held), since: m.since });
            let s = of.standing(&key);
            let standing = Standing { chosen: s.chosen.map(fit), ..s };
            match member {
                Some(m) => drop(self.members.insert(key, m)),
                None => drop(self.members.remove(&key)),
            }
            // As it is there: nobody makes way for it.
            let rows = Arc::make_mut(&mut self.standings);
            if standing == Standing::default() {
                rows.remove(&key);
            } else {
                rows.insert(key, standing);
            }
        }
    }

    /// Whether `a` and `b` say the same about `key`.
    pub fn same_row(a: &GovTable, b: &GovTable, key: &MemberKey) -> bool {
        a.members.get(key) == b.members.get(key) && a.standing(key) == b.standing(key)
    }

    /// Whether the roles and the matrix are the same.
    pub fn same_rules(a: &GovTable, b: &GovTable) -> bool {
        a.rules == b.rules
    }

    pub fn members(&self) -> &BTreeMap<MemberKey, Member> {
        &self.members
    }

    pub fn contains(&self, k: &MemberKey) -> bool {
        self.members.contains_key(k)
    }

    /// The rights `k` has; `None` for one who is no member.
    pub fn rights(&self, k: &MemberKey) -> Option<u32> {
        self.members.get(k).map(|m| self.rights_of(&m.held))
    }

    /// Every member with their rights, by key.
    pub fn all_rights(&self) -> impl Iterator<Item = (MemberKey, u32)> + '_ {
        self.members.iter().map(|(k, m)| (*k, self.rights_of(&m.held)))
    }

    pub fn is_admin(&self, k: &MemberKey) -> bool {
        self.rights(k).is_some_and(|r| r & ROLE_ADMIN != 0)
    }

    /// Whether `k` may let players in.
    pub fn may_admit(&self, k: &MemberKey) -> bool {
        self.rights(k).is_some_and(|r| r & CLAIMS != 0)
    }

    /// The roles, the highest first.
    pub fn roles(&self) -> &[Role] {
        &self.rules.roles
    }

    pub fn cell(&self, row: Row) -> RoleId {
        self.rules.matrix[row as usize]
    }

    /// How many seconds the domain stays open while no admin is reached, after the last one dropped out.
    pub fn stays_open(&self) -> u16 {
        self.rules.stays_open
    }

    pub fn standing(&self, k: &MemberKey) -> Standing {
        self.standings.get(k).copied().unwrap_or_default()
    }

    pub fn standings(&self) -> &BTreeMap<MemberKey, Standing> {
        &self.standings
    }

    /// A role's place in the order, 0 the highest.
    pub fn place(&self, role: RoleId) -> Option<usize> {
        self.rules.roles.iter().position(|r| r.id == role)
    }

    fn rights_of(&self, held: &Held) -> u32 {
        held.own.or_else(|| self.place(held.role).map(|i| self.rules.roles[i].rights)).unwrap_or(0)
    }

    /// Whether somebody can hold it: the role is there, [`ROLE_ADMIN`] goes with Admin alone, and there are no rights this
    /// build doesn't know, which a later one could give a meaning nobody decided on.
    fn can_be_held(&self, held: &Held) -> bool {
        let fits = |own: u32| (own & ROLE_ADMIN != 0) == (held.role == ADMIN_ROLE) && own & !ADMIN_RIGHTS == 0;
        self.place(held.role).is_some() && held.own.is_none_or(fits)
    }

    /// What `key` comes in with, let in by an admin or not (module doc).
    fn for_newcomer(&self, key: &MemberKey, by_admin: bool, named: Option<Held>, relation: Relation) -> Held {
        let named = named.filter(|h| by_admin && self.can_be_held(h));
        let from_matrix = || Held { role: self.cell(Row::of(relation, by_admin)), own: None };
        named.or(self.standing(key).chosen).unwrap_or_else(from_matrix)
    }

    /// What `act` does to this table: the one place that decides it (module doc).
    pub fn judge(&self, act: &Act) -> Verdict {
        use Verdict::{Closes, Forged, Nothing, Opens, Present, Reopens};
        let (at, author, op) = (act.at, act.by, &act.op);
        let Some(by) = self.rights(&author) else { return Nothing(Why::NotAllowed) };
        let admin = by & ROLE_ADMIN != 0;
        // A claim over somebody else by a member without the right for it (option A, the user's rulings of 2026-12-08).
        let claim = || match () {
            () if self.standing(&author).named => Nothing(Why::NoRight),
            () if self.is_proven(act) => Verdict::Proven,
            () => Forged,
        };
        match op {
            GovOp::Leave => Closes { key: author, for_cause: false },
            // A member's own departure is as its `Leave`; ruling (a): another key's is an admin's to write.
            GovOp::Departed { key } if *key == author => Closes { key: author, for_cause: false },
            GovOp::Departed { .. } if !admin => claim(),
            GovOp::Departed { key } if self.contains(key) => Closes { key: *key, for_cause: false },
            GovOp::Departed { .. } => Nothing(Why::GoneAlready),
            // Its own kick too is a claim without the right.
            GovOp::Kick { .. } if !admin => claim(),
            GovOp::Kick { key, .. } if *key == author => Nothing(Why::NotAllowed),
            GovOp::Kick { key, .. } if self.contains(key) => Closes { key: *key, for_cause: true },
            GovOp::Kick { .. } => Nothing(Why::NoMember),
            GovOp::Admit { key, .. } if self.standing(key).kept_out != KeptOut::No && !self.contains(key) => {
                Nothing(Why::KeptOut)
            }
            GovOp::Admit { .. } if by & CLAIMS == 0 => claim(),
            GovOp::Admit { key, .. } if self.contains(key) => Present { key: *key },
            // (C1) Never past the cap: a new key into a full table opens nothing.
            GovOp::Admit { .. } if self.members.len() >= MAX_MEMBERS => Nothing(Why::Full),
            GovOp::Admit { key, held, relation } => {
                Opens { key: *key, rights: self.rights_of(&self.for_newcomer(key, admin, *held, *relation)) }
            }
            // One naming its own author is no claim over anyone.
            GovOp::Return { key, .. } if *key == author => Nothing(Why::NotAllowed),
            GovOp::Return { key, asked } => {
                let Some(m) = self.members.get(key) else {
                    let innocent = by & CLAIMS != 0 || asked.is_some();
                    return if innocent { Nothing(Why::NoMember) } else { claim() };
                };
                let rights = self.rights_of(&m.held);
                let may = admin || (by & CLAIMS != 0 && rights & CLAIMS == 0);
                match asked {
                    _ if may => Reopens { key: *key, rights },
                    // The player's own request, whoever passes it on. It opens the membership later than the one it is
                    // about, so none counts twice, not even one that names a frame still to come.
                    Some(a) if m.since <= a.since && a.since < at && at <= a.until => Reopens { key: *key, rights },
                    Some(_) => Nothing(Why::Stale),
                    None => claim(),
                }
            }
            GovOp::Standing(_) if !admin => claim(),
            GovOp::Standing(s) => self.judge_standing(author, s),
            GovOp::Relation { key, relation } => self.judge_relation(author, admin, key, *relation),
            GovOp::Matrix(_) if !admin => Nothing(Why::NotAllowed),
            GovOp::Matrix(m) => match self.changed_rules(m) {
                Ok(_) => Verdict::Rules,
                Err(why) => Nothing(why),
            },
        }
    }

    /// Whether what `act` carries proves that its author was given a right by somebody who had it: from one to the next, each
    /// gave it no later, to the one who wrote what comes after, and the last is known here to have held one.
    fn is_proven(&self, act: &Act) -> bool {
        let (mut who, mut before) = (act.by, act.at);
        for (i, g) in act.proof.iter().enumerate() {
            let names = match g.to {
                GivenTo::Player(k) => k == who,
                // Of one who gave it on, nobody can tell any more which role they had.
                GivenTo::Role(role) => {
                    i == 0 && self.members.get(&who).is_some_and(|m| m.held == Held { role, own: None })
                }
            };
            if !names || g.at > before {
                return false;
            }
            if self.standing(&g.by).named {
                return true;
            }
            (who, before) = (g.by, g.at);
        }
        false
    }

    /// An admin's `SetStanding`.
    fn judge_standing(&self, author: MemberKey, s: &SetStanding) -> Verdict {
        use Verdict::Nothing;
        let keeps_out = s.kept_out.is_some_and(|k| k != KeptOut::No);
        if s.key == author && keeps_out {
            return Nothing(Why::NotAllowed);
        }
        if s.chosen.is_some_and(|h| !self.can_be_held(&h)) {
            return Nothing(Why::NoRole);
        }
        // Of its author's own role alone: in every other case the author stays an admin.
        let steps_down = s.key == author && s.chosen.is_some_and(|h| h.role != ADMIN_ROLE);
        if steps_down && !self.members.keys().any(|k| *k != author && self.is_admin(k)) {
            return Nothing(Why::LastAdmin);
        }
        let (was, now) = (self.standing(&s.key), self.standing_after(s));
        let room = now == was || self.has_room(&s.key);
        match (self.members.get(&s.key), s.chosen) {
            (Some(_), _) if keeps_out && !room => Verdict::ClosesNotKept { key: s.key },
            (Some(_), _) if keeps_out => Verdict::Closes { key: s.key, for_cause: true },
            _ if !room => Nothing(Why::ListFull),
            (Some(m), Some(h)) if m.held != h => Verdict::Role { key: s.key, rights: self.rights_of(&h) },
            _ if now == was => Nothing(Why::NoChange),
            _ => Verdict::Row { key: s.key },
        }
    }

    /// What `author` reports `key` to be to them: it can raise the role, never lower it.
    fn judge_relation(&self, author: MemberKey, admin: bool, key: &MemberKey, relation: Relation) -> Verdict {
        use Verdict::Nothing;
        if *key == author || relation == Relation::Stranger {
            return Nothing(Why::NotAllowed);
        }
        let Some(m) = self.members.get(key) else { return Nothing(Why::NoMember) };
        if m.held.own.is_some() || self.standing(key).chosen.is_some() {
            return Nothing(Why::Chosen);
        }
        let held = Held { role: self.cell(Row::of(relation, admin)), own: None };
        if self.place(held.role) < self.place(m.held.role) {
            Verdict::Role { key: *key, rights: self.rights_of(&held) }
        } else {
            Nothing(Why::NoChange)
        }
    }

    fn standing_after(&self, s: &SetStanding) -> Standing {
        let was = self.standing(&s.key);
        let mut now = Standing {
            chosen: s.chosen.or(was.chosen),
            kept_out: s.kept_out.unwrap_or(was.kept_out),
            saved: s.saved.unwrap_or(was.saved),
            named: was.named,
        };
        // To keep what nobody decided means nothing.
        now.saved &= !now.undecided();
        now
    }

    fn changed_rules(&self, m: &SetMatrix) -> Result<Rules, Why> {
        let mut rules = (*self.rules).clone();
        let at = |role: RoleId| self.place(role).ok_or(Why::NoRole);
        // Nobody changes Admin, and no other role gets its right, nor one this build doesn't know.
        let not_admin = |role: RoleId, rights: u32| {
            if role == ADMIN_ROLE || rights & !(ADMIN_RIGHTS & !ROLE_ADMIN) != 0 {
                Err(Why::NotAllowed)
            } else {
                Ok(())
            }
        };
        match m {
            SetMatrix::Cell { row, role } => {
                at(*role)?;
                rules.matrix[*row as usize] = *role;
            }
            SetMatrix::Rights { role, rights } => {
                not_admin(*role, *rights)?;
                rules.roles[at(*role)?].rights = *rights;
            }
            SetMatrix::Place { role, place } => {
                not_admin(*role, 0)?;
                let r = rules.roles.remove(at(*role)?);
                let to = usize::from(*place).clamp(1, rules.roles.len());
                rules.roles.insert(to, r);
            }
            SetMatrix::Name { role, name } => {
                not_admin(*role, 0)?;
                rules.roles[at(*role)?].name.clone_from(name);
            }
            SetMatrix::New { role, name, rights } => {
                not_admin(*role, *rights)?;
                // Of two made with one id at once, the second doesn't change the first.
                if at(*role).is_ok() {
                    return Err(Why::InUse);
                }
                if rules.roles.len() >= MAX_ROLES {
                    return Err(Why::ListFull);
                }
                rules.roles.push(Role { id: *role, name: name.clone(), rights: *rights });
            }
            SetMatrix::Drop { role } => {
                if *role == ADMIN_ROLE || *role == GUEST_ROLE {
                    return Err(Why::NotAllowed);
                }
                let i = at(*role)?;
                let used = rules.matrix.contains(role)
                    || self.members.values().any(|m| m.held.role == *role)
                    || self.standings.values().any(|s| s.chosen.is_some_and(|h| h.role == *role));
                if used {
                    return Err(Why::InUse);
                }
                rules.roles.remove(i);
            }
            SetMatrix::StaysOpen { secs } => {
                if !STAYS_OPEN.contains(secs) {
                    return Err(Why::NotAllowed);
                }
                rules.stays_open = *secs;
            }
        }
        if rules == *self.rules { Err(Why::NoChange) } else { Ok(rules) }
    }

    /// Steps the table by `act`, and says what it did ([`GovTable::judge`]).
    pub fn step(&mut self, act: &Act) -> Verdict {
        let verdict = self.judge(act);
        let (at, author, op) = (act.at, act.by, &act.op);
        match (verdict, op) {
            (Verdict::Nothing(_) | Verdict::Present { .. }, _) => return verdict,
            (Verdict::Opens { key, .. }, GovOp::Admit { held, relation, .. }) => {
                let by_admin = self.is_admin(&author);
                let gets = self.for_newcomer(&key, by_admin, *held, *relation);
                self.members.insert(key, Member { held: gets, since: at });
                // An admin who names the role has chosen it. With no room for the row it counts for this stay alone.
                if by_admin && *held == Some(gets) {
                    self.put(key, Standing { chosen: *held, ..self.standing(&key) }, false);
                }
            }
            (Verdict::Reopens { key, .. }, _) => {
                if let Some(m) = self.members.get_mut(&key) {
                    m.since = at;
                }
            }
            (Verdict::Forged, _) => {
                self.members.remove(&author);
            }
            (Verdict::Proven, _) => self.put(author, Standing { named: true, ..self.standing(&author) }, true),
            (_, GovOp::Standing(s)) => {
                let now = self.standing_after(s);
                if matches!(verdict, Verdict::Closes { .. } | Verdict::ClosesNotKept { .. }) {
                    self.members.remove(&s.key);
                } else if let (Some(m), Some(h)) = (self.members.get_mut(&s.key), s.chosen) {
                    m.held = h;
                }
                if !matches!(verdict, Verdict::ClosesNotKept { .. }) {
                    self.put(s.key, now, false);
                }
            }
            (Verdict::Role { key, .. }, GovOp::Relation { relation, .. }) => {
                let role = self.cell(Row::of(*relation, self.is_admin(&author)));
                if let Some(m) = self.members.get_mut(&key) {
                    m.held = Held { role, own: None };
                }
            }
            (Verdict::Rules, GovOp::Matrix(m)) => {
                if let Ok(rules) = self.changed_rules(m) {
                    self.rules = Arc::new(rules);
                }
            }
            (Verdict::Closes { key, .. }, _) => {
                self.members.remove(&key);
            }
            (v, op) => unreachable!("{op:?} judged {v:?}"),
        }
        self.mark_named();
        verdict
    }

    /// Marks every present player who holds a right to claim something ([`Standing::named`]), however they came by it.
    fn mark_named(&mut self) {
        let held: Vec<MemberKey> =
            (self.all_rights()).filter(|(k, r)| r & CLAIMS != 0 && !self.standing(k).named).map(|(k, _)| k).collect();
        for k in held {
            self.put(k, Standing { named: true, ..self.standing(&k) }, true);
        }
    }

    /// The row that makes way when there is no room: one that holds only the mark, of a player who isn't here.
    fn makes_way(&self) -> Option<MemberKey> {
        self.standings.iter().find(|(k, s)| s.undecided() && !self.contains(k)).map(|(k, _)| *k)
    }

    fn has_room(&self, key: &MemberKey) -> bool {
        self.standings.contains_key(key) || self.standings.len() < MAX_STANDINGS || self.makes_way().is_some()
    }

    /// Writes `key`'s row, or takes it out if it holds nothing. Without room it does so only if it `must`.
    fn put(&mut self, key: MemberKey, s: Standing, must: bool) {
        if s == Standing::default() {
            if self.standings.contains_key(&key) {
                Arc::make_mut(&mut self.standings).remove(&key);
            }
            return;
        }
        if !self.standings.contains_key(&key) && self.standings.len() >= MAX_STANDINGS {
            match self.makes_way() {
                Some(k) => {
                    Arc::make_mut(&mut self.standings).remove(&k);
                }
                None if !must => return,
                None => {}
            }
        }
        Arc::make_mut(&mut self.standings).insert(key, s);
    }
}

/// The key of the row that holds the roles and the matrix ([`GovTable::rows`]). It sorts before every player's.
pub const RULES_KEY: &[u8] = &[0];

const PRESENT: u8 = 1;
const OWN: u8 = 1 << 1;
const CHOSEN: u8 = 1 << 2;
const CHOSEN_OWN: u8 = 1 << 3;
const SAVED: u8 = 1 << 4;
const NAMED: u8 = 1 << 5;

impl GovTable {
    /// The table as rows of (key, value) in key order, the same for equal tables: for a world's root and image. Every number
    /// little endian.
    ///
    /// - The roles and the matrix, at [`RULES_KEY`], if they aren't what every table starts with: a u8 count, each role's
    ///   id u32, rights u32 and name (a u8 length, then its text), then the matrix as 4 x u32, then how long the domain stays
    ///   open without an admin (u16), if that isn't what every table starts with.
    /// - One row for each player who is here or of whom something is kept, at their key: flags, then if present the role u32,
    ///   its own rights u32 if there are any, and the frame u64; if a role is chosen that u32 and its own rights likewise;
    ///   then kept out u8.
    pub fn rows(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut out = Vec::new();
        if *self.rules != Rules::default() {
            let mut b = vec![self.rules.roles.len() as u8];
            for r in &self.rules.roles {
                b.extend_from_slice(&r.id.to_le_bytes());
                b.extend_from_slice(&r.rights.to_le_bytes());
                b.push(r.name.len() as u8);
                b.extend_from_slice(r.name.as_bytes());
            }
            self.rules.matrix.iter().for_each(|c| b.extend_from_slice(&c.to_le_bytes()));
            if self.rules.stays_open != STAYS_OPEN_AT_FIRST {
                b.extend_from_slice(&self.rules.stays_open.to_le_bytes());
            }
            out.push((RULES_KEY.to_vec(), b));
        }
        let keys: BTreeSet<&MemberKey> = self.members.keys().chain(self.standings.keys()).collect();
        out.extend(keys.into_iter().map(|k| (k.0.to_vec(), self.row(k))));
        out
    }

    fn row(&self, k: &MemberKey) -> Vec<u8> {
        let (member, s) = (self.members.get(k), self.standing(k));
        let own = |h: Option<Held>| h.is_some_and(|h| h.own.is_some());
        let flag = |on: bool, f: u8| if on { f } else { 0 };
        let mut b = vec![
            flag(member.is_some(), PRESENT)
                | flag(own(member.map(|m| m.held)), OWN)
                | flag(s.chosen.is_some(), CHOSEN)
                | flag(own(s.chosen), CHOSEN_OWN)
                | flag(s.saved, SAVED)
                | flag(s.named, NAMED),
        ];
        let put = |b: &mut Vec<u8>, h: Held| {
            b.extend_from_slice(&h.role.to_le_bytes());
            h.own.iter().for_each(|own| b.extend_from_slice(&own.to_le_bytes()));
        };
        if let Some(m) = member {
            put(&mut b, m.held);
            b.extend_from_slice(&m.since.0.to_le_bytes());
        }
        s.chosen.iter().for_each(|h| put(&mut b, *h));
        b.push(s.kept_out as u8);
        b
    }

    /// [`GovTable::rows`]' inverse. `None` for anything it doesn't write, a table that can't be included: a role that isn't
    /// there, a second Admin, an empty row.
    pub fn from_rows<'a>(rows: impl IntoIterator<Item = (&'a [u8], &'a [u8])>) -> Option<GovTable> {
        let mut t = GovTable::default();
        let (mut standings, mut last) = (BTreeMap::new(), None);
        for (key, value) in rows {
            if last.is_some_and(|l| l >= key) {
                return None;
            }
            last = Some(key);
            let mut r = Reader(value);
            if key == RULES_KEY {
                t.rules = Arc::new(r.rules().filter(|x| *x != Rules::default())?);
            } else {
                let k = MemberKey(key.try_into().ok()?);
                let (member, s) = r.row()?;
                t.members.extend(member.map(|m| (k, m)));
                if s != Standing::default() {
                    standings.insert(k, s);
                }
            }
            if !r.0.is_empty() {
                return None;
            }
        }
        t.standings = Arc::new(standings);
        let all_held = (t.members.values().map(|m| m.held))
            .chain(t.standings.values().filter_map(|s| s.chosen))
            .all(|h| t.can_be_held(&h));
        all_held.then_some(t)
    }
}

/// Takes bytes from the front; `None` where they run out.
pub(crate) struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn slice(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(a)
    }

    pub fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.slice(N)?.try_into().ok()
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }

    pub fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }

    pub fn key(&mut self) -> Option<MemberKey> {
        self.take().map(MemberKey)
    }

    /// A role's name: its length in a byte, at most [`MAX_ROLE_NAME`], then its text.
    pub fn name(&mut self) -> Option<String> {
        let len = usize::from(self.u8()?);
        let text = std::str::from_utf8(self.slice(len)?).ok()?;
        (len <= MAX_ROLE_NAME).then(|| text.to_owned())
    }

    fn held(&mut self, own: bool) -> Option<Held> {
        Some(Held { role: self.u32()?, own: if own { Some(self.u32()?) } else { None } })
    }

    /// One player's row ([`GovTable::rows`]).
    fn row(&mut self) -> Option<(Option<Member>, Standing)> {
        let f = self.u8()?;
        let is = |flag: u8| f & flag != 0;
        let known = f & !(PRESENT | OWN | CHOSEN | CHOSEN_OWN | SAVED | NAMED) == 0;
        if !known || (is(OWN) && !is(PRESENT)) || (is(CHOSEN_OWN) && !is(CHOSEN)) {
            return None;
        }
        let member = match is(PRESENT) {
            true => Some(Member { held: self.held(is(OWN))?, since: Frame(u64::from_le_bytes(self.take()?)) }),
            false => None,
        };
        let chosen = if is(CHOSEN) { Some(self.held(is(CHOSEN_OWN))?) } else { None };
        let s = Standing { chosen, kept_out: KeptOut::from_byte(self.u8()?)?, saved: is(SAVED), named: is(NAMED) };
        let sound = !(s.saved && s.undecided()) && (member.is_some() || s != Standing::default());
        sound.then_some((member, s))
    }

    fn rules(&mut self) -> Option<Rules> {
        let mut roles: Vec<Role> = Vec::new();
        for _ in 0..self.u8()? {
            let (id, rights, name) = (self.u32()?, self.u32()?, self.name()?);
            if roles.iter().any(|x| x.id == id)
                || (rights & ROLE_ADMIN != 0) != (id == ADMIN_ROLE)
                || rights & !ADMIN_RIGHTS != 0
            {
                return None;
            }
            roles.push(Role { id, name, rights });
        }
        let mut matrix = [ADMIN_ROLE; 4];
        for c in &mut matrix {
            *c = self.u32()?;
        }
        let there = |id: RoleId| roles.iter().any(|x| x.id == id);
        let admin_first = roles.first().is_some_and(|x| x.id == ADMIN_ROLE && x.rights == ADMIN_RIGHTS);
        let sound = roles.len() <= MAX_ROLES && admin_first && there(GUEST_ROLE) && matrix.iter().all(|c| there(*c));
        let stays_open = match self.0.is_empty() {
            true => STAYS_OPEN_AT_FIRST,
            false => self.u16().filter(|s| *s != STAYS_OPEN_AT_FIRST && STAYS_OPEN.contains(s))?,
        };
        sound.then_some(Rules { roles, matrix, stays_open })
    }
}

#[cfg(test)]
mod tests;
