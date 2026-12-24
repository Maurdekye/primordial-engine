//! What a running home's next save holds: the objects that differ from the state last saved, with their numbers.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use pe_core::{ObjectId, Pos};
use pe_sim::{ComponentId, SimStore};

use super::{Change, Entry, State, at_number, entry_size, is_script, number_at};
use crate::WorldSnapshot;
use crate::components::{BlobRef, Playback, ids};
use crate::content::{ContentError, blobs_of, object_rows, root_of, row_at_rest};
use crate::file::Manifest;
use crate::links::{links, relink};
use crate::saved_scripts::{kept_of, modes_bytes, row_fits};
use crate::script::AssetId;

/// How many objects each save reads again although nothing says they changed ([`Tracker::next`]).
const AGAIN: usize = 100;

/// What the file has of a running home, without its rows.
pub struct Tracker {
    /// The home's scenery, which is made anew at every opening.
    exclude: Vec<ObjectId>,
    numbers: HashMap<ObjectId, u64>,
    held: BTreeMap<u64, Held>,
    /// The blobs the file has.
    blobs: HashSet<[u8; 32]>,
    /// Those an object names that weren't here yet at the last save.
    missing: Missing,
    /// How many bytes a base would take now, about: blobs that nothing uses any more count until the next opening.
    size: u64,
    next: u64,
    /// Which objects link to each object, whether the file has that one or not: one that comes or goes changes the entries
    /// of those that link to it, though nothing changed on them.
    linked: HashMap<ObjectId, BTreeSet<ObjectId>>,
    /// Of each script as saved, the hash and the components.
    scripts: BTreeMap<AssetId, ([u8; 32], Vec<ComponentId>)>,
    steps: u64,
    /// The state last saved. `None` until this session's first save, which compares every object.
    then: Option<Arc<WorldSnapshot>>,
    /// The number after the last one read again.
    again: u64,
}

/// Blobs an object names that aren't here yet, and whether each is a file's manifest, which names more once it comes.
type Missing = BTreeMap<[u8; 32], (BlobRef, bool)>;

struct Held {
    id: ObjectId,
    size: u64,
    /// Of the entry as saved.
    digest: [u8; 16],
    /// What it links to, in the world.
    links: Vec<ObjectId>,
}

/// One save, ready to be written. [`Tracker::saved`] takes it back once it is on the disk; if it never is, the tracker
/// stays as it was and the next save holds all of it again.
pub struct Next {
    pub change: Change,
    /// The first number not used yet.
    pub next: u64,
    /// How many objects differed although nothing said they had changed: a fault in the comparison, put right here.
    pub missed: usize,
    /// Rows on the objects that changed of scripts whose first version is still being built, which no save keeps.
    pub skipped: usize,
    /// The parts of files that some object names and that aren't here yet. A later save adds them.
    missing: Missing,
    /// How many of them the file has: in a new base they would be gone.
    pub lost: usize,
    /// The objects in `change.put`, and what each links to.
    ids: Vec<(u64, ObjectId, Vec<ObjectId>)>,
    scripts: BTreeMap<AssetId, ([u8; 32], Vec<ComponentId>)>,
    /// The domain's steps now, if they aren't what the file says ([`crate::content::Content::steps`]).
    steps: Option<u64>,
    again: u64,
    snap: Arc<WorldSnapshot>,
    whole: bool,
}

impl Next {
    /// How many blobs, parts of files among them, aren't here yet and are saved once they are.
    pub fn missing(&self) -> usize {
        self.missing.len()
    }

    /// For the last save of a session: scripts count on from here, so with any the steps are saved though nothing else
    /// changed. Without, a visit in which nothing happened writes nothing.
    pub fn closing(&mut self) {
        if !self.scripts.is_empty() {
            self.change.steps = self.steps;
        }
    }
}

impl Tracker {
    /// The home that was just opened from `state`: `ids` are the objects the session made of its content, `numbers` the
    /// content's ([`State::content`]), one for one.
    pub fn open(state: &State, ids: &[ObjectId], numbers: &[u64], exclude: Vec<ObjectId>) -> Tracker {
        let mut t = Tracker {
            exclude,
            numbers: ids.iter().copied().zip(numbers.iter().copied()).collect(),
            held: BTreeMap::new(),
            blobs: state.blobs.keys().copied().collect(),
            missing: Missing::new(),
            size: state.blobs.values().map(|b| b.len() as u64 + 8).sum(),
            next: state.next,
            linked: HashMap::new(),
            scripts: state.scripts.iter().map(|(a, k)| (*a, saved_as(k))).collect(),
            steps: state.steps,
            then: None,
            again: 0,
        };
        let real: HashMap<u64, ObjectId> = numbers.iter().copied().zip(ids.iter().copied()).collect();
        let descs: HashMap<ComponentId, &pe_sim::ComponentDesc> =
            state.scripts.values().flat_map(|k| &k.script.components).map(|d| (d.id(), d)).collect();
        for (&id, n) in ids.iter().zip(numbers) {
            if let Some(e) = state.objects.get(n) {
                let desc = |c| crate::saved::saved_desc(c).or_else(|| descs.get(&c).copied());
                let to = e.rows.iter().filter_map(|(c, row)| Some(links(desc(*c)?, row).collect::<Vec<_>>())).flatten();
                let to = to.filter_map(|l| real.get(&number_at(l)?).copied()).collect();
                t.hold(*n, id, e, to);
            }
        }
        t
    }

    fn hold(&mut self, n: u64, id: ObjectId, e: &Entry, links: Vec<ObjectId>) {
        let size = entry_size(e) as u64;
        self.size += size;
        if let Some(old) = self.held.remove(&n) {
            self.let_go(&old);
        }
        for to in &links {
            self.linked.entry(*to).or_default().insert(id);
        }
        self.held.insert(n, Held { id, size, digest: digest(e), links });
    }

    fn let_go(&mut self, old: &Held) {
        self.size -= old.size;
        for to in &old.links {
            if let Some(from) = self.linked.get_mut(to) {
                from.remove(&old.id);
                if from.is_empty() {
                    self.linked.remove(to);
                }
            }
        }
    }

    /// How many bytes a base would take now, about.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// What the next save holds, from `snap`. Costs what changed since the last one, but for this session's first, and
    /// for `whole`, which gives every object for a new base.
    pub fn next(&self, snap: &Arc<WorldSnapshot>, whole: bool) -> Result<Next, ContentError> {
        let store = &snap.store;
        let out = not_content(store, &self.exclude);
        let is_content = |x: ObjectId| store.exists(x) && !out.contains(&root_of(store, x));
        let mut look: BTreeSet<ObjectId> = match &self.then {
            Some(then) if !whole => {
                let mut look = snap.content_changes(then);
                // A tree a player's hand came into or left: what is in it needn't have changed itself.
                for root in out.symmetric_difference(&not_content(&then.store, &self.exclude)) {
                    if store.exists(*root) {
                        look.extend(store.subtree(*root));
                    }
                }
                look
            }
            _ => store.objects().chain(self.numbers.keys().copied()).collect(),
        };
        // The scripts, gone over whole only where one of them, its pins or its modes changed, or the source of one came.
        let world = &snap.world;
        let all = world.modules().len() + world.idle_scripts().len();
        let kept = match &self.then {
            Some(then) if !whole && all == self.scripts.len() && same_scripts(world, &then.world) => None,
            _ => Some(kept_of(world)),
        };
        let mut scripts = self.scripts.clone();
        let mut change = Change::default();
        if let Some(kept) = kept {
            scripts = kept.iter().map(|k| (k.script.asset, saved_as(k))).collect();
            change.scripts_gone =
                self.scripts.keys().filter(|a| !whole && !scripts.contains_key(*a)).copied().collect();
            let new = |a: &AssetId| whole || self.scripts.get(a) != scripts.get(a);
            change.scripts = kept.into_iter().filter(|k| new(&k.script.asset)).collect();
        }
        let theirs = |s: &BTreeMap<AssetId, ([u8; 32], Vec<ComponentId>)>| -> BTreeSet<ComponentId> {
            s.values().flat_map(|k| &k.1).copied().collect()
        };
        let (ours, before) = (theirs(&scripts), theirs(&self.scripts));
        // One that can be saved from now on has its rows already.
        for c in ours.difference(&before) {
            look.extend(store.rows(*c).map(|r| r.0));
        }
        // Some that nothing was said about, in turn, whatever the home's size.
        let mut checked = BTreeSet::new();
        let mut again = 0;
        for (n, h) in self.held.range(self.again..).take(AGAIN) {
            again = n + 1;
            if look.insert(h.id) {
                checked.insert(h.id);
            }
        }

        let mut next = Next {
            change,
            next: self.next,
            missed: 0,
            skipped: 0,
            missing: if whole { Missing::new() } else { self.missing.clone() },
            lost: 0,
            ids: Vec::new(),
            steps: (self.steps != world.steps()).then(|| world.steps()),
            scripts,
            again,
            snap: snap.clone(),
            whole,
        };
        let mut new: HashMap<ObjectId, u64> = HashMap::new();
        let mut gone = BTreeSet::new();
        let mut blobs = BTreeSet::new();
        // What came since the last save, though the objects that name it are as they were.
        for (r, file) in self.missing.values().filter(|_| !whole) {
            let Some(bytes) = snap.blobs.get(r) else { continue };
            next.missing.remove(&r.hash);
            if self.blobs.contains(&r.hash) || !blobs.insert(r.hash) {
                continue;
            }
            let chunks = file.then(|| Manifest::decode(bytes.as_ref(), crate::file::MAX_FILE)).flatten();
            next.change.blobs.push(bytes.to_vec());
            for c in chunks.iter().flat_map(Manifest::chunks) {
                match snap.blobs.get(&c) {
                    _ if self.blobs.contains(&c.hash) || blobs.contains(&c.hash) => {}
                    Some(b) => {
                        blobs.insert(c.hash);
                        next.change.blobs.push(b.to_vec());
                    }
                    None => drop(next.missing.insert(c.hash, (c, false))),
                }
            }
        }
        let sources: Vec<BlobRef> = next.change.scripts.iter().map(|k| k.script.source).collect();
        for r in sources {
            if (whole || !self.blobs.contains(&r.hash)) && blobs.insert(r.hash) {
                let bytes = snap.blobs.get(&r).ok_or(ContentError::MissingBlob(r))?;
                next.change.blobs.push(bytes.to_vec());
            }
        }
        let linkers = |x: ObjectId| self.linked.get(&x).into_iter().flatten().copied();
        let mut queue: VecDeque<ObjectId> = look.iter().copied().collect();
        // With any real change, where the songs that play have got to.
        let mut playing: Option<BTreeSet<ObjectId>> = None;
        loop {
            let Some(x) = queue.pop_front() else {
                if whole || playing.is_some() || (next.change.put.is_empty() && gone.is_empty()) {
                    break;
                }
                let plays = store.iter::<Playback>().filter(|(_, p)| p.playing != 0).map(|(x, _)| x);
                let new: BTreeSet<ObjectId> = plays.filter(|x| self.numbers.contains_key(x)).collect();
                let put: BTreeSet<ObjectId> = next.ids.iter().map(|i| i.1).collect();
                queue.extend(new.difference(&put).filter(|x| is_content(**x)));
                playing = Some(new);
                continue;
            };
            if !is_content(x) {
                // With everything under it that the file has: only the top one's place need have changed.
                let under = if store.exists(x) { store.subtree(x) } else { vec![x] };
                for y in under {
                    if self.numbers.get(&y).is_some_and(|n| gone.insert(*n)) {
                        queue.extend(linkers(y));
                    }
                }
                continue;
            }
            let fresh = !self.numbers.contains_key(&x) && !new.contains_key(&x);
            // It gets a number on the way, and is looked at itself, if it has none.
            let mut number = |y: ObjectId, queue: &mut VecDeque<ObjectId>, new: &mut HashMap<ObjectId, u64>| {
                self.numbers.get(&y).copied().unwrap_or_else(|| {
                    *new.entry(y).or_insert_with(|| {
                        queue.push_back(y);
                        queue.extend(linkers(y));
                        next.next += 1;
                        next.next - 1
                    })
                })
            };
            if fresh {
                number(x, &mut queue, &mut new);
                // It came into the home, and what is under it with it.
                for y in store.subtree(x) {
                    number(y, &mut queue, &mut new);
                }
                continue;
            }
            let node = store.node(x);
            let parent = node.parent.some().map(|p| number(p, &mut queue, &mut new));
            let n = number(x, &mut queue, &mut new);
            // What scripts hold on it is looked at here.
            let (mut rows, _) = object_rows(world, x, parent.is_none().then_some(Pos::ORIGIN))?;
            for d in store.registry().iter().filter(|d| is_script(d.id())) {
                match store.get_raw(d.id(), x).filter(|row| row_fits(d, row)) {
                    Some(row) if ours.contains(&d.id()) => rows.push((d.id(), row.to_vec())),
                    Some(_) => next.skipped += 1,
                    None => {}
                }
            }
            rows.sort_by_key(|r| r.0);
            let mut to = Vec::new();
            for (c, row) in &mut rows {
                let Some(d) = store.registry().get(*c) else { continue };
                let named: Vec<ObjectId> = links(d, row).collect();
                if named.is_empty() {
                    continue;
                }
                let mut at = HashMap::new();
                for y in named {
                    to.push(y);
                    if is_content(y) {
                        if !self.numbers.contains_key(&y) && !new.contains_key(&y) {
                            for z in store.subtree(y) {
                                number(z, &mut queue, &mut new);
                            }
                        }
                        at.insert(y, number(y, &mut queue, &mut new));
                    }
                }
                relink(d, row, |y| at.get(&y).map_or(ObjectId::NONE, |n| at_number(*n)));
            }
            let modes = world.per_player().modes.of(x).map(|(k, m)| (k.component, k.field, m));
            let modes = modes.filter(|m| !is_script(m.0) || ours.contains(&m.0)).collect();
            let entry = Entry {
                id: x,
                parent,
                place: node.place,
                made: node.made,
                rows,
                modes,
                maker: crate::guests::maker_of(store, x),
            };
            let same = self.held.get(&n).is_some_and(|h| h.digest == digest(&entry));
            next.missed += usize::from(!same && checked.contains(&x) && self.then.is_some());
            for (c, row) in &entry.rows {
                let Some(d) = store.registry().get(*c) else { continue };
                for (r, sim) in blobs_of(d, row, |r| snap.blobs.get(r)) {
                    if (!whole && self.blobs.contains(&r.hash)) || blobs.contains(&r.hash) {
                        continue;
                    }
                    match snap.blobs.get(&r) {
                        Some(bytes) => {
                            blobs.insert(r.hash);
                            next.change.blobs.push(bytes.to_vec());
                        }
                        None if sim => return Err(ContentError::MissingBlob(r)),
                        None => {
                            next.lost += usize::from(self.blobs.contains(&r.hash));
                            next.missing.insert(r.hash, (r, is_manifest(d, row, &r)));
                        }
                    }
                }
            }
            // One looked at twice is as it is found the second time.
            let put = next.change.put.contains_key(&n);
            if same && !whole && !put && !playing.as_ref().is_some_and(|p| p.contains(&x)) {
                continue;
            }
            if !put {
                next.ids.push((n, x, to));
            } else if let Some(i) = next.ids.iter_mut().find(|i| i.0 == n) {
                i.2 = to;
            }
            next.change.put.insert(n, entry);
        }
        if !whole {
            next.change.gone = gone.into_iter().collect();
        }
        if whole || !next.change.is_empty() {
            next.change.steps = next.steps;
        }
        Ok(next)
    }

    /// `next` is on the disk, or there was nothing in it to write.
    pub fn saved(&mut self, next: Next) {
        if next.whole {
            (self.numbers, self.held, self.blobs, self.size, self.linked) = Default::default(); // `missing` comes with `next`
        }
        for n in &next.change.gone {
            if let Some(h) = self.held.remove(n) {
                self.numbers.remove(&h.id);
                self.let_go(&h);
            }
        }
        for (n, id, links) in next.ids {
            self.numbers.insert(id, n);
            self.hold(n, id, &next.change.put[&n], links);
        }
        self.scripts = next.scripts;
        self.steps = next.change.steps.unwrap_or(self.steps);
        for b in &next.change.blobs {
            self.blobs.insert(BlobRef::of(b).hash);
            self.size += b.len() as u64 + 8;
        }
        self.next = next.next;
        self.missing = next.missing;
        self.again = next.again;
        self.then = Some(next.snap);
    }
}

/// The roots that are no content: the scenery, and those that hold a player's body or hand or the domain's settings
/// ([`crate::World::content_roots`]'s rule), found from those few objects.
fn not_content(store: &SimStore, exclude: &[ObjectId]) -> BTreeSet<ObjectId> {
    let few = [ids::HAND, ids::PLAYER].iter().chain(&ids::SETTINGS).flat_map(|&c| store.rows(c));
    few.map(|(x, _)| root_of(store, x)).chain(exclude.iter().copied()).collect()
}

/// Whether the row names `r` as a file, whose manifest it is, and not as a part of one.
fn is_manifest(d: &pe_sim::ComponentDesc, row: &[u8], r: &BlobRef) -> bool {
    crate::inline::named(d, row).iter().any(|b| b.file && b.r.hash == r.hash)
}

/// How the tracker knows a script that was saved.
fn saved_as(k: &crate::saved_scripts::Kept) -> ([u8; 32], Vec<ComponentId>) {
    (BlobRef::of(&k.encode(true)).hash, k.script.components.iter().map(|d| d.id()).collect())
}

/// Whether both have the same scripts, running or not, with the same pins and modes.
fn same_scripts(a: &crate::World, b: &crate::World) -> bool {
    Arc::ptr_eq(&a.modules, &b.modules)
        && Arc::ptr_eq(&a.idle, &b.idle)
        && Arc::ptr_eq(&a.cycle_pins, &b.cycle_pins)
        && (Arc::ptr_eq(&a.per_player, &b.per_player) || a.per_player.modes.same_wide(&b.per_player.modes))
}

/// Whether some object of the home has data of a script whose first version is still being built, which no save keeps until
/// it runs. Looks at objects with such scripts only, until it finds one.
pub fn unsaved_scripts(snap: &WorldSnapshot, exclude: &[ObjectId]) -> bool {
    let store = &snap.store;
    let world = &snap.world;
    let saved: BTreeSet<ComponentId> = (world.modules().values().map(|m| (m.source, &m.components)))
        .chain(world.idle_scripts().values().map(|i| (i.source, &i.components)))
        .filter(|(source, _)| snap.blobs.get(source).is_some())
        .flat_map(|(_, c)| c.iter().copied())
        .collect();
    let mut left = store.registry().iter().filter(|d| is_script(d.id()) && !saved.contains(&d.id())).peekable();
    if left.peek().is_none() {
        return false;
    }
    let out = not_content(store, exclude);
    left.flat_map(|d| store.rows(d.id())).any(|(x, _)| !out.contains(&root_of(store, x)))
}

fn digest(e: &Entry) -> [u8; 16] {
    let mut w = Vec::with_capacity(entry_size(e));
    w.extend_from_slice(&e.id.to_u128().to_le_bytes());
    w.extend_from_slice(&e.parent.unwrap_or(u64::MAX).to_le_bytes());
    w.extend_from_slice(&e.place.to_u128().to_le_bytes());
    w.extend_from_slice(&e.made.to_le_bytes());
    for (c, b) in &e.rows {
        let b = row_at_rest(*c, b);
        w.extend_from_slice(&c.0.to_le_bytes());
        w.extend_from_slice(&(b.len() as u64).to_le_bytes());
        w.extend_from_slice(&b);
    }
    w.extend_from_slice(&modes_bytes(&e.modes));
    w.extend_from_slice(&crate::guests::Maker::bytes(e.maker.as_ref()));
    let h = BlobRef::of(&w).hash;
    std::array::from_fn(|i| h[i])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::Content;
    use crate::preset::{Preset, Session, m1_session_with};
    use crate::savelog::{At, encode, header, read};
    use crate::test_util::{big_home, shelves};
    use crate::{BlobStore, World};
    use pe_core::{Frame, LineId, MemberKey};
    use pe_sim::Transform;

    /// A home with a player in it, and its file.
    struct Home {
        w: World,
        t: Tracker,
        bytes: Vec<u8>,
        at: At,
        /// How many objects [`Home::put`] moved.
        moved: usize,
    }

    fn open(content: &Content) -> Home {
        let session = Session {
            seed: 5,
            origin: Pos::ORIGIN,
            preset: Preset::Home,
            line: LineId(pe_core::Hash([4; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            gravity: [0.0, -9.81, 0.0],
            agree: vec![],
            members: vec![(MemberKey([7; 32]), crate::perm::ADMIN | crate::perm::EDITOR)],
        };
        let w = m1_session_with(&session, BlobStore::default(), Some(content)).unwrap();
        let exclude = crate::preset::home::scenery_ids().to_vec();
        let t = Tracker::open(&State::default(), &[], &[], exclude);
        let mut h = Home { w, t, bytes: header(), at: At { file: [3; 16], seq: 0 }, moved: 0 };
        h.write(true);
        h
    }

    impl Home {
        fn write(&mut self, whole: bool) -> (usize, usize) {
            let next = self.t.next(&self.w.snapshot(Frame(0)), whole).unwrap();
            let b = encode(&mut self.at, &next.change, next.next, 0, whole);
            self.bytes.extend_from_slice(&b);
            let missed = next.missed;
            self.t.saved(next);
            (b.len(), missed)
        }

        /// The file against the whole home, collected as it always was.
        fn check(&self, what: &str) {
            let roots = self.w.content_roots(&self.t.exclude);
            let whole = Content::from_world(&self.w, &roots, Pos::ORIGIN, None).unwrap();
            let saved = read(&self.bytes).unwrap();
            let c = saved.state.content().0;
            assert_eq!(c.blobs, whole.blobs, "{what}");
            assert_eq!(tops(&c), tops(&whole), "{what}");
            let ids: BTreeSet<ObjectId> = c.ids.iter().copied().collect();
            assert_eq!(ids, roots.iter().flat_map(|&r| self.w.store.subtree(r)).collect(), "{what}");
            // And the count of what is held is the file's.
            assert_eq!(self.t.held.len(), saved.state.objects.len(), "{what}");
        }

        fn tops(&self) -> Vec<ObjectId> {
            self.w.content_roots(&self.t.exclude)
        }

        fn nudge(&mut self, x: ObjectId, by: f32) {
            self.w.store.get_mut::<Transform>(x).unwrap().scale[0] += by;
        }

        /// Puts `x` under `to`, or at the top, where it stands. A move the world refuses changes nothing.
        fn put(&mut self, x: ObjectId, to: Option<ObjectId>, index: Option<usize>) {
            let place = to.zip(index).map(|(p, k)| self.w.store.place_at(p, x, k).0);
            self.moved += usize::from(self.w.store.set_parent_keep_world(x, to, place).is_ok());
        }
    }

    type Top = Vec<(Option<u32>, Vec<(pe_sim::ComponentId, Vec<u8>)>)>;

    /// Each top-level object with what is under it, sorted: their order means nothing.
    fn tops(c: &Content) -> Vec<Top> {
        let mut v: Vec<Top> = Vec::new();
        let mut at = 0;
        for (i, it) in c.items.iter().enumerate() {
            if it.parent.is_none() {
                at = i as u32;
                v.push(Vec::new());
            }
            v.last_mut().unwrap().push((it.parent.map(|p| p - at), it.rows.clone()));
        }
        v.sort();
        v
    }

    /// What is put into an opened home goes behind what was there, though its session counts from 0 again, and a save after
    /// it holds only that one: the others stand where they stood.
    #[test]
    fn a_child_made_after_opening_is_the_last_one() {
        use crate::edit::{Op, Target};
        let add = |w: &mut World, frame: u64, under: ObjectId| {
            w.set_frame(Frame(frame));
            let id = ObjectId::from_u128(0xabc0_0000 + w.store.children(under).count() as u128);
            let mut tx = crate::content::empty();
            tx.ops = vec![Op::Create { new: 0, parent: Target::Existing(under), index: None, rows: vec![] }];
            let chain = pe_core::ChainId(pe_core::Hash([frame as u8; 32]));
            let draft = crate::apply::Draft { author: MemberKey([7; 32]), line: w.line(), chain, seq: 1 };
            w.apply_unsent(Frame(frame), &draft, &tx, &[id]).unwrap();
            assert_eq!(w.store.children(under).last(), Some(id), "at {frame}");
            id
        };
        let mut h = open(&shelves());
        let shelf = h.tops().into_iter().find(|&t| h.w.store.children(t).count() > 1).unwrap();
        for frame in [40_000, 50_000] {
            add(&mut h.w, frame, shelf);
        }
        h.write(false);
        for frame in [3, 4] {
            let saved = read(&h.bytes).unwrap();
            let mut again = open(&saved.state.content().0);
            let numbers = saved.state.content().1;
            let ids: Vec<ObjectId> = saved.state.content().0.ids.clone();
            assert!(again.w.store.children(shelf).eq(h.w.store.children(shelf)), "opened as it was");
            add(&mut again.w, frame, shelf);
            // What the tracker of the opened home finds changed.
            let mut t = Tracker::open(&saved.state, &ids, &numbers, crate::preset::home::scenery_ids().to_vec());
            let next = t.next(&again.w.snapshot(Frame(frame)), false).unwrap();
            assert_eq!(next.change.put.len(), 1, "only the new one");
            t.saved(next);
            again.write(false);
            h = again;
        }
    }

    /// (The plan's "nothing is missed") After each of many edits at random, the file holds what collecting the whole home
    /// gives, and nothing was found by the check that the comparison should have named. Red with the trees a hand came
    /// into left out, and with an object's place left out.
    #[test]
    fn the_file_follows_every_change() {
        let mut h = open(&shelves());
        h.check("opened");
        let hand = h.w.store.rows(ids::HAND).next().unwrap().0;
        let mut x = 88172645463325252u64;
        let mut rnd = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n.max(1) as u64) as usize
        };
        let mut made = 0u128;
        for step in 0..600 {
            for _ in 0..1 + rnd(3) {
                let tops = h.tops();
                let all: Vec<ObjectId> = tops.iter().flat_map(|&t| h.w.store.subtree(t)).collect();
                if all.len() < 6 {
                    // Made new, under one that is there or at the top.
                    for _ in 0..4 {
                        made += 1;
                        let id = ObjectId::from_u128(0xabc0_0000 + made);
                        h.w.store.create(id).unwrap();
                        h.w.store.insert(id, Transform::IDENTITY).unwrap();
                        let under = all.get(rnd(all.len() + 1)).copied();
                        h.w.store.set_parent(id, under, None).unwrap();
                    }
                    continue;
                }
                let one = all[rnd(all.len())];
                match rnd(8) {
                    0..=2 => h.nudge(one, 0.25),
                    3 => drop(h.w.store.destroy(one)),
                    4 => {
                        let to = all[rnd(all.len())];
                        if !h.w.store.is_ancestor_or_self(one, to) {
                            h.put(one, Some(to), Some(0));
                        }
                    }
                    5 => h.put(one, None, None),
                    6 => h.put(one, Some(hand), None),
                    _ => {
                        // Out of the hand again, or the hand's whole tree into an object and back.
                        let held: Vec<ObjectId> = h.w.store.children(hand).collect();
                        match held.last().filter(|&&y| h.w.store.get_raw(ids::PLAYER, y).is_none()) {
                            Some(&y) if rnd(2) == 0 => h.put(y, Some(one), None),
                            _ => {
                                let root = root_of(&h.w.store, hand);
                                let into = if h.w.store.parent(hand).is_some() { None } else { Some(one) };
                                if root == hand || into.is_none() {
                                    h.put(hand, into, None);
                                }
                            }
                        }
                    }
                }
            }
            let (_, missed) = h.write(false);
            assert_eq!(missed, 0, "step {step}");
            h.check(&format!("step {step}"));
            if step % 150 == 149 {
                (h.bytes, h.at) = (header(), At { file: [step as u8; 16], seq: 0 });
                h.write(true);
                h.check(&format!("a new base at {step}"));
            }
        }
        assert!(h.moved > 300, "only {} moves from one parent to another", h.moved);
    }

    /// Isolation Invariance: one changed object writes the same in a home of 6,000 as in one of 200, and finding it looks
    /// at about as many blocks of the tables; an idle home writes nothing.
    #[test]
    fn a_running_home_writes_what_changed() {
        let sizes = [200, 6000].map(|n| {
            let mut h = open(&big_home(n, 0, 0));
            assert_eq!(h.write(false), (0, 0));
            h.w.set_frame(Frame(1_000));
            let mut last = h.t.next(&h.w.snapshot(Frame(1_000)), false).unwrap();
            last.closing();
            assert!(last.change.is_empty(), "nor does its last save");
            let one = h.tops()[7];
            h.nudge(one, 0.5);
            let snap = h.w.snapshot(Frame(0));
            let from = pe_core::idmap::visits();
            assert!(snap.content_changes(h.t.then.as_ref().unwrap()).contains(&one));
            (h.write(false).0, pe_core::idmap::visits() - from)
        });
        assert_eq!(sizes[0].0, sizes[1].0);
        assert!((100..1000).contains(&sizes[0].0), "{}", sizes[0].0);
        let (small, large) = (sizes[0].1, sizes[1].1);
        assert!(small > 0 && large <= 3 * small, "{small} blocks in a home of 200, {large} in one of 6,000");
    }

    /// A save that failed is owed: the next one holds it.
    #[test]
    fn what_a_failed_save_held_is_in_the_next() {
        let mut h = open(&shelves());
        let one = h.tops()[1];
        h.nudge(one, 0.5);
        let failed = h.t.next(&h.w.snapshot(Frame(1)), false).unwrap();
        assert_eq!(failed.change.put.len(), 1);
        drop(failed);
        h.write(false);
        h.check("after it");
    }

    /// A change the comparison doesn't see, here one hidden by handing it the changed state as the saved one, is found by
    /// reading objects again in turn, counted, and saved.
    #[test]
    fn a_change_nothing_named_is_found_in_turn() {
        let mut h = open(&big_home(250, 0, 0));
        h.write(false);
        let one = h.tops()[240];
        h.nudge(one, 0.5);
        h.t.then = Some(h.w.snapshot(Frame(1)));
        let found: Vec<usize> = (0..6).map(|_| h.write(false).1).collect();
        assert_eq!(found.iter().sum::<usize>(), 1, "{found:?}");
        h.check("found");
    }

    /// An object that came into the file without an id has the one the session gave it from the first save on, and only that
    /// save writes for it.
    #[test]
    fn the_first_save_writes_down_new_ids() {
        // As a world has them: in the shelves as written, more than the ids would differ.
        let mut content = read(&open(&shelves()).bytes).unwrap().state.content().0;
        content.ids.clear();
        let mut state = State::default();
        let super::super::Changed { change, next, numbers } = state.change_to(&content);
        state.apply(change, next);
        assert_eq!(state.content().0, content);
        let mut h = open(&content);
        let ids = crate::preset::home::content_ids(LineId(pe_core::Hash([4; 32])), 5, &content);
        h.t = Tracker::open(&state, &ids, &numbers, h.t.exclude.clone());
        let first = h.t.next(&h.w.snapshot(Frame(0)), false).unwrap();
        assert_eq!(first.change.put.len(), content.items.len());
        state.apply(first.change.clone(), first.next);
        h.t.saved(first);
        assert_eq!(state.content().0.ids, ids);
        assert!(h.t.next(&h.w.snapshot(Frame(1)), false).unwrap().change.is_empty());
    }

    /// A home read back from its file goes on with its numbers.
    #[test]
    fn an_opened_home_goes_on_in_the_same_file() {
        let h = open(&shelves());
        let r = read(&h.bytes).unwrap();
        let (content, numbers) = r.state.content();
        let mut again = open(&content);
        let ids = crate::preset::home::content_ids(LineId(pe_core::Hash([4; 32])), 5, &content);
        again.t = Tracker::open(&r.state, &ids, &numbers, again.t.exclude.clone());
        (again.bytes, again.at) = (h.bytes.clone(), r.at);
        assert_eq!(again.write(false), (0, 0), "the same home");
        let one = again.tops()[0];
        again.nudge(one, 0.5);
        again.write(false);
        again.check("one moved");
        assert_eq!(read(&again.bytes).unwrap().state.next, r.state.next, "no object got a new number");
    }
}
