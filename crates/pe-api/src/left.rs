//! A change whose place the player has left before it settled there (api.md 5.3.2a; regions, step 4). This machine doesn't
//! have the place any more, so it can't see how the change ends. Somebody who is there tells it (`pe_diverge::ended`), and
//! the caller hears it as that member's word: nobody here can check it.
//!
//! What comes over the network is a number for the reason, never words: the sentences are this machine's own.

use pe_seams::StepRecord;
use pe_seams::world_api::{Frame, MemberBrief, ObjectBrief, ObjectId, Outcome, Refusal, RefusalCode, Status};
use pe_world::WorldSnapshot;
use pe_world::edit::Transaction;

/// How it ended, by the word of whoever is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Counted {
        settled: Frame,
    },
    Refused {
        settled: Frame,
        code: RefusalCode,
        object: Option<ObjectId>,
    },
    /// Nobody could say.
    Unknown,
}

/// The refusal codes by their number on the wire. Only ever added to at the end.
const CODES: [RefusalCode; 16] = [
    RefusalCode::Invalid,
    RefusalCode::StaleVersion,
    RefusalCode::NotFound,
    RefusalCode::Ambiguous,
    RefusalCode::InChange,
    RefusalCode::TooMany,
    RefusalCode::NotPermitted,
    RefusalCode::Protected,
    RefusalCode::Held,
    RefusalCode::TooLarge,
    RefusalCode::RateLimited,
    RefusalCode::NotReady,
    RefusalCode::Compile,
    RefusalCode::Dropped,
    RefusalCode::NotHere,
    RefusalCode::OutOfRange,
];

/// A refusal code as a number for another machine.
pub fn number(code: RefusalCode) -> u8 {
    CODES.iter().position(|c| *c == code).unwrap_or(0) as u8
}

/// The code of a number another machine gave; one this build doesn't know is `Invalid`.
pub fn code(number: u8) -> RefusalCode {
    CODES.get(usize::from(number)).copied().unwrap_or(RefusalCode::Invalid)
}

/// How `step`, whose place is settled up to `settled`, ended here, for whoever left that place and asks. `tx`: what it asked for,
/// if this machine still has it.
pub fn end_of(step: &StepRecord, settled: Frame, tx: Option<&Transaction>, snap: &WorldSnapshot) -> End {
    match &step.outcome {
        pe_seams::Outcome::Applied { .. } => End::Counted { settled },
        pe_seams::Outcome::Refused { op, reason } => {
            let refusal = tx.map(|tx| {
                let (tx, op_of) = (tx.clone(), (0..tx.ops.len() as u32).collect());
                let e =
                    crate::edit::WorldEdit { tx, blobs: vec![], op_of, undo: false, replaced: vec![], notes: vec![] };
                crate::outcome::map_refusal(snap, &e, *op, reason)
            });
            let code = refusal.as_ref().map_or(RefusalCode::Invalid, |r| r.code);
            End::Refused { settled, code, object: refusal.and_then(|r| r.object).map(|o| o.id) }
        }
        pe_seams::Outcome::Dropped { .. } => End::Refused { settled, code: RefusalCode::Dropped, object: None },
        pe_seams::Outcome::Unknown { .. } | pe_seams::Outcome::NotHere { .. } => End::Unknown,
    }
}

/// Why, as far as a number can say it.
fn because(code: RefusalCode) -> &'static str {
    match code {
        RefusalCode::StaleVersion => "somebody else changed it first",
        RefusalCode::NotFound => "what it changes was deleted",
        RefusalCode::NotPermitted => "it isn't allowed there",
        RefusalCode::Protected => "it's protected",
        RefusalCode::Held => "someone was holding it",
        RefusalCode::TooLarge => "there was no room for it",
        RefusalCode::OutOfRange => "you were too far away when it took effect",
        _ => "the world didn't accept it",
    }
}

/// Puts into `o`, as this machine knows the change, that its player has left the place, and how it ended if that was told.
pub fn put_in(o: &mut Outcome, told: Option<(End, Option<MemberBrief>)>) {
    use pe_seams::world_api::LeftPlace;
    let Some((end, by)) = told else {
        let message = "You've left that place, so somebody who is there is asked how this change ends.".into();
        o.left = Some(LeftPlace { message, told_by: None });
        return;
    };
    let named = by.as_ref().map(|b| b.name.as_str()).filter(|n| !n.is_empty());
    let who = named.unwrap_or("Somebody").to_string();
    let message = match end {
        End::Counted { settled } => {
            (o.status, o.is_settled, o.settled_frame) = (Status::Settled, true, settled);
            format!("You've left that place. {who}'s game says the change counted.")
        }
        End::Refused { settled, code, object } => {
            let message =
                format!("You've left that place. {who}'s game says that this didn't count: {}.", because(code));
            (o.status, o.is_settled, o.settled_frame) = (Status::Refused, true, settled);
            (o.count, o.created, o.changed) = (0, Default::default(), vec![]);
            o.refusal = Some(Refusal {
                code,
                message: message.clone(),
                op: None,
                object: object.map(|id| ObjectBrief { id, name: String::new() }),
                field: None,
                read: None,
                now: None,
                winner: None,
                next: None,
                details: None,
            });
            message
        }
        End::Unknown => {
            (o.status, o.is_settled) = (Status::Unknown, true);
            "You've left that place, and nobody there can say how it ended.".into()
        }
    };
    o.left = Some(LeftPlace { message, told_by: by });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every code keeps its number, and a number from a newer build isn't an error.
    #[test]
    fn a_code_is_its_number() {
        for (n, c) in CODES.iter().enumerate() {
            assert_eq!((number(*c), code(n as u8)), (n as u8, *c));
        }
        assert_eq!(code(200), RefusalCode::Invalid);
        assert_eq!((number(RefusalCode::StaleVersion), number(RefusalCode::OutOfRange)), (1, 15), "on the wire");
    }
}
