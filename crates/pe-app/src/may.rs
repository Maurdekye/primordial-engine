//! What the local player may do in this domain, for the menu's buttons (guest rights, piece 7): a button that can't work is
//! grey and says why. The world refuses what may not be whatever a button shows, so without a table everything looks open.

use pe_seams::MemberKey;
use pe_seams::table::GovTable;
use pe_world::perm;

/// Beside a button that would bring something into the domain.
pub const NO_BRINGING: &str = "You can't bring things into this domain. An admin can allow it.";
/// Over settings that are the admins'.
pub const ADMINS_ONLY: &str = "Only admins can change this";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct May {
    /// Bring and build things.
    pub bring: bool,
    /// Change what others made.
    pub others: bool,
    /// Change the domain's settings.
    pub admin: bool,
}

impl Default for May {
    fn default() -> May {
        May { bring: true, others: true, admin: true }
    }
}

impl May {
    /// What `me` may do by `table`; everything while it isn't in there.
    pub fn by(table: &GovTable, me: &MemberKey) -> May {
        let Some(rights) = table.rights(me) else { return May::default() };
        let has = |bit: u32| rights & (perm::ADMIN | bit) != 0;
        May { bring: has(perm::EDIT), others: has(perm::OTHERS), admin: has(perm::ADMIN) }
    }

    /// What `me` may do in the present session.
    pub fn here(me: Option<MemberKey>) -> May {
        let table = crate::gov_desk::desk().and_then(|d| d.table());
        table.zip(me).map_or_else(May::default, |(t, me)| May::by(&t, &me))
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::{Frame, GUEST_RIGHTS};

    use super::*;

    #[test]
    fn an_admin_may_all_and_a_guest_only_bring() {
        let [ana, sam, kim] = [1, 2, 3].map(|n| MemberKey([n; 32]));
        let t = GovTable::of_rights(Frame(0), [(ana, perm::ADMIN), (sam, GUEST_RIGHTS), (kim, perm::ADMIT)]);
        assert_eq!(May::by(&t, &ana), May::default());
        assert_eq!(May::by(&t, &sam), May { bring: true, others: false, admin: false });
        assert_eq!(May::by(&t, &kim), May { bring: false, others: false, admin: false });
    }
}
