//! (Regions, step 4) An admin puts a place back to how a saved version has it (world-model.md 7.8c).
//!
//! - **The first press opens the version** and says what putting it back would change. Nothing is written.
//! - **Held until it fills, it begins:** how the place is now is kept as a version too, and only then the first portion is signed
//!   ([`pe_world::back`]). The next one is worked out once that has settled, from the world as it is by then.
//! - **It ends:** each thing is brought once. What came back and moved since stays as it is, and what wasn't taken twice is left out, so
//!   that everything after it still comes back ([`Work`]).
//! - **Whatever ends it halfway,** each thing is as it was or as the version has it, and pressing again does the rest.
//!
//! The simulation's thread calls [`PutBack::tick`] and never waits: all that takes long is on a thread of its own.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use pe_seams::{EntryRef, Frame, LineId, MemberKey, ObjectId, Outcome, Reason};
use pe_world::back::{Back, Place, Portion};
use pe_world::called::Calls;
use pe_world::edit::{Op, Target, Transaction};
use pe_world::{BlobStore, Draft, World, WorldSnapshot};

use crate::home::sides::{self, Cells, Side, Site, Unkept};
use crate::home::versions::{Version, Versions};

pub mod told;

/// The version, opened as a world of its own.
struct Was {
    world: World,
    cells: Cells,
    piles: Vec<Vec<ObjectId>>,
    /// What the place is called.
    name: String,
    /// The label of the edits that put it back: the others read of it from that ([`told`]).
    label: String,
    settings: crate::home::Settings,
}

impl Was {
    fn open(versions: &Versions, v: &Version, line: LineId) -> Result<Was, String> {
        let about = versions.list().map_err(|e| e.to_string())?.into_iter().find(|l| l.version == *v);
        let about = about.ok_or("it isn't there any more")?.about;
        let cells = Cells::of(versions, v).ok_or("what it is of can't be read")?;
        let (content, settings, _) = versions.open(v).map_err(|e| e.to_string())?;
        // Whatever has no id was in no version ever: it would come back as another thing each time.
        if content.ids.len() != content.items.len() || content.ids.iter().any(|x| x.is_none()) {
            return Err("its things have no lasting ids".into());
        }
        let seed = crate::session::WORLD_SEED;
        let piles = pe_world::preset::home::content_piles(line, seed, &content);
        let piles = piles.into_iter().map(|p| p.members.into_iter().chain(p.on).collect()).collect();
        let home = pe_world::preset::home::home_on(line, seed, BlobStore::default(), pe_seams::Pos::ORIGIN, &content);
        let home = home.map_err(|e| format!("{e:?}"))?;
        if !home.left.whole() {
            return Err("part of it can't be opened".into());
        }
        let until = about.place.as_ref().map_or(about.saved, |p| p.until);
        let ago = crate::sessions_page::ago(sides::now(), until);
        let label = told::label(&crate::home::versions::name(&about), &ago);
        let name = about.place.map(|p| p.name).unwrap_or_default();
        Ok(Was { world: home.world, cells, piles, name, label, settings })
    }

    fn place(&self) -> Place<'_> {
        let Cells { cells, parted, removed, .. } = &self.cells;
        Place { cells, parted: *parted, removed, piles: &self.piles }
    }

    /// Keeps the place as it is in `now`.
    fn keep(&self, versions: &Versions, now: &WorldSnapshot, line: LineId) -> Result<(), String> {
        let world = now.as_it_is(&self.place()).map_err(|e| format!("{e:?}"))?;
        // Whoever puts it back to how it is now has to take out again what comes back with this.
        let removed = now.deleted_of(&self.world, &self.place());
        let side = Side { state: sides::state(&world, None), people: Vec::new(), until: sides::now(), removed };
        let site = Site {
            settings: &self.settings,
            built: (line, crate::session::WORLD_SEED),
            cells: self.cells.cells.clone(),
            // Whoever puts it back to this again takes out what was made after now.
            parted: now.steps(),
            name: self.name.clone(),
        };
        sides::save_own(versions, &site, &side).map(drop).map_err(|e| match e {
            Unkept::Full => "this PC's disk is full".into(),
            Unkept::Other(e) => e,
        })
    }
}

/// What comes next, as far as the world was at the last look, and what this domain doesn't take of what would have come before it.
struct Next {
    what: What,
    refused: Vec<(Vec<ObjectId>, String)>,
}

enum What {
    /// A portion, and how many things are left with it.
    Portion(Box<Portion>, usize),
    /// What goes at the end.
    Goes(Vec<Transaction>),
    Nothing,
}

/// How often a thing is brought, or what was made since taken out, before it is left as it is.
const TRIES: u8 = 2;
/// How often in a row agreement may refuse to take a part of it.
const REFUSALS: u8 = 3;

/// How far a press has come.
#[derive(Default)]
struct Work {
    /// The things that aren't brought (again): they came back, or can't.
    over: BTreeSet<ObjectId>,
    /// How often each was brought that didn't come back.
    tries: BTreeMap<ObjectId, u8>,
    /// The portion that was signed last.
    last: Option<(EntryRef, Vec<ObjectId>)>,
    /// The portion that was given last, until it is signed.
    given: Vec<ObjectId>,
    /// The call behind an edit that was signed without it. It comes before anything else.
    call: Option<Calls>,
    /// When agreement refused that last.
    uncalled: Frame,
    /// How often what was made since was taken out, and what that was at first.
    goes: u8,
    went: BTreeSet<ObjectId>,
    /// Why not all of it comes back.
    lacks: Option<String>,
    refusals: u8,
}

impl Work {
    /// What was signed last is settled: whether it is in the world.
    fn settled(&mut self, world: &WorldSnapshot) {
        let Some((by, ids)) = self.last.take() else { return };
        if world.has_of(by, &ids) {
            self.over.extend(ids);
            return;
        }
        for x in ids {
            let n = self.tries.entry(x).or_default();
            *n += 1;
            if *n >= TRIES {
                self.over.insert(x);
                self.lacks = Some("part of it wasn't taken".into());
            }
        }
    }

    /// Whether what goes is to be signed. Somebody may make things as fast as they are taken out, so that ends too.
    fn takes_out(&mut self, edits: &[Transaction]) -> bool {
        let ids: BTreeSet<ObjectId> = edits.iter().flat_map(deleted).collect();
        if self.goes >= TRIES {
            if !ids.is_disjoint(&self.went) {
                self.lacks = Some("not all that was made since could be taken out".into());
            }
            return false;
        }
        if self.goes == 0 {
            self.went = ids;
        }
        self.goes += 1;
        true
    }

    fn end(&mut self) -> Doing {
        self.lacks.take().map_or(Doing::Done, Doing::Part)
    }
}

type Told<T> = Receiver<Result<T, String>>;

enum Doing {
    Opening(Told<(Arc<Was>, [usize; 3])>),
    /// How many things would come back, how many objects go, and how many rows of scripts stay out.
    Ready(Arc<Was>, [usize; 3]),
    Keeping(Arc<Was>, Told<()>),
    Reckoning(Arc<Was>, Told<Next>),
    /// Signed at this frame, or [`UNSIGNED`].
    Settling(Arc<Was>, Frame),
    Done,
    /// It is through, but not all of it came back.
    Part(String),
    Stopped,
    Failed(String),
}

const UNSIGNED: Frame = Frame(u64::MAX);

/// What the page shows of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Opening,
    /// `skipped`: how many rows of scripts don't come back, as the scripts were changed.
    Ready {
        back: usize,
        gone: usize,
        skipped: usize,
    },
    Keeping,
    Working {
        done: usize,
        all: usize,
    },
    Done,
    /// It is through, but not all of it came back.
    Part(String),
    Stopped,
    Failed(String),
}

/// What a player asked for on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// What putting it back would do.
    Look(Version),
    /// It was held until it filled.
    Go(Version),
    /// Nothing further of it is signed.
    Stop(Version),
}

/// What is to be signed now, all of it at one frame.
pub enum Signs {
    /// The edit, then the call that names it.
    Portion(Box<Portion>),
    /// A call whose edit was signed without it.
    Call(Calls),
    Edits(Vec<Transaction>),
}

/// What [`PutBack::tick`] goes by.
pub struct Now<'a> {
    pub world: &'a Arc<WorldSnapshot>,
    /// Everything up to here is settled.
    pub settled: Frame,
    pub me: MemberKey,
    pub admin: bool,
    pub line: LineId,
    pub versions: &'a Versions,
    /// The domain that is open.
    pub domain: Option<[u8; 16]>,
}

/// One at a time.
#[derive(Default)]
pub struct PutBack {
    at: Option<(Version, Doing)>,
    /// How many things there were to bring at the first look.
    all: usize,
    left: usize,
    work: Work,
    stops: bool,
}

const NO_ADMIN: &str = "only an admin can put a place back";

impl PutBack {
    pub fn is_idle(&self) -> bool {
        self.at.is_none() && self.work.call.is_none()
    }

    /// What the page shows, and of which version.
    pub fn shown(&self) -> Option<(Version, Step)> {
        let (v, doing) = self.at.as_ref()?;
        let working = Step::Working { done: self.all.saturating_sub(self.left), all: self.all };
        let step = match doing {
            Doing::Opening(_) => Step::Opening,
            Doing::Ready(_, [back, gone, skipped]) => Step::Ready { back: *back, gone: *gone, skipped: *skipped },
            Doing::Keeping(..) => Step::Keeping,
            Doing::Reckoning(..) | Doing::Settling(..) => working,
            Doing::Done => Step::Done,
            Doing::Part(why) => Step::Part(why.clone()),
            Doing::Stopped => Step::Stopped,
            Doing::Failed(why) => Step::Failed(why.clone()),
        };
        Some((*v, step))
    }

    fn is_at_it(&self) -> bool {
        matches!(&self.at, Some((_, Doing::Keeping(..) | Doing::Reckoning(..) | Doing::Settling(..))))
    }

    /// What is to be signed now, if anything. Whoever signs it says what became of it: [`PutBack::signed`], [`PutBack::uncalled`] or
    /// [`PutBack::not_taken`].
    pub fn tick(&mut self, now: &Now<'_>, asks: Vec<Ask>) -> Option<Signs> {
        for ask in asks {
            match ask {
                // While one is under way nothing else begins.
                Ask::Look(v) if !self.is_at_it() => self.look(v, now),
                Ask::Go(v) => {
                    if let Some((at, Doing::Ready(was, [back, ..]))) = &self.at
                        && *at == v
                    {
                        (self.all, self.left, self.stops) = (*back, *back, false);
                        let (call, uncalled) = (self.work.call.take(), self.work.uncalled);
                        self.work = Work { call, uncalled, ..Work::default() };
                        let was = was.clone();
                        self.at = Some((v, if now.admin { keeping(was, now) } else { Doing::Failed(NO_ADMIN.into()) }));
                    }
                }
                Ask::Stop(v) => self.stops |= self.is_at_it() && self.at.as_ref().is_some_and(|(at, _)| *at == v),
                Ask::Look(_) => {}
            }
        }
        // The edit counts without its call, but whoever has the thing elsewhere keeps it until they hear of that. So it is said after a
        // stop too, and nothing else is signed before.
        if !now.admin {
            self.work.call = None;
        }
        if let Some(call) = &self.work.call {
            let second = u64::from(now.world.rate().hz());
            if now.world.frame().0 >= self.work.uncalled.0 + second {
                return Some(Signs::Call(call.clone()));
            }
            if self.is_at_it() && !self.stops {
                return None;
            }
        }
        let (v, doing) = self.at.take()?;
        let mut signs = None;
        let doing = match doing {
            Doing::Opening(rx) => match told(&rx) {
                None => Doing::Opening(rx),
                Some(Ok((was, n))) => Doing::Ready(was, n),
                Some(Err(e)) => Doing::Failed(e),
            },
            // Between two portions they may have lost the role. What is done is whole.
            Doing::Reckoning(..) | Doing::Settling(..) if !now.admin => Doing::Failed(NO_ADMIN.into()),
            Doing::Keeping(..) | Doing::Reckoning(..) | Doing::Settling(..) if self.stops => Doing::Stopped,
            Doing::Keeping(was, rx) => match told(&rx) {
                None => Doing::Keeping(was, rx),
                Some(Ok(())) => reckoning(was, now, &self.work),
                Some(Err(e)) => Doing::Failed(format!("how it is now couldn't be saved: {e}")),
            },
            Doing::Reckoning(was, rx) => match told(&rx) {
                None => Doing::Reckoning(was, rx),
                Some(Ok(Next { what, refused })) => {
                    for (ids, why) in refused {
                        self.work.over.extend(ids);
                        self.work.lacks = Some(why);
                    }
                    match what {
                        What::Portion(mut p, left) => {
                            p.edit.label = Some(was.label.clone());
                            self.left = left;
                            self.work.given = p.ids.clone();
                            signs = Some(Signs::Portion(p));
                            Doing::Settling(was, UNSIGNED)
                        }
                        What::Goes(edits) if self.work.takes_out(&edits) => {
                            self.left = 0;
                            signs = Some(Signs::Edits(edits));
                            Doing::Settling(was, UNSIGNED)
                        }
                        What::Goes(_) | What::Nothing => self.work.end(),
                    }
                }
                Some(Err(e)) => Doing::Failed(e),
            },
            // Once more after the last too: that says whether something was refused after all.
            Doing::Settling(was, at) if now.settled > at => {
                self.work.settled(now.world);
                reckoning(was, now, &self.work)
            }
            same => same,
        };
        self.at = Some((v, doing));
        signs
    }

    /// What [`PutBack::tick`] gave was signed at `at`, all of it. A portion by the edit `by`.
    pub fn signed(&mut self, at: Frame, by: Option<EntryRef>) {
        (self.work.refusals, self.work.call) = (0, None);
        let ids = std::mem::take(&mut self.work.given);
        if let Some(by) = by {
            self.work.last = Some((by, ids));
        }
        self.settles(at);
    }

    /// The edit of a portion was signed at `at`, and agreement didn't take the call behind it: that is given again before anything else.
    pub fn uncalled(&mut self, at: Frame, call: Calls) {
        self.signed(at, Some(call.by));
        (self.work.call, self.work.uncalled) = (Some(call), at);
    }

    /// Agreement didn't take it, or not all of it. After a while it is worked out anew, but not for ever.
    pub fn not_taken(&mut self, at: Frame) {
        if self.work.call.is_some() {
            self.work.uncalled = at;
            return;
        }
        self.work.given.clear();
        self.work.refusals += 1;
        match &mut self.at {
            Some((_, doing)) if self.work.refusals >= REFUSALS => {
                *doing = Doing::Failed("it couldn't be sent to the others".into());
            }
            _ => self.settles(at),
        }
    }

    fn settles(&mut self, at: Frame) {
        if let Some((_, Doing::Settling(_, f))) = &mut self.at {
            *f = at;
        }
    }

    fn look(&mut self, v: Version, now: &Now<'_>) {
        let doing = if !now.admin {
            Doing::Failed(NO_ADMIN.into())
        } else if now.domain != Some(v.domain) {
            Doing::Failed("it is of another domain".into())
        } else {
            let (world, versions, line, me) = (now.world.clone(), now.versions.clone(), now.line, now.me);
            Doing::Opening(on_a_thread(move || {
                let was = Arc::new(Was::open(&versions, &v, line)?);
                let b = world.back(&was.world, &was.place(), &BTreeSet::new(), false);
                // Better now than after how it is was saved for nothing.
                let first = b.portions.first().and_then(|p| refusal(&world, line, me, &p.edit));
                if let Some(Reason::TooFar { .. }) = first {
                    return Err(TOO_FAR.into());
                }
                Ok((was, [b.back, b.gone, b.skipped]))
            }))
        };
        self.at = Some((v, doing));
    }

    /// What is over is shown until the player looks at something else.
    pub fn clear(&mut self) {
        if !self.is_at_it() {
            self.at = None;
        }
    }
}

fn told<T>(rx: &Told<T>) -> Option<Result<T, String>> {
    match rx.try_recv() {
        Ok(r) => Some(r),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err("the thread that does it has ended".into())),
    }
}

fn on_a_thread<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Told<T> {
    let (tx, rx) = channel();
    let started = std::thread::Builder::new().name("pe-put-back".into()).spawn(move || drop(tx.send(work())));
    if let Err(e) = started {
        crate::err!("put back: its thread didn't start: {e}");
    }
    rx
}

fn keeping(was: Arc<Was>, now: &Now<'_>) -> Doing {
    let (w, world, versions, line) = (was.clone(), now.world.clone(), now.versions.clone(), now.line);
    Doing::Keeping(was, on_a_thread(move || w.keep(&versions, &world, line)))
}

const TOO_FAR: &str = "you're too far away from it";

/// Why `world` wouldn't take `tx` from `me`.
fn refusal(world: &WorldSnapshot, line: LineId, me: MemberKey, tx: &Transaction) -> Option<Reason> {
    let draft = Draft { author: me, line, chain: pe_seams::ChainId::new(line, me, [0; 32]), seq: 1 };
    match world.dry_run(world.frame(), &draft, tx) {
        Outcome::Refused { reason, .. } => Some(reason),
        _ => None,
    }
}

/// What the player reads of it.
fn sentence(why: &Reason) -> String {
    match why {
        Reason::TooFar { .. } => TOO_FAR.into(),
        Reason::NoPermission => NO_ADMIN.into(),
        Reason::Protected { .. } => "somebody protects something there, and only they can change it".into(),
        Reason::Held { .. } => "somebody holds something of it".into(),
        Reason::TooLarge { .. } => "something in it is too large to be sent at once".into(),
        Reason::TooManyShapes { .. } => "this domain has no room for more solid things".into(),
        Reason::OutOfRange => "something of it would lie too far out".into(),
        Reason::TooDeep { .. } => "something of it hangs in too many other things".into(),
        r => format!("this domain doesn't take it ({r:?})"),
    }
}

/// What `tx` deletes.
fn deleted(tx: &Transaction) -> impl Iterator<Item = ObjectId> + '_ {
    tx.ops.iter().filter_map(|op| match op {
        Op::Delete { id: Target::Existing(x) } => Some(*x),
        _ => None,
    })
}

/// Works out what still differs but for what is over, and tries the next portion on the world as it is, so that nothing is called back
/// whose edit would be refused. One that would be is left out, and the one after it is next.
fn reckoning(was: Arc<Was>, now: &Now<'_>, work: &Work) -> Doing {
    let (w, world, mut over) = (was.clone(), now.world.clone(), work.over.clone());
    let (line, me) = (now.line, now.me);
    Doing::Reckoning(
        was,
        on_a_thread(move || {
            let refused_for = |tx: &Transaction| {
                if tx.encode().len() > pe_seams::MAX_PAYLOAD {
                    return Some("something in it is too large to be sent at once".to_string());
                }
                refusal(&world, line, me, tx).map(|r| sentence(&r))
            };
            let mut refused: Vec<(Vec<ObjectId>, String)> = Vec::new();
            // Each time round one thing more is over, or it ends.
            let what = loop {
                let mut b: Back = world.back(&w.world, &w.place(), &over, false);
                // One that is refused by itself takes nothing else of its edit along.
                let apart = || world.back(&w.world, &w.place(), &over, true);
                let left = b.back;
                if !b.portions.is_empty() {
                    let mut p = b.portions.swap_remove(0);
                    if refused_for(&p.edit).is_some() {
                        let its = apart().portions.into_iter().filter(|q| q.ids.iter().any(|x| p.ids.contains(x)));
                        let (mut bad, mut good) = (Vec::new(), None);
                        for q in its {
                            match refused_for(&q.edit) {
                                Some(why) => bad.push((q.ids, why)),
                                None => good = good.or(Some(q)),
                            }
                        }
                        if !bad.is_empty() {
                            over.extend(bad.iter().flat_map(|(ids, _)| ids));
                            refused.extend(bad);
                            continue;
                        }
                        // Only all of them at once are too much.
                        let Some(q) = good else {
                            over.extend(&p.ids);
                            refused.push((p.ids, "this domain doesn't take it".into()));
                            continue;
                        };
                        p = q;
                    }
                    // What an entry doesn't carry is asked of this machine by its hash.
                    world.take_blobs(&w.world, &p.ids);
                    break What::Portion(Box::new(p), left);
                }
                if b.stuck > 0 {
                    refused
                        .push((Vec::new(), "something made since is somebody's own, with older things in it".into()));
                }
                if b.goes.iter().all(|tx| refused_for(tx).is_none()) {
                    break if b.goes.is_empty() { What::Nothing } else { What::Goes(b.goes) };
                }
                let mut goes = apart().goes;
                let mut bad: Vec<(Vec<ObjectId>, String)> = Vec::new();
                goes.retain(|tx| match refused_for(tx) {
                    Some(why) => {
                        bad.push((deleted(tx).collect(), why));
                        false
                    }
                    None => true,
                });
                if bad.iter().all(|(ids, _)| ids.is_empty()) {
                    // Each by itself would do.
                    break if goes.is_empty() { What::Nothing } else { What::Goes(goes) };
                }
                over.extend(bad.iter().flat_map(|(ids, _)| ids));
                refused.extend(bad);
            };
            Ok(Next { what, refused })
        }),
    )
}

/// Whether it can't be called off or begun anew now.
pub fn under_way(step: &Step) -> bool {
    matches!(step, Step::Keeping | Step::Working { .. })
}

/// What the player reads of it: a line that says where it is, and one with what more there is to it.
pub fn text(step: &Step) -> [String; 2] {
    let things = |n: usize| format!("{n} thing{}", if n == 1 { "" } else { "s" });
    let s = |n: usize| if n == 1 { "s" } else { "" };
    match step {
        Step::Opening => ["Looking at what would change…".into(), String::new()],
        Step::Ready { back: 0, gone: 0, .. } => ["Nothing here would change".into(), String::new()],
        Step::Ready { back, gone, skipped } => {
            let what = match (*back, *gone) {
                (0, g) => format!("{} go{}", things(g), if g == 1 { "es" } else { "" }),
                (b, 0) => format!("{} come{} back", things(b), s(b)),
                (b, g) => format!("{} come{} back, {g} go{}", things(b), s(b), if g == 1 { "es" } else { "" }),
            };
            let out = match skipped {
                0 => String::new(),
                1 => ". 1 script setting doesn't: that script was changed since".into(),
                n => format!(". {n} script settings don't: those scripts were changed since"),
            };
            [format!("{what}{out}"), "Hold Put back until it fills".into()]
        }
        Step::Keeping => ["Saving how it is now…".into(), String::new()],
        Step::Working { done, all } => [format!("Putting it back: {done} of {}", things(*all)), String::new()],
        Step::Done => ["It is back. How it was before is saved here too".into(), String::new()],
        Step::Part(why) => {
            ["Not everything could be put back".into(), format!("{why}. How it was before is saved here too")]
        }
        Step::Stopped => ["Stopped halfway. What's done so far stays".into(), "Put back does the rest".into()],
        Step::Failed(why) if why == TOO_FAR => {
            ["You're too far away to put it back".into(), "Go there, then press Put back again".into()]
        }
        Step::Failed(why) => ["It couldn't be put back".into(), why.clone()],
    }
}

/// What putting back does, said while it waits for the hold.
pub const SAYS: &str = "Things made since the two versions parted go if they are here now, and so do things that had been \
                        deleted in that version. Things deleted or carried away since then come back, even out of \
                        somebody's hands. Older things that were brought here later stay, and so does anything else \
                        somebody holds. How it is now is saved first.";

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{CellKey, Class, Hash, Pos};
    use pe_world::content::Content;
    use pe_world::edit::Actor;
    use pe_world::preset::home::{home_on, scenery_ids};
    use pe_world::{Input, perm};

    use super::*;

    const LINE: LineId = LineId(Hash([4; 32]));
    const DOMAIN: [u8; 16] = [7; 16];
    /// How long it takes until a frame is settled.
    const LATE: u64 = 100;

    /// A home with 400 boxes, in which an admin puts things back, and its versions on the disk.
    struct Run {
        dir: PathBuf,
        versions: Versions,
        w: World,
        keys: TestKeys,
        chain: EntryBuilder,
        ids: Vec<ObjectId>,
        version: Version,
        admin: bool,
        portions: usize,
        /// When it signed last.
        last: u64,
        /// What happens right after each portion of these objects.
        then: Option<fn(&mut Run, u64, &[ObjectId])>,
        /// How often agreement refuses all, and only the call behind an edit.
        refuses: usize,
        uncalled: usize,
        calls: usize,
        /// How many calls more are refused, and when one was given last.
        no_calls: usize,
        called: u64,
    }

    impl Run {
        /// The version is of the place as it was at first; then everything in it was deleted, and one box was made.
        fn new(name: &str) -> Run {
            let dir = std::env::temp_dir().join(format!("pe-put-back-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let versions = Versions::at(dir.clone());
            let open = |c: &Content| home_on(LINE, 0, BlobStore::default(), Pos::ORIGIN, c).unwrap().world;
            let mut w = open(&pe_world::test_util::big_home(400, 0, 0));
            let c = Content::whole(&w, &w.content_roots(&scenery_ids()), Pos::ORIGIN, None).unwrap();
            let ids = c.ids.clone();
            let places = w.places();
            let mut cells: Vec<CellKey> = ids.iter().filter_map(|x| places.cell(*x)).collect();
            cells.sort_unstable();
            cells.dedup();
            let settings = crate::home::Settings { domain: Some(DOMAIN), ..Default::default() };
            let site = Site { settings: &settings, built: (LINE, 0), cells, parted: 100, name: "Mill".into() };
            let side = Side { state: sides::state(&w, None), people: vec![], until: 5, removed: vec![] };
            let version = sides::save_own(&versions, &site, &side).ok().unwrap();
            let keys = TestKeys::new(3, 3);
            w.set_member(keys.key(0), perm::ADMIN);
            let mut r = Run {
                dir,
                versions,
                w,
                chain: EntryBuilder::new(&keys, 0),
                keys,
                ids,
                version,
                admin: true,
                portions: 0,
                last: 0,
                then: None,
                refuses: 0,
                uncalled: 0,
                calls: 0,
                no_calls: 0,
                called: 0,
            };
            let ops = r.ids.iter().map(|&x| Op::Delete { id: Target::Existing(x) }).collect();
            r.signs_edit(500, ops);
            r
        }

        fn signs_edit(&mut self, at: u64, ops: Vec<Op>) {
            let (actor, label, preconditions, blobs, inline) = (Actor::Person, None, vec![], vec![], vec![]);
            self.takes(at, &Transaction { actor, label, preconditions, ops, blobs, inline });
        }

        fn takes(&mut self, at: u64, tx: &Transaction) -> pe_seams::EntryRef {
            self.w.set_frame(Frame(at));
            let e = self.chain.next(Class::Edit, Frame(at), tx.encode().into());
            let out = self.w.apply_edit(Frame(at), &e).0;
            assert!(matches!(out, Outcome::Applied { .. }), "{out:?}");
            e.id()
        }

        fn tick(&mut self, p: &mut PutBack, at: u64, asks: Vec<Ask>) -> Step {
            self.w.set_frame(Frame(at));
            let world = self.w.snapshot(Frame(0));
            let now = Now {
                world: &world,
                settled: Frame(at.saturating_sub(LATE)),
                me: self.keys.key(0),
                admin: self.admin,
                line: LINE,
                versions: &self.versions,
                domain: Some(DOMAIN),
            };
            let signs = p.tick(&now, asks);
            if self.refuses > 0 && signs.is_some() {
                self.refuses -= 1;
                p.not_taken(Frame(at));
                return p.shown().expect("it is at it").1;
            }
            if matches!(signs, Some(Signs::Portion(_) | Signs::Edits(_))) {
                assert!(at > self.last + LATE, "at {at}, and the one of {} hasn't settled", self.last);
                self.last = at;
            }
            match signs {
                None => {}
                Some(Signs::Portion(q)) => {
                    let label = q.edit.label.as_deref().expect("the others read what it is");
                    assert!(label.starts_with("Put back: the place around Mill as it was here, "), "{label}");
                    let by = self.takes(at, &q.edit);
                    let calls = Calls { by, cells: q.cells.clone(), ids: q.ids.clone() };
                    self.portions += 1;
                    if self.uncalled > 0 {
                        self.uncalled -= 1;
                        p.uncalled(Frame(at), calls);
                    } else {
                        self.calls_back(at, calls);
                        p.signed(Frame(at), Some(by));
                    }
                    if let Some(then) = self.then {
                        then(self, at, &q.ids);
                    }
                }
                Some(Signs::Call(calls)) => {
                    let hz = u64::from(self.w.rate().hz());
                    assert!(at >= self.called + hz, "again within a second");
                    self.called = at;
                    match self.no_calls.checked_sub(1) {
                        Some(n) => {
                            self.no_calls = n;
                            p.not_taken(Frame(at));
                        }
                        None => {
                            self.calls_back(at, calls);
                            p.signed(Frame(at), None);
                        }
                    }
                }
                Some(Signs::Edits(all)) => {
                    for tx in &all {
                        self.takes(at, tx);
                    }
                    p.signed(Frame(at), None);
                }
            }
            p.shown().expect("it is at it").1
        }

        /// Saves the version anew, from its world as `change` leaves it.
        fn version_is(&mut self, change: impl FnOnce(&mut World, &[ObjectId])) {
            let was = Was::open(&self.versions, &self.version, LINE).unwrap();
            let mut w = was.world;
            change(&mut w, &self.ids);
            let site = Site {
                settings: &was.settings,
                built: (LINE, 0),
                cells: was.cells.cells,
                parted: was.cells.parted,
                name: was.name,
            };
            let side = Side { state: sides::state(&w, None), people: vec![], until: 5, removed: vec![] };
            self.version = sides::save_own(&self.versions, &site, &side).ok().unwrap();
        }

        fn calls_back(&mut self, at: u64, calls: Calls) {
            let e = self.chain.next(Class::Input, Frame(at), Input::Calls(calls).encode().into());
            assert!(matches!(self.w.apply_input(Frame(at), &e).0, Outcome::Applied { .. }));
            self.calls += 1;
        }

        /// Looks at the version, holds it through, and goes on until it is over.
        fn puts_back(&mut self, p: &mut PutBack, at: u64) -> (u64, Step) {
            self.tick(p, at, vec![Ask::Look(self.version)]);
            let (at, _) = self.until(p, at, |_, s| *s != Step::Opening);
            self.tick(p, at + 1, vec![Ask::Go(self.version)]);
            self.until(p, at + 1, OVER)
        }

        /// On from frame `at` until `done`, and the frame then.
        fn until(&mut self, p: &mut PutBack, mut at: u64, done: impl Fn(&Run, &Step) -> bool) -> (u64, Step) {
            for _ in 0..20_000 {
                at += 1;
                let step = self.tick(p, at, vec![]);
                if done(self, &step) {
                    return (at, step);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            panic!("it never came to that: {:?}", p.shown());
        }

        fn there(&self) -> usize {
            self.ids.iter().filter(|x| self.w.store().exists(**x)).count()
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const OVER: fn(&Run, &Step) -> bool = |_, s| !under_way(s) && *s != Step::Opening;

    /// A press looks and changes nothing. Held through, the place is kept as it is, and everything comes back, one portion after the other.
    /// Then there is nothing left to do. What it was before can be put back in the same way.
    #[test]
    fn a_place_comes_back_in_portions_and_can_go_forward_again() {
        let mut r = Run::new("all");
        let mut p = PutBack::default();
        assert_eq!(r.tick(&mut p, 1_000, vec![Ask::Look(r.version)]), Step::Opening);
        let (at, step) = r.until(&mut p, 1_000, |_, s| *s != Step::Opening);
        assert_eq!(step, Step::Ready { back: 400, gone: 0, skipped: 0 });
        assert_eq!((r.there(), r.versions.list().unwrap().len()), (0, 1), "it only looked");

        r.tick(&mut p, at + 1, vec![Ask::Go(r.version)]);
        assert!(under_way(&p.shown().unwrap().1));
        let (at, step) = r.until(&mut p, at + 1, OVER);
        assert_eq!((step, r.there()), (Step::Done, 400));
        assert!(r.portions > 1, "{} portions", r.portions);
        let list = r.versions.list().unwrap();
        assert_eq!(list.len(), 2, "and how it was before");

        let before = list.iter().map(|l| l.version).find(|v| *v != r.version).unwrap();
        r.tick(&mut p, at + 1, vec![Ask::Look(before)]);
        let (_, step) = r.until(&mut p, at + 1, |_, s| *s != Step::Opening);
        assert_eq!(step, Step::Ready { back: 0, gone: 400, skipped: 0 }, "they had been deleted by then");
        r.tick(&mut p, at + 1, vec![Ask::Go(before)]);
        assert_eq!((r.until(&mut p, at + 1, OVER).1, r.there()), (Step::Done, 0));
    }

    /// What came back moves right away, as something that falls or that a script moves. It is left as it is, and all that comes after it is
    /// brought too. Red with everything compared anew: the first portion comes again and again.
    #[test]
    fn what_moves_after_it_came_back_isn_t_brought_again() {
        let mut r = Run::new("moves");
        r.then = Some(|r, at, ids| {
            let mut t = *r.w.store().get::<pe_sim::Transform>(ids[0]).expect("it is back");
            t.pos[1] += 3.0;
            let component = pe_sim::ComponentId::TRANSFORM;
            let row = pe_world::edit::Row { component, instance: 0, bytes: bytemuck::bytes_of(&t).to_vec() };
            r.signs_edit(at, vec![Op::SetRow { id: Target::Existing(ids[0]), row }]);
        });
        let mut p = PutBack::default();
        let (_, step) = r.puts_back(&mut p, 1_000);
        assert_eq!((step, r.there()), (Step::Done, 400));
        assert!((2..100).contains(&r.portions), "{} portions", r.portions);
    }

    /// What is taken out again as soon as it is there is tried twice and then left out: it ends, says so, and the rest is there. Red
    /// without a limit.
    #[test]
    fn what_isn_t_taken_twice_is_left_out() {
        let mut r = Run::new("twice");
        r.then = Some(|r, at, ids| {
            if ids.contains(&r.ids[0]) {
                r.signs_edit(at, ids.iter().map(|&x| Op::Delete { id: Target::Existing(x) }).collect());
            }
        });
        let mut p = PutBack::default();
        let (_, step) = r.puts_back(&mut p, 1_000);
        assert!(matches!(step, Step::Part(_)), "{step:?}");
        assert!((1..400).contains(&r.there()), "{}", r.there());
    }

    /// A stop between two portions: nothing further is signed, and another press does the rest.
    #[test]
    fn it_can_be_stopped() {
        let mut r = Run::new("stop");
        let mut p = PutBack::default();
        r.tick(&mut p, 1_000, vec![Ask::Look(r.version)]);
        let (at, _) = r.until(&mut p, 1_000, |_, s| *s != Step::Opening);
        r.tick(&mut p, at + 1, vec![Ask::Go(r.version)]);
        let (at, _) = r.until(&mut p, at + 1, |r, _| r.portions == 1);
        assert_eq!(r.tick(&mut p, at + 1, vec![Ask::Stop(r.version)]), Step::Stopped);
        for k in 2..300 {
            r.tick(&mut p, at + k, vec![]);
        }
        assert_eq!(r.portions, 1);
        assert_eq!((r.puts_back(&mut p, at + 300).1, r.there()), (Step::Done, 400));
    }

    /// The domain refuses one thing: that one is left out, and all else of its portion comes back. Red with the whole portion left out.
    #[test]
    fn one_that_is_refused_takes_nothing_along() {
        let mut r = Run::new("one");
        let owner = r.keys.key(2);
        r.version_is(|w, ids| w.insert(ids[3], pe_world::components::Protection { owner }).map(drop).unwrap());
        let mut p = PutBack::default();
        let (_, step) = r.puts_back(&mut p, 1_000);
        assert!(matches!(&step, Step::Part(why) if why.starts_with("somebody protects")), "{step:?}");
        assert!(!r.w.store().exists(r.ids[3]));
        assert_eq!(r.there(), 399);
    }

    /// Agreement goes on refusing a call: it is given once a second, a stop shows at once, and the call is still said once it is taken.
    #[test]
    fn a_call_that_isn_t_taken_is_said_once_a_second() {
        let mut r = Run::new("call");
        (r.uncalled, r.no_calls) = (1, 3);
        let mut p = PutBack::default();
        r.tick(&mut p, 1_000, vec![Ask::Look(r.version)]);
        let (at, _) = r.until(&mut p, 1_000, |_, s| *s != Step::Opening);
        r.tick(&mut p, at + 1, vec![Ask::Go(r.version)]);
        let (at, _) = r.until(&mut p, at + 1, |r, _| r.no_calls == 2);
        assert_eq!(r.tick(&mut p, at + 1, vec![Ask::Stop(r.version)]), Step::Stopped);
        let (_, step) = r.until(&mut p, at + 1, |r, _| r.calls == 1);
        assert_eq!((step, r.portions), (Step::Stopped, 1));
        assert!(!p.is_idle() && p.work.call.is_none());
    }

    /// Agreement refuses all three times in a row: it ends. Less often, and it goes on. An edit whose call wasn't taken gets it before
    /// anything else is signed. Red with the call left away.
    #[test]
    fn what_agreement_refuses_is_said_again_but_not_for_ever() {
        let mut r = Run::new("refused");
        r.refuses = usize::from(REFUSALS);
        let mut p = PutBack::default();
        let (at, step) = r.puts_back(&mut p, 1_000);
        assert!(matches!(step, Step::Failed(_)), "{step:?}");
        assert_eq!((r.portions, r.refuses), (0, 0));
        (r.refuses, r.uncalled) = (usize::from(REFUSALS) - 1, 1);
        assert_eq!((r.puts_back(&mut p, at + 1).1, r.there()), (Step::Done, 400));
        assert_eq!(r.calls, r.portions, "each has its call");
    }

    /// It ends halfway: what is there is whole, and pressing again does the rest. Somebody who is no admin any more signs nothing further,
    /// and one who never was gets no look.
    #[test]
    fn what_ends_halfway_goes_on_with_another_press() {
        let mut r = Run::new("halfway");
        let mut p = PutBack::default();
        r.tick(&mut p, 1_000, vec![Ask::Look(r.version)]);
        let (at, _) = r.until(&mut p, 1_000, |_, s| *s != Step::Opening);
        r.tick(&mut p, at + 1, vec![Ask::Go(r.version)]);
        let (at, _) = r.until(&mut p, at + 1, |r, _| r.portions == 1);
        r.admin = false;
        let (at, step) = r.until(&mut p, at, OVER);
        assert_eq!(step, Step::Failed(NO_ADMIN.into()));
        let there = r.there();
        assert!((1..400).contains(&there), "{there}");
        assert_eq!(r.tick(&mut p, at + 1, vec![Ask::Look(r.version)]), Step::Failed(NO_ADMIN.into()));

        // Another game of theirs, and an admin again. It knows nothing of what the first one signed last.
        (r.admin, r.last) = (true, 0);
        let mut p = PutBack::default();
        r.tick(&mut p, at + 2, vec![Ask::Look(r.version)]);
        let (at, step) = r.until(&mut p, at + 2, |_, s| *s != Step::Opening);
        assert_eq!(step, Step::Ready { back: 400 - there, gone: 0, skipped: 0 });
        r.tick(&mut p, at + 1, vec![Ask::Go(r.version)]);
        assert_eq!((r.until(&mut p, at + 1, OVER).1, r.there()), (Step::Done, 400));
    }

    /// Without room on the disk for how it is now, or without the version, nothing is signed.
    #[test]
    fn nothing_is_signed_without_keeping_how_it_is() {
        let mut r = Run::new("unkept");
        let mut p = PutBack::default();
        r.tick(&mut p, 1_000, vec![Ask::Look(r.version)]);
        let (at, _) = r.until(&mut p, 1_000, |_, s| *s != Step::Opening);
        // A file stands where the domain's versions are.
        std::fs::remove_dir_all(&r.dir).unwrap();
        std::fs::write(&r.dir, b"in the way").unwrap();
        r.tick(&mut p, at + 1, vec![Ask::Go(r.version)]);
        let (at, step) = r.until(&mut p, at + 1, OVER);
        assert!(matches!(&step, Step::Failed(why) if why.starts_with("how it is now couldn't be saved")), "{step:?}");
        assert_eq!((r.portions, r.there()), (0, 0));
        r.tick(&mut p, at + 1, vec![Ask::Look(r.version)]);
        assert!(matches!(r.until(&mut p, at + 1, OVER).1, Step::Failed(_)));
        std::fs::remove_file(&r.dir).unwrap();
    }
}
