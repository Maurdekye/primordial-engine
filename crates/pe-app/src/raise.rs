//! Raising who is here already (guest rights): each game looks at its own player's friends list, and reports a friend or a
//! confidant who would get a higher role by it (pe-seams `GovReport`). An admin's game reports whomever an admin invited by
//! name too, as a friend: they may have come in through somebody else.
//!
//! - **It looks** when somebody comes in, when its own player becomes an admin or no longer is one, when its player's list
//!   changes, and once when it has come in itself. Not when the matrix changes: that raises nobody who is here.
//! - **It asks the agreed table first,** and signs only what has an effect there. So nobody signs anything for friends whose
//!   role is as high already, and one report does for each player and occasion.

use std::collections::BTreeSet;

use pe_seams::{Act, Frame, GovOp, GovReport, GovTable, MemberKey, Relation};

#[derive(Default)]
pub struct Reports {
    /// Whom to look at. One whose report couldn't be signed stays, for the next frame.
    due: BTreeSet<MemberKey>,
    /// Whose report was handed out, until [`Reports::written`].
    out: Option<MemberKey>,
    /// The list's revision and whether this player is an admin, as last looked at.
    seen: Option<(u64, bool)>,
}

impl Reports {
    /// Once a tick, while the agreed table is known: `revision` is [`crate::friends::revision`].
    pub fn tick(&mut self, revision: u64, admin: bool, present: &[MemberKey]) {
        if self.seen.replace((revision, admin)) != Some((revision, admin)) {
            self.due.extend(present);
        }
    }

    pub fn came_in(&mut self, key: MemberKey) {
        self.due.insert(key);
    }

    pub fn waits(&self) -> bool {
        !self.due.is_empty()
    }

    /// The next report's payload, as `me`'s entry at `stamp`; none before the table has `me`. `invited`: whom an admin invited by name, `None` while it can't be
    /// read; an admin's game then keeps whom it would look up there.
    pub fn take(
        &mut self,
        me: MemberKey,
        stamp: Frame,
        table: &GovTable,
        invited: Option<&[MemberKey]>,
    ) -> Option<Vec<u8>> {
        if !table.contains(&me) {
            return None;
        }
        for key in self.due.clone() {
            let relation = match crate::friends::relation(me, key) {
                Relation::Stranger if table.is_admin(&me) && key != me => match invited {
                    None => continue,
                    Some(list) if list.contains(&key) => Relation::Friend,
                    Some(_) => Relation::Stranger,
                },
                r => r,
            };
            let act = Act { by: me, at: stamp, op: GovOp::Relation { key, relation }, proof: Vec::new() };
            if table.judge(&act).has_effect() {
                self.out = Some(key);
                return Some(GovReport { key, relation, gives: false }.encode().to_vec());
            }
            self.due.remove(&key);
        }
        None
    }

    /// Whether the entry just written, or refused, was [`Reports::take`]'s.
    pub fn written(&mut self, signed: bool) -> bool {
        let Some(key) = self.out.take() else { return false };
        if signed {
            self.due.remove(&key);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::friends::{OF, Store, add, confide};
    use pe_seams::{ADMIN_RIGHTS, GUEST_ROLE, Row, SetMatrix, Verdict};
    use std::sync::{Arc, Mutex};

    /// The player whose game this is, who isn't in the domain's first members of any other test.
    const ANA: MemberKey = MemberKey([0x71; 32]);
    const PAL: MemberKey = MemberKey([2; 32]);
    const KIN: MemberKey = MemberKey([3; 32]);
    const KIM: MemberKey = MemberKey([4; 32]);
    const SAM: MemberKey = MemberKey([5; 32]);

    fn step(t: &mut GovTable, by: MemberKey, op: GovOp) -> Verdict {
        t.step(&Act { by, at: Frame(5), op, proof: Vec::new() })
    }

    fn cell(t: &mut GovTable, row: Row, role: pe_seams::RoleId) {
        assert_eq!(step(t, ANA, GovOp::Matrix(SetMatrix::Cell { row, role })), Verdict::Rules);
    }

    /// The reports one after the other, each signed and folded.
    fn all(r: &mut Reports, t: &mut GovTable, me: MemberKey, invited: Option<&[MemberKey]>) -> Vec<GovReport> {
        let mut out = Vec::new();
        while let Some(p) = r.take(me, Frame(6), t, invited) {
            let report = GovReport::decode(&p).flatten().expect("a report");
            let op = GovOp::Relation { key: report.key, relation: report.relation };
            assert!(matches!(step(t, me, op), Verdict::Role { .. }), "{report:?} raises nobody");
            assert!(r.written(true) && !r.written(true), "one entry each");
            out.push(report);
        }
        out
    }

    #[test]
    fn a_game_reports_whom_its_player_s_list_raises_and_nobody_else() {
        let dir = std::env::temp_dir().join(format!("pe-raise-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let list = Arc::new(Mutex::new(Store::load(&dir, Some(ANA))));
        for k in [PAL, KIN] {
            add(&list, k, None).expect("added");
        }
        confide(&list, KIN, true).expect("confided");
        OF.lock().unwrap().insert(ANA, list.clone());
        // Everybody but her came in as a guest, by Sam's word.
        let mut t = GovTable::of_rights(Frame(0), [(ANA, ADMIN_RIGHTS), (SAM, ADMIN_RIGHTS)]);
        cell(&mut t, Row::Stranger, GUEST_ROLE);
        for key in [PAL, KIN, KIM] {
            step(&mut t, SAM, GovOp::Admit { key, held: None, relation: Relation::Stranger });
        }
        let here = [ANA, PAL, KIN, KIM, SAM];
        let role = |t: &GovTable, k: MemberKey| t.members()[&k].held.role;
        let report = |key, relation| GovReport { key, relation, gives: false };
        // A table that hasn't her yet, as while it is built anew from a world: nobody is forgotten for it.
        let mut early = Reports::default();
        early.tick(7, true, &here);
        assert!(early.take(ANA, Frame(6), &GovTable::default(), Some(&[])).is_none() && early.waits());
        // She comes in: her friend and her confidant. Whether Kim is invited can't be read yet, so it waits.
        let mut r = Reports::default();
        r.tick(7, true, &here);
        let first = all(&mut r, &mut t, ANA, None);
        assert_eq!(first, [report(PAL, Relation::Friend), report(KIN, Relation::Confidant)]);
        assert!(r.waits());
        assert_eq!(all(&mut r, &mut t, ANA, Some(&[KIM])), [report(KIM, Relation::Friend)]);
        assert!(!r.waits() && [PAL, KIN, KIM].iter().all(|k| t.is_admin(k)));
        // Nothing changed, or only the matrix: nobody is looked at. And then a list that raises nobody signs nothing.
        r.tick(7, true, &here);
        assert!(!r.waits());
        cell(&mut t, Row::FriendOfPlayer, GUEST_ROLE);
        r.tick(8, true, &here);
        assert!(r.waits() && all(&mut r, &mut t, ANA, Some(&[KIM])).is_empty() && !r.waits());
        // Taking a mark away takes no role.
        confide(&list, KIN, false).expect("a friend");
        r.tick(9, true, &here);
        assert!(all(&mut r, &mut t, ANA, Some(&[])).is_empty() && t.is_admin(&KIN));
        // Somebody comes in; the entry isn't taken at first, and by the time it is, they have the role, or are gone.
        for raised_by_sam in [false, true] {
            let mut t = GovTable::of_rights(Frame(0), [(ANA, ADMIN_RIGHTS), (SAM, ADMIN_RIGHTS)]);
            cell(&mut t, Row::Stranger, GUEST_ROLE);
            step(&mut t, SAM, GovOp::Admit { key: PAL, held: None, relation: Relation::Stranger });
            r.came_in(PAL);
            for _ in 0..3 {
                assert!(r.take(ANA, Frame(6), &t, Some(&[])).is_some());
                assert!(r.written(false) && r.waits());
            }
            let op =
                if raised_by_sam { GovOp::Relation { key: PAL, relation: Relation::Friend } } else { GovOp::Leave };
            step(&mut t, if raised_by_sam { SAM } else { PAL }, op);
            assert!(r.take(ANA, Frame(7), &t, Some(&[])).is_none() && !r.waits());
        }
        // A guest's game: her friends count for the third row, and the invited list is an admin's to read.
        let mut t = GovTable::of_rights(Frame(0), [(SAM, ADMIN_RIGHTS), (ANA, 1)]);
        let visitor = SetMatrix::New { role: 9, name: "Visitor".into(), rights: 0 };
        for m in [
            visitor,
            SetMatrix::Cell { row: Row::Stranger, role: 9 },
            SetMatrix::Cell { row: Row::FriendOfPlayer, role: GUEST_ROLE },
        ] {
            step(&mut t, SAM, GovOp::Matrix(m));
        }
        for key in [PAL, KIM] {
            step(&mut t, SAM, GovOp::Admit { key, held: None, relation: Relation::Stranger });
        }
        r.tick(9, false, &here);
        assert_eq!(all(&mut r, &mut t, ANA, Some(&[KIM])), [report(PAL, Relation::Friend)]);
        assert_eq!((role(&t, PAL), role(&t, KIM)), (GUEST_ROLE, 9));
        OF.lock().unwrap().remove(&ANA);
        let _ = std::fs::remove_dir_all(dir);
    }
}
