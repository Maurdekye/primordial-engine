//! (Regions, step 4) An admin puts a place back to how a saved version has it (world-model.md 7.8c).
//!
//! - **The first press opens the version** and says what putting it back would change. Nothing is written.
//! - **Held until it fills, it begins:** how the place is now is kept as a version too, and only then the first portion is signed
//!   ([`pe_world::back`]). The next one is worked out as soon as this machine's own world has it, a second later at the earliest, so it
//!   waits for nobody.
//! - **It ends:** each thing is brought once. What came back and moved since stays as it is, and what wasn't taken twice is left out, so
//!   that everything after it still comes back ([`Work`]).
//! - **Whether each portion was taken** shows once it is settled, by what became of its edit, and not by what is there then: others may have
//!   changed all of it. That goes on out of sight, and nothing waits for it, nor for somebody who is gone: settled among those who are
//!   here is enough. Should they come back with something that has it refused, that is seen too. One that was refused after all is brought once more, and
//!   if that fails too, the player reads what is missing and that the version still has it ([`PutBack::take_lines`]).
//! - **If this machine takes over the others' world meanwhile,** that may not say what became of a portion. What isn't there then is named, and
//!   not brought: somebody may have taken it out since ([`PutBack::went_over`]).
//! - **Whatever ends it halfway,** each thing is as it was or as the version has it, and pressing again does the rest.
//!
//! The simulation's thread calls [`PutBack::tick`] and never waits: all that takes long is on a thread of its own.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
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

    /// Whether it says of `x` what becomes of it: it has it, or had removed it.
    fn knows(&self, x: ObjectId) -> bool {
        self.world.store().exists(x) || self.cells.removed.contains(&x)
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
/// How often in a row, a second apart, agreement may refuse to take a part of it.
const REFUSALS: u8 = 10;
const UNSENT: &str = "it couldn't be sent to the others";
const UNTAKEN: &str = "the other players' games didn't accept it";
const NOT_THERE: &str = "your game went over to the other players' world, where it's missing";
/// How long, s, what is missing is gathered into one line.
const GATHERS: u64 = 10;

/// How far a press has come.
#[derive(Default)]
struct Work {
    /// The things that aren't brought (again): they came back, or can't.
    over: BTreeSet<ObjectId>,
    /// How often each was brought that didn't come back.
    tries: BTreeMap<ObjectId, u8>,
    /// What was signed last: a portion's edit with its things, or without any those that take something out.
    last: Vec<(EntryRef, Vec<ObjectId>)>,
    /// How often what was made since was taken out, and what that was at first.
    goes: u8,
    went: BTreeSet<ObjectId>,
    /// Why not all of it comes back.
    lacks: Option<String>,
}

/// What was signed and isn't final for everybody yet.
struct Sent {
    by: EntryRef,
    at: Frame,
    /// Whether it counted here at the last look. How it went is forgotten some time after it is settled.
    took: Option<bool>,
    /// It is settled among those who are here. Somebody who is gone may still come back with something that has it refused.
    seen: bool,
    /// The world is another one since, and it isn't known yet whether it counted there.
    over: bool,
    part: Part,
}

/// Some of what a press brings or takes out.
struct Part {
    was: Arc<Was>,
    of: Version,
    ids: BTreeSet<ObjectId>,
    /// How often it was signed, and how often in a row agreement didn't take it.
    tries: u8,
    refusals: u8,
}

impl Part {
    /// Takes out of it what `was` says something of: a later press counts.
    fn split(&mut self, of: Version, was: &Arc<Was>) -> Option<Part> {
        let (its, rest) = std::mem::take(&mut self.ids).into_iter().partition(|x| was.knows(*x));
        self.ids = rest;
        let its: BTreeSet<ObjectId> = its;
        (!its.is_empty()).then(|| Part { was: was.clone(), of, ids: its, tries: self.tries, refusals: self.refusals })
    }
}

/// What [`PutBack::tick`] gave, until it is signed: what each of its edits brings or takes out.
struct Given {
    edits: Vec<BTreeSet<ObjectId>>,
    was: Arc<Was>,
    of: Version,
    /// The things of a portion.
    brings: Vec<ObjectId>,
    /// It was refused before, and this is all of it that is to be done again.
    again: Option<Part>,
}

/// What didn't come back or go in the end, and wasn't said yet.
struct Lost {
    since: Frame,
    /// The place.
    name: String,
    missing: BTreeSet<ObjectId>,
    stays: BTreeSet<ObjectId>,
    why: String,
}

impl Lost {
    fn line(&self) -> String {
        let place = if self.name.is_empty() { "The place".into() } else { format!("The place around {}", self.name) };
        let (n, m) = (self.missing.len(), self.stays.len());
        let missing = if n == 1 { "1 thing is missing".into() } else { format!("{n} things are missing") };
        let is = if m == 1 { "is" } else { "are" };
        let kept = |what| format!("{what} still in the saved version under Domains.");
        let says = match (n, m) {
            (0, _) => {
                let things = if m == 1 { "thing" } else { "things" };
                format!("{place} is back, but {m} newer {things} that should have gone {is} still there.")
            }
            (_, 0) => {
                let kept = kept(if n == 1 { "It's" } else { "They're" });
                format!("{place} isn't completely back: {missing}. {kept}")
            }
            _ => {
                let ones = if m == 1 { "one" } else { "ones" };
                let kept = kept(if n == 1 { "The missing one is" } else { "The missing ones are" });
                format!(
                    "{place} isn't completely back: {missing}, and {m} newer {ones} that should have gone {is} still \
                     there. {kept}"
                )
            }
        };
        format!("{says} Reason: {}.", self.why)
    }
}

impl Work {
    /// What was signed last is in this machine's own world, or was `refused` there.
    fn arrived(&mut self, refused: &BTreeSet<EntryRef>) {
        for (by, ids) in std::mem::take(&mut self.last) {
            if !refused.contains(&by) {
                self.over.extend(ids);
                continue;
            }
            for x in ids {
                let n = self.tries.entry(x).or_default();
                *n += 1;
                if *n >= TRIES {
                    self.over.insert(x);
                    self.lacks = Some(UNTAKEN.into());
                }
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
    /// Signed at this frame, or [`UNSIGNED`]. The next one follows once this machine's world has it.
    Arriving(Arc<Was>, Frame),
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
    /// Everything before this is settled among those who are here, whoever is gone.
    pub settled: Frame,
    /// Everything before this is final for everybody, and how it went is told. It stands still while somebody is gone.
    pub last: Frame,
    /// Whether an entry counted in this machine's world, if it is known.
    pub took: &'a dyn Fn(&EntryRef) -> Option<bool>,
    pub me: MemberKey,
    pub admin: bool,
    pub line: LineId,
    pub versions: &'a Versions,
    /// The domain that is open.
    pub domain: Option<[u8; 16]>,
}

/// One at a time. What was signed before is still looked after.
#[derive(Default)]
pub struct PutBack {
    at: Option<(Version, Doing)>,
    /// How many things there were to bring at the first look.
    all: usize,
    left: usize,
    work: Work,
    stops: bool,
    /// How often in a row agreement didn't take what the press gave.
    refusals: u8,
    given: Option<Given>,
    /// The call behind an edit that was signed without it. It comes before anything else.
    call: Option<Calls>,
    /// When agreement refused that last.
    uncalled: Frame,
    /// When something was signed last.
    signed_at: Frame,
    open: Vec<Sent>,
    /// What was refused after all, to be done once more, and the one of it that is worked out now.
    again: VecDeque<Part>,
    mending: Option<(Part, Told<Next>)>,
    lost: Option<Lost>,
    lines: Vec<String>,
}

const NO_ADMIN: &str = "only an admin can put a place back";

impl PutBack {
    pub fn is_idle(&self) -> bool {
        let nothing_open = self.open.is_empty() && !self.is_unsure();
        self.at.is_none() && self.call.is_none() && nothing_open && self.lost.is_none() && self.lines.is_empty()
    }

    /// Whether something that was signed may still be refused, or is to be done once more.
    fn is_unsure(&self) -> bool {
        self.open.iter().any(|s| !s.seen) || !self.again.is_empty() || self.mending.is_some()
    }

    /// How many edits aren't final for everybody, and how many of them aren't settled among those who are here either.
    #[cfg(test)]
    pub(crate) fn unsettled(&self) -> [usize; 2] {
        [self.open.len(), self.open.iter().filter(|s| !s.seen).count()]
    }

    /// What the player should read, wherever they are by now.
    pub fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.lines)
    }

    /// The player leaves the domain: what they should know, as nobody looks after it any more.
    pub fn leaves(&mut self) -> Vec<String> {
        self.says_lost();
        if self.is_unsure() {
            self.lines.push(UNSURE.into());
        }
        (self.open, self.again, self.mending) = Default::default();
        self.take_lines()
    }

    /// This machine's world is another one from now on: the others', in which nothing says what became of what is signed. What was being worked
    /// out goes by the old one, so that begins anew.
    pub fn went_over(&mut self) {
        for s in &mut self.open {
            (s.took, s.seen, s.over) = (None, false, true);
        }
        if let Some((part, _)) = self.mending.take() {
            self.again.push_front(part);
        }
        if let Some((_, doing)) = &mut self.at
            && let Doing::Reckoning(was, _) = doing
        {
            *doing = Doing::Arriving(was.clone(), self.signed_at);
        }
    }

    /// What the page shows, and of which version.
    pub fn shown(&self) -> Option<(Version, Step)> {
        let (v, doing) = self.at.as_ref()?;
        let working = Step::Working { done: self.all.saturating_sub(self.left), all: self.all };
        let step = match doing {
            Doing::Opening(_) => Step::Opening,
            Doing::Ready(_, [back, gone, skipped]) => Step::Ready { back: *back, gone: *gone, skipped: *skipped },
            Doing::Keeping(..) => Step::Keeping,
            Doing::Reckoning(..) | Doing::Arriving(..) => working,
            Doing::Done => Step::Done,
            Doing::Part(why) => Step::Part(why.clone()),
            Doing::Stopped => Step::Stopped,
            Doing::Failed(why) => Step::Failed(why.clone()),
        };
        Some((*v, step))
    }

    fn is_at_it(&self) -> bool {
        matches!(&self.at, Some((_, Doing::Keeping(..) | Doing::Reckoning(..) | Doing::Arriving(..))))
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
                        (self.all, self.left, self.stops, self.refusals) = (*back, *back, false, 0);
                        self.work = Work::default();
                        let was = was.clone();
                        if now.admin {
                            self.takes_over(v, &was);
                        }
                        self.at = Some((v, if now.admin { keeping(was, now) } else { Doing::Failed(NO_ADMIN.into()) }));
                    }
                }
                Ask::Stop(v) => self.stops |= self.is_at_it() && self.at.as_ref().is_some_and(|(at, _)| *at == v),
                Ask::Look(_) => {}
            }
        }
        self.checks(now);
        // The edit counts without its call, but whoever has the thing elsewhere keeps it until they hear of that. So it is said after a
        // stop too, and nothing else is signed before.
        if !now.admin {
            self.call = None;
        }
        if let Some(call) = &self.call {
            let second = u64::from(now.world.rate().hz());
            if now.world.frame().0 >= self.uncalled.0 + second {
                return Some(Signs::Call(call.clone()));
            }
            if self.is_at_it() && !self.stops {
                return None;
            }
        }
        let signs = self.goes_on(now);
        // What was refused after all is done once more, but not between the portions of a press.
        if signs.is_none() && !self.is_at_it() && self.call.is_none() { self.mends(now) } else { signs }
    }

    /// The press goes on.
    fn goes_on(&mut self, now: &Now<'_>) -> Option<Signs> {
        let (v, doing) = self.at.take()?;
        let mut signs = None;
        let doing = match doing {
            Doing::Opening(rx) => match told(&rx) {
                None => Doing::Opening(rx),
                Some(Ok((was, n))) => Doing::Ready(was, n),
                Some(Err(e)) => Doing::Failed(e),
            },
            // Between two portions they may have lost the role. What is done is whole.
            Doing::Reckoning(..) | Doing::Arriving(..) if !now.admin => Doing::Failed(NO_ADMIN.into()),
            Doing::Keeping(..) | Doing::Reckoning(..) | Doing::Arriving(..) if self.stops => Doing::Stopped,
            Doing::Keeping(was, rx) => match told(&rx) {
                None => Doing::Keeping(was, rx),
                // Something may have been signed just now that a press before it brought.
                Some(Ok(())) => Doing::Arriving(was, self.signed_at),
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
                            let (edits, brings) = (vec![all_of(now.world, &p.edit)], p.ids.clone());
                            self.given = Some(Given { edits, was: was.clone(), of: v, brings, again: None });
                            signs = Some(Signs::Portion(p));
                            Doing::Arriving(was, UNSIGNED)
                        }
                        What::Goes(edits) if self.work.takes_out(&edits) => {
                            self.left = 0;
                            let its = edits.iter().map(|tx| all_of(now.world, tx)).collect();
                            self.given =
                                Some(Given { edits: its, was: was.clone(), of: v, brings: vec![], again: None });
                            signs = Some(Signs::Edits(edits));
                            Doing::Arriving(was, UNSIGNED)
                        }
                        What::Goes(_) | What::Nothing => self.work.end(),
                    }
                }
                Some(Err(e)) => Doing::Failed(e),
            },
            // Once more after the last too: that says whether something was refused after all.
            Doing::Arriving(was, at) if self.has_arrived(now, at) => {
                let last: BTreeSet<EntryRef> = self.work.last.iter().map(|(by, _)| *by).collect();
                let is_refused = |s: &Sent| s.took == Some(false) && last.contains(&s.by);
                let refused = self.open.extract_if(.., |s| is_refused(s)).map(|s| s.by).collect();
                self.work.arrived(&refused);
                Doing::Reckoning(was.clone(), reckoning(was, now, Without::These(self.work.over.clone())))
            }
            same => same,
        };
        self.at = Some((v, doing));
        signs
    }

    /// Whether what was signed at `at` is in this machine's world by now. At most one a second is signed, so that the others get on with it too.
    fn has_arrived(&self, now: &Now<'_>, at: Frame) -> bool {
        let known = |by: &EntryRef| self.open.iter().any(|s| s.by == *by && s.took.is_some());
        let all = now.settled > at || self.work.last.iter().all(|(by, _)| known(by));
        all && now.world.frame() > at && rested(now, at)
    }

    /// Looks what became of all that was signed. What was refused after all is to be done once more, or is lost.
    fn checks(&mut self, now: &Now<'_>) {
        // What is settled among those who are here changes only once somebody comes back: once a second will do.
        let looks = now.world.frame().0.is_multiple_of(u64::from(now.world.rate().hz()));
        for s in self.open.iter_mut().filter(|s| !s.seen || looks || now.last > s.at) {
            s.took = (now.took)(&s.by).or(s.took);
            s.over &= s.took.is_none();
        }
        // The press itself sees to what it signed last.
        let its = self.is_at_it();
        let last = |s: &Sent| its && self.work.last.iter().any(|(by, _)| *by == s.by);
        let settled = now.settled.max(now.last).min(now.world.frame());
        for s in self.open.iter_mut().filter(|s| !s.seen && settled > s.at && !last(s)) {
            if s.over {
                let version = s.part.was.world.store();
                let differs = |x: &ObjectId| version.exists(*x) != now.world.exists(*x);
                let lacks: BTreeSet<ObjectId> = s.part.ids.iter().copied().filter(differs).collect();
                if !lacks.is_empty() {
                    // It is only named.
                    (s.part.ids, s.part.tries, s.took) = (lacks, TRIES, Some(false));
                }
            }
            // Of one that never was in this world nobody can say it: what is missing tells, and only now, as others go on with it.
            let there = || s.part.ids.iter().all(|&x| !s.part.was.world.store().exists(x) || now.world.exists(x));
            s.took = Some(s.took.unwrap_or_else(there));
            s.seen = true;
        }
        let over: Vec<Sent> =
            self.open.extract_if(.., |s| s.seen && (s.took == Some(false) || now.last > s.at)).collect();
        for s in over.into_iter().filter(|s| s.took == Some(false)) {
            match s.part.tries < TRIES {
                true => self.again.push_back(s.part),
                false => {
                    let why = if s.over { NOT_THERE } else { UNTAKEN };
                    self.loses(now, &s.part, s.part.ids.iter().copied(), why);
                }
            }
        }
        if !now.admin {
            self.again.extend(self.mending.take().map(|m| m.0));
            for p in std::mem::take(&mut self.again) {
                self.loses(now, &p, p.ids.iter().copied(), NO_ADMIN);
            }
        }
        let gathers = GATHERS * u64::from(now.world.rate().hz());
        if self.lost.as_ref().is_some_and(|l| !self.is_unsure() || now.world.frame().0 >= l.since.0 + gathers) {
            self.says_lost();
        }
    }

    /// What earlier presses still have open and the one that begins now says something of is brought as that has it.
    fn takes_over(&mut self, of: Version, was: &Arc<Was>) {
        self.again.extend(self.mending.take().map(|m| m.0));
        let again: Vec<Part> = self.again.iter_mut().filter_map(|p| p.split(of, was)).collect();
        self.again.extend(again);
        self.again.retain(|p| !p.ids.is_empty());
        let (mut open, before) = (Vec::new(), std::mem::take(&mut self.open));
        for mut s in before {
            let (by, at, took, seen, over) = (s.by, s.at, s.took, s.seen, s.over);
            open.extend(s.part.split(of, was).map(|part| Sent { by, at, took, seen, over, part }));
            open.extend((!s.part.ids.is_empty()).then_some(s));
        }
        self.open = open;
    }

    /// The next of what was refused after all, once more.
    fn mends(&mut self, now: &Now<'_>) -> Option<Signs> {
        let Some((mut part, rx)) = self.mending.take() else {
            if rested(now, self.signed_at)
                && let Some(part) = self.again.pop_front()
            {
                let rx = reckoning(part.was.clone(), now, Without::AllBut(part.ids.clone()));
                self.mending = Some((part, rx));
            }
            return None;
        };
        let next = match told(&rx) {
            None => {
                self.mending = Some((part, rx));
                return None;
            }
            Some(Ok(next)) => next,
            Some(Err(why)) => {
                self.loses(now, &part, part.ids.iter().copied(), &why);
                return None;
            }
        };
        for (ids, why) in next.refused {
            let its: Vec<ObjectId> = ids.into_iter().filter(|x| part.ids.remove(x)).collect();
            self.loses(now, &part, its.into_iter(), &why);
        }
        let (was, of) = (part.was.clone(), part.of);
        let (edits, brings, signs) = match next.what {
            What::Portion(mut p, _) => {
                p.edit.label = Some(was.label.clone());
                (vec![all_of(now.world, &p.edit)], p.ids.clone(), Signs::Portion(p))
            }
            What::Goes(all) => (all.iter().map(|tx| all_of(now.world, tx)).collect(), vec![], Signs::Edits(all)),
            // It is as it should be.
            What::Nothing => return None,
        };
        self.given = Some(Given { edits, was, of, brings, again: Some(part) });
        Some(signs)
    }

    /// `ids` of `part` didn't come back or go, and nothing more is done for them.
    fn loses(&mut self, now: &Now<'_>, part: &Part, ids: impl Iterator<Item = ObjectId>, why: &str) {
        let version = part.was.world.store();
        let (missing, stays): (BTreeSet<ObjectId>, BTreeSet<ObjectId>) = ids.partition(|&x| version.exists(x));
        // A thing and all that hangs on it count as one.
        let missing: BTreeSet<ObjectId> =
            missing.iter().copied().filter(|&x| version.parent(x).is_none_or(|p| !missing.contains(&p))).collect();
        let under = |x: ObjectId| now.world.parent(x).is_some_and(|p| stays.contains(&p));
        let stays: BTreeSet<ObjectId> = stays.iter().copied().filter(|&x| now.world.exists(x) && !under(x)).collect();
        if missing.is_empty() && stays.is_empty() {
            return;
        }
        // What the page says of that version must not stay as if all of it were back.
        if let Some((v, doing)) = &mut self.at
            && *v == part.of
        {
            match doing {
                Doing::Done => *doing = Doing::Part(why.into()),
                Doing::Keeping(..) | Doing::Reckoning(..) | Doing::Arriving(..) => {
                    self.work.lacks = Some(why.into());
                }
                _ => {}
            }
        }
        if self.lost.as_ref().is_some_and(|l| l.name != part.was.name) {
            self.says_lost();
        }
        let l = self.lost.get_or_insert_with(|| Lost {
            since: now.world.frame(),
            name: part.was.name.clone(),
            missing: BTreeSet::new(),
            stays: BTreeSet::new(),
            why: String::new(),
        });
        l.missing.extend(missing);
        l.stays.extend(stays);
        l.why = why.into();
    }

    fn says_lost(&mut self) {
        self.lines.extend(self.lost.take().map(|l| l.line()));
    }

    /// What [`PutBack::tick`] gave was signed at `at`, by the edits `by`: all of them, or the first ones. None for a call that was given
    /// again.
    pub fn signed(&mut self, at: Frame, by: Vec<EntryRef>) {
        (self.refusals, self.call, self.signed_at) = (0, None, at);
        if let Some(Given { edits, was, of, brings, again }) = self.given.take() {
            let before = |x| self.work.tries.get(x).copied().unwrap_or_default();
            let tries = 1 + match &again {
                Some(p) => p.tries,
                None => brings.iter().map(before).max().unwrap_or_default(),
            };
            let rest = again.map(|p| {
                let left = p.ids.iter().filter(|x| !edits.iter().take(by.len()).any(|its| its.contains(*x)));
                Part { ids: left.copied().collect(), refusals: 0, ..p }
            });
            match rest {
                None => self.work.last = by.iter().map(|by| (*by, brings.clone())).collect(),
                Some(rest) if !rest.ids.is_empty() => self.again.push_front(rest),
                Some(_) => {}
            }
            for (by, ids) in by.into_iter().zip(edits) {
                let part = Part { was: was.clone(), of, ids, tries, refusals: 0 };
                self.open.push(Sent { by, at, took: None, seen: false, over: false, part });
            }
        }
        self.arrives(at);
    }

    /// The edit of a portion was signed at `at`, and agreement didn't take the call behind it: that is given again before anything else.
    pub fn uncalled(&mut self, at: Frame, call: Calls) {
        self.signed(at, vec![call.by]);
        (self.call, self.uncalled) = (Some(call), at);
    }

    /// Agreement took nothing of it. After a while it is worked out anew, but not for ever.
    pub fn not_taken(&mut self, now: &Now<'_>, at: Frame) {
        if self.call.is_some() {
            self.uncalled = at;
            return;
        }
        self.signed_at = at;
        let Some(given) = self.given.take() else { return };
        if let Some(mut part) = given.again {
            part.refusals += 1;
            match part.refusals >= REFUSALS {
                true => self.loses(now, &part, part.ids.iter().copied(), UNSENT),
                false => self.again.push_front(part),
            }
            return;
        }
        if given.brings.is_empty() {
            self.work.goes = self.work.goes.saturating_sub(1);
        }
        self.refusals += 1;
        match &mut self.at {
            Some((_, doing)) if self.refusals >= REFUSALS => *doing = Doing::Failed(UNSENT.into()),
            _ => self.arrives(at),
        }
    }

    fn arrives(&mut self, at: Frame) {
        if let Some((_, Doing::Arriving(_, f))) = &mut self.at {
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

/// Whether a second has passed since `at`.
fn rested(now: &Now<'_>, at: Frame) -> bool {
    now.world.frame().0 >= at.0.saturating_add(u64::from(now.world.rate().hz()))
}

/// All that `tx` brings, and what it deletes with everything below that in `world`.
fn all_of(world: &WorldSnapshot, tx: &Transaction) -> BTreeSet<ObjectId> {
    let brought = tx.ops.iter().filter_map(|op| match op {
        Op::Bring { id, .. } => Some(*id),
        _ => None,
    });
    let s = world.store();
    let gone = deleted(tx).filter(|x| s.exists(*x)).flat_map(|x| s.subtree(x));
    brought.chain(gone).collect()
}

/// What is left as it is.
enum Without {
    These(BTreeSet<ObjectId>),
    AllBut(BTreeSet<ObjectId>),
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
fn reckoning(w: Arc<Was>, now: &Now<'_>, without: Without) -> Told<Next> {
    let world = now.world.clone();
    let (line, me) = (now.line, now.me);
    on_a_thread(move || {
        let (mut over, only) = match without {
            Without::These(over) => (over, BTreeSet::new()),
            Without::AllBut(ids) => {
                let all = world.all().into_iter().chain(w.world.store().objects());
                (all.filter(|x| !ids.contains(x)).collect(), ids)
            }
        };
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
                refused.push((Vec::new(), "something made since is somebody's own, with older things in it".into()));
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
        if matches!(what, What::Nothing) {
            // One that hangs together with something else wasn't even tried.
            let lacks = |x: &ObjectId| w.world.store().exists(*x) && !world.exists(*x) && !over.contains(x);
            let ids: Vec<ObjectId> = only.into_iter().filter(lacks).collect();
            refused.extend((!ids.is_empty()).then(|| (ids, UNTAKEN.to_string())));
        }
        Ok(Next { what, refused })
    })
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

/// Said when somebody leaves before all of it is final.
const UNSURE: &str = "What you put back isn't final for everybody yet. If something turns out to be missing, it's still in the saved \
                      version under Domains.";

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
        /// How long it takes until a frame is settled.
        late: u64,
        /// Where what is final for everybody stands still, as somebody is gone.
        stands: Option<u64>,
        /// The world is another one, which has nothing of how the edits up to this one went.
        unknown: usize,
        /// Every edit of a portion, with when it was signed, what it brought and whether it counts.
        edits: Vec<(pe_seams::EntryRef, u64, Vec<ObjectId>, bool)>,
        /// How many portions with this thing are refused at once, and how many once they are settled.
        refused: (ObjectId, usize, usize),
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
                late: LATE,
                stands: None,
                unknown: 0,
                edits: vec![],
                refused: (ObjectId::from_u128(0), 0, 0),
            };
            r.refused.0 = r.ids[0];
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
            let settled = at.saturating_sub(self.late);
            // What is refused once all is known was never there.
            for k in 0..self.edits.len() {
                let (_, signed, ids, counts) = &self.edits[k];
                if *signed < settled && *counts && self.refused.2 > 0 && ids.contains(&self.refused.0) {
                    self.refused.2 -= 1;
                    let there = ids.iter().filter(|x| self.w.store().exists(**x));
                    let ops: Vec<Op> = there.map(|&x| Op::Delete { id: Target::Existing(x) }).collect();
                    self.edits[k].3 = false;
                    if !ops.is_empty() {
                        self.signs_edit(at, ops);
                    }
                }
            }
            let world = self.w.snapshot(Frame(0));
            let (edits, versions) = (self.edits.clone(), self.versions.clone());
            let known = &edits[self.unknown..];
            let took = |by: &pe_seams::EntryRef| known.iter().find(|e| e.0 == *by).map(|e| e.3);
            let now = Now {
                world: &world,
                settled: Frame(settled),
                last: Frame(self.stands.map_or(settled, |f| f.min(settled))),
                took: &took,
                me: self.keys.key(0),
                admin: self.admin,
                line: LINE,
                versions: &versions,
                domain: Some(DOMAIN),
            };
            let signs = p.tick(&now, asks);
            if self.refuses > 0 && signs.is_some() {
                self.refuses -= 1;
                p.not_taken(&now, Frame(at));
                return p.shown().expect("it is at it").1;
            }
            if matches!(signs, Some(Signs::Portion(_) | Signs::Edits(_))) {
                let hz = u64::from(self.w.rate().hz());
                assert!(self.last == 0 || at >= self.last + hz, "at {at}, within a second of {}", self.last);
                self.last = at;
            }
            match signs {
                None => {}
                Some(Signs::Portion(q)) => {
                    let label = q.edit.label.as_deref().expect("the others read what it is");
                    assert!(label.starts_with("Put back: the place around Mill as it was here, "), "{label}");
                    let is_it = q.ids.contains(&self.refused.0) && self.refused.1 > 0;
                    let by = match is_it {
                        true => self.chain.next(Class::Edit, Frame(at), q.edit.encode().into()).id(),
                        false => self.takes(at, &q.edit),
                    };
                    self.refused.1 -= usize::from(is_it);
                    self.edits.push((by, at, q.ids.clone(), !is_it));
                    let calls = Calls { by, cells: q.cells.clone(), ids: q.ids.clone() };
                    self.portions += 1;
                    if self.uncalled > 0 {
                        self.uncalled -= 1;
                        p.uncalled(Frame(at), calls);
                    } else {
                        self.calls_back(at, calls);
                        p.signed(Frame(at), vec![by]);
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
                            p.not_taken(&now, Frame(at));
                        }
                        None => {
                            self.calls_back(at, calls);
                            p.signed(Frame(at), vec![]);
                        }
                    }
                }
                Some(Signs::Edits(all)) => {
                    let by: Vec<_> = all.iter().map(|tx| self.takes(at, tx)).collect();
                    self.edits.extend(by.iter().map(|by| (*by, at, vec![], true)));
                    p.signed(Frame(at), by);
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

    /// What doesn't count is tried twice and then left out: it ends, says so, and the rest is there. Red without a limit.
    #[test]
    fn what_isn_t_taken_twice_is_left_out() {
        let mut r = Run::new("twice");
        r.refused.1 = usize::MAX;
        let mut p = PutBack::default();
        let (_, step) = r.puts_back(&mut p, 1_000);
        assert!(matches!(step, Step::Part(_)), "{step:?}");
        assert!((1..400).contains(&r.there()), "{}", r.there());
        assert_eq!(r.edits.iter().filter(|e| e.2.contains(&r.ids[0])).count(), 2);
    }

    /// Nothing settles, as while somebody comes back: all of it is there all the same, it says so, and another version can be looked at.
    /// Whoever leaves then reads that it isn't final. Once it settles, nothing is brought again. Red with a wait for that.
    #[test]
    fn it_goes_on_while_nothing_settles() {
        let mut r = Run::new("unsettled");
        r.late = u64::MAX;
        let mut p = PutBack::default();
        let (at, step) = r.puts_back(&mut p, 1_000);
        assert_eq!((step, r.there()), (Step::Done, 400));
        assert!(r.portions > 1 && p.open.len() == r.portions);
        r.tick(&mut p, at + 1, vec![Ask::Look(r.version)]);
        let (at, step) = r.until(&mut p, at + 1, |_, s| *s != Step::Opening);
        assert_eq!(step, Step::Ready { back: 0, gone: 0, skipped: 0 });
        let n = r.portions;
        r.late = 0;
        r.tick(&mut p, at + 1, vec![]);
        assert!(!p.is_unsure() && p.take_lines().is_empty());
        assert_eq!((r.portions, r.there()), (n, 400));

        let mut p = PutBack::default();
        (r.late, r.last) = (u64::MAX, 0);
        let all = r.ids.iter().map(|&x| Op::Delete { id: Target::Existing(x) }).collect();
        r.signs_edit(at + 2, all);
        r.puts_back(&mut p, at + 2);
        assert_eq!((p.leaves(), p.leaves()), (vec![UNSURE.to_string()], vec![]));
    }

    /// A portion is refused once it is settled, long after it said that all is back: it is brought once more, and nothing else is.
    /// Red with what became of it not looked at.
    #[test]
    fn what_is_refused_after_all_comes_once_more() {
        let mut r = Run::new("after-all");
        (r.late, r.refused.2) = (3_000, 1);
        let mut p = PutBack::default();
        let (at, step) = r.puts_back(&mut p, 1_000);
        assert_eq!((step, r.there()), (Step::Done, 400));
        let n = r.portions;
        let (at, _) = r.until(&mut p, at, |r, _| r.refused.2 == 0);
        assert!(r.there() < 400 && p.take_lines().is_empty());
        for k in 1..4_000 {
            r.tick(&mut p, at + k, vec![]);
            if !p.is_unsure() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!p.is_unsure() && p.take_lines().is_empty());
        assert_eq!((r.portions, r.there(), p.shown().unwrap().1), (n + 1, 400, Step::Done));
    }

    /// Somebody has crashed, so nothing gets final for everybody any more. All portions come, and each is looked at: one that is refused as the
    /// others settle it comes once more, and nothing is left to be sure of. Then the one who crashed is back, and what they did has a portion
    /// refused: that comes once more too. Red with the look only once it is final for everybody, and with none after the others have settled it.
    #[test]
    fn all_of_it_is_looked_at_though_somebody_has_crashed() {
        let mut r = Run::new("crashed");
        (r.late, r.stands, r.refused.2) = (3_000, Some(600), 1);
        let mut p = PutBack::default();
        let (mut at, step) = r.puts_back(&mut p, 1_000);
        assert_eq!((step, r.there()), (Step::Done, 400));
        let n = r.portions;
        assert!(n > 1);
        for more in 1..=2 {
            for _ in 0..8_000 {
                at += 1;
                r.tick(&mut p, at, vec![]);
                if r.refused.2 == 0 && r.portions == n + more && !p.is_unsure() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!((r.portions, r.there(), p.is_unsure()), (n + more, 400, false));
            assert_eq!(p.unsettled(), [n, 0], "nothing of it is final for the one who is gone");
            // They are back, and what they did comes before it.
            let other = r.edits.iter().find(|e| !e.2.contains(&r.ids[0])).expect("another portion");
            r.refused.0 = other.2[0];
            r.refused.2 = usize::from(more == 1);
        }
        assert!(p.take_lines().is_empty() && !p.is_idle());
        r.stands = None;
        r.tick(&mut p, at + 1, vec![]);
        assert_eq!(p.unsettled(), [0, 0]);
    }

    /// Before any of it is settled this machine takes over the others' world, which lacks one portion and says of none what became of it. The player
    /// reads how much is missing, once, and nothing is brought: somebody may have taken it out. Red with what was known before kept.
    #[test]
    fn what_the_others_world_lacks_is_named_after_going_over() {
        let mut r = Run::new("over");
        r.late = u64::MAX;
        let mut p = PutBack::default();
        let (at, step) = r.puts_back(&mut p, 1_000);
        assert_eq!((step, r.there()), (Step::Done, 400));
        let (n, lacks) = (r.portions, r.edits[1].2.clone());
        let ops = lacks.iter().map(|&x| Op::Delete { id: Target::Existing(x) }).collect();
        r.signs_edit(at + 1, ops);
        (r.late, r.unknown) = (0, r.edits.len());
        p.went_over();
        let mut lines = Vec::new();
        for k in 2..300 {
            r.tick(&mut p, at + k, vec![]);
            lines.extend(p.take_lines());
        }
        assert_eq!(lines.len(), 1, "{lines:?}");
        let says = format!("The place around Mill isn't completely back: {} things are missing.", lacks.len());
        assert!(lines[0].starts_with(&says) && lines[0].ends_with(&format!("Reason: {NOT_THERE}.")), "{lines:?}");
        assert_eq!((r.portions, r.there()), (n, 400 - lacks.len()));
        assert_eq!((p.unsettled(), p.shown().unwrap().1), ([0, 0], Step::Part(NOT_THERE.into())));
    }

    /// It is refused after all the second time too: the player reads how much is missing and where it still is, once, though they look at
    /// something else by then.
    #[test]
    fn what_is_refused_twice_after_all_is_named() {
        let mut r = Run::new("named");
        (r.late, r.refused.2) = (1_000, 2);
        let mut p = PutBack::default();
        let (mut at, step) = r.puts_back(&mut p, 1_000);
        assert_eq!(step, Step::Done);
        r.tick(&mut p, at + 1, vec![Ask::Look(r.version)]);
        let mut lines = Vec::new();
        for _ in 0..8_000 {
            at += 1;
            r.tick(&mut p, at + 1, vec![]);
            lines.extend(p.take_lines());
            if !p.is_unsure() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let gone = 400 - r.there();
        assert!(gone > 0 && !p.is_unsure());
        assert_eq!(lines.len(), 1, "{lines:?}");
        let says = format!("The place around Mill isn't completely back: {gone} things are missing. They're still in");
        assert!(lines[0].starts_with(&says) && lines[0].ends_with(&format!("Reason: {UNTAKEN}.")), "{lines:?}");
    }

    /// What the player reads, for one thing and for several.
    #[test]
    fn what_is_missing_and_what_stays_is_one_line() {
        let ids = |n: u128| (0..n).map(ObjectId::from_u128).collect::<BTreeSet<_>>();
        let line = |missing, stays| {
            let (since, name, why) = (Frame(0), "Mill".to_string(), "why".to_string());
            Lost { since, name, missing: ids(missing), stays: ids(stays), why }.line()
        };
        assert_eq!(
            [line(1, 0), line(0, 1), line(0, 3), line(12, 3)],
            [
                "The place around Mill isn't completely back: 1 thing is missing. It's still in the saved version under \
                 Domains. Reason: why.",
                "The place around Mill is back, but 1 newer thing that should have gone is still there. Reason: why.",
                "The place around Mill is back, but 3 newer things that should have gone are still there. Reason: why.",
                "The place around Mill isn't completely back: 12 things are missing, and 3 newer ones that should have \
                 gone are still there. The missing ones are still in the saved version under Domains. Reason: why.",
            ]
        );
    }

    /// Players change every thing of each portion before it is settled. Nothing is brought again, so what they did stays. Red with what is
    /// there taken as the sign that it wasn't refused.
    #[test]
    fn what_others_changed_before_it_settled_stays() {
        let mut r = Run::new("changed");
        r.late = 1_000;
        r.then = Some(|r, at, ids| {
            let ops = ids.iter().map(|&x| {
                let mut t = *r.w.store().get::<pe_sim::Transform>(x).expect("it is back");
                t.pos[1] += 3.0;
                let component = pe_sim::ComponentId::TRANSFORM;
                let row = pe_world::edit::Row { component, instance: 0, bytes: bytemuck::bytes_of(&t).to_vec() };
                Op::SetRow { id: Target::Existing(x), row }
            });
            let ops = ops.collect();
            r.signs_edit(at, ops);
        });
        let mut p = PutBack::default();
        let (at, step) = r.puts_back(&mut p, 1_000);
        assert_eq!(step, Step::Done);
        for k in 1..1_500 {
            r.tick(&mut p, at + k, vec![]);
        }
        assert!(!p.is_unsure());
        assert_eq!(r.edits.iter().map(|e| e.2.len()).sum::<usize>(), 400, "each came once");
        let up = |x: &&ObjectId| r.w.store().get::<pe_sim::Transform>(**x).is_some_and(|t| t.pos[1] > 2.0);
        assert_eq!(r.ids.iter().filter(up).count(), 400);
    }

    /// Before it is settled the player puts the place back to how it was just before. What is refused of the first press after that isn't
    /// brought any more: the later one counts.
    #[test]
    fn a_later_press_counts_for_what_the_first_one_left_open() {
        let mut r = Run::new("later");
        (r.late, r.refused.2) = (u64::MAX, 1);
        let mut p = PutBack::default();
        let (at, step) = r.puts_back(&mut p, 1_000);
        assert_eq!(step, Step::Done);
        let first = r.version;
        r.version = r.versions.list().unwrap().iter().map(|l| l.version).find(|v| *v != first).unwrap();
        let (at, step) = r.puts_back(&mut p, at + 1);
        assert_eq!((step, r.there()), (Step::Done, 0));
        let n = r.portions;
        r.late = 0;
        for k in 1..2_000 {
            r.tick(&mut p, at + k, vec![]);
            if !p.is_unsure() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!p.is_unsure() && p.take_lines().is_empty());
        assert_eq!((r.refused.2, r.portions, r.there()), (0, n, 0));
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
        assert!(!p.is_idle() && p.call.is_none());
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
