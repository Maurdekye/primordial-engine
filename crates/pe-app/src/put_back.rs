//! (Regions, step 4) An admin puts a place back to how a saved version has it (world-model.md 7.8c).
//!
//! - **The first press opens the version** and says what putting it back would change. Nothing is written.
//! - **Held until it fills, it begins:** how the place is now is kept as a version too, and only then the first portion is signed
//!   ([`pe_world::back`]). The next one is worked out once that has settled, from the world as it is by then.
//! - **Whatever ends it halfway,** each thing is as it was or as the version has it, and pressing again does the rest.
//!
//! The simulation's thread calls [`PutBack::tick`] and never waits: all that takes long is on a thread of its own.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use pe_seams::{Frame, LineId, MemberKey, ObjectId, Outcome};
use pe_world::back::{Back, Place, Portion};
use pe_world::edit::Transaction;
use pe_world::{BlobStore, Draft, World, WorldSnapshot};

use crate::home::sides::{self, Cells, Side, Site, Unkept};
use crate::home::versions::{Version, Versions};

/// The version, opened as a world of its own.
struct Was {
    world: World,
    cells: Cells,
    piles: Vec<Vec<ObjectId>>,
    /// What the place is called.
    name: String,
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
        let name = about.place.map(|p| p.name).unwrap_or_default();
        Ok(Was { world: home.world, cells, piles, name, settings })
    }

    fn place(&self) -> Place<'_> {
        let Cells { cells, parted, removed, .. } = &self.cells;
        Place { cells, parted: *parted, removed, piles: &self.piles }
    }

    /// Keeps the place as it is in `now`.
    fn keep(&self, versions: &Versions, now: &WorldSnapshot, line: LineId) -> Result<(), String> {
        let world = now.as_it_is(&self.place()).map_err(|e| format!("{e:?}"))?;
        let side =
            Side { state: sides::state(&world, None), people: Vec::new(), until: sides::now(), removed: Vec::new() };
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

/// What comes next, as far as the world was at the last look.
enum Next {
    /// A portion, and how many things are left with it.
    Portion(Box<Portion>, usize),
    /// What goes at the end.
    Goes(Vec<Transaction>),
    Nothing,
}

type Told<T> = Receiver<Result<T, String>>;

enum Doing {
    Opening(Told<(Arc<Was>, [usize; 2])>),
    /// How many things would come back and how many objects go.
    Ready(Arc<Was>, [usize; 2]),
    Keeping(Arc<Was>, Told<()>),
    Reckoning(Arc<Was>, Told<Next>),
    /// Signed at this frame.
    Settling(Arc<Was>, Frame),
    Done,
    Failed(String),
}

/// What the page shows of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Opening,
    Ready { back: usize, gone: usize },
    Keeping,
    Working { done: usize, all: usize },
    Done,
    Failed(String),
}

/// What a player asked for on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// What putting it back would do.
    Look(Version),
    /// It was held until it filled.
    Go(Version),
}

/// What is to be signed now, all of it at one frame.
pub enum Signs {
    /// The edit, then the call that names it.
    Portion(Box<Portion>),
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
}

const NO_ADMIN: &str = "only an admin can put a place back";

impl PutBack {
    pub fn is_idle(&self) -> bool {
        self.at.is_none()
    }

    /// What the page shows, and of which version.
    pub fn shown(&self) -> Option<(Version, Step)> {
        let (v, doing) = self.at.as_ref()?;
        let working = Step::Working { done: self.all.saturating_sub(self.left), all: self.all };
        let step = match doing {
            Doing::Opening(_) => Step::Opening,
            Doing::Ready(_, [back, gone]) => Step::Ready { back: *back, gone: *gone },
            Doing::Keeping(..) => Step::Keeping,
            Doing::Reckoning(..) | Doing::Settling(..) => working,
            Doing::Done => Step::Done,
            Doing::Failed(why) => Step::Failed(why.clone()),
        };
        Some((*v, step))
    }

    fn is_at_it(&self) -> bool {
        matches!(&self.at, Some((_, Doing::Keeping(..) | Doing::Reckoning(..) | Doing::Settling(..))))
    }

    /// What is to be signed now, if anything. Whoever signs it says so by [`PutBack::signed`]; until then it is given again.
    pub fn tick(&mut self, now: &Now<'_>, asks: Vec<Ask>) -> Option<Signs> {
        for ask in asks {
            match ask {
                // While one is under way nothing else begins.
                Ask::Look(v) if !self.is_at_it() => self.look(v, now),
                Ask::Go(v) => {
                    if let Some((at, Doing::Ready(was, [back, _]))) = &self.at
                        && *at == v
                    {
                        (self.all, self.left) = (*back, *back);
                        let was = was.clone();
                        self.at = Some((v, if now.admin { keeping(was, now) } else { Doing::Failed(NO_ADMIN.into()) }));
                    }
                }
                Ask::Look(_) => {}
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
            Doing::Keeping(was, rx) => match told(&rx) {
                None => Doing::Keeping(was, rx),
                Some(Ok(())) => reckoning(was, now),
                Some(Err(e)) => Doing::Failed(format!("how it is now couldn't be saved: {e}")),
            },
            Doing::Reckoning(was, rx) => match told(&rx) {
                None => Doing::Reckoning(was, rx),
                Some(Ok(Next::Nothing)) => Doing::Done,
                Some(Ok(Next::Portion(p, left))) => {
                    self.left = left;
                    signs = Some(Signs::Portion(p));
                    Doing::Settling(was, Frame(0))
                }
                Some(Ok(Next::Goes(edits))) => {
                    self.left = 0;
                    signs = Some(Signs::Edits(edits));
                    Doing::Settling(was, Frame(0))
                }
                Some(Err(e)) => Doing::Failed(e),
            },
            // Once more after the last too: that says whether something was refused after all. One that wasn't signed is at frame 0.
            Doing::Settling(was, at) if now.settled > at => reckoning(was, now),
            same => same,
        };
        self.at = Some((v, doing));
        signs
    }

    /// What [`PutBack::tick`] gave was signed at `at`, all of it.
    pub fn signed(&mut self, at: Frame) {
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
            let (world, versions, line) = (now.world.clone(), now.versions.clone(), now.line);
            Doing::Opening(on_a_thread(move || {
                let was = Arc::new(Was::open(&versions, &v, line)?);
                let b = world.back(&was.world, &was.place());
                Ok((was, [b.back, b.gone]))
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

/// Works out what still differs, and tries the next portion on the world as it is, so that nothing is called back whose edit would be
/// refused.
fn reckoning(was: Arc<Was>, now: &Now<'_>) -> Doing {
    let (w, world) = (was.clone(), now.world.clone());
    let chain = pe_seams::ChainId::new(now.line, now.me, [0; 32]);
    let draft = Draft { author: now.me, line: now.line, chain, seq: 1 };
    Doing::Reckoning(
        was,
        on_a_thread(move || {
            let b: Back = world.back(&w.world, &w.place());
            let refused = |tx: &Transaction| match world.dry_run(world.frame(), &draft, tx) {
                Outcome::Refused { reason, .. } => Some(format!("this domain doesn't take it: {reason:?}")),
                _ => None,
            };
            if let Some(p) = b.portions.into_iter().next() {
                // What an entry doesn't carry is asked of this machine by its hash.
                world.take_blobs(&w.world, &p.ids);
                return refused(&p.edit).map_or(Ok(Next::Portion(Box::new(p), b.back)), Err);
            }
            if b.goes.is_empty() {
                return Ok(Next::Nothing);
            }
            b.goes.iter().find_map(refused).map_or(Ok(Next::Goes(b.goes)), Err)
        }),
    )
}

/// Whether it can't be called off or begun anew now.
pub fn under_way(step: &Step) -> bool {
    matches!(step, Step::Keeping | Step::Working { .. })
}

/// What the player reads of it: a line that says where it is, and one with what more there is to it.
pub fn text(step: &Step, name: &str) -> [String; 2] {
    let things = |n: usize| format!("{n} thing{}", if n == 1 { "" } else { "s" });
    match step {
        Step::Opening => ["Looking at what would change…".into(), String::new()],
        Step::Ready { back: 0, gone: 0 } => [format!("{name} is already like this"), String::new()],
        Step::Ready { back, gone } => [
            format!("{} would come back, {gone} made since would go", things(*back)),
            "Hold Put back until it fills".into(),
        ],
        Step::Keeping => ["Saving how it is now…".into(), String::new()],
        Step::Working { done, all } => [format!("Putting it back: {done} of {}", things(*all)), String::new()],
        Step::Done => ["It is back. How it was before is saved here too".into(), String::new()],
        Step::Failed(why) => ["It couldn't be put back".into(), why.clone()],
    }
}

/// What putting back does, said while it waits for the hold.
pub const SAYS: &str = "Everything made since the two versions parted goes, wherever it was made. Older things stay, even if they \
                        were brought here later. Things that were carried away from here come back, even out of somebody's hands, \
                        but anything else in somebody's hands stays. How it is now is saved first.";

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{CellKey, Class, Hash, Pos};
    use pe_world::called::Calls;
    use pe_world::content::Content;
    use pe_world::edit::{Actor, Op, Target};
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
            let keys = TestKeys::new(3, 1);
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
            if signs.is_some() {
                assert!(at > self.last + LATE, "at {at}, and the one of {} hasn't settled", self.last);
                self.last = at;
            }
            match signs {
                None => {}
                Some(Signs::Portion(q)) => {
                    let by = self.takes(at, &q.edit);
                    let calls = Input::Calls(Calls { by, cells: q.cells, ids: q.ids });
                    let e = self.chain.next(Class::Input, Frame(at), calls.encode().into());
                    assert!(matches!(self.w.apply_input(Frame(at), &e).0, Outcome::Applied { .. }));
                    self.portions += 1;
                    p.signed(Frame(at));
                }
                Some(Signs::Edits(all)) => {
                    for tx in &all {
                        self.takes(at, tx);
                    }
                    p.signed(Frame(at));
                }
            }
            p.shown().expect("it is at it").1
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

    const OVER: fn(&Run, &Step) -> bool = |_, s| matches!(s, Step::Done | Step::Failed(_));

    /// A press looks and changes nothing. Held through, the place is kept as it is, and everything comes back, one portion after the other.
    /// Then there is nothing left to do. What it was before can be put back in the same way.
    #[test]
    fn a_place_comes_back_in_portions_and_can_go_forward_again() {
        let mut r = Run::new("all");
        let mut p = PutBack::default();
        assert_eq!(r.tick(&mut p, 1_000, vec![Ask::Look(r.version)]), Step::Opening);
        let (at, step) = r.until(&mut p, 1_000, |_, s| *s != Step::Opening);
        assert_eq!(step, Step::Ready { back: 400, gone: 0 });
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
        assert_eq!(step, Step::Ready { back: 0, gone: 0 }, "the boxes are older than that");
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
        assert_eq!(step, Step::Ready { back: 400 - there, gone: 0 });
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
