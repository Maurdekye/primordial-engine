//! What this machine has of the world, where that is only a part of it (api.md 5.2, "A part of the world"): what isn't
//! here is told as not here, never as something that doesn't exist, and an answer that something else could belong to
//! says so.
//!
//! **[`Snapshot::reach`](crate::ports::Snapshot::reach) is the one place that says whether the world is whole.** `None`
//! means it is, and then nothing here is asked and no answer has a field more than before.

use pe_seams::world_api::{
    Away, Frame, LastSeen, NotHere, ObjRef, ObjectId, Partial, RefusalCode, Surroundings, Within,
};

/// How an object, or everything in a place, stands here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Is {
    Here,
    /// In the player's range and on its way.
    Arriving,
    /// Outside the range, or nobody here can say: a made-up id is this too.
    Elsewhere,
    /// Known to be deleted.
    Gone,
}

/// The part of the world one snapshot has. What its machine holds beyond the player's range counts as elsewhere, and the
/// snapshot shows none of it: agents side by side would get different answers otherwise.
pub trait Reach: Send + Sync {
    fn object(&self, id: ObjectId) -> Is;
    /// Everything within `within_m` metres of `of`, which is here, at every size.
    fn around(&self, of: ObjectId, within_m: f64) -> Is;
    /// Whether all that hangs below `id` is certain to be here. It isn't once something that comes by itself was put below it,
    /// a car in a town or a loose chair in a house: nobody knows of others that are elsewhere (world-model.md 3.5a).
    fn whole(&self, id: ObjectId) -> bool;
    /// Whether `id` comes by itself, and not along with something it hangs on: a loose box in a house, not its wall. It
    /// stays where it is when that is deleted.
    fn by_itself(&self, id: ObjectId) -> bool;
    /// Whether a delete of `id` lets go of what is loose on it. A car brings its crates along wherever they are, so it goes with all
    /// of them or not at all.
    fn lets_go(&self, id: ObjectId) -> bool;
    /// Whether the place of `id` itself is here, and not just something that hangs below it.
    fn lies_in_range(&self, id: ObjectId) -> bool;
    /// How far from the player everything is here, for each size of thing there is.
    fn complete(&self) -> Vec<Within>;
    /// Whether something in range is on its way.
    fn loading(&self) -> bool;
    /// Whether nobody online has the latest state of a place in range.
    fn latest_missing(&self) -> bool;
    /// When this machine last had the object, and how far from the player it was then.
    fn last_seen(&self, id: ObjectId) -> Option<(Frame, f64)>;
}

/// The sentences for what isn't here: a player reads the same ones on the menu as an agent does here, each with what helps.
pub mod says {
    pub const ARRIVING: (&str, &str) = ("This place is still arriving.", "Try again in a moment.");
    /// A made-up id can't be told from a far one, so it says both: an agent would look for it for ever.
    pub const ELSEWHERE: (&str, &str) =
        ("That isn't here. It may be too far away from you, or not exist.", "Go closer, or check the id.");
    pub const NO_SUCH_PATH: (&str, &str) =
        ("Nothing here has that path. It may be too far away from you, or not exist.", "Go closer, or check the path.");
    pub const GONE: &str = "That was deleted.";
    pub const TOO_FAR: (&str, &str) =
        ("You were too far away when this change took effect. Nothing was changed.", "Go closer and try again.");

    /// For a change that everybody refuses, since nobody can know of all that is below something in it.
    pub const MORE_BELOW: (&str, &str) = (
        "Some of this may be far away, so it can't be changed as a whole. Its things here can.",
        "Name the things you mean, each by its id. A light, a mesh or a script goes on a new object below it.",
    );

    /// An answer that is complete only within `m` metres of the player.
    pub fn complete_within(m: f64) -> String {
        format!("Complete within {m:.0} m. More may be farther away.")
    }

    /// A delete of `group` with the `n` loose things on it or in it that are here. Without `itself`, since that lies out of the
    /// player's range, only of those.
    pub fn deleted_of(n: usize, group: &str, itself: bool) -> String {
        let are = if n == 1 { "is" } else { "are" };
        match (itself, n) {
            (true, 0) => format!("Deleted {group:?}. Anything loose on it farther away stays where it is."),
            // "Loose", or somebody would think of its walls, which go anyway.
            (true, _) => {
                let what = if n == 1 { "the loose thing".to_string() } else { format!("the {n} loose things") };
                format!("Deleted {group:?} and {what} on it that {are} here. Anything farther away stays where it is.")
            }
            (false, _) => {
                let what = if n == 1 { "the one thing".to_string() } else { format!("the {n} things") };
                format!(
                    "Deleted {what} of {group:?} that {are} here. The rest stays, since more of it may be farther away."
                )
            }
        }
    }

    /// A copy of `group` with the `n` loose things on it or in it that are here.
    pub fn copied_of(n: usize, group: &str) -> String {
        let what = match n {
            0 => return format!("Copied {group:?}. Anything loose on it farther away isn't copied."),
            1 => "the loose thing on it that is here".to_string(),
            _ => format!("the {n} loose things on it that are here"),
        };
        format!("Copied {group:?} and {what}. Anything farther away isn't copied.")
    }

    /// Of a copy, what is here and wasn't copied: cars, each with something out of range.
    pub fn not_copied(names: &[String]) -> Option<String> {
        let (who, them) = some_of(names)?;
        let are = if names.len() == 1 { "isn't" } else { "aren't" };
        Some(format!("{who} {are} copied, since a part of {them} is out of range."))
    }

    /// Of a copy, the `n` things that weren't copied and that it is linked to all the same, as the original is.
    pub fn linked_outside(n: usize) -> Option<String> {
        match n {
            0 => None,
            1 => Some("The copy is still linked to one thing that wasn't copied.".into()),
            _ => Some(format!("The copy is still linked to {n} things that weren't copied.")),
        }
    }

    /// The first few of `names` and how many more, and the word for any of them.
    fn some_of(names: &[String]) -> Option<(String, &'static str)> {
        const NAMED: usize = 3;
        let shown: Vec<String> = names.iter().take(NAMED).map(|n| format!("{n:?}")).collect();
        let more = names.len().saturating_sub(NAMED);
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        let them = if names.len() == 1 { "it" } else { "each" };
        (!names.is_empty()).then(|| (format!("{}{more}", shown.join(", ")), them))
    }

    /// Of a delete, what is here and stays all the same: cars, each with something out of range.
    pub fn stays(names: &[String]) -> Option<String> {
        let (who, them) = some_of(names)?;
        let stay = if names.len() == 1 { "stays" } else { "stay" };
        Some(format!("{who} {stay} too, since a part of {them} is out of range."))
    }
}

/// How far from the player everything is here, whatever its size.
fn complete_to(r: &dyn Reach) -> Option<f64> {
    r.complete().iter().map(|w| w.complete_to_m).reduce(f64::min).filter(|m| *m > 0.0)
}

/// `asked`, an id or a path that named nothing here.
pub fn not_here(r: &dyn Reach, asked: &ObjRef) -> NotHere {
    let id = ObjectId::parse(&asked.0);
    let (why, (message, next)) = match id.map(|id| r.object(id)) {
        Some(Is::Gone) => (Away::Gone, (says::GONE, "")),
        Some(Is::Arriving) => (Away::Arriving, says::ARRIVING),
        Some(_) => (Away::Elsewhere, says::ELSEWHERE),
        None => (Away::Elsewhere, says::NO_SUCH_PATH),
    };
    let last_seen = id.filter(|_| why != Away::Gone).and_then(|id| r.last_seen(id));
    NotHere {
        id: asked.clone(),
        why,
        message: message.into(),
        next: Some(next).filter(|n| !n.is_empty()).map(Into::into),
        last_seen: last_seen.map(|(frame, away_m)| LastSeen { frame, away_m }),
    }
}

/// The refusal of a change that names `asked`, which isn't here: its code, its sentence and what to do next.
pub fn refused(r: &dyn Reach, asked: &ObjRef) -> (RefusalCode, String, Option<String>) {
    let n = not_here(r, asked);
    (if n.why == Away::Gone { RefusalCode::NotFound } else { RefusalCode::NotHere }, n.message, n.next)
}

/// What to say with an answer whose matches stand as `is`: nothing if all of them are certain to be here.
pub fn partial(r: &dyn Reach, is: Is) -> Option<Partial> {
    let complete_to_m = complete_to(r);
    let (why, message) = match (is, complete_to_m) {
        (Is::Here | Is::Gone, _) => return None,
        (Is::Elsewhere, Some(m)) => (Away::Elsewhere, says::complete_within(m)),
        _ => (Away::Arriving, format!("{} {}", says::ARRIVING.0, says::ARRIVING.1)),
    };
    Some(Partial { why, message, complete_to_m })
}

/// `session`'s word on how far this machine sees.
pub fn surroundings(r: &dyn Reach) -> Surroundings {
    Surroundings { loading: r.loading(), complete: r.complete(), latest_missing: r.latest_missing() }
}
