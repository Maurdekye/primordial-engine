//! (Regions, step 4) The admins' question before two histories are joined (app.md 4.1a; texts by @gnosarium-ux): somebody comes back after more than about a minute apart and built meanwhile, or a place gets its real state.
//!
//! - **What waits for a yes** says the course of the return ([`Course`]), and it has both sides' states.
//! - **A press** first keeps both versions on this machine ([`crate::home::sides`]) and only then signs the yes
//!   ([`pe_world::agreed`]). If they can't be kept, nothing is signed and the admin reads why; another admin can press on their machine.
//! - **"Later" is nothing at all.** The card stays, for every admin.
//! - **What is here has its end with the yes:** once that is settled, its state takes the place of the one that was kept before.
//!
//! The simulation's thread calls [`Joins::tick`] and never waits: each write is a thread's of its own.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pe_seams::{CellKey, Frame, MemberKey};
use pe_world::agreed::{Agreed, Agrees, Answer, Said, Whose};

use crate::home::Settings;
use crate::home::sides::{self, Kept, Side, Site, Unkept};
use crate::home::versions::{Version, Versions};
use crate::put_back::Ask;

/// How long until a full disk is tried again by itself.
const AGAIN: Duration = Duration::from_secs(30);
/// How long a signed yes is waited for before it counts as refused.
const UNHEARD: Duration = Duration::from_secs(60);
/// How long one isn't asked any more before it counts as joined: it may only be counted anew.
const GONE: Duration = Duration::from_secs(1);
/// How long a card stays once all is done.
const DONE_S: Duration = Duration::from_secs(60);

/// Which of the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Which {
    /// Those who came back, or the real state of the place.
    Theirs,
    /// Those who are here.
    Ours,
}

/// One matter that takes an admin's yes, by all it names, in order.
pub type Matter = Vec<Whose>;

/// What the card says of it. All of it comes from the two sides' notes, and nothing is computed for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Asking {
    pub matter: Matter,
    /// Who came back, or who has the real state.
    pub back: Vec<MemberKey>,
    /// The step at which the two parted, and when that was and when theirs ended, in seconds since 1970 by this machine's clock.
    pub parted: u64,
    pub parted_unix: u64,
    pub until_unix: u64,
    /// The cells that have to be worked out, as far as they are known.
    pub cells: Vec<CellKey>,
    /// Each place in it by its largest named thing, the largest first; empty for one without a name.
    pub places: Vec<String>,
    /// How many things each player made there, on each side.
    pub theirs: Vec<(MemberKey, u32)>,
    pub ours: Vec<(MemberKey, u32)>,
    /// The notes are coarse by now: the numbers are about right.
    pub about: bool,
    /// They can't be worked out together: one of the two stays.
    pub apart_for_good: bool,
    /// How far the working out is, in percent, once it began.
    pub worked: Option<u8>,
}

/// One side's state in the cells of a matter, as of its end.
pub enum SideNow {
    Here(Box<Side>),
    /// It is on its way.
    Coming,
    /// Nobody who is connected has it.
    Nobody,
}

/// The course of the returns, as far as the question needs it.
pub trait Course {
    fn asking(&self) -> Vec<Asking>;
    /// Before the yes ours is as of now, after it as of its frame.
    fn side(&self, matter: &Matter, which: Which) -> SideNow;
    /// Cells that weren't known at the yes and had to be worked out too, with what both sides have in them alone: theirs, then ours. They
    /// are added to the versions before the result goes in.
    fn grown(&self) -> Option<(Matter, Vec<CellKey>, [Side; 2])> {
        None
    }
    /// They are, or there are none here to add them to.
    fn has_grown(&self, matter: &Matter) {
        let _ = matter;
    }
}

/// Where the versions go.
#[derive(Clone)]
pub struct Place {
    pub versions: Versions,
    pub settings: Settings,
    /// The line and the seed the session's world was built with.
    pub built: (pe_seams::LineId, u64),
}

/// What an admin pressed on a card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    Says(Answer),
    /// After an error.
    TryAgain,
    /// While the other side is on its way.
    Cancel,
}

/// Where this machine's own part of it is.
enum Doing {
    /// Waiting for a side's state.
    Fetching,
    Saving(Receiver<Result<Kept, Unkept>>),
    /// Both are on the disk, and the yes is to be signed.
    Kept(Kept),
    /// The yes is on its way, since then.
    Signed(Kept, Instant),
    /// Ours is being written as of the yes.
    Ending(Receiver<Kept>),
    /// It is. The versions stay open until the two are joined: more cells may come to them.
    Ended(Kept),
    /// More cells are being added to both, and where it goes on then: signed at that time, or ended.
    Adding(Receiver<(Kept, Option<Unkept>)>, Option<Instant>),
    Failed(Unkept, Instant),
    Over,
}

struct Own {
    answer: Answer,
    doing: Doing,
    /// They gave another answer than the one that is signed. The versions that are kept do for that one too.
    again: bool,
    /// The cells that were added to the versions, or tried to.
    added: Vec<CellKey>,
    /// They couldn't be: the player reads why, once.
    lacks: Option<Unkept>,
}

impl Own {
    fn new(answer: Answer) -> Own {
        Own { answer, doing: Doing::Fetching, again: false, added: Vec::new(), lacks: None }
    }

    /// Whether what counts by now is an answer to this one: a yes to joining is none once they said which of the two stays.
    fn is_heard(&self, said: &Said) -> bool {
        self.answer == Answer::Join || said.answer != Answer::Join
    }
}

/// What a card shows of where the matter is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nobody said yes.
    Open,
    Waiting,
    Saving,
    Full,
    Failed(String),
    Agreed {
        by: MemberKey,
        answer: Answer,
        worked: Option<u8>,
    },
    /// By the word that counted.
    Done {
        by: MemberKey,
        answer: Answer,
    },
}

/// One card, for whoever shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub asking: Asking,
    pub step: Step,
}

/// The questions of this session.
#[derive(Default)]
pub struct Joins {
    own: BTreeMap<Matter, Own>,
    /// Those that were agreed to and aren't asked any more, and since when. They are done after [`GONE`].
    done: BTreeMap<Matter, (Asking, Said, Instant)>,
    agreed_before: BTreeMap<Matter, (Asking, Said)>,
    /// Those whose card was there at the last look.
    seen: BTreeSet<Matter>,
}

/// What every one of them is told, and what this machine signs.
pub struct Told {
    pub cards: Vec<Card>,
    pub signs: Vec<Agrees>,
    /// A line for each card that is new.
    pub news: Vec<String>,
}

/// What [`Joins::tick`] goes by.
pub struct Now<'a> {
    pub at: Instant,
    /// Everything up to here is settled.
    pub settled: Frame,
    /// What the world has of a yes.
    pub agreed: &'a dyn Fn(&Whose) -> Option<Agreed>,
    /// This machine's player, and whether they are an admin now.
    pub me: MemberKey,
    pub admin: bool,
    pub place: &'a Place,
}

/// The word that counts for all of a matter: one that isn't named in any yes still waits.
fn word(matter: &Matter, agreed: &dyn Fn(&Whose) -> Option<Agreed>) -> Option<Said> {
    let all: Option<Vec<_>> = matter.iter().map(|w| agreed(w)?.counts().copied()).collect();
    all?.into_iter().max_by_key(|s| s.at)
}

impl Joins {
    pub fn tick(&mut self, course: &dyn Course, now: &Now<'_>, presses: Vec<(Matter, Press)>) -> Told {
        let asking = course.asking();
        for (matter, press) in presses {
            let is_asked = asking.iter().any(|a| a.matter == matter);
            if !now.admin || !is_asked {
                continue;
            }
            match press {
                Press::Says(answer) => {
                    let own = self.own.entry(matter).or_insert(Own::new(answer));
                    match own.doing {
                        Doing::Failed(..) | Doing::Over => *own = Own::new(answer),
                        // A second press while the first is at it changes nothing.
                        _ if own.answer == answer => {}
                        // It may turn out only after a yes that the two can't be joined.
                        Doing::Fetching | Doing::Saving(_) | Doing::Kept(_) => own.answer = answer,
                        _ => (own.answer, own.again) = (answer, true),
                    }
                }
                Press::TryAgain => {
                    if let Some(own) = self.own.get_mut(&matter).filter(|o| matches!(o.doing, Doing::Failed(..))) {
                        own.doing = Doing::Fetching;
                    }
                }
                Press::Cancel => {
                    if matches!(self.own.get(&matter), Some(Own { doing: Doing::Fetching, .. })) {
                        self.own.remove(&matter);
                    }
                }
            }
        }

        let (mut signs, mut cards, mut news) = (Vec::new(), Vec::new(), Vec::new());
        self.seen.retain(|m| asking.iter().any(|a| a.matter == *m));
        for a in &asking {
            let said = word(&a.matter, now.agreed);
            self.done.remove(&a.matter);
            if let Some(own) = self.own.get_mut(&a.matter) {
                go_on(own, a, course, now, &mut signs);
                news.extend(own.lacks.take().map(|why| {
                    let why = match why {
                        Unkept::Full => "this PC's disk is full".into(),
                        Unkept::Other(e) => e,
                    };
                    format!("The two versions saved on this PC lack some places that are joined as well: {why}.")
                }));
            }
            // A yes to joining what can't be joined joins nothing.
            match said.filter(|s| !(a.apart_for_good && s.answer == Answer::Join)) {
                Some(said) => drop(self.agreed_before.insert(a.matter.clone(), (a.clone(), said))),
                None => drop(self.agreed_before.remove(&a.matter)),
            }
            let own = self.own.get(&a.matter);
            let (doing, said) = (own.map(|o| &o.doing), said.filter(|s| own.is_none_or(|o| o.is_heard(s))));
            let step = match (doing, said) {
                // What is said counts for the card, but for the saving that is still under way here.
                (Some(Doing::Saving(_)), _) => Step::Saving,
                (_, Some(s)) => Step::Agreed { by: s.by, answer: s.answer, worked: a.worked },
                (Some(Doing::Fetching), None) => Step::Waiting,
                (
                    Some(Doing::Kept(_) | Doing::Signed(..) | Doing::Ending(_) | Doing::Ended(_) | Doing::Adding(..)),
                    None,
                ) => Step::Saving,
                (Some(Doing::Failed(Unkept::Full, _)), None) => Step::Full,
                (Some(Doing::Failed(Unkept::Other(e), _)), None) => Step::Failed(e.clone()),
                (Some(Doing::Over) | None, None) => Step::Open,
            };
            // One that was agreed to before this player came in is no news.
            if self.seen.insert(a.matter.clone()) && step == Step::Open {
                news.extend(is_new(a, now));
            }
            cards.push(Card { asking: a.clone(), step });
        }
        // What was agreed to and isn't asked any more is joined.
        let over = std::mem::take(&mut self.agreed_before);
        for (matter, (a, said)) in over {
            match asking.iter().any(|x| x.matter == matter) {
                true => drop(self.agreed_before.insert(matter, (a, said))),
                false => drop(self.done.insert(matter, (a, said, now.at))),
            }
        }
        // One whose versions are still being written stays until they are.
        let gone = |at: &Instant| now.at.saturating_duration_since(*at);
        self.own.retain(|m, o| {
            let asked = asking.iter().any(|a| a.matter == *m) || self.done.get(m).is_some_and(|d| gone(&d.2) < GONE);
            asked
                || match &o.doing {
                    Doing::Ending(rx) => matches!(rx.try_recv(), Err(TryRecvError::Empty)),
                    Doing::Adding(rx, _) => matches!(rx.try_recv(), Err(TryRecvError::Empty)),
                    _ => false,
                }
        });
        self.done.retain(|_, (_, _, at)| gone(at) < DONE_S);
        cards.extend(self.done.values().map(|(a, said, at)| {
            let (by, answer) = (said.by, said.answer);
            let step =
                if gone(at) < GONE { Step::Agreed { by, answer, worked: a.worked } } else { Step::Done { by, answer } };
            Card { asking: a.clone(), step }
        }));
        Told { cards, signs, news }
    }

    /// The yes about `matter` couldn't be signed now: the next [`Self::tick`] says it again.
    pub fn unsigned(&mut self, matter: &Matter) {
        if let Some(own) = self.own.get_mut(matter) {
            own.doing = match std::mem::replace(&mut own.doing, Doing::Over) {
                Doing::Signed(kept, _) => Doing::Kept(kept),
                same => same,
            };
        }
    }

    /// Whether there is nothing to do while nothing is asked.
    pub fn idle(&self) -> bool {
        self.own.is_empty() && self.done.is_empty() && self.agreed_before.is_empty() && self.seen.is_empty()
    }

    /// More cells had to be worked out than were known at the yes: they are added to the versions kept here, on a thread. Whether that is
    /// done, or none are kept here. Until then it is asked again.
    pub fn grew(&mut self, matter: &Matter, cells: &[CellKey], [theirs, ours]: [Side; 2]) -> bool {
        let Some(own) = self.own.get_mut(matter) else { return true };
        let (mut kept, then) = match std::mem::replace(&mut own.doing, Doing::Over) {
            Doing::Signed(kept, since) if own.added != cells => (kept, Some(since)),
            Doing::Ended(kept) if own.added != cells => (kept, None),
            same => {
                own.doing = same;
                return !matches!(own.doing, Doing::Saving(_) | Doing::Kept(_) | Doing::Ending(_) | Doing::Adding(..));
            }
        };
        own.added = cells.to_vec();
        let (tx, rx) = channel();
        let cells = own.added.clone();
        std::thread::spawn(move || {
            let e = kept.grew(&cells, &theirs, &ours).err();
            if let Some(e) = &e {
                crate::err!("versions: {} places more couldn't be added to what was kept: {e:?}", cells.len());
            }
            let _ = tx.send((kept, e));
        });
        own.doing = Doing::Adding(rx, then);
        false
    }
}

/// What a player reads as a card comes up: admins, and whoever came back.
fn is_new(a: &Asking, now: &Now<'_>) -> Option<String> {
    let own = a.back.contains(&now.me);
    match a.matter.first()? {
        Whose::Return { .. } if own && now.admin => {
            Some("What you built while apart waits for your answer. See Domains.".into())
        }
        Whose::Return { .. } if own => Some("What you built while apart waits for an admin.".into()),
        Whose::Return { .. } if now.admin => {
            let back = names(&a.back.iter().map(name).collect::<Vec<_>>());
            Some(format!("{back} built while apart from you. See Domains."))
        }
        Whose::Place { .. } if now.admin => Some("A place has two versions. See Domains.".into()),
        Whose::Places { .. } if now.admin => match a.places.len() {
            0 | 1 => Some("A place has two versions. See Domains.".into()),
            n => Some(format!("{n} places have two versions. See Domains.")),
        },
        _ => None,
    }
}

/// The next step of what this machine does for `a`, whose answer its player gave.
fn go_on(own: &mut Own, a: &Asking, course: &dyn Course, now: &Now<'_>, signs: &mut Vec<Agrees>) {
    let doing = match std::mem::replace(&mut own.doing, Doing::Over) {
        Doing::Signed(kept, _) | Doing::Ended(kept) if own.again => {
            own.again = false;
            Doing::Kept(kept)
        }
        same => same,
    };
    match doing {
        Doing::Fetching => {
            let sides = (course.side(&a.matter, Which::Theirs), course.side(&a.matter, Which::Ours));
            own.doing = match sides {
                (SideNow::Here(theirs), SideNow::Here(ours)) => save(now.place.clone(), a, *theirs, *ours),
                _ => Doing::Fetching,
            };
        }
        Doing::Saving(rx) => {
            own.doing = match rx.try_recv() {
                Err(TryRecvError::Empty) => Doing::Saving(rx),
                Ok(Ok(kept)) => sign(own.answer, kept, a, now, signs),
                Ok(Err(e)) => Doing::Failed(e, now.at),
                Err(TryRecvError::Disconnected) => {
                    Doing::Failed(Unkept::Other("the thread that saves them has ended".into()), now.at)
                }
            };
        }
        Doing::Kept(kept) => own.doing = sign(own.answer, kept, a, now, signs),
        Doing::Signed(mut kept, since) => {
            let said = word(&a.matter, now.agreed).filter(|s| own.is_heard(s));
            // It was refused, as from somebody who is no admin any more by then: the question stands again.
            if said.is_none() && now.at.saturating_duration_since(since) >= UNHEARD {
                return;
            }
            let settled = said.is_some_and(|s| s.at < now.settled);
            own.doing = match settled.then(|| course.side(&a.matter, Which::Ours)) {
                Some(SideNow::Here(ours)) => {
                    let (tx, rx) = channel();
                    std::thread::spawn(move || {
                        if let Err(e) = kept.ours_ended(&ours) {
                            crate::err!("versions: what was here is kept as of just before the yes: {e:?}");
                        }
                        let _ = tx.send(kept);
                    });
                    Doing::Ending(rx)
                }
                _ => Doing::Signed(kept, since),
            };
        }
        Doing::Ending(rx) => {
            own.doing = match rx.try_recv() {
                Err(TryRecvError::Empty) => Doing::Ending(rx),
                Ok(kept) => Doing::Ended(kept),
                Err(TryRecvError::Disconnected) => Doing::Over,
            };
        }
        Doing::Adding(rx, then) => {
            own.doing = match rx.try_recv() {
                Err(TryRecvError::Empty) => Doing::Adding(rx, then),
                Ok((kept, lacks)) => {
                    own.lacks = lacks;
                    match then {
                        Some(since) => Doing::Signed(kept, since),
                        None => Doing::Ended(kept),
                    }
                }
                Err(TryRecvError::Disconnected) => Doing::Over,
            };
        }
        Doing::Failed(Unkept::Full, since) if now.at.saturating_duration_since(since) >= AGAIN => {
            own.doing = Doing::Fetching;
        }
        same => own.doing = same,
    }
}

/// Both are on the disk. Whoever pressed may not be an admin any more: then nothing is signed, also not later, and the versions stay.
fn sign(answer: Answer, kept: Kept, a: &Asking, now: &Now<'_>, signs: &mut Vec<Agrees>) -> Doing {
    if !now.admin {
        return Doing::Over;
    }
    signs.push(Agrees { answer, to: a.matter.clone() });
    Doing::Signed(kept, now.at)
}

/// Both are written on a thread of their own.
fn save(place: Place, a: &Asking, theirs: Side, ours: Side) -> Doing {
    let (tx, rx) = channel();
    let (cells, parted) = (a.cells.clone(), a.parted);
    let name = a.places.first().cloned().unwrap_or_default();
    std::thread::spawn(move || {
        let site = Site { settings: &place.settings, built: place.built, cells, parted, name };
        let _ = tx.send(sides::save(&place.versions, &site, &theirs, &ours));
    });
    Doing::Saving(rx)
}

#[derive(Default)]
struct Inner {
    cards: Vec<Card>,
    /// This player, and every admin who is here.
    me: Option<MemberKey>,
    admins: Vec<MemberKey>,
    presses: Vec<(Matter, Press)>,
    /// A place that is put back ([`crate::put_back`]), and what was asked for it.
    back: Option<(Version, crate::put_back::Step)>,
    asks: Vec<Ask>,
}

/// The cards and the presses, shared between the simulation and the menu.
#[derive(Clone, Default)]
pub struct Question(Arc<Mutex<Inner>>);

impl Question {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What each card says at `now`, in seconds since 1970. Those that say nothing to this player aren't among them.
    pub fn texts(&self, now: u64) -> Vec<(Matter, Text)> {
        let g = self.lock();
        let Some(me) = g.me else { return Vec::new() };
        let all = g.cards.iter().map(|c| (c.asking.matter.clone(), c.text(me, &g.admins, now)));
        all.filter(|(_, t)| !t.title.is_empty()).collect()
    }

    /// Whether one of them waits for this player's answer.
    pub fn waits(&self) -> bool {
        let g = self.lock();
        let admin = g.me.is_some_and(|me| g.admins.contains(&me));
        admin && g.cards.iter().any(|c| matches!(c.step, Step::Open | Step::Full | Step::Failed(_)))
    }

    /// The place that is put back, or looked at for that.
    pub fn back(&self) -> Option<(Version, crate::put_back::Step)> {
        self.lock().back.clone()
    }

    pub fn ask(&self, ask: Ask) {
        self.lock().asks.push(ask);
    }

    /// The simulation's side of both.
    pub fn take_asks(&self) -> Vec<Ask> {
        std::mem::take(&mut self.lock().asks)
    }

    pub fn set_back(&self, back: Option<(Version, crate::put_back::Step)>) {
        self.lock().back = back;
    }

    pub fn press(&self, matter: Matter, press: Press) {
        self.lock().presses.push((matter, press));
    }

    /// The simulation's side: the presses since the last call.
    pub fn take_presses(&self) -> Vec<(Matter, Press)> {
        std::mem::take(&mut self.lock().presses)
    }

    pub fn set_cards(&self, cards: Vec<Card>, me: MemberKey, admins: Vec<MemberKey>) {
        let mut g = self.lock();
        (g.cards, g.me, g.admins) = (cards, Some(me), admins);
    }

    /// What each card is about, for tests of whole games.
    #[cfg(test)]
    pub(crate) fn cards(&self) -> Vec<Card> {
        self.lock().cards.clone()
    }

    /// A new session: nothing waits.
    pub fn clear(&self) {
        *self.lock() = Inner::default();
    }
}

/// What a card says and offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Text {
    pub title: String,
    /// Two lines in each: what is so, and what more there is to it.
    pub rows: Vec<[String; 2]>,
    /// What a press does, said once for all cards.
    pub note: &'static str,
    /// All of them are held until they fill, but for [`Press::TryAgain`] and [`Press::Cancel`].
    pub buttons: Vec<(Press, String)>,
}

fn name(k: &MemberKey) -> String {
    crate::player_name::seen(*k).unwrap_or_else(|| crate::people_page::name(k))
}

/// What **Join them** does.
const JOIN_SAYS: &str = "Hold Join them until it fills. What everybody did is worked out again together, in the order it happened. \
                         Some of it may not count any more, and things may end up elsewhere. Both versions are saved first, and an \
                         admin can put a place back to either. The longer you wait, the more there is to join.";
/// What the two other buttons do.
const KEEP_SAYS: &str = "Hold a button until it fills. Both versions are saved first.";

fn row(a: impl Into<String>, b: impl Into<String>) -> [String; 2] {
    [a.into(), b.into()]
}

/// Three names at the most, then how many others.
pub(crate) fn names(all: &[String]) -> String {
    match all {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, c, rest @ ..] => {
            let more = rest.len();
            format!("{a}, {b}, {c} and {more} other{}", if more == 1 { "" } else { "s" })
        }
    }
}

/// A span in the largest unit that fits.
fn span(s: u64) -> String {
    match s {
        0..60 => format!("{s} s"),
        60..5_400 => format!("{} min", (s + 30) / 60),
        5_400..129_600 => format!("{} h", (s + 1_800) / 3_600),
        _ => format!("{} days", (s + 43_200) / 86_400),
    }
}

fn things(n: u32, about: bool) -> String {
    let about = if about { "about " } else { "" };
    format!("{about}{n} thing{} made", if n == 1 { "" } else { "s" })
}

impl Card {
    /// The card for `me` at `now`, in seconds since 1970, with everybody who is an admin and here.
    pub fn text(&self, me: MemberKey, admins: &[MemberKey], now: u64) -> Text {
        let admin = admins.contains(&me);
        let a = &self.asking;
        let place = matches!(a.matter.first(), Some(Whose::Place { .. } | Whose::Places { .. }));
        let own = a.back.contains(&me);
        let back = names(&a.back.iter().map(name).collect::<Vec<_>>());
        let named = a.places.first().filter(|n| !n.is_empty()).map(|n| format!("the place around {n}"));
        let around = named.unwrap_or_else(|| "a place here".into());
        // What one person brought is one question, however many places it is.
        let around = if place && a.places.len() > 1 { format!("{} places", a.places.len()) } else { around };
        if !admin {
            let what = match (place, own) {
                (true, _) => format!("Two versions of {around} wait"),
                (false, true) => "What you built while apart waits".into(),
                (false, false) => format!("{back}'s version waits"),
            };
            let lost = if own && !place { "Nothing is lost" } else { "" };
            let nobody = if admins.is_empty() { "No admin is here" } else { "" };
            let rows = if lost.is_empty() { row(nobody, "") } else { row(lost, nobody) };
            let rows = if rows[0].is_empty() { vec![] } else { vec![rows] };
            return match self.step {
                Step::Done { .. } | Step::Agreed { .. } => Text::default(),
                _ => Text { title: format!("{what} for an admin"), rows, ..Text::default() },
            };
        }
        // Who made something here, the reader first, by "you".
        let here_too = a.ours.iter().any(|(k, _)| *k == me);
        let mut ours: Vec<String> = a.ours.iter().filter(|(k, _)| *k != me).map(|(k, _)| name(k)).collect();
        ours.sort();
        if here_too {
            ours.insert(0, "You".into());
        }
        let ours_who = if ours.is_empty() { "Here".to_string() } else { names(&ours) };
        let theirs_who = if own { "You".to_string() } else { back.clone() };
        let (theirs_n, ours_n) = (a.theirs.iter().map(|x| x.1).sum::<u32>(), a.ours.iter().map(|x| x.1).sum::<u32>());

        let title = match (place, own) {
            (true, _) => format!("Two versions of {around}"),
            (false, true) => "You were apart from the others and built meanwhile".to_string(),
            (false, false) => {
                format!("{back} {} apart and built meanwhile", if a.back.len() == 1 { "was" } else { "were" })
            }
        };
        let mut rows = Vec::new();
        if place {
            let changed = span(now.saturating_sub(a.parted_unix));
            rows.push(row(
                format!("{back} brought the latest from before"),
                format!("It was changed here for {changed}"),
            ));
            rows.push(row(format!("{ours_who}: {}", things(ours_n, a.about)), ""));
        } else {
            let long = span(a.until_unix.saturating_sub(a.parted_unix));
            let where_ = match (a.places.len(), a.places.first().filter(|n| !n.is_empty())) {
                (0 | 1, _) => format!("At {around}"),
                (n, None) => format!("In {n} places"),
                (n, Some(named)) => format!("In {n} places, the largest around {named}"),
            };
            rows.push(row(format!("Apart for {long}, until {} ago", span(now.saturating_sub(a.until_unix))), where_));
            rows.push(row(
                format!("{theirs_who}: {}", things(theirs_n, a.about)),
                format!("{ours_who}: {}", things(ours_n, a.about)),
            ));
        }

        let (mut buttons, mut note) = (Vec::new(), "");
        let theirs_s = if own { "yours".to_string() } else { format!("{back}'s") };
        let version = if own { "your version".to_string() } else { format!("{back}'s version") };
        let mut ask = |rows: &mut Vec<[String; 2]>| {
            if a.apart_for_good {
                rows.push(row("These can't be joined", "One stays, and the other is saved"));
                buttons.push((Press::Says(Answer::KeepTheirs), format!("Keep {theirs_s}")));
                let ours = if own { "Keep theirs" } else { "Keep what is here" };
                buttons.push((Press::Says(Answer::KeepOurs), ours.into()));
                note = KEEP_SAYS;
            } else {
                buttons.push((Press::Says(Answer::Join), "Join them".into()));
                note = JOIN_SAYS;
            }
        };
        match &self.step {
            Step::Open => ask(&mut rows),
            Step::Waiting => {
                rows.push(row(format!("Waiting for {version}"), "It goes on when anybody who has it is here"));
                buttons.push((Press::Cancel, "Cancel".into()));
            }
            Step::Saving => rows.push(row("Saving both versions…", "")),
            Step::Full => {
                rows.push(row("Both versions can't be saved: this PC's disk is full", "Nothing was joined"));
                if admins.iter().any(|k| *k != me) {
                    rows.push(row("Another admin can press on their PC instead", ""));
                }
                buttons.push((Press::TryAgain, "Try again".into()));
            }
            Step::Failed(why) => {
                rows.push(row("Both versions couldn't be saved. Nothing was joined", why.clone()));
                buttons.push((Press::TryAgain, "Try again".into()));
            }
            Step::Agreed { by, answer, worked } => {
                let who = if *by == me { "You agreed".to_string() } else { format!("{} agreed", name(by)) };
                match (answer, a.apart_for_good) {
                    // Somebody said yes before it was known that they can't be.
                    (Answer::Join, true) => {
                        rows.push(row(who, ""));
                        ask(&mut rows);
                    }
                    (Answer::Join, false) => rows.push(row(who, format!("Joining: {}%", worked.unwrap_or(0)))),
                    (Answer::KeepTheirs, _) => rows.push(row(who, format!("{} stays", capital(&version)))),
                    (Answer::KeepOurs, _) => rows.push(row(who, "What is here stays")),
                }
            }
            Step::Done { by, answer } => {
                let on = if *by == me { "on this PC".to_string() } else { format!("on {}'s PC", name(by)) };
                let version = capital(&version);
                rows.push(match answer {
                    Answer::Join => row("Joined", format!("Both versions are saved under Domains, {on}")),
                    Answer::KeepTheirs => {
                        row(format!("{version} is here now"), format!("The other is saved under Domains, {on}"))
                    }
                    Answer::KeepOurs => row("What was here stayed", format!("{version} is saved under Domains, {on}")),
                });
            }
        }
        Text { title, rows, note, buttons }
    }
}

fn capital(s: &str) -> String {
    crate::leave::capitalized(s.to_string())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;

    use pe_seams::{EntryRef, Hash, LineId, Pos};

    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const SAM: MemberKey = MemberKey([2; 32]);
    const ANA: MemberKey = MemberKey([3; 32]);
    const LINE: LineId = LineId(Hash([4; 32]));

    fn matter() -> Matter {
        vec![Whose::Return { who: ANA, began: Frame(50) }]
    }

    fn asking() -> Asking {
        Asking {
            matter: matter(),
            back: vec![ANA],
            parted: 40,
            parted_unix: 1_000,
            until_unix: 11_800,
            cells: vec![CellKey { level: -5, c: [0, 0, 0] }],
            places: vec!["Harbour gate".into(), String::new(), "Mill".into()],
            theirs: vec![(ANA, 60)],
            ours: vec![(ME, 5), (SAM, 7)],
            ..Asking::default()
        }
    }

    /// A course with one question, whose sides are here or not.
    struct Fake {
        asks: RefCell<Vec<Asking>>,
        theirs_here: RefCell<bool>,
        asked_ours: RefCell<u32>,
    }

    impl Course for Fake {
        fn asking(&self) -> Vec<Asking> {
            self.asks.borrow().clone()
        }
        fn side(&self, _: &Matter, which: Which) -> SideNow {
            if which == Which::Theirs && !*self.theirs_here.borrow() {
                return SideNow::Coming;
            }
            *self.asked_ours.borrow_mut() += u32::from(which == Which::Ours);
            let c = pe_world::test_util::big_home(3, 0, 0);
            let w = pe_world::preset::home::home_on(LINE, 5, pe_world::BlobStore::default(), Pos::ORIGIN, &c);
            let state = sides::state(&w.unwrap().world, None);
            SideNow::Here(Box::new(Side { state, people: vec![], until: 9, removed: vec![] }))
        }
    }

    struct Run {
        dir: PathBuf,
        joins: Joins,
        course: Fake,
        place: Place,
        agreed: BTreeMap<Whose, Agreed>,
        settled: Frame,
        admin: bool,
        at: Instant,
    }

    impl Run {
        fn new(name: &str) -> Run {
            let dir = std::env::temp_dir().join(format!("pe-joining-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Run {
                joins: Joins::default(),
                course: Fake {
                    asks: RefCell::new(vec![asking()]),
                    theirs_here: RefCell::new(true),
                    asked_ours: RefCell::default(),
                },
                place: Place {
                    versions: Versions::at(dir.clone()),
                    settings: Settings { domain: Some([7; 16]), ..Settings::default() },
                    built: (LINE, 5),
                },
                dir,
                agreed: BTreeMap::new(),
                settled: Frame(0),
                admin: true,
                at: Instant::now(),
            }
        }

        fn tick(&mut self, presses: Vec<(Matter, Press)>) -> (Step, Vec<Agrees>) {
            let agreed = |w: &Whose| self.agreed.get(w).copied();
            let now = Now {
                at: self.at,
                settled: self.settled,
                agreed: &agreed,
                me: ME,
                admin: self.admin,
                place: &self.place,
            };
            let told = self.joins.tick(&self.course, &now, presses);
            assert_eq!(told.cards.len(), 1);
            (told.cards[0].step.clone(), told.signs)
        }

        /// Until the thread that writes is done.
        fn until(&mut self, done: impl Fn(&Step, &[Agrees]) -> bool) -> (Step, Vec<Agrees>) {
            for _ in 0..6_000 {
                let (step, signs) = self.tick(vec![]);
                if done(&step, &signs) {
                    return (step, signs);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("it never came to that");
        }

        fn says(&mut self, by: MemberKey, at: u64) {
            let said = Said { answer: Answer::Join, by, at: Frame(at), entry: EntryRef(Hash([6; 32])) };
            self.agreed.insert(matter()[0], Agreed { join: Some(said), keep: None });
        }

        fn stays(&mut self, by: MemberKey, at: u64) {
            let said = Said { answer: Answer::KeepOurs, by, at: Frame(at), entry: EntryRef(Hash([7; 32])) };
            self.agreed.get_mut(&matter()[0]).expect("a yes before").keep = Some(said);
        }

        fn doing(&self) -> Option<&Doing> {
            self.joins.own.get(&matter()).map(|o| &o.doing)
        }

        fn versions(&self) -> usize {
            self.place.versions.list().unwrap().len()
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const YES: Press = Press::Says(Answer::Join);

    /// The yes is signed once, and only when both versions are on the disk: not while a side is on its way, not twice for two presses.
    /// Once it is settled, what is here is written again as of then. Red with the yes signed at the press.
    #[test]
    fn a_yes_is_signed_once_both_versions_are_kept() {
        let mut r = Run::new("signed");
        assert_eq!(r.tick(vec![]), (Step::Open, vec![]));
        *r.course.theirs_here.borrow_mut() = false;
        assert_eq!(r.tick(vec![(matter(), YES)]), (Step::Waiting, vec![]));
        assert_eq!((r.tick(vec![(matter(), YES)]), r.versions()), ((Step::Waiting, vec![]), 0));
        assert_eq!(r.tick(vec![(matter(), Press::Cancel)]).0, Step::Open);
        r.tick(vec![(matter(), YES)]);
        *r.course.theirs_here.borrow_mut() = true;
        assert_eq!(r.tick(vec![]), (Step::Saving, vec![]), "neither is kept yet");
        let (_, signs) = r.until(|_, signs| !signs.is_empty());
        assert_eq!(signs, [Agrees { answer: Answer::Join, to: matter() }]);
        assert_eq!(r.versions(), 2);
        assert_eq!(r.tick(vec![(matter(), YES)]), (Step::Saving, vec![]), "it is on its way");
        r.at += UNHEARD - Duration::from_secs(1);
        assert_eq!(r.tick(vec![]).0, Step::Saving);

        r.says(ME, 70);
        let asked = *r.course.asked_ours.borrow();
        let (step, signs) = r.tick(vec![]);
        assert_eq!((step, signs.len()), (Step::Agreed { by: ME, answer: Answer::Join, worked: None }, 0));
        assert_eq!(*r.course.asked_ours.borrow(), asked, "it isn't settled yet");
        r.settled = Frame(71);
        r.tick(vec![]);
        assert_eq!(*r.course.asked_ours.borrow(), asked + 1);
        for _ in 0..200 {
            assert!(r.tick(vec![]).1.is_empty());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!((*r.course.asked_ours.borrow(), r.versions()), (asked + 1, 2));
    }

    /// A full disk, or another error: nothing is signed, the admin reads why, and it goes on at a press. "Later" and a guest's press do
    /// nothing. Red with a yes signed after an error.
    #[test]
    fn without_both_versions_nothing_is_signed() {
        let mut r = Run::new("unkept");
        r.admin = false;
        assert_eq!(r.tick(vec![(matter(), YES)]), (Step::Open, vec![]), "a guest's press");
        r.admin = true;
        r.place.settings.domain = None;
        r.tick(vec![(matter(), YES)]);
        let (step, signs) = r.until(|step, _| matches!(step, Step::Failed(_)));
        assert!(signs.is_empty() && r.versions() == 0, "{step:?}");
        r.place.settings.domain = Some([7; 16]);
        assert!(matches!(r.tick(vec![]).0, Step::Failed(_)), "it waits for a press");
        r.tick(vec![(matter(), Press::TryAgain)]);
        assert_eq!(r.until(|_, signs| !signs.is_empty()).1.len(), 1);

        // One that agreement didn't take is signed at the next look, but not by somebody who is no admin any more.
        r.joins.unsigned(&matter());
        assert_eq!(r.tick(vec![]).1.len(), 1);
        r.joins.unsigned(&matter());
        r.admin = false;
        assert_eq!(r.tick(vec![]), (Step::Open, vec![]));
        r.admin = true;
        assert_eq!(r.tick(vec![]), (Step::Open, vec![]));

        // One that was signed and that the world refused: the question stands again.
        let mut refused = Run::new("refused");
        refused.tick(vec![(matter(), YES)]);
        refused.until(|_, signs| !signs.is_empty());
        refused.at += UNHEARD;
        refused.tick(vec![]);
        assert_eq!(refused.tick(vec![]), (Step::Open, vec![]));

        // A full disk is tried again by itself.
        let mut own = Own { doing: Doing::Failed(Unkept::Full, r.at), ..Own::new(Answer::Join) };
        let agreed = |_: &Whose| None;
        let mut now = Now { at: r.at, settled: Frame(0), agreed: &agreed, me: ME, admin: true, place: &r.place };
        go_on(&mut own, &asking(), &r.course, &now, &mut vec![]);
        assert!(matches!(own.doing, Doing::Failed(Unkept::Full, _)));
        now.at += AGAIN;
        go_on(&mut own, &asking(), &r.course, &now, &mut vec![]);
        assert!(matches!(own.doing, Doing::Fetching));
    }

    /// Another admin was first: the card says so, without an error, also for one who pressed at the same moment, whose versions stay.
    /// Once it isn't asked any more it is done, and the card goes after a minute.
    #[test]
    fn another_admin_was_first() {
        let mut r = Run::new("first");
        r.tick(vec![(matter(), YES)]);
        r.says(SAM, 60);
        r.settled = Frame(90);
        let agreed = Step::Agreed { by: SAM, answer: Answer::Join, worked: None };
        assert_eq!(r.until(|step, _| *step != Step::Saving).0, agreed);
        assert_eq!(r.versions(), 2);
        r.course.asks.borrow_mut()[0].worked = Some(40);
        let (step, _) = r.tick(vec![]);
        let text = Card { asking: r.course.asks.borrow()[0].clone(), step }.text(ME, &[ME, SAM], 12_000);
        assert!(text.buttons.is_empty() && text.rows.last().unwrap()[1] == "Joining: 40%", "{text:?}");
        assert!(
            text.rows.last().unwrap()[0].ends_with(" agreed") && !text.rows.last().unwrap()[0].starts_with("You"),
            "{text:?}"
        );
        r.course.asks.borrow_mut().clear();
        assert!(matches!(r.tick(vec![]).0, Step::Agreed { worked: Some(40), .. }), "it may come up again");
        r.at += GONE;
        assert_eq!(r.tick(vec![]).0, Step::Done { by: SAM, answer: Answer::Join });
        r.at += DONE_S;
        let now = Now { at: r.at, settled: Frame(90), agreed: &|_| None, me: ME, admin: true, place: &r.place };
        assert_eq!(r.joins.tick(&r.course, &now, vec![]).cards, []);
    }

    /// They agreed to join the two, and then it turns out that these can't be: whoever said yes says which one stays, from the versions that
    /// are kept already, also while those are being written. Nothing says "Joined" in between, though the card was away for a tick. Red
    /// with a second press that changes nothing, and with any yes counted as joined.
    #[test]
    fn after_a_yes_they_can_still_say_which_stays() {
        for (name, gap, ended) in [("other", false, false), ("other-gap", true, false), ("other-ended", true, true)] {
            let mut r = Run::new(name);
            r.tick(vec![(matter(), YES)]);
            r.until(|_, signs| !signs.is_empty());
            r.says(ME, 70);
            if ended {
                r.settled = Frame(71);
                while !matches!(r.doing(), Some(Doing::Ended(_))) {
                    r.tick(vec![]);
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            assert!(matches!(r.tick(vec![]).0, Step::Agreed { .. }));
            if gap {
                let asks = std::mem::take(&mut *r.course.asks.borrow_mut());
                assert!(matches!(r.tick(vec![]).0, Step::Agreed { .. }), "nothing was joined");
                *r.course.asks.borrow_mut() = asks;
            }
            r.course.asks.borrow_mut()[0].apart_for_good = true;
            let (step, signs) = r.tick(vec![]);
            assert!(matches!(step, Step::Agreed { .. }) && signs.is_empty());
            let text = Card { asking: r.course.asks.borrow()[0].clone(), step }.text(ME, &[ME], 12_000);
            assert_eq!(text.buttons.len(), 2, "{text:?}");

            let keep = (matter(), Press::Says(Answer::KeepOurs));
            let (step, signs) = r.tick(vec![keep.clone()]);
            assert_eq!((step, signs), (Step::Saving, vec![Agrees { answer: Answer::KeepOurs, to: matter() }]));
            assert_eq!(r.tick(vec![keep]), (Step::Saving, vec![]), "once");
            assert_eq!(r.versions(), 2, "the two that were kept do");
            r.stays(ME, 90);
            assert_eq!(r.tick(vec![]).0, Step::Agreed { by: ME, answer: Answer::KeepOurs, worked: None });
            r.course.asks.borrow_mut().clear();
            r.tick(vec![]);
            r.at += GONE;
            assert_eq!(r.tick(vec![]).0, Step::Done { by: ME, answer: Answer::KeepOurs });
        }

        // What nobody could join isn't joined, however long it is away.
        let mut r = Run::new("never");
        r.says(SAM, 60);
        r.course.asks.borrow_mut()[0].apart_for_good = true;
        r.tick(vec![]);
        r.course.asks.borrow_mut().clear();
        let now = Now { at: r.at, settled: Frame(90), agreed: &|_| None, me: ME, admin: true, place: &r.place };
        assert_eq!(r.joins.tick(&r.course, &now, vec![]).cards, []);
    }

    /// Cells that come in after the yes are written on a thread, and the course waits until both versions have them, also while what is here
    /// is still being written. Where none are kept nothing is waited for. Red with it going on while they are written.
    #[test]
    fn more_cells_wait_for_the_versions() {
        let mut r = Run::new("grown");
        let more = [CellKey { level: -5, c: [1, 0, 0] }];
        let sides = |r: &Run| {
            [Which::Theirs, Which::Ours].map(|w| match r.course.side(&matter(), w) {
                SideNow::Here(s) => *s,
                _ => panic!("both are here"),
            })
        };
        let both = sides(&r);
        assert!(r.joins.grew(&matter(), &more, both), "none are kept here");
        r.tick(vec![(matter(), YES)]);
        let both = sides(&r);
        assert!(!r.joins.grew(&matter(), &more, both), "they are being saved");
        r.until(|_, signs| !signs.is_empty());
        r.says(ME, 70);
        r.settled = Frame(71);
        r.tick(vec![]);
        assert!(matches!(r.doing(), Some(Doing::Ending(_))));
        let mut waits = 0;
        loop {
            let both = sides(&r);
            if r.joins.grew(&matter(), &more, both) {
                break;
            }
            waits += 1;
            assert!(waits < 6_000, "it never came to that");
            std::thread::sleep(Duration::from_millis(5));
            r.tick(vec![]);
        }
        assert!(waits > 1);
        let all = r.place.versions.list().unwrap();
        let cells: Vec<_> = all.iter().filter_map(|l| sides::Cells::of(&r.place.versions, &l.version)).collect();
        assert_eq!(cells.len(), 2);
        assert!(cells.iter().all(|c| c.cells.contains(&more[0]) && c.cells.len() == 2), "{cells:?}");
    }

    /// A card is told of once, to admins and to whoever came back.
    #[test]
    fn a_new_card_is_told_of_once() {
        let r = Run::new("news");
        let news = |joins: &mut Joins, me: MemberKey, admin: bool| {
            let now = Now { at: r.at, settled: Frame(0), agreed: &|_| None, me, admin, place: &r.place };
            joins.tick(&r.course, &now, vec![]).news
        };
        let mut joins = Joins::default();
        let first = news(&mut joins, ME, true);
        assert!(first.len() == 1 && first[0].ends_with(" built while apart from you. See Domains."), "{first:?}");
        assert!(news(&mut joins, ME, true).is_empty());
        assert_eq!(news(&mut Joins::default(), ANA, false), ["What you built while apart waits for an admin."]);
        assert!(news(&mut Joins::default(), SAM, false).is_empty());
    }

    /// Two who came back together are one matter: a yes to only one of them isn't one for both.
    #[test]
    fn a_yes_has_to_name_all_of_them() {
        let two = vec![Whose::Return { who: SAM, began: Frame(3) }, Whose::Return { who: ANA, began: Frame(50) }];
        let said = Said { answer: Answer::Join, by: ME, at: Frame(9), entry: EntryRef(Hash([6; 32])) };
        let one = Agreed { join: Some(said), keep: None };
        assert_eq!(word(&two, &|w| (*w == two[0]).then_some(one)), None);
        assert_eq!(word(&two, &|_| Some(one)), Some(said));
    }

    /// The card says since when, where, how much on each side and what happens; a guest reads one line without a button; the end is
    /// that of their history, not when they came back.
    #[test]
    fn the_card_says_what_is_at_stake() {
        let card = |step: Step, a: Asking| Card { asking: a, step };
        let t = card(Step::Open, asking()).text(ME, &[ME], 13_000);
        assert!(t.title.ends_with(" was apart and built meanwhile"), "{t:?}");
        assert_eq!(t.rows[0], ["Apart for 3 h, until 20 min ago", "In 3 places, the largest around Harbour gate"]);
        assert!(t.rows[1][0].ends_with(": 60 things made") && t.rows[1][1].starts_with("You and "), "{t:?}");
        assert!(t.rows[1][1].ends_with(": 12 things made") && t.note == JOIN_SAYS, "{t:?}");
        assert_eq!(t.buttons, [(YES, "Join them".to_string())]);

        let own = card(Step::Open, asking()).text(ANA, &[ANA], 13_000);
        assert_eq!(own.title, "You were apart from the others and built meanwhile");
        assert!(own.rows[1][0] == "You: 60 things made");

        let guest = card(Step::Open, asking()).text(SAM, &[ME], 13_000);
        assert!(
            guest.buttons.is_empty() && guest.rows.is_empty() && guest.title.ends_with("version waits for an admin")
        );

        let full = card(Step::Full, asking()).text(ME, &[ME], 13_000);
        assert!(full.rows.last().unwrap()[1] == "Nothing was joined" && full.buttons.len() == 1);

        let full = card(Step::Full, asking()).text(ME, &[ME, SAM], 13_000);
        assert_eq!(full.rows.last().unwrap()[0], "Another admin can press on their PC instead");

        // Whoever came back and is no admin reads it of themselves.
        let back = card(Step::Open, asking()).text(ANA, &[], 13_000);
        assert_eq!(back.title, "What you built while apart waits for an admin");
        assert_eq!((back.rows, back.buttons), (vec![row("Nothing is lost", "No admin is here")], vec![]));

        let unnamed = card(Step::Open, Asking { places: vec!["".into(), "Mill".into()], ..asking() });
        assert_eq!(unnamed.text(ME, &[ME], 13_000).rows[0][1], "In 2 places");

        // Where one stays, nothing was joined.
        let kept = card(Step::Done { by: ME, answer: Answer::KeepOurs }, asking()).text(ME, &[ME], 13_000);
        let last = kept.rows.last().unwrap();
        assert!(last[0] == "What was here stayed" && last[1].ends_with("saved under Domains, on this PC"), "{last:?}");

        let t = card(Step::Open, Asking { apart_for_good: true, about: true, ..asking() }).text(ME, &[ME], 13_000);
        let says: BTreeSet<_> = t.buttons.iter().map(|b| format!("{:?}", b.0)).collect();
        assert_eq!(says.len(), 2);
        assert!(!t.buttons.iter().any(|b| b.0 == YES) && t.rows[1][0].contains("about 60 things"), "{t:?}");

        let cell = CellKey { level: -5, c: [0, 0, 0] };
        let place = Whose::Place { cell, copy: pe_world::presence::Copied { hash: Hash([1; 32]), step: 3 } };
        let gate = vec!["Harbour gate".to_string()];
        let one = Asking { matter: vec![place], places: gate.clone(), ..asking() };
        assert_eq!(
            card(Step::Open, one).text(ME, &[ME], 13_000).title,
            "Two versions of the place around Harbour gate"
        );
        let all = Whose::Places { by: ANA, to: Frame(9), hash: Hash([1; 32]) };
        let many =
            Asking { matter: vec![all], places: [gate, vec!["Mill".into(), String::new()]].concat(), ..asking() };
        assert_eq!(card(Step::Open, many).text(ME, &[ME], 13_000).title, "Two versions of 3 places");
    }
}
