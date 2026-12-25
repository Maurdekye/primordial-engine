//! DBG, never for a version: what becomes of the things that edits made, in the world and in every small one (case 44, the lost box).
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use pe_seams::{Frame, ObjectId, Outcome, SignedEntry};
use pe_world::World;

#[derive(Default)]
struct All {
    things: BTreeSet<ObjectId>,
    was: BTreeMap<usize, BTreeSet<ObjectId>>,
    said: BTreeSet<String>,
}

static ALL: Mutex<Option<All>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut All) -> T) -> T {
    let mut all = ALL.lock().unwrap_or_else(|e| e.into_inner());
    f(all.get_or_insert_with(All::default))
}

/// Once each, and no more than some ten thousands.
pub fn say(line: String) {
    with(|a| {
        if a.said.len() < 30_000 && a.said.insert(line.clone()) {
            println!("WATCH {line}");
        }
    });
}

/// Also what others built: whoever is far away or comes later never had the edit. Everything in the test's world is less than this.
pub fn know(ids: impl IntoIterator<Item = ObjectId>) {
    with(|a| ids.into_iter().for_each(|x| _ = (a.things.len() < 600 && a.things.insert(x))));
}

pub fn things() -> Vec<ObjectId> {
    with(|a| a.things.iter().copied().collect())
}

pub fn applied(me: usize, f: Frame, e: &SignedEntry, outcome: &Outcome) {
    if e.entry.class != pe_seams::Class::Edit {
        return;
    }
    if let Outcome::Applied { created, .. } = outcome {
        know(created.iter().copied());
    }
    let what: String = format!("{outcome:?}").chars().take(260).collect();
    say(format!("[{me:x}] edit {:02x}/{} of {} at {}: {what}", e.entry.author.0[0], e.entry.seq, e.entry.stamp.0, f.0));
}

fn there(w: &World) -> BTreeSet<ObjectId> {
    things().into_iter().filter(|x| w.store().exists(*x)).collect()
}

pub fn before(me: usize, w: Option<&World>, f: Frame) {
    after(me, w, &format!("before {}, by another state or by a hand outside a step", f.0));
}

/// Which of them came or went since the last look, in one line.
pub fn after(me: usize, w: Option<&World>, what: &str) {
    let Some(w) = w else { return };
    let now = there(w);
    let was = with(|a| a.was.insert(me, now.clone())).unwrap_or_default();
    if now == was {
        return;
    }
    let came = now
        .difference(&was)
        .map(|x| format!("{:032x} in {:?}", x.to_u128(), w.places().cell(*x).map(|c| (c.level, c.c))));
    let went = was
        .difference(&now)
        .map(|x| format!("{:032x} from {:?}", x.to_u128(), w.went_from(*x).map(|c| (c.level, c.c))));
    say(format!("[{me:x}] {what}: there now {:?}; GONE {:?}", came.collect::<Vec<_>>(), went.collect::<Vec<_>>()));
}
