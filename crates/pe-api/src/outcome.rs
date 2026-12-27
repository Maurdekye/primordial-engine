//! A change's dry run on pe-world, and pe-world's outcomes as the API's (api.md 5.3.2, 5.3.3, 9.2 step 3).
//!
//! `dry_run` runs pe-world's one edit path (`WorldSnapshot::dry_run_state`) on the base snapshot, before anything
//! is signed, and reads each created object's id and version from the scratch world it returns: pe-world's own
//! `touch` result, no second copy of its rules. Ids derive from the draft's coordinates, which are a prediction
//! (another entry on the chain may go first), and versions name pe-world's stand-in draft entry, so both are
//! provisional, as the outcome's `dry_run` flag says; a live change's come from its receipt and the next snapshot. A refusal names the API op it came from (a `where` or a `set` of several fields is
//! many pe-world ops).
//!
//! A stale refusal carries the winning change's id in `details.winner_change`; `Api` fills the refusal's `winner`
//! (frame, member, producer, label, value) from the change log once this machine has stepped it.
//!
//! Not yet: `Note::Orphaned` in the outcome (it needs `Outcome.orphaned` in pe-seams), and the dry run's field diff.

use pe_core::Frame as CoreFrame;
use pe_seams::world_api::{
    IdVersion, MemberId, ObjectBrief, ObjectId, Outcome, Refusal, RefusalCode, ScriptVersion, Status, TxId,
};
use pe_seams::{GuestLimit, Note, Reason};
use pe_world::edit::{MAX_OPS, MAX_ROW_BYTES, OWN_CHECK, Op, Precondition, Target};
use pe_world::{Draft, WorldSnapshot};
use serde_json::json;

use crate::edit::WorldEdit;
use crate::resolve::Resolved;
use crate::world::version_text;

/// `n` with a comma between thousands.
fn grouped(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (k, d) in digits.chars().enumerate() {
        if k > 0 && (digits.len() - k).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

fn refusal(code: RefusalCode, op: Option<u32>, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
        op,
        object: None,
        field: None,
        read: None,
        now: None,
        winner: None,
        next: None,
        details: None,
    }
}

pub(crate) fn brief(snap: &WorldSnapshot, id: pe_core::ObjectId) -> Option<ObjectBrief> {
    snap.info(id).map(|i| ObjectBrief { id: id.into(), name: i.name.unwrap_or_default() })
}

/// The refusal of a new script in a domain that has no room for one more (logic.md 4.4), before its build or after.
pub(crate) fn too_many_scripts(op: Option<u32>, limit: u32) -> Refusal {
    let mut f = refusal(
        RefusalCode::TooLarge,
        op,
        format!("This domain already has {limit} scripts, the most it can have. This script wasn't added."),
    );
    f.details = Some(json!({ "limit": limit }));
    f.next = Some("A new version of a script the domain already has always fits: add this one's systems there.".into());
    f
}

/// The refusal of what goes past a guest's limit, or that of all guests in one place (world-model.md 7.8a).
fn guest_limit(op: Option<u32>, which: GuestLimit, limit: u32) -> Refusal {
    let (message, next) = match which {
        GuestLimit::Things => (
            format!("You would have more than {limit} things in this domain, the most a guest may have."),
            "Delete some of yours first.",
        ),
        GuestLimit::Parts => (
            format!("Your things here would have more than {limit} parts together, the most a guest's may have."),
            "Delete some of yours first.",
        ),
        GuestLimit::Scripts => (
            format!("You have {limit} scripts in this domain, the most a guest may have."),
            "Remove one of yours first, on the Scripts page or with `remove_script`.",
        ),
        GuestLimit::AllThings | GuestLimit::AllParts => (
            "Guests can't bring more here now.".to_string(),
            "An admin can make room, or you go somewhere else in the domain.",
        ),
    };
    let mut f = refusal(RefusalCode::TooLarge, op, message);
    f.details = Some(json!({ "limit": limit }));
    f.next = Some(next.into());
    f
}

/// The refusal of a script in a domain opened without its scripts (world-model.md 7.9b), to an `admin` or someone else, or
/// to a caller of whom that isn't known.
pub(crate) fn scripts_held(op: Option<u32>, admin: Option<bool>) -> Refusal {
    let off = "Scripts are switched off in this domain for now.";
    let (message, next) = match admin {
        Some(true) => ("Scripts are switched off in this visit.", "Start them first, then add yours."),
        Some(false) => (off, "An admin can start them."),
        None => (off, "Once an admin has started them, send it again."),
    };
    let mut f = refusal(RefusalCode::NotPermitted, op, message);
    f.next = Some(next.into());
    f
}

/// The first op of `tx`, by its place, that takes along what is below an object of which more may be elsewhere, and that object:
/// one that moves, copies or switches it before any other, since painting such a thing goes through.
fn asks_for_more(snap: &WorldSnapshot, tx: &pe_world::edit::Transaction) -> Option<(usize, pe_core::ObjectId)> {
    use pe_world::components::ids;
    let takes =
        [pe_sim::ComponentId::TRANSFORM, ids::ACTIVE, ids::FOLDER, ids::RIGID_BODY, ids::COLLIDER, ids::SIM_SIZE];
    // Whose op it is, and whether it surely asks for all below.
    let of = |op: &Op| match op {
        Op::Reparent { id: Target::Existing(id), .. } | Op::Copy { source: Target::Existing(id), .. } => {
            Some((*id, true))
        }
        Op::SetRow { id: Target::Existing(id), row } => Some((*id, takes.contains(&row.component))),
        Op::SetField { id: Target::Existing(id), component, .. }
        | Op::RemoveRow { id: Target::Existing(id), component, .. } => Some((*id, takes.contains(component))),
        _ => None,
    };
    let part = |&(_, (id, _)): &(usize, (pe_core::ObjectId, bool))| snap.exists(id) && !snap.goes_along(id);
    let mut first = None;
    for (k, (id, surely)) in tx.ops.iter().enumerate().filter_map(|(k, op)| Some((k, of(op)?))).filter(part) {
        if surely {
            return Some((k, id));
        }
        first.get_or_insert((k, id));
    }
    first
}

/// pe-world's refusal of `e` as the API's, naming the API op.
pub fn map_refusal(snap: &WorldSnapshot, e: &WorldEdit, op: Option<u32>, reason: &Reason) -> Refusal {
    let api_op = op.and_then(|o| e.op_of.get(o as usize).copied());
    let mut f = match reason {
        Reason::Malformed => {
            let rows: usize =
                e.tx.ops
                    .iter()
                    .map(|o| match o {
                        Op::Create { rows, .. } | Op::Bring { rows, .. } => rows.iter().map(|r| r.bytes.len()).sum(),
                        Op::SetRow { row, .. } => row.bytes.len(),
                        Op::SetField { value, .. } => value.len(),
                        _ => 0,
                    })
                    .sum();
            if e.tx.ops.len() > MAX_OPS || rows > MAX_ROW_BYTES {
                let mut f = refusal(
                    RefusalCode::TooLarge,
                    None,
                    format!(
                        "The change is past the world's limits: at most {MAX_OPS} edits and {MAX_ROW_BYTES} bytes of values."
                    ),
                );
                f.details = Some(
                    json!({ "ops": e.tx.ops.len(), "ops_limit": MAX_OPS, "bytes": rows, "bytes_limit": MAX_ROW_BYTES }),
                );
                f
            } else {
                refusal(RefusalCode::Invalid, api_op, "The world could not read this change.")
            }
        }
        Reason::NoPermission => refusal(RefusalCode::NotPermitted, api_op, "You may not edit this world."),
        Reason::Protected { owner } => {
            let mut f = refusal(RefusalCode::Protected, api_op, "This is protected by its owner.");
            f.details = Some(json!({ "owner": MemberId::from(*owner).to_string() }));
            f
        }
        // world-model.md 7.8a: who may not change what others made.
        Reason::NotYours { object, maker } => {
            let why = if maker.is_logic() {
                "This came with the domain, and only its admins can change that."
            } else {
                "Someone else made this, and guests can only change what they made themselves."
            };
            let mut f = refusal(RefusalCode::NotPermitted, api_op, why);
            f.object = brief(snap, *object);
            f
        }
        // pe-world's own checks (no precondition of the caller's): which one depends on the op it refused. A copy's
        // subtree changed; a script's commit met a newer or pending version; anything else names a script component
        // (its tag, as an attach does) that the script's active version here doesn't list yet, as when its commit
        // hasn't activated in the order this machine follows (light_blink's bind, 2026-12-10).
        Reason::Stale { precondition, .. } if *precondition == OWN_CHECK => {
            let refused = op.and_then(|o| e.tx.ops.get(o as usize));
            // The script components the op names (a tag, as an attach does; a create's rows; a field's component or
            // mode), and whether a commit still pending here registers one: then the script isn't active yet;
            // otherwise a newer version replaced the one read (@gnosarium-ux's M1: never send an agent to wait for an
            // activation that won't come). Every op `World::superseded` guards is here (@neon-reviewer).
            let components: Vec<pe_sim::ComponentId> = match refused {
                Some(Op::SetRow { row, .. }) => vec![row.component],
                Some(Op::Create { rows, .. } | Op::Bring { rows, .. }) => rows.iter().map(|r| r.component).collect(),
                Some(
                    Op::SetField { component, .. }
                    | Op::SetLink { component, .. }
                    | Op::SetAsset { component, .. }
                    | Op::SetFieldIn { component, .. }
                    | Op::RemoveRow { component, .. }
                    | Op::SetFieldMode { component, .. },
                ) => vec![*component],
                _ => Vec::new(),
            };
            let pending = (snap.pending().values())
                .any(|p| p.void.is_none() && p.components.iter().any(|c| components.contains(c)));
            let message = match refused {
                Some(Op::Copy { .. }) => "The subtree you copied has changed since you read it; read it again.",
                Some(Op::RemoveScript { script, .. }) if !snap.has_script(script) => {
                    "This script was already removed from the domain."
                }
                Some(Op::CommitShader { .. }) => "This shader has a newer version since you read it; read it again.",
                Some(Op::CommitScript { .. } | Op::RemoveScript { .. }) => {
                    "This script has a newer or pending version since you read it; read it again."
                }
                _ if pending => {
                    "This script isn't active here yet: its commit is still pending. Wait for its activation, then \
                     try again."
                }
                _ if !components.is_empty() => {
                    "A newer version of this script replaced the one you read; read it again."
                }
                _ => {
                    "This script isn't active here: its commit is still pending (wait for its activation, then try \
                     again), or a newer version replaced it (read it again)."
                }
            };
            refusal(RefusalCode::StaleVersion, api_op, message)
        }
        Reason::Stale { precondition, current, winner } => {
            let mut f = refusal(RefusalCode::StaleVersion, api_op, "Someone changed this since you read it.");
            match e.tx.preconditions.get(*precondition as usize) {
                Some(Precondition::ObjectVersion { id, is }) => {
                    f.object = brief(snap, *id);
                    f.read = Some(version_text(is));
                }
                // A delete's children (api.md 4.2). No single change is the winner.
                Some(Precondition::Children { id, .. }) => {
                    f.message = "Someone put something under this object, or took something out, since you read it. \
                                 Deleting it would take along what is under it now."
                        .into();
                    f.object = brief(snap, *id);
                    f.next = Some("Read what is under it, then delete it again.".into());
                    return f;
                }
                // A plain `add`'s guard (api.md 5.3): the row it would write was added or changed since it was read.
                Some(Precondition::Version { id, component, is, .. }) => {
                    let name =
                        snap.component_desc(*component).map_or_else(|| "that".to_string(), |d| d.name().to_string());
                    f.message = if *is == pe_world::GENESIS {
                        format!("Someone added a {name:?} component to this object since you read it.")
                    } else {
                        format!("Someone changed this object's {name:?} component since you read it.")
                    };
                    f.object = brief(snap, *id);
                    f.field = Some(name);
                    f.read = Some(version_text(is));
                }
                _ => {}
            }
            f.now = Some(version_text(current));
            f.details = Some(json!({ "winner_change": TxId::from(*winner).to_string() }));
            f
        }
        Reason::NewIndexOverlap => refusal(
            RefusalCode::StaleVersion,
            api_op,
            "Something you copied has changed since you read it; read it again.",
        ),
        Reason::Deleted { object, by } => {
            let mut f = refusal(RefusalCode::NotFound, api_op, "That object has been deleted.");
            f.object = Some(ObjectBrief { id: (*object).into(), name: String::new() });
            f.details = Some(json!({ "deleted_by": TxId::from(*by).to_string() }));
            f
        }
        Reason::Unknown(o) => {
            // Only a machine that has the whole world can say that there is none.
            let mut f = if snap.here().is_all() || !pe_world::here::SOME_LACK_PARTS {
                refusal(RefusalCode::NotFound, api_op, "No such object.")
            } else {
                let (message, next) = crate::reach::says::ELSEWHERE;
                Refusal { next: Some(next.into()), ..refusal(RefusalCode::NotHere, api_op, message) }
            };
            f.object = Some(ObjectBrief { id: (*o).into(), name: String::new() });
            f
        }
        Reason::Exists(_) => refusal(RefusalCode::Invalid, api_op, "An object with that id already exists."),
        Reason::Invalid { .. } => refusal(RefusalCode::Invalid, api_op, "A value the world doesn't accept."),
        Reason::OutOfRange => refusal(RefusalCode::Invalid, api_op, "A position past the world's range."),
        Reason::TooFar { object } => {
            let (message, next) = crate::reach::says::TOO_FAR;
            Refusal {
                next: Some(next.into()),
                object: brief(snap, *object),
                ..refusal(RefusalCode::OutOfRange, api_op, message)
            }
        }
        Reason::TooWide { object, limit } => Refusal {
            next: Some("Make it smaller, or build it of several things that don't belong together.".into()),
            object: brief(snap, *object),
            details: Some(json!({ "limit": limit })),
            ..refusal(
                RefusalCode::TooLarge,
                api_op,
                format!(
                    "It would reach farther than {limit} m from its middle, the most this domain takes. Nothing was changed."
                ),
            )
        },
        // What the API doesn't refuse before it is sent: the first light, mesh or script on a group, a floor made to move.
        Reason::MoreBelow => {
            let (message, next) = crate::reach::says::MORE_BELOW;
            // The world doesn't say what of the change it is about: those who refuse it agree only that something is. By what
            // is here it's worked out for the words.
            let (at, object) = asks_for_more(snap, &e.tx).unzip();
            let api_op = at.and_then(|k| e.op_of.get(k).copied()).or(api_op);
            Refusal {
                next: Some(next.into()),
                object: object.and_then(|x| brief(snap, x)),
                ..refusal(RefusalCode::NotHere, api_op, message)
            }
        }
        Reason::Cycle => refusal(RefusalCode::Invalid, api_op, "That would put an object inside itself."),
        Reason::TooDeep { object, limit } => {
            let mut f =
                refusal(RefusalCode::Invalid, api_op, format!("That would nest objects more than {limit} deep."));
            f.object = brief(snap, *object);
            f.details = Some(json!({ "limit": limit }));
            f
        }
        // pe-world's cap on an entry's inline bytes (world-model.md 3.4): pe-api's own 8 KiB check comes first, so
        // only an undo grown past it through a race reaches this (ruling).
        Reason::TooLarge { limit } if *limit as usize == pe_world::inline::MAX_INLINE_BYTES => {
            let mut f = undo_in_parts();
            f.details = Some(json!({ "limit": limit }));
            f
        }
        // pe-world's cap on an entry's carried bytes, and on one carried blob (both 960 KiB; world-model.md 3.4):
        // pe-api's 768 KiB check comes first, so a forward change reaches this only with a blob pe-api didn't count.
        Reason::TooLarge { limit }
            if *limit as usize == pe_world::inline::MAX_CARRIED_BYTES
                || *limit as usize == pe_world::inline::MAX_CARRIED_BLOB =>
        {
            let mut f = if e.undo {
                carried_undo_in_parts()
            } else {
                refusal(
                    RefusalCode::TooLarge,
                    None,
                    format!("The change carries more than {limit} bytes of meshes or hulls; split this change."),
                )
            };
            f.details = Some(json!({ "limit": limit }));
            f
        }
        Reason::TooLarge { limit } => {
            let mut f = refusal(RefusalCode::TooLarge, None, format!("The change creates more than {limit} objects."));
            f.details = Some(json!({ "limit": limit }));
            f
        }
        // pe-world's shape limit (world-model.md 7.1): the slowest machine's measured bound, for the whole world.
        Reason::TooManyShapes { limit, count } => {
            let mut f = refusal(
                RefusalCode::TooLarge,
                None,
                format!(
                    "The world can hold at most {limit} shapes (things that collide), and this change would leave {count}. Nothing was changed."
                ),
            );
            f.details = Some(json!({ "limit": limit, "count": count }));
            let over = count.saturating_sub(*limit);
            let shapes = if over == 1 { "shape" } else { "shapes" };
            f.next = Some(format!("Delete at least {over} {shapes} first, or add that many fewer."));
            f
        }
        // The same limit where it goes by cell. Where a cell's border runs can't be seen, so "close together" and "farther away".
        Reason::TooManyShapesHere { limit, had, adds } => {
            let mut f = refusal(
                RefusalCode::TooLarge,
                None,
                format!(
                    "This place already has {} of the {} shapes (things that collide) allowed close together, and this change would add {}. Nothing was changed.",
                    grouped(*had),
                    grouped(*limit),
                    grouped(*adds)
                ),
            );
            f.details = Some(json!({ "limit": limit, "had": had, "adds": adds }));
            let over = had.saturating_add(*adds).saturating_sub(*limit);
            f.next = Some(format!("Delete at least {} here, or build farther away.", grouped(over)));
            f
        }
        // logic.md 4.4: the most scripts a world has.
        Reason::TooManyScripts { limit } => too_many_scripts(api_op, *limit),
        Reason::GuestLimit { which, limit } => guest_limit(api_op, *which, *limit),
        Reason::ScriptsHeld => scripts_held(api_op, None),
        Reason::Held { by } => {
            let mut f = refusal(RefusalCode::Held, api_op, "Someone is holding it.");
            f.details = Some(json!({ "by": MemberId::from(*by).to_string() }));
            f
        }
        Reason::OutOfReach | Reason::NotYourHand => refusal(RefusalCode::NotPermitted, api_op, "Not yours to move."),
        Reason::Supports => refusal(RefusalCode::NotPermitted, api_op, "You're standing on it."),
        // world-model.md 8.1, "Agent powers": the most objects one member may hold at once.
        Reason::TooManyClaims { limit } => {
            let mut f = refusal(
                RefusalCode::NotPermitted,
                api_op,
                format!("You already hold as many objects as you may at once ({limit}); let one go first."),
            );
            f.details = Some(json!({ "limit": limit }));
            f
        }
        // world-model.md 8.1, "Speed-change caps on pushes": `limit` in mm/s.
        Reason::TooFast { limit } => {
            let mut f = refusal(
                RefusalCode::Invalid,
                api_op,
                format!(
                    "That push is faster than the world allows ({:.2} m/s); push more gently.",
                    *limit as f64 / 1000.0
                ),
            );
            f.details = Some(json!({ "limit_mm_per_s": limit }));
            f
        }
        // world-model.md 7.9: a script commit whose re-key would lose data on objects its committer may not edit.
        Reason::RekeyBlocked { objects, more } => {
            let removes = matches!(op.and_then(|o| e.tx.ops.get(o as usize)), Some(Op::RemoveScript { .. }));
            let message = if removes {
                concat!(
                    "Removing this script would erase data on objects that someone else protects. Only an admin may ",
                    "do that. Nothing was changed."
                )
            } else {
                concat!(
                    "This script change would lose data on objects you may not edit (held by someone else, or ",
                    "protected by their owner). Nothing was changed."
                )
            };
            let mut f = refusal(RefusalCode::Protected, api_op, message);
            let ids: Vec<String> = objects.iter().map(|o| ObjectId::from(*o).to_string()).collect();
            f.details = Some(json!({ "objects": ids, "more": more }));
            f.next = Some(if removes {
                "Ask an admin to remove it, or the owners to take their protection off.".into()
            } else {
                "Wait until they are let go, or ask their owner, then commit again.".into()
            });
            f
        }
        // world-model.md 8.1: the author's own cooldown on the object; retryable from `until`.
        Reason::Cooldown { until } => {
            let mut f = refusal(RefusalCode::NotReady, api_op, "You let go of it a moment ago; wait a little.");
            f.details = Some(json!({ "until_frame": until.0 }));
            f.next = Some(format!("Try again from frame {}.", until.0));
            f
        }
        // `Reason` is `#[non_exhaustive]` in pe-seams, so this crate must keep a wildcard; a new reason lands here
        // as `invalid` with its name in the message until it gets its own arm.
        _ => refusal(RefusalCode::Invalid, api_op, format!("The world refused this change ({reason:?}).")),
    };
    if f.object.is_none()
        && let Some(o) = op
        && let Some(id) = e.tx.ops.get(o as usize).and_then(op_object)
    {
        f.object = brief(snap, id);
    }
    f
}

/// The existing object a pe-world op acts on, if it names one.
fn op_object(op: &Op) -> Option<pe_core::ObjectId> {
    use pe_world::edit::Target;
    let t = match op {
        Op::Delete { id }
        | Op::SetRow { id, .. }
        | Op::SetField { id, .. }
        | Op::SetLink { id, .. }
        | Op::SetAsset { id, .. }
        | Op::RemoveRow { id, .. }
        | Op::SetFieldIn { id, .. }
        | Op::SetFieldMode { id, .. } => id,
        Op::RestoreFeed { id, .. } => return Some(*id),
        Op::Reparent { id, .. } => id,
        Op::Copy { source, .. } => source,
        Op::Create { parent, .. } => parent,
        Op::Undelete { id } | Op::Bring { id, .. } => return Some(*id),
        // A script's ops name no object (world-model.md 7.9).
        Op::Register { .. }
        | Op::CommitScript { .. }
        | Op::CommitShader { .. }
        | Op::AttestBuild { .. }
        | Op::BuildFailed { .. }
        | Op::RemoveScript { .. }
        | Op::SetCycleBreak { .. } => return None,
    };
    if let Target::Existing(id) = t { Some(*id) } else { None }
}

/// The change's dry run on `snap`: pe-world's edit path on a scratch copy, as from `draft`, changing nothing.
/// The key `Outcome.scripts` gives a committed script: its `$name` if this change creates it, else its id.
pub fn script_key(r: &Resolved, script: &pe_world::edit::AssetTarget) -> String {
    match script {
        pe_world::edit::AssetTarget::New(k) => {
            r.script_refs.iter().find(|(_, v)| *v == k).map(|(n, _)| n.clone()).unwrap_or_default()
        }
        pe_world::edit::AssetTarget::Existing(a) => crate::resolve::asset_text(a),
    }
}

/// The bytes of names a transaction carries: its inline-class blobs (1-256 B). A longer one in `inline` is a carried
/// simulation blob (world-model.md 3.4), counted by [`carried_bytes`] instead.
fn inline_bytes(tx: &pe_world::edit::Transaction) -> usize {
    tx.inline.iter().map(Vec::len).filter(|&n| n <= pe_world::inline::MAX_INLINE_BLOB).sum()
}

/// The carried bytes a transaction carries: simulation blobs over 256 B (meshes, hulls; world-model.md 3.4).
fn carried_bytes(tx: &pe_world::edit::Transaction) -> usize {
    tx.inline.iter().map(Vec::len).filter(|&n| n > pe_world::inline::MAX_INLINE_BLOB).sum()
}

fn carried_undo_in_parts() -> Refusal {
    let mut f = refusal(
        RefusalCode::TooLarge,
        None,
        format!(
            "Undoing this would carry more than {} bytes of meshes or hulls; undo this in parts.",
            pe_world::inline::MAX_CARRIED_BYTES
        ),
    );
    f.next =
        Some("Revert the later, smaller changes that touched these objects first, or edit them back by hand.".into());
    f
}

/// The carried-byte limit (pe-api's 768 KiB, under pe-world's 960 KiB; @coordinator-opus): `what` is
/// "change" or "undo", `key` the details' name for the count.
fn carried_over(n: usize, undo_of: bool) -> Option<Refusal> {
    (n > crate::edit::CARRIED_MAX).then(|| {
        let what = if undo_of { "Undoing this change would carry" } else { "The change carries" };
        let mut f = refusal(
            RefusalCode::TooLarge,
            None,
            format!("{what} {n} bytes of meshes or hulls, more than {}; split this change.", crate::edit::CARRIED_MAX),
        );
        let key = if undo_of { "undo_bytes" } else { "bytes" };
        f.details = Some(json!({ "limit": crate::edit::CARRIED_MAX, key: n }));
        f
    })
}

fn undo_in_parts() -> Refusal {
    let mut f = refusal(
        RefusalCode::TooLarge,
        None,
        "Undoing this would bring back too many names and small files at once; undo this in parts.",
    );
    f.next =
        Some("Revert the later, smaller changes that touched these objects first, or edit them back by hand.".into());
    f
}

/// The inline-byte limits (api.md 5.3; rulings), checked before pe-world's dry run: a
/// change carries at most [`INLINE_MAX`](crate::edit::INLINE_MAX) bytes of names; a revert, up to pe-world's cap.
fn inline_refusal(e: &WorldEdit) -> Option<Refusal> {
    let n = inline_bytes(&e.tx);
    let carried = carried_bytes(&e.tx);
    if e.undo {
        return (n > pe_world::inline::MAX_INLINE_BYTES)
            .then(undo_in_parts)
            .or_else(|| (carried > pe_world::inline::MAX_CARRIED_BYTES).then(carried_undo_in_parts));
    }
    if let Some(f) = carried_over(carried, false) {
        return Some(f);
    }
    (n > crate::edit::INLINE_MAX).then(|| {
        let mut f = refusal(
            RefusalCode::TooLarge,
            None,
            "This change holds too many names and small files; split this change into smaller ones.",
        );
        f.details = Some(json!({ "limit": crate::edit::INLINE_MAX, "bytes": n }));
        f
    })
}

/// Whether undoing an applied change would carry more names than one change may (ruling, point 2):
/// its recorded inverse, predicted by the dry run.
fn undo_refusal(e: &WorldEdit, inverse: Option<&[u8]>) -> Option<Refusal> {
    if e.undo {
        return None;
    }
    let inverse = inverse.and_then(pe_world::edit::Transaction::decode);
    let n = inverse.as_ref().map_or(0, inline_bytes);
    if let Some(f) = carried_over(inverse.as_ref().map_or(0, carried_bytes), true) {
        return Some(f);
    }
    (n > crate::edit::INLINE_MAX).then(|| {
        let mut f = refusal(
            RefusalCode::TooLarge,
            None,
            "Undoing this change would bring back too many names and small files at once; split this change into smaller ones.",
        );
        f.details = Some(json!({ "limit": crate::edit::INLINE_MAX, "undo_bytes": n }));
        f
    })
}

pub fn dry_run(snap: &WorldSnapshot, r: &Resolved, e: &WorldEdit, draft: &Draft) -> Outcome {
    let base = Outcome {
        diagnostics: Vec::new(),
        notes: Vec::new(),
        dry_run: true,
        status: Status::Accepted,
        repaired_at: None,
        is_settled: false,
        change: None,
        frame: None,
        settled_frame: snap.final_frame().0,
        created: Default::default(),
        changed: vec![],
        count: r.count,
        refusal: None,
        diff: None,
        resent_as: None,
        held: None,
        removal: None,
        activation: None,
        scripts: Default::default(),
        partial: None,
        corrected: false,
        left: None,
    };
    // A commit's `activate_at` is the frame it applies at (api.md 7); live, step 2 sets it.
    let tx = if e.tx.ops.iter().any(|o| matches!(o, pe_world::edit::Op::CommitScript { .. })) {
        let mut tx = e.tx.clone();
        tx.set_activation(CoreFrame(snap.frame().0));
        std::borrow::Cow::Owned(tx)
    } else {
        std::borrow::Cow::Borrowed(&e.tx)
    };
    if let Some(f) = inline_refusal(e) {
        return Outcome { status: Status::Refused, refusal: Some(f), count: 0, ..base };
    }
    let (outcome, after) = snap.dry_run_state(CoreFrame(snap.frame().0), draft, &tx);
    match outcome {
        pe_seams::Outcome::Applied { notes, inverse, .. } => {
            if let Some(f) = undo_refusal(e, inverse.as_deref()) {
                return Outcome { status: Status::Refused, refusal: Some(f), count: 0, ..base };
            }
            let mut created = std::collections::BTreeMap::new();
            for (name, k) in &r.refs {
                let id = pe_core::ObjectId::created(draft.line, draft.author, draft.chain, draft.seq, *k);
                // A script's $ref is not an object; only objects the world now has are reported.
                if let Some(info) = after.info(id) {
                    created.insert(
                        name.clone(),
                        IdVersion { id: ObjectId::from(id), version: version_text(&info.version) },
                    );
                }
            }
            let _orphans: Vec<_> = notes.iter().filter(|n| matches!(n, Note::Orphaned { .. })).collect();
            // The script it commits, its id derived from the draft's coordinates as a new object's (api.md 7).
            let mut scripts = std::collections::BTreeMap::new();
            for op in &e.tx.ops {
                if let Some((script, ..)) = op.commits() {
                    let a = match script {
                        pe_world::edit::AssetTarget::Existing(a) => a,
                        pe_world::edit::AssetTarget::New(k) => {
                            pe_world::script::asset_created(draft.line, draft.author, draft.chain, draft.seq, k)
                        }
                    };
                    // Pending, or a local version or a shader's, which is current at once (logic.md 7.5).
                    let pending = after.pending().get(&a).map(|p| p.version);
                    let current = || after.modules().get(&a).filter(|m| m.local).map(|m| m.version);
                    let shader = || after.idle_scripts().get(&a).map(|i| i.version);
                    if let Some(v) = pending.or_else(current).or_else(shader) {
                        scripts.insert(
                            script_key(r, &script),
                            ScriptVersion { id: crate::resolve::asset_text(&a), version: version_text(&v) },
                        );
                    }
                }
            }
            let ours = after.just_committed().iter().skip(snap.just_committed().len());
            let lost = ours.filter_map(|(_, _, r)| r.as_ref()).flat_map(|r| lost_notes(&r.losses));
            // A replacing `add`'s old -> new values (api.md 5.3); other edits' field diffs aren't reported yet.
            let diff = (!e.replaced.is_empty()).then(|| pe_seams::world_api::Diff {
                created: vec![],
                deleted: vec![],
                set: e.replaced.clone(),
            });
            Outcome { created, scripts, diff, notes: lost.collect(), ..base }
        }
        pe_seams::Outcome::Refused { op, reason } => {
            let f = map_refusal(snap, e, op, &reason);
            Outcome { status: Status::Refused, refusal: Some(f), count: 0, ..base }
        }
        // pe-world's dry run never returns these two: they are the replica's, in its change records (S5).
        pe_seams::Outcome::Unknown { repaired_at } => {
            Outcome { status: Status::Unknown, repaired_at: Some(repaired_at.frame.0), count: 0, ..base }
        }
        pe_seams::Outcome::Dropped { .. } => Outcome { status: Status::Dropped, count: 0, ..base },
        pe_seams::Outcome::NotHere { .. } => Outcome { status: Status::Unknown, count: 0, ..base },
    }
}

/// What a new version that is current at once takes from objects, in sentences: values somebody had set.
fn lost_notes(losses: &[pe_world::Loss]) -> Vec<String> {
    let said = |l: &pe_world::Loss| match (&l.field, l.zeroed) {
        (Some(f), true) => format!(
            "`{}.{f}` has another type in this version, so what objects had set there is lost and starts anew.",
            l.component
        ),
        (Some(f), false) => format!(
            "This version has no `{f}`, so what objects had set in `{}.{f}` is lost. A value stays only under the same name.",
            l.component
        ),
        (None, _) => format!("This version has no `{}`, so what objects had set in it is lost.", l.component),
    };
    losses.iter().map(said).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::to_world;
    use crate::resolve::resolve_tx;
    use crate::world::WorldView;
    use pe_core::{ChainId, EntryRef, Frame, Hash, LineId, MemberKey, Offset, Pos};
    use pe_seams::world_api::{Json, Transaction as ApiTx, Version};
    use pe_sim::Transform;
    use pe_world::components::{Name, Protection};
    use pe_world::edit::Actor;
    use pe_world::{BlobStore, World, perm};
    use std::sync::Arc;

    const ALICE: MemberKey = MemberKey([1; 32]);
    const BOB: MemberKey = MemberKey([2; 32]);

    fn id(n: u128) -> pe_core::ObjectId {
        pe_core::ObjectId::from_u128(n)
    }
    fn ver(b: u8, op: u32) -> pe_seams::Version {
        pe_seams::Version { entry: EntryRef(Hash([b; 32])), op }
    }

    /// A Table (root, protected by Alice) with a Lamp under it, a Floor root, and a "box" template; Alice and Bob may
    /// edit.
    fn world() -> (Arc<WorldSnapshot>, WorldView) {
        world_with(|_| {})
    }

    /// [`world`], with `more` done to it before its snapshot.
    fn world_with(more: impl FnOnce(&mut World)) -> (Arc<WorldSnapshot>, WorldView) {
        let mut w = World::new(1, BlobStore::default());
        w.set_member(ALICE, perm::EDITOR);
        w.set_member(BOB, perm::EDITOR);
        for (n, name, parent) in [
            (10u128, "Table", None),
            (20, "Lamp", Some(10)),
            (30, "Floor", None),
            (40, "Templates", None),
            (50, "box", Some(40)),
        ] {
            let text = w.blobs().put(name.as_bytes());
            w.create(id(n), parent.map(id), ALICE, ver(n as u8, 0)).unwrap();
            let t = match parent {
                None => Transform::at(Pos::ORIGIN.checked_add(Offset([n as f64, 0.0, 0.0])).unwrap()),
                Some(_) => Transform::local([0.0, 1.0, 0.0]),
            };
            w.insert(id(n), t).unwrap();
            w.insert(id(n), Name { text }).unwrap();
        }
        w.insert(id(10), Protection { owner: ALICE }).unwrap();
        more(&mut w);
        w.set_frame(Frame(5));
        let s = w.snapshot(Frame(5));
        (s.clone(), WorldView::new(s, None))
    }

    fn draft(author: MemberKey) -> Draft {
        Draft { author, line: LineId(Hash([7; 32])), chain: ChainId(Hash([8; 32])), seq: 3 }
    }

    fn run(author: MemberKey, ops: Json, seen: &dyn Fn(ObjectId) -> Option<Version>) -> Outcome {
        let (s, v) = world();
        let tx: ApiTx = serde_json::from_value(json!({ "label": "t", "ops": ops })).unwrap();
        let r = resolve_tx(&v, &tx, seen).map_err(|e| e.message).unwrap();
        let e = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap();
        dry_run(&s, &r, &e, &draft(author))
    }

    /// One change makes two objects that link to each other and to an old one: the world takes it whole.
    #[test]
    fn a_change_links_the_objects_it_makes() {
        let (s, v) = world_with(pe_world::test_util::register_links);
        let lamp = ObjectId::from(id(20)).to_string();
        let ops = json!([
            {"op": "create", "as": "$a", "parent": "/Floor", "name": "A", "components": {"Links": {"to": "$b"}}},
            {"op": "create", "as": "$b", "parent": "/Floor", "name": "B", "components": {"Links": {"two": ["$a", lamp]}}},
        ]);
        let tx: ApiTx = serde_json::from_value(json!({ "label": "t", "ops": ops })).unwrap();
        let r = resolve_tx(&v, &tx, &|_| None).map_err(|e| e.message).unwrap();
        let e = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap();
        let o = dry_run(&s, &r, &e, &draft(BOB));
        assert_eq!(o.status, Status::Accepted, "{o:?}");
        assert_eq!(o.created.keys().collect::<Vec<_>>(), ["$a", "$b"]);
        let (_, after) = s.dry_run_state(CoreFrame(s.frame().0), &draft(BOB), &e.tx);
        let view = WorldView::new(after, None);
        let parent = pe_seams::world_api::ObjRef("parent".into());
        use crate::ports::Snapshot as _;
        let links = |k: &str| view.fields(o.created[k].id, "Links", &parent).expect("its links");
        assert_eq!(links("$a")["to"], json!(o.created["$b"].id.to_string()));
        assert_eq!(links("$b")["two"], json!([o.created["$a"].id.to_string(), lamp]));
    }

    /// G8 (world edits' acceptance): every pe-world refusal reason has its own arm, with its own code and a message
    /// that reads as one sentence; none reaches the wildcard `Reason`'s `#[non_exhaustive]` forces on this crate. A
    /// reason pe-seams adds later can't fail this (the enum is non-exhaustive): give it an arm and a line here.
    #[test]
    fn every_world_refusal_reason_has_its_own_mapping() {
        use RefusalCode as C;
        let (snap, _) = world();
        let tx = pe_world::edit::Transaction {
            inline: vec![],
            actor: pe_world::edit::Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![],
            blobs: vec![],
        };
        let e = WorldEdit { tx, blobs: vec![], op_of: vec![], undo: false, replaced: vec![], notes: vec![] };
        let entry = EntryRef(Hash([9; 32]));
        let all = [
            (Reason::Malformed, C::Invalid),
            (Reason::NoPermission, C::NotPermitted),
            (Reason::Protected { owner: ALICE }, C::Protected),
            (Reason::Stale { precondition: 0, current: ver(3, 0), winner: entry }, C::StaleVersion),
            (Reason::Deleted { object: id(20), by: entry }, C::NotFound),
            (Reason::Unknown(id(99)), C::NotFound),
            (Reason::Exists(id(20)), C::Invalid),
            (Reason::Invalid { field: None }, C::Invalid),
            (Reason::OutOfRange, C::Invalid),
            (Reason::TooFar { object: id(20) }, C::OutOfRange),
            (Reason::TooWide { object: id(20), limit: 512 }, C::TooLarge),
            (Reason::MoreBelow, C::NotHere),
            (Reason::Cycle, C::Invalid),
            (Reason::TooDeep { object: id(20), limit: 64 }, C::Invalid),
            (Reason::TooLarge { limit: 1000 }, C::TooLarge),
            (Reason::TooManyShapes { limit: 520, count: 521 }, C::TooLarge),
            (Reason::TooManyShapesHere { limit: 520, had: 519, adds: 2 }, C::TooLarge),
            (Reason::TooManyScripts { limit: 256 }, C::TooLarge),
            (Reason::ScriptsHeld, C::NotPermitted),
            (Reason::NotYours { object: id(20), maker: ALICE }, C::NotPermitted),
            (Reason::GuestLimit { which: GuestLimit::Things, limit: 100 }, C::TooLarge),
            (Reason::Held { by: BOB }, C::Held),
            (Reason::TooManyClaims { limit: 2 }, C::NotPermitted),
            (Reason::TooFast { limit: 5000 }, C::Invalid),
            (Reason::OutOfReach, C::NotPermitted),
            (Reason::Supports, C::NotPermitted),
            (Reason::Cooldown { until: Frame(42) }, C::NotReady),
            (Reason::NotYourHand, C::NotPermitted),
            (Reason::NewIndexOverlap, C::StaleVersion),
            (Reason::RekeyBlocked { objects: vec![id(20)], more: 0 }, C::Protected),
        ];
        // Each variant once, by name: a new one isn't silently left out of the list above.
        let names: std::collections::BTreeSet<String> = all
            .iter()
            .map(|(r, _)| format!("{r:?}").split([' ', '(', '{']).next().unwrap_or_default().to_string())
            .collect();
        assert_eq!(names.len(), all.len(), "{names:?}");
        let limits = [GuestLimit::Parts, GuestLimit::AllThings, GuestLimit::AllParts, GuestLimit::Scripts];
        let limits = limits.map(|which| (Reason::GuestLimit { which, limit: 16 }, C::TooLarge));
        let logic = [(Reason::NotYours { object: id(20), maker: MemberKey::LOGIC }, C::NotPermitted)];
        for (reason, code) in all.iter().chain(&limits).chain(&logic) {
            let f = map_refusal(&snap, &e, None, reason);
            assert_eq!(f.code, *code, "{reason:?}: {}", f.message);
            assert!(!f.message.starts_with("The world refused this change ("), "{reason:?} reached the wildcard");
            assert!(!f.message.contains("  "), "{reason:?}: a run of spaces in {:?}", f.message);
            assert!(f.message.ends_with('.'), "{reason:?}: {:?}", f.message);
        }
    }

    /// Where the shape limit goes by cell (regions), the words speak of this place and never of the whole world.
    #[test]
    fn a_full_place_says_what_it_holds() {
        let (snap, _) = world();
        let tx = pe_world::edit::Transaction {
            inline: vec![],
            actor: pe_world::edit::Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![],
            blobs: vec![],
        };
        let e = WorldEdit { tx, blobs: vec![], op_of: vec![], undo: false, replaced: vec![], notes: vec![] };
        let f = map_refusal(&snap, &e, None, &Reason::TooManyShapesHere { limit: 52_000, had: 51_990, adds: 40 });
        assert_eq!(f.code, RefusalCode::TooLarge);
        assert_eq!(
            f.message,
            "This place already has 51,990 of the 52,000 shapes (things that collide) allowed close together, and this change would add 40. Nothing was changed."
        );
        assert_eq!(f.next.unwrap(), "Delete at least 30 here, or build farther away.");
        assert_eq!([0, 999, 1_000, 1_234_567].map(grouped), ["0", "999", "1,000", "1,234,567"]);
    }

    #[test]
    fn a_cooldown_is_not_ready_until_its_frame() {
        let (snap, _) = world();
        let tx = pe_world::edit::Transaction {
            inline: vec![],
            actor: pe_world::edit::Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![],
            blobs: vec![],
        };
        let e = WorldEdit { tx, blobs: vec![], op_of: vec![], undo: false, replaced: vec![], notes: vec![] };
        let f = map_refusal(&snap, &e, None, &Reason::Cooldown { until: pe_core::Frame(42) });
        assert_eq!(f.code, RefusalCode::NotReady);
        assert_eq!(f.details.unwrap()["until_frame"], 42);
        assert!(f.next.unwrap().contains("42"));
    }

    #[test]
    fn an_accepted_dry_run_reports_provisional_created_ids() {
        let o = run(ALICE, json!([{"op": "create", "as": "$cup", "parent": "/Floor", "name": "Cup"}]), &|_| None);
        assert!(o.dry_run);
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        let d = draft(ALICE);
        let want = pe_core::ObjectId::created(d.line, d.author, d.chain, d.seq, 0);
        assert_eq!(o.created["$cup"].id, ObjectId::from(want));
        assert!(o.created["$cup"].version.0.ends_with(".0"));
    }

    // chunks-reviewer's Medium: a new object's version names the last op that touched it.
    #[test]
    fn a_created_version_names_the_last_op_that_touched_it() {
        let ops = json!([
            {"op": "create", "as": "$b", "parent": "/Floor", "name": "Red box", "template": "box"},
            {"op": "set", "id": "$b", "field": "Transform.scale", "value": [2, 2, 2]},
            {"op": "create", "as": "$c", "parent": "/Floor", "name": "Cup"},
            {"op": "create", "parent": "$c", "name": "Handle"},
        ]);
        let o = run(ALICE, ops, &|_| None);
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        // pe-world ops: 0 Copy box, 1 SetRow Name on it, 2 SetField scale on it, 3 Create Cup, 4 Create Handle under Cup.
        assert!(o.created["$b"].version.0.ends_with(".2"), "{}", o.created["$b"].version.0);
        // A child that comes doesn't touch the object it goes under (world-model.md 3.3, 7.3).
        assert!(o.created["$c"].version.0.ends_with(".3"), "{}", o.created["$c"].version.0);
    }

    /// Names ride inline (world-model.md 3.4), at most 255 bytes each and 8 KiB a change (rulings).
    #[test]
    fn names_ride_inline_within_their_limits() {
        let name = |k: u8| format!("{k:0>width$}", width = crate::edit::NAME_MAX);
        let creates = |n: u8| {
            json!((0..n).map(|k| json!({"op": "create", "parent": "/Floor", "name": name(k)})).collect::<Vec<_>>())
        };
        // 32 longest names: 8,160 bytes, carried, and pe-world takes them.
        let (s, v) = world();
        let tx: ApiTx = serde_json::from_value(json!({ "label": "t", "ops": creates(32) })).unwrap();
        let r = resolve_tx(&v, &tx, &|_| None).map_err(|e| e.message).unwrap();
        let e = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap();
        assert_eq!(e.tx.inline.len(), 32);
        assert!(pe_world::inline::canonical(&e.tx.inline));
        assert_eq!(dry_run(&s, &r, &e, &draft(ALICE)).status, Status::Accepted);
        // 33: over 8 KiB, refused before pe-world.
        let o = run(ALICE, creates(33), &|_| None);
        let f = o.refusal.expect("refused");
        assert_eq!((o.status, f.code), (Status::Refused, RefusalCode::TooLarge));
        assert!(f.message.contains("split this change"), "{}", f.message);
        // A name one byte too long.
        let long = String::from_utf8(vec![b'x'; crate::edit::NAME_MAX + 1]).unwrap();
        let tx: ApiTx = serde_json::from_value(
            json!({ "label": "t", "ops": [{"op": "create", "parent": "/Floor", "name": "ok"}, {"op": "create", "parent": "/Floor", "name": long}] }),
        )
        .unwrap();
        let r = resolve_tx(&v, &tx, &|_| None).map_err(|e| e.message).unwrap();
        match to_world(&r, Actor::Person, &s, None) {
            Err(crate::edit::Unmapped::Refused(f)) => assert_eq!((f.code, f.op), (RefusalCode::Invalid, Some(1))),
            other => panic!("{other:?}"),
        }
    }

    /// An undo's size (ruling): a change whose undo would carry over 8 KiB is refused at its dry run;
    /// a revert may carry up to pe-world's 16 KiB, and past that is refused "undo this in parts".
    #[test]
    fn undos_over_the_limits_are_refused() {
        let blobs = |n: u8| -> Vec<Vec<u8>> {
            let mut v: Vec<Vec<u8>> = (0..n).map(|k| vec![k; 255]).collect();
            v.sort_by_key(|b| pe_world::BlobRef::of(b).hash);
            v
        };
        let tx = |inline| pe_world::edit::Transaction {
            inline,
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![],
            blobs: vec![],
        };
        let forward =
            WorldEdit { tx: tx(vec![]), blobs: vec![], op_of: vec![], undo: false, replaced: vec![], notes: vec![] };
        let big = tx(blobs(33)).encode();
        let f = undo_refusal(&forward, Some(&big)).expect("refused");
        assert!(f.message.contains("Undoing this change") && f.message.contains("split this change"), "{}", f.message);
        assert!(undo_refusal(&forward, Some(&tx(blobs(32)).encode())).is_none());
        // A revert: 8,415 bytes is fine; 16,575 is refused in parts, as is pe-world's own TooLarge at its cap.
        let revert = |n| WorldEdit {
            tx: tx(blobs(n)),
            blobs: vec![],
            op_of: vec![],
            undo: true,
            replaced: vec![],
            notes: vec![],
        };
        assert!(inline_refusal(&revert(33)).is_none());
        assert!(undo_refusal(&revert(33), Some(&big)).is_none());
        assert!(inline_refusal(&revert(65)).expect("refused").message.contains("undo this in parts"));
        let (snap, _) = world();
        let limit = pe_world::inline::MAX_INLINE_BYTES as u32;
        let f = map_refusal(&snap, &revert(65), None, &Reason::TooLarge { limit });
        assert!(f.message.contains("undo this in parts"), "{}", f.message);
    }

    /// Carried simulation blobs (meshes and hulls over 256 B, world-model.md 3.4; @coordinator-opus)
    /// count against their own 768 KiB, never against the 8 KiB of names: an undo that restores a 300 KiB mesh is
    /// fine; one past 768 KiB, a change past it and a revert past pe-world's 960 KiB are refused, each saying so.
    #[test]
    fn carried_blobs_have_their_own_limit_apart_from_names() {
        let tx = |inline: Vec<Vec<u8>>| {
            let mut inline = inline;
            inline.sort_by_key(|b| pe_world::BlobRef::of(b).hash);
            pe_world::edit::Transaction {
                inline,
                actor: Actor::Person,
                label: None,
                preconditions: vec![],
                ops: vec![],
                blobs: vec![],
            }
        };
        let edit = |inline, undo| WorldEdit {
            tx: tx(inline),
            blobs: vec![],
            op_of: vec![],
            undo,
            replaced: vec![],
            notes: vec![],
        };
        let mesh = |kib: usize, k: u8| vec![k; kib * 1024];
        // A 300 KiB mesh and a name: neither limit is passed, forward, undone or predicted.
        let one = vec![mesh(300, 1), b"Cup".to_vec()];
        assert!(inline_refusal(&edit(one.clone(), false)).is_none(), "a mesh is not names");
        assert!(undo_refusal(&edit(vec![], false), Some(&tx(one.clone()).encode())).is_none());
        assert!(inline_refusal(&edit(one, true)).is_none());
        // 800 KiB carried: refused forward, and as a predicted undo, with the counts.
        let over = vec![mesh(400, 1), mesh(400, 2)];
        let f = inline_refusal(&edit(over.clone(), false)).expect("refused");
        assert_eq!(f.code, RefusalCode::TooLarge);
        assert!(f.message.contains("meshes or hulls") && f.message.contains("split this change"), "{}", f.message);
        assert_eq!(f.details, Some(json!({ "limit": crate::edit::CARRIED_MAX, "bytes": 800 * 1024 })));
        let f = undo_refusal(&edit(vec![], false), Some(&tx(over.clone()).encode())).expect("refused");
        assert!(f.message.starts_with("Undoing this change"), "{}", f.message);
        // A revert may carry up to pe-world's cap; past it, in parts. pe-world's own refusal reads the same.
        assert!(inline_refusal(&edit(over, true)).is_none());
        let huge = vec![mesh(500, 1), mesh(500, 2)];
        assert!(inline_refusal(&edit(huge.clone(), true)).expect("refused").message.contains("undo this in parts"));
        let (snap, _) = world();
        let limit = pe_world::inline::MAX_CARRIED_BYTES as u32;
        let f = map_refusal(&snap, &edit(huge, true), None, &Reason::TooLarge { limit });
        assert!(f.message.contains("meshes or hulls") && f.message.contains("undo this in parts"), "{}", f.message);
    }

    /// pe-world's shape limit reaches the agent as `too_large`, with both counts and what to do (world-model.md 7.1;
    /// the M1 recording's laptop, @coordinator-opus): `world()` with `n` more shaped objects under the
    /// Floor and a shape on the box template, so a `duplicate` of the box adds one.
    #[test]
    fn a_change_past_the_world_s_shape_limit_is_too_large_with_the_counts() {
        use pe_world::components::{Collider, shape_kind};
        // The world's own limit as a `Limits` row on the Table (world-model.md 7.1): the build's 52,000 would make
        // this test build 52,000 objects twice.
        let max = 520u128;
        let with = |n: u128| {
            world_with(|w| {
                w.set_limits(id(10), pe_world::components::Limits { max_shapes: max as u32 }).unwrap();
                let ball = Collider { kind: shape_kind::SPHERE, size: [0.06, 0.0, 0.0], ..Collider::default() };
                w.insert(id(50), ball).unwrap();
                for k in 0..n {
                    w.create(id(1000 + k), Some(id(30)), ALICE, ver(1, 0)).unwrap();
                    w.insert(id(1000 + k), Transform::local([0.0, 1.0, 0.0])).unwrap();
                    w.insert(id(1000 + k), ball).unwrap();
                }
            })
        };
        let copy = json!([{"op": "duplicate", "id": "/Templates/box", "parent": "/Floor"}]);
        let dry = |n: u128| {
            let (s, v) = with(n);
            let tx: ApiTx = serde_json::from_value(json!({ "label": "t", "ops": copy })).unwrap();
            let r = resolve_tx(&v, &tx, &|_| None).map_err(|e| e.message).unwrap();
            let e = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap();
            dry_run(&s, &r, &e, &draft(ALICE))
        };
        // The box and `max - 1` others: its copy makes `max + 1`.
        let o = dry(max - 1);
        assert_eq!(o.status, Status::Refused);
        let f = o.refusal.unwrap();
        assert_eq!(f.code, RefusalCode::TooLarge, "{}", f.message);
        assert_eq!(f.details, Some(json!({ "limit": max as u64, "count": max as u64 + 1 })));
        assert!(f.message.contains(&format!("at most {max} shapes")) && f.message.contains("Nothing was changed"));
        assert_eq!(f.next.as_deref(), Some("Delete at least 1 shape first, or add that many fewer."));
        // One fewer, and the copy reaches the limit exactly.
        assert_eq!(dry(max - 2).status, Status::Accepted);
    }

    /// pe-world's own check names what it is by the op it refused (light_blink's bind, 2026-12-10): an attach whose
    /// script's tag no current or pending version here lists is told a newer version replaced it, never "the subtree
    /// you copied"; a copy keeps its subtree message.
    #[test]
    fn an_own_check_says_what_it_is_by_its_op() {
        let (snap, _) = world();
        let edit = |ops: Vec<Op>| {
            let tx = pe_world::edit::Transaction {
                inline: vec![],
                actor: pe_world::edit::Actor::Person,
                label: None,
                preconditions: vec![],
                ops,
                blobs: vec![],
            };
            WorldEdit { tx, blobs: vec![], op_of: vec![0], undo: false, replaced: vec![], notes: vec![] }
        };
        let stale = Reason::Stale { precondition: OWN_CHECK, current: ver(1, 0), winner: ver(1, 0).entry };
        let id = pe_world::edit::Target::Existing(id(7));
        let tag = pe_world::edit::Row { component: pe_sim::ComponentId(9), instance: 0, bytes: vec![] };
        let f = map_refusal(&snap, &edit(vec![Op::SetRow { id, row: tag.clone() }]), Some(0), &stale);
        assert_eq!((f.code, f.op), (RefusalCode::StaleVersion, Some(0)));
        // No commit here registers the tag: a newer version replaced the one read (never "wait", @gnosarium-ux's M1).
        assert!(f.message.contains("replaced the one you read"), "{}", f.message);
        let copy = Op::Copy { source: id, new: 0, parent: id, index: None, size: 1, of: 1 };
        let f = map_refusal(&snap, &edit(vec![copy]), Some(0), &stale);
        assert!(f.message.contains("subtree you copied"), "{}", f.message);
        // A create carrying a script row no version here lists: replaced, as for an attach (@neon-reviewer).
        let create = Op::Create { new: 0, parent: id, index: None, rows: vec![tag.clone()] };
        let f = map_refusal(&snap, &edit(vec![create]), Some(0), &stale);
        assert!(f.message.contains("replaced the one you read"), "{}", f.message);
        let commit = Op::commit_script(
            pe_world::edit::AssetTarget::New(0),
            None,
            vec![1].into(),
            pe_core::Hash([1; 32]),
            pe_core::Hash([2; 32]),
            pe_core::Hash([3; 32]),
            4,
        );
        let f = map_refusal(&snap, &edit(vec![commit]), Some(0), &stale);
        assert!(f.message.contains("newer or pending version"), "{}", f.message);
    }

    #[test]
    fn refusals_map_to_the_api_and_name_the_api_op() {
        // A stale version: the connection read an older one.
        let old = |_: ObjectId| Some(version_text(&ver(99, 0)));
        let o = run(ALICE, json!([{"op": "delete", "id": "/Floor"}]), &old);
        assert_eq!(o.status, Status::Refused);
        let f = o.refusal.unwrap();
        // A precondition, not an op, failed: the refusal names the object and both versions.
        assert_eq!(f.code, RefusalCode::StaleVersion, "{}", f.message);
        assert_eq!(f.read, Some(version_text(&ver(99, 0))));
        assert_eq!(f.now, Some(version_text(&ver(30, 0))));
        assert_eq!(f.object.map(|b| b.name).as_deref(), Some("Floor"));
        // A protection: Bob may add a child under the protected Table (7.8), but not copy it.
        let o = run(BOB, json!([{"op": "create", "parent": "/Table", "name": "Cup"}]), &|_| None);
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        let o = run(
            BOB,
            json!([{"op": "set", "id": "/Floor", "field": "Transform.scale", "value": [1, 1, 1]}, {"op": "duplicate", "id": "/Table", "parent": "/Floor"}]),
            &|_| None,
        );
        assert_eq!(o.status, Status::Refused);
        let f = o.refusal.unwrap();
        assert_eq!((f.code, f.op), (RefusalCode::Protected, Some(1)), "{}", f.message);
        assert_eq!(f.details, Some(json!({ "owner": MemberId::from(ALICE).to_string() })));
    }
}
