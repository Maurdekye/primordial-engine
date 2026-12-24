use super::*;
use crate::gov::RemoveReason;
use crate::membership::Asked;

/// Ana and Bea are admins, Gus and Gil guests; the rest aren't here.
const ANA: MemberKey = MemberKey([1; 32]);
const BEA: MemberKey = MemberKey([2; 32]);
const GUS: MemberKey = MemberKey([3; 32]);
const GIL: MemberKey = MemberKey([4; 32]);
const KIM: MemberKey = MemberKey([5; 32]);
const LEE: MemberKey = MemberKey([6; 32]);

const BUILDER: RoleId = 77;
const VISITOR: RoleId = 78;

fn step(t: &mut GovTable, at: u64, by: MemberKey, op: GovOp) -> Verdict {
    let before = t.clone();
    let act = Act { by, at: Frame(at), op: op.clone(), proof: Vec::new() };
    let verdict = t.step(&act);
    if !verdict.changes_table() {
        assert_eq!(*t, before, "{op:?} did nothing, and changed the table");
    }
    assert_eq!(read(&t.rows()).as_ref(), Some(&*t), "after {op:?}");
    verdict
}

fn admit(key: MemberKey, relation: Relation) -> GovOp {
    GovOp::Admit { key, held: None, relation }
}

fn kick(key: MemberKey) -> GovOp {
    GovOp::Kick { key, reason: RemoveReason::Admin }
}

/// With the player's own request, if any, which counts for 1,000 frames.
fn back(key: MemberKey, asked_since: Option<u64>) -> GovOp {
    GovOp::Return { key, asked: asked_since.map(|f| Asked { since: Frame(f), until: Frame(f + 1_000) }) }
}

fn choose(key: MemberKey, held: Held) -> GovOp {
    GovOp::Standing(SetStanding { chosen: Some(held), ..SetStanding::about(key) })
}

fn keep_out(key: MemberKey) -> GovOp {
    GovOp::Standing(SetStanding { kept_out: Some(KeptOut::UntilClosed), ..SetStanding::about(key) })
}

fn report(key: MemberKey, relation: Relation) -> GovOp {
    GovOp::Relation { key, relation }
}

fn cell(row: Row, role: RoleId) -> GovOp {
    GovOp::Matrix(SetMatrix::Cell { row, role })
}

fn new_role(role: RoleId, rights: u32) -> GovOp {
    GovOp::Matrix(SetMatrix::New { role, name: format!("role {role}"), rights })
}

/// The table of a domain with guests: a confidant and a friend of an admin come in as admins, everybody else as a guest.
fn table() -> GovTable {
    let mut t = GovTable::of_rights(Frame(0), [(ANA, ADMIN_RIGHTS)]);
    for row in [Row::FriendOfPlayer, Row::Stranger] {
        assert_eq!(step(&mut t, 1, ANA, cell(row, GUEST_ROLE)), Verdict::Rules);
    }
    for (key, relation) in [(BEA, Relation::Friend), (GUS, Relation::Stranger), (GIL, Relation::Stranger)] {
        assert!(matches!(step(&mut t, 2, ANA, admit(key, relation)), Verdict::Opens { .. }));
    }
    t
}

fn role(t: &GovTable, k: MemberKey) -> Option<RoleId> {
    t.members().get(&k).map(|m| m.held.role)
}

/// Each row of the matrix, by whoever lets the player in: what they say counts only as far as they may decide it.
#[test]
fn whoever_comes_in_gets_the_role_of_their_row() {
    let mut t = table();
    for r in [BUILDER, VISITOR] {
        step(&mut t, 3, ANA, new_role(r, 1));
    }
    let rows = [
        (Row::ConfidantOfAdmin, ADMIN_ROLE),
        (Row::FriendOfAdmin, BUILDER),
        (Row::FriendOfPlayer, GUEST_ROLE),
        (Row::Stranger, VISITOR),
    ];
    for (row, r) in rows {
        step(&mut t, 4, ANA, cell(row, r));
    }
    // Gus may let players in, by a switch of his own.
    let may_admit = Held { role: GUEST_ROLE, own: Some(GUEST_RIGHTS | ROLE_ADMIT) };
    step(&mut t, 5, ANA, choose(GUS, may_admit));
    let cases = [
        (ANA, Relation::Confidant, ADMIN_ROLE),
        (ANA, Relation::Friend, BUILDER),
        (ANA, Relation::Stranger, VISITOR),
        (GUS, Relation::Confidant, GUEST_ROLE),
        (GUS, Relation::Friend, GUEST_ROLE),
        (GUS, Relation::Stranger, GUEST_ROLE),
    ];
    for (by, relation, want) in cases {
        let mut t = t.clone();
        let rights = t.roles()[t.place(want).unwrap()].rights;
        assert_eq!(step(&mut t, 9, by, admit(KIM, relation)), Verdict::Opens { key: KIM, rights }, "{relation:?}");
        let kim = Member { held: Held { role: want, own: None }, since: Frame(9) };
        assert_eq!(t.members()[&KIM], kim, "{relation:?} by {by:?}");
        assert_eq!(t.standing(&KIM).chosen, None, "nobody chose it");
    }
    // Gil may not: a forged claim.
    assert_eq!(step(&mut t, 9, GIL, admit(KIM, Relation::Friend)), Verdict::Forged);
    assert_eq!((role(&t, KIM), role(&t, GIL)), (None, None));
}

/// A role an admin names or chose goes before the matrix; a role named by anybody else counts for nothing.
#[test]
fn a_chosen_role_goes_before_the_matrix_and_only_an_admin_chooses() {
    let mut t = table();
    let builder = Held { role: BUILDER, own: None };
    step(&mut t, 3, ANA, new_role(BUILDER, 5));
    let named = |held| GovOp::Admit { key: KIM, held: Some(held), relation: Relation::Confidant };
    let mut by_admin = t.clone();
    assert_eq!(step(&mut by_admin, 4, ANA, named(builder)), Verdict::Opens { key: KIM, rights: 5 });
    assert_eq!(by_admin.standing(&KIM).chosen, Some(builder), "an admin who names it chooses it");
    // Gone and back, let in by a friend this time: the same role.
    step(&mut by_admin, 5, KIM, GovOp::Leave);
    step(&mut by_admin, 6, BEA, admit(KIM, Relation::Stranger));
    assert_eq!(role(&by_admin, KIM), Some(BUILDER));
    // Somebody with the right to let in alone.
    step(&mut t, 4, ANA, choose(GUS, Held { role: GUEST_ROLE, own: Some(GUEST_RIGHTS | ROLE_ADMIT) }));
    let mut by_guest = t.clone();
    step(&mut by_guest, 5, GUS, named(Held::ADMIN));
    assert_eq!((role(&by_guest, KIM), by_guest.standing(&KIM).chosen), (Some(GUEST_ROLE), None));
    // One that isn't there, or gives an admin's right with another role: the matrix decides.
    for held in [Held { role: 9, own: None }, Held { role: GUEST_ROLE, own: Some(ROLE_ADMIN) }] {
        let mut t = t.clone();
        step(&mut t, 5, ANA, named(held));
        assert_eq!((role(&t, KIM), t.standing(&KIM).chosen), (Some(ADMIN_ROLE), None), "{held:?}");
    }
}

/// A changed cell raises nobody who is here, and a changed role's rights reach everyone who has it, but for switches of
/// their own.
#[test]
fn a_changed_cell_is_for_later_and_changed_rights_are_at_once() {
    let mut t = table();
    assert_eq!(step(&mut t, 3, BEA, cell(Row::Stranger, ADMIN_ROLE)), Verdict::Rules);
    assert_eq!((role(&t, GUS), role(&t, GIL)), (Some(GUEST_ROLE), Some(GUEST_ROLE)));
    step(&mut t, 4, ANA, admit(KIM, Relation::Stranger));
    assert_eq!(role(&t, KIM), Some(ADMIN_ROLE), "whoever comes later");
    step(&mut t, 5, ANA, choose(GIL, Held { role: GUEST_ROLE, own: Some(2) }));
    let rights = |t: &GovTable| [ANA, GUS, GIL].map(|k| t.rights(&k).unwrap());
    assert_eq!(rights(&t), [ADMIN_RIGHTS, GUEST_RIGHTS, 2]);
    step(&mut t, 6, ANA, GovOp::Matrix(SetMatrix::Rights { role: GUEST_ROLE, rights: 1 | ROLE_ADMIT }));
    assert_eq!(rights(&t), [ADMIN_RIGHTS, 1 | ROLE_ADMIT, 2]);
    assert!(t.standing(&GUS).named && !t.standing(&GIL).named, "who may let in now is known for it");
}

/// What a game says about somebody else's player can raise their role by the row it counts for. It never lowers one, and
/// never touches one that was chosen.
#[test]
fn a_report_only_raises_and_never_a_chosen_role() {
    let t = table();
    let after = |by, about, relation| {
        let mut t = t.clone();
        (step(&mut t, 5, by, report(about, relation)), role(&t, about).unwrap())
    };
    let raised = Verdict::Role { key: GUS, rights: ADMIN_RIGHTS };
    assert_eq!(after(ANA, GUS, Relation::Friend), (raised, ADMIN_ROLE));
    assert_eq!(after(ANA, GUS, Relation::Confidant), (raised, ADMIN_ROLE));
    let nothing = |why, r| (Verdict::Nothing(why), r);
    assert_eq!(after(GIL, GUS, Relation::Confidant), nothing(Why::NoChange, GUEST_ROLE), "a guest's word: row 3");
    assert_eq!(after(GIL, BEA, Relation::Friend), nothing(Why::NoChange, ADMIN_ROLE), "never lowered");
    assert_eq!(after(GUS, GUS, Relation::Friend), nothing(Why::NotAllowed, GUEST_ROLE), "about oneself");
    // Somebody below Guest is raised to it by a guest's word. The order decides, though the lower one has more rights.
    let mut t = t.clone();
    step(&mut t, 5, ANA, new_role(VISITOR, 0x1f));
    step(&mut t, 5, ANA, cell(Row::Stranger, VISITOR));
    step(&mut t, 6, ANA, admit(KIM, Relation::Stranger));
    assert_eq!(role(&t, KIM), Some(VISITOR));
    let now = step(&mut t, 7, GIL, report(KIM, Relation::Friend));
    assert_eq!(now, Verdict::Role { key: KIM, rights: GUEST_RIGHTS });
    // Chosen: it stays, the same role even.
    step(&mut t, 8, ANA, choose(KIM, Held::GUEST));
    assert_eq!(step(&mut t, 9, ANA, report(KIM, Relation::Confidant)), Verdict::Nothing(Why::Chosen));
}

/// An admin's decision about a player: their role at once, or out and kept out until it is lifted, whoever lets them in.
#[test]
fn an_admin_decides_about_a_player_here_or_not() {
    let mut t = table();
    let now = step(&mut t, 5, BEA, choose(GUS, Held::ADMIN));
    assert_eq!(now, Verdict::Role { key: GUS, rights: ADMIN_RIGHTS });
    assert_eq!(step(&mut t, 6, BEA, choose(KIM, Held::ADMIN)), Verdict::Row { key: KIM }, "not here yet");
    step(&mut t, 7, ANA, admit(KIM, Relation::Stranger));
    assert_eq!(role(&t, KIM), Some(ADMIN_ROLE));
    // Only what it names changes: her role is still chosen once she may come back.
    assert_eq!(step(&mut t, 8, ANA, keep_out(KIM)), Verdict::Closes { key: KIM, for_cause: true });
    for by in [ANA, BEA] {
        assert_eq!(step(&mut t, 9, by, admit(KIM, Relation::Confidant)), Verdict::Nothing(Why::KeptOut));
    }
    let lift = SetStanding { kept_out: Some(KeptOut::No), ..SetStanding::about(KIM) };
    assert_eq!(step(&mut t, 10, BEA, GovOp::Standing(lift)), Verdict::Row { key: KIM });
    step(&mut t, 11, ANA, admit(KIM, Relation::Stranger));
    assert_eq!(role(&t, KIM), Some(ADMIN_ROLE));
    // Kept with the domain: only once there is something to keep.
    let save = |key| GovOp::Standing(SetStanding { saved: Some(true), ..SetStanding::about(key) });
    assert_eq!(step(&mut t, 12, ANA, save(LEE)), Verdict::Nothing(Why::NoChange));
    assert_eq!(step(&mut t, 12, ANA, save(KIM)), Verdict::Row { key: KIM });
    // By a guest it is a forged claim.
    assert_eq!(step(&mut t, 13, GIL, choose(GIL, Held::ADMIN)), Verdict::Forged);
    assert_eq!(role(&t, GIL), None);
}

/// There is always an admin: the last one can't step down or keep themselves out, and of two who demote each other the
/// first in the order stays.
#[test]
fn the_last_admin_stays_one() {
    let mut t = table();
    assert_eq!(step(&mut t, 3, ANA, keep_out(ANA)), Verdict::Nothing(Why::NotAllowed));
    assert_eq!(step(&mut t, 3, ANA, kick(ANA)), Verdict::Nothing(Why::NotAllowed));
    let demote = |key| choose(key, Held::GUEST);
    let mut both = t.clone();
    assert!(step(&mut both, 4, BEA, demote(ANA)).has_effect());
    assert_eq!(
        step(&mut both, 4, ANA, demote(BEA)),
        Verdict::Nothing(Why::NoRight),
        "no admin any more, and no forger"
    );
    assert_eq!((role(&both, ANA), role(&both, BEA)), (Some(GUEST_ROLE), Some(ADMIN_ROLE)));
    assert!(step(&mut t, 5, ANA, demote(ANA)).has_effect(), "with Bea there");
    assert_eq!(step(&mut t, 6, BEA, demote(BEA)), Verdict::Nothing(Why::LastAdmin));
}

/// Somebody who held the right before is never a forger: their claims do nothing, also after they left and came back. Anyone
/// else's take their author out.
#[test]
fn whoever_held_the_right_is_no_forger() {
    let mut t = table();
    step(&mut t, 4, ANA, choose(BEA, Held::GUEST));
    step(&mut t, 5, BEA, GovOp::Leave);
    step(&mut t, 6, ANA, admit(BEA, Relation::Stranger));
    assert_eq!(role(&t, BEA), Some(GUEST_ROLE));
    let claims = [
        kick(ANA),
        kick(BEA),
        admit(KIM, Relation::Friend),
        back(GUS, None),
        GovOp::Departed { key: GUS },
        choose(GUS, Held::ADMIN),
    ];
    for c in claims {
        assert_eq!(step(&mut t, 7, BEA, c.clone()), Verdict::Nothing(Why::NoRight), "{c:?}");
        // Of Gus's own, two are about himself: no claim over anyone.
        let want = match &c {
            GovOp::Return { .. } => Verdict::Nothing(Why::NotAllowed),
            GovOp::Departed { .. } => Verdict::Closes { key: GUS, for_cause: false },
            _ => Verdict::Forged,
        };
        assert_eq!(step(&mut t.clone(), 7, GUS, c.clone()), want, "{c:?}");
    }
    // The matrix isn't about anybody: changing it without the right only does nothing.
    assert_eq!(step(&mut t, 8, GUS, cell(Row::Stranger, ADMIN_ROLE)), Verdict::Nothing(Why::NotAllowed));
}

/// Who may write a `Return` on their own right: an admin for anybody, a member with the right to let in for one who has
/// none, so nobody throws an admin's game out by "returning" it.
#[test]
fn a_return_without_a_request_takes_the_right_for_it() {
    let mut t = table();
    step(&mut t, 4, ANA, choose(GUS, Held { role: GUEST_ROLE, own: Some(GUEST_RIGHTS | ROLE_ADMIT) }));
    assert_eq!(step(&mut t, 5, ANA, back(BEA, None)), Verdict::Reopens { key: BEA, rights: ADMIN_RIGHTS });
    assert_eq!(t.members()[&BEA].since, Frame(5));
    assert_eq!(step(&mut t, 6, GUS, back(GIL, None)), Verdict::Reopens { key: GIL, rights: GUEST_RIGHTS });
    assert_eq!(step(&mut t, 7, GUS, back(ANA, None)), Verdict::Nothing(Why::NoRight), "an admin's game stays");
    assert_eq!(step(&mut t, 7, GUS, back(KIM, None)), Verdict::Nothing(Why::NoMember));
    assert_eq!(step(&mut t, 8, GIL, back(ANA, None)), Verdict::Forged);
}

/// With the player's own request any member can let them back in, once: also after the membership turned out to have
/// opened earlier than the player was told, and never for a frame that is still to come.
#[test]
fn a_player_s_own_request_counts_once() {
    let mut t = table();
    step(&mut t, 10, ANA, admit(KIM, Relation::Friend));
    let opens = Verdict::Reopens { key: KIM, rights: ADMIN_RIGHTS };
    let stale = Verdict::Nothing(Why::Stale);
    // She was told 100, by a second `Admit`; the one at 10 arrived later.
    assert_eq!(step(&mut t, 120, GUS, back(KIM, Some(100))), opens);
    assert_eq!(t.members()[&KIM].since, Frame(120));
    assert_eq!(step(&mut t, 130, GUS, back(KIM, Some(100))), stale, "the same again");
    assert_eq!(step(&mut t, 130, GIL, back(KIM, Some(100))), stale, "by somebody else");
    assert!(t.contains(&GUS) && t.contains(&GIL), "and nobody is a forger for it");
    // A false frame, far ahead.
    assert_eq!(step(&mut t, 140, GUS, back(KIM, Some(5_000))), stale);
    assert_eq!(step(&mut t, 5_000, GUS, back(KIM, Some(5_000))), stale, "nor at that very frame");
    assert_eq!(step(&mut t, 5_001, GUS, back(KIM, Some(5_000))), opens);
    assert_eq!(step(&mut t, 5_002, GUS, back(KIM, Some(5_000))), stale);
    // Asked before an ordinary return, and used after it.
    step(&mut t, 5_100, ANA, back(KIM, None));
    assert_eq!(step(&mut t, 5_110, GUS, back(KIM, Some(5_050))), stale);
    // It runs out.
    assert_eq!(step(&mut t, 6_151, GUS, back(KIM, Some(5_150))), stale);
    assert_eq!(step(&mut t, 6_150, GUS, back(KIM, Some(5_150))), opens);
    // About one who is gone: nothing, and no forger.
    step(&mut t, 5_200, ANA, kick(KIM));
    assert_eq!(step(&mut t, 5_210, GUS, back(KIM, Some(5_150))), Verdict::Nothing(Why::NoMember));
    assert!(t.contains(&GUS));
}

/// The only admin comes back through a guest, and is the admin they were.
#[test]
fn the_only_admin_comes_back_through_a_guest() {
    let mut t = table();
    step(&mut t, 5, BEA, GovOp::Leave);
    assert_eq!(step(&mut t, 700, GUS, back(ANA, Some(0))), Verdict::Reopens { key: ANA, rights: ADMIN_RIGHTS });
    assert!(t.is_admin(&ANA));
    assert_eq!(role(&t, GUS), Some(GUEST_ROLE));
}

/// How long the domain stays open without an admin: 30 s at first, which no row says, and what an admin sets after that. Red with
/// it left out of the rows: whoever joins would count 30 s.
#[test]
fn how_long_it_stays_open_is_an_admin_s_choice() {
    let mut t = table();
    let open = |secs| GovOp::Matrix(SetMatrix::StaysOpen { secs });
    let at_first = t.rows();
    assert_eq!((t.stays_open(), step(&mut t, 3, ANA, open(30))), (30, Verdict::Nothing(Why::NoChange)));
    assert!(!step(&mut t, 3, GUS, open(60)).has_effect(), "a guest can't");
    assert_eq!((step(&mut t, 4, ANA, open(300)), t.stays_open()), (Verdict::Rules, 300));
    assert_eq!(read(&t.rows()), Some(t.clone()));
    step(&mut t, 5, ANA, open(30));
    assert_eq!(t.rows(), at_first);
    // One that says it though it is what every table starts with isn't a table's.
    let mut rows = t.rows();
    rows[0].1.extend_from_slice(&30u16.to_le_bytes());
    assert_eq!(read(&rows), None);
}

/// What can be done to the roles: Admin is out of reach, one in use can't go, there are at most [`MAX_ROLES`], and a new
/// one never takes another's id.
#[test]
fn the_roles_can_be_changed_but_for_admin() {
    let mut t = table();
    let m = GovOp::Matrix;
    let not_allowed = Verdict::Nothing(Why::NotAllowed);
    let refused = [
        SetMatrix::Rights { role: ADMIN_ROLE, rights: 1 },
        SetMatrix::Place { role: ADMIN_ROLE, place: 2 },
        SetMatrix::Name { role: ADMIN_ROLE, name: "Boss".into() },
        SetMatrix::Drop { role: ADMIN_ROLE },
        SetMatrix::Drop { role: GUEST_ROLE },
        SetMatrix::Rights { role: GUEST_ROLE, rights: ROLE_ADMIN },
        SetMatrix::New { role: BUILDER, name: "Boss".into(), rights: ROLE_ADMIN | 1 },
        SetMatrix::New { role: BUILDER, name: "Later".into(), rights: 1 << 9 },
        SetMatrix::Rights { role: GUEST_ROLE, rights: 1 << 5 },
        SetMatrix::StaysOpen { secs: 4 },
        SetMatrix::StaysOpen { secs: 3_601 },
    ];
    for c in refused {
        assert_eq!(step(&mut t, 3, ANA, m(c.clone())), not_allowed, "{c:?}");
    }
    assert_eq!(step(&mut t, 3, ANA, cell(Row::Stranger, BUILDER)), Verdict::Nothing(Why::NoRole));
    assert_eq!(step(&mut t, 4, ANA, new_role(BUILDER, 5)), Verdict::Rules);
    assert_eq!(step(&mut t, 4, BEA, new_role(BUILDER, 9)), Verdict::Nothing(Why::InUse), "both at once");
    let order = |t: &GovTable| t.roles().iter().map(|r| r.id).collect::<Vec<_>>();
    assert_eq!(order(&t), [ADMIN_ROLE, GUEST_ROLE, BUILDER]);
    step(&mut t, 5, ANA, m(SetMatrix::Place { role: BUILDER, place: 0 }));
    assert_eq!(order(&t), [ADMIN_ROLE, BUILDER, GUEST_ROLE], "never above Admin");
    step(&mut t, 5, ANA, m(SetMatrix::Place { role: BUILDER, place: 200 }));
    assert_eq!(order(&t), [ADMIN_ROLE, GUEST_ROLE, BUILDER], "at the end");
    // In a cell, chosen for somebody who isn't here, held.
    let drop = || m(SetMatrix::Drop { role: BUILDER });
    let builder = Held { role: BUILDER, own: None };
    for (use_it, free_it) in [
        (cell(Row::Stranger, BUILDER), cell(Row::Stranger, GUEST_ROLE)),
        (choose(KIM, builder), choose(KIM, Held::GUEST)),
        (choose(GUS, builder), choose(GUS, Held::GUEST)),
    ] {
        step(&mut t, 6, ANA, use_it);
        assert_eq!(step(&mut t, 7, ANA, drop()), Verdict::Nothing(Why::InUse));
        step(&mut t, 8, ANA, free_it);
    }
    assert_eq!(step(&mut t, 9, ANA, drop()), Verdict::Rules);
    for i in 2..MAX_ROLES as u32 {
        assert_eq!(step(&mut t, 10, ANA, new_role(100 + i, 1)), Verdict::Rules);
    }
    assert_eq!(step(&mut t, 11, ANA, new_role(100, 1)), Verdict::Nothing(Why::ListFull));
}

/// With [`MAX_STANDINGS`] rows a new choice is refused and a removal still happens, though it can't be kept. A row that is
/// only a mark, of somebody who isn't here, makes way; a present player's mark always finds room.
#[test]
fn a_full_list_refuses_a_choice_and_not_a_removal() {
    let mut t = table();
    let other = |i: u32| {
        let mut k = [9; 32];
        k[..4].copy_from_slice(&i.to_be_bytes());
        MemberKey(k)
    };
    let marks = t.standings().len();
    for i in 0..(MAX_STANDINGS - marks) as u32 {
        assert!(step(&mut t, 5, ANA, choose(other(i), Held::GUEST)).has_effect());
    }
    assert_eq!(t.standings().len(), MAX_STANDINGS);
    assert_eq!(step(&mut t, 6, ANA, choose(KIM, Held::GUEST)), Verdict::Nothing(Why::ListFull));
    assert_eq!(step(&mut t, 6, ANA, keep_out(KIM)), Verdict::Nothing(Why::ListFull));
    assert_eq!(step(&mut t, 7, ANA, keep_out(GUS)), Verdict::ClosesNotKept { key: GUS });
    assert!(!t.contains(&GUS));
    // An admin who names a role for somebody lets them in with it all the same, for this stay.
    let named = GovOp::Admit { key: GUS, held: Some(Held::ADMIN), relation: Relation::Stranger };
    assert!(step(&mut t, 8, ANA, named).has_effect());
    assert_eq!((t.is_admin(&GUS), t.standing(&GUS)), (true, Standing { named: true, ..Standing::default() }));
    assert_eq!(t.standings().len(), MAX_STANDINGS + 1, "the mark of one who is here");
    // Gone, both marks make way, the lower key first.
    step(&mut t, 9, GUS, GovOp::Leave);
    step(&mut t, 9, BEA, GovOp::Leave);
    assert!(step(&mut t, 10, ANA, choose(KIM, Held::GUEST)).has_effect());
    assert!(!t.standings().contains_key(&BEA) && t.standings().contains_key(&GUS));
}

/// A table as [`GovTable::from_rows`] reads it back.
fn read(rows: &[(Vec<u8>, Vec<u8>)]) -> Option<GovTable> {
    GovTable::from_rows(rows.iter().map(|(k, v)| (&k[..], &v[..])))
}

/// The same table has the same rows, and nothing else reads as one.
#[test]
fn only_a_sound_table_reads_back() {
    let mut t = table();
    step(&mut t, 3, ANA, new_role(BUILDER, 5));
    step(&mut t, 4, ANA, choose(KIM, Held { role: BUILDER, own: Some(3) }));
    step(&mut t, 5, ANA, choose(GIL, Held { role: BUILDER, own: Some(3) }));
    step(&mut t, 6, ANA, keep_out(LEE));
    let rows = t.rows();
    assert_eq!(rows.len(), 7, "the rules, and a row for each of the six");
    assert_eq!(read(&rows), Some(t.clone()));
    assert!(GovTable::default().rows().is_empty());
    for (i, (_, v)) in rows.iter().enumerate() {
        let with = |v: Vec<u8>| {
            let mut odd = rows.clone();
            odd[i].1 = v;
            read(&odd)
        };
        for n in 0..v.len() {
            assert_eq!(with(v[..n].to_vec()), None, "row {i} cut at {n}");
            // Every other byte says something else or nothing at all.
            for x in [1, 0x81] {
                let mut b = v.clone();
                b[n] ^= x;
                if let Some(other) = with(b.clone()) {
                    assert_eq!(other.rows()[i].1, b, "row {i}, byte {n}");
                    assert_ne!(other, t, "row {i}, byte {n}");
                }
            }
        }
        assert_eq!(with([&v[..], &[0]].concat()), None, "row {i} and one byte more");
    }
    let mut twice = rows.clone();
    twice.insert(1, rows[1].clone());
    assert_eq!(read(&twice), None);
    let mut swapped = rows.clone();
    swapped.swap(1, 2);
    assert_eq!(read(&swapped), None);
    assert_eq!(read(&rows[1..]), None, "without the role some have");
    let odd = |change: fn(&mut GovTable)| {
        let mut odd = t.clone();
        change(&mut odd);
        read(&odd.rows())
    };
    assert_eq!(odd(|t| Arc::make_mut(&mut t.rules).matrix[0] = 9), None, "a cell with no such role");
    assert_eq!(
        odd(|t| Arc::make_mut(&mut t.rules).roles[1].rights |= ROLE_ADMIN),
        None,
        "a second role with an admin's right"
    );
    let nothing = odd(|t| {
        Arc::make_mut(&mut t.standings).insert(MemberKey([9; 32]), Standing::default());
    });
    assert_eq!(nothing, None, "a row that says nothing");
}

/// Rows taken from another table bring what that one says about those players, and leave everybody else's rights as they are
/// here. With the roles too and everybody named who differs, nothing differs any more.
#[test]
fn a_row_taken_from_another_table_is_that_player_s_alone() {
    let base = table();
    let (mut here, mut there) = (base.clone(), base.clone());
    step(&mut here, 5, ANA, choose(GIL, Held::ADMIN));
    step(&mut there, 5, ANA, new_role(BUILDER, 5));
    step(&mut there, 6, ANA, choose(GUS, Held { role: BUILDER, own: None }));
    step(&mut there, 7, ANA, kick(BEA));
    let mut all = here.clone();
    let both = [GUS, BEA].into();
    all.take(&there, &both, false);
    let rights = |t: &GovTable| [ANA, BEA, GUS, GIL].map(|k| t.rights(&k));
    let admin = Some(ADMIN_RIGHTS);
    assert_eq!(rights(&all), [admin, None, Some(5), admin], "the Builder's rights, though the role isn't here");
    assert_eq!(read(&all.rows()), Some(all.clone()));
    all.take(&there, &both, true);
    assert_eq!((role(&all, GUS), rights(&all)), (Some(BUILDER), [admin, None, Some(5), admin]));
    let mut same = here.clone();
    same.take(&there, &[GUS, BEA, GIL].into(), true);
    assert_eq!(same, there);
    // Roles that went, or have other rights: whoever isn't named keeps what they could do.
    all.take(&base, &BTreeSet::new(), true);
    assert_eq!((all.roles().len(), rights(&all)[2]), (2, Some(5)));
    assert_eq!(all.members()[&GUS].held, Held { role: GUEST_ROLE, own: Some(5) });
    let (mut more, before) = (base.clone(), base.clone());
    step(&mut more, 8, ANA, GovOp::Matrix(SetMatrix::Rights { role: GUEST_ROLE, rights: 1 }));
    let mut all = before;
    all.take(&more, &[GUS].into(), true);
    assert_eq!(rights(&all), [admin, admin, Some(1), Some(GUEST_RIGHTS)]);
    assert_eq!(read(&all.rows()), Some(all.clone()));
}
