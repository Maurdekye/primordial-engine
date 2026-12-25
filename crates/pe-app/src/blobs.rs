//! W7, the blob transport, in the simulation loop (docs/spec/blobs.md 2; @api-eng). [`BlobLoop`] holds this
//! machine's [`pe_blobs::Fetcher`] and feeds it: step 1's Bulk messages and link changes, and after each publication
//! the references the world names, from the edits the view's records name and, after an import or at the first
//! view, from the whole state. What it returns goes out on the Bulk lane at the end of the tick.

use std::time::Duration;

use bytes::Bytes;
use pe_blobs::file::Manifest;
use pe_blobs::names::{Came, Names};
use pe_blobs::refs::Named;
use pe_blobs::{Fetcher, Params, Stats};
use pe_seams::statement::Lack;
use pe_seams::{Agreement, Class, EntryRef, Frame, FrameView, HostTime, Outcome, PeerId, Replica};
use pe_world::{BlobRef, BlobStore, WorldSnapshot};

/// (Regions) How often a part of a world is looked at for files that came with a place. Many come in one after another while a player
/// walks or arrives.
const LOOKS: Duration = Duration::from_millis(250);
/// For how long it is remembered who gave a place: it goes in some ticks after it came.
const GAVE: Duration = Duration::from_secs(10);
/// This player's own edits are looked for from so many frames before the last look to so many after the present: they are signed for one a little ahead.
const OWN: (u64, u64) = (8, 32);

/// The loop's part of W7.
#[derive(Debug, Default)]
pub struct BlobLoop {
    fetcher: Fetcher,
    /// What the present and the agreed state name, as they were followed last.
    names: Names,
    /// The first view is to come, or an import has ended since the last one.
    scan: bool,
    importing: bool,
    /// In a part of a world: when it is looked at next, and who gave which places lately, until when that counts.
    next: Option<HostTime>,
    gave: Vec<(PeerId, Vec<Lack>, HostTime)>,
    /// (Regions) What places name that this machine stores in the domain's file and isn't in: fetched, and served to whoever comes there.
    stored: std::collections::BTreeSet<[u8; 32]>,
    /// This player's own edits whose names are served already, until their frame is past.
    own: std::collections::BTreeSet<(Frame, EntryRef)>,
    /// The present when they were looked for last.
    own_looked: Option<Frame>,
    /// Times the present state was compared with the one followed last, for its new names: for the tests.
    scans: u64,
    /// The members last given to the fetcher.
    peers: std::collections::BTreeSet<PeerId>,
    /// Rechecks of the wanted set against the state, for the tests.
    rechecks: u64,
}

impl BlobLoop {
    pub fn new(p: Params) -> Self {
        BlobLoop { fetcher: Fetcher::new(p), scan: true, ..Default::default() }
    }

    /// This machine's member: it asks for blobs from its own key's place on ([`Fetcher::start_from`]).
    pub(crate) fn start_from(&mut self, me: PeerId) {
        self.fetcher.start_from(me.0);
    }

    /// Each tick, before the messages come in: what this player's own edits name is served from when they are signed, not only once this machine has
    /// stepped them. Whoever steps that frame a moment sooner asks the author at once, as over a home network, and after "lack" from everybody it is ten
    /// seconds until they ask again. It begins where the last look was, however long that is ago: after a hitch the present is past what was signed before
    /// it, and just then the others have asked already (@chunks-reviewer).
    pub(crate) fn note_own(&mut self, me: PeerId, present: Frame, replica: &dyn Replica, agree: &dyn Agreement) {
        let last = self.own_looked.replace(present).unwrap_or(present);
        let (from, to) = (last.min(present).0.saturating_sub(OWN.0), present.0 + OWN.1);
        self.own = self.own.split_off(&(Frame(from), EntryRef(pe_seams::Hash([0; 32]))));
        let mut new = Vec::new();
        for f in (from..=to).map(Frame) {
            let own = agree.entries_at(f).into_iter().flatten().filter(|e| e.entry.author == me);
            for e in own.filter(|e| e.entry.class == Class::Edit) {
                if self.own.insert((f, e.id()))
                    && let Some(tx) = pe_world::edit::Transaction::decode(&e.entry.payload)
                {
                    new.push(tx);
                }
            }
        }
        if new.is_empty() {
            return;
        }
        let Some(snap) = crate::api::snapshot_of(replica) else { return };
        for n in new.iter().flat_map(|tx| pe_blobs::refs::of_transaction(&snap, tx)) {
            self.note(n, Some(me), snap.blob_store());
        }
    }

    /// Step 1: one Bulk message. A fault is the sender's, counted by the fetcher.
    pub(crate) fn receive(&mut self, from: PeerId, bytes: &Bytes, replica: &dyn Replica, now: HostTime) -> bool {
        let Some(snap) = crate::api::snapshot_of(replica) else { return false };
        self.fetcher.receive(from, bytes, snap.blob_store(), now).is_ok()
    }

    /// Each tick, before [`BlobLoop::poll`]: the members it may ask, agreement's other members whose link is up.
    /// Read from agreement and the links' state, not from link events alone, since a link made before the simulation
    /// started (a joiner's to its inviter) has no `LinkUp` here. Given to the fetcher only when it changes.
    pub(crate) fn peers(&mut self, peers: std::collections::BTreeSet<PeerId>) {
        if peers != self.peers {
            self.fetcher.set_up(&peers);
            self.peers = peers;
        }
    }

    /// Each tick: whether a joiner's or a resync's import is under way. Its end means a new state to scan.
    pub(crate) fn importing(&mut self, importing: bool) {
        if self.importing && !importing {
            self.scan = true;
        }
        self.importing = importing;
    }

    /// (Regions) `giver` gave these places: whoever has a place may be the only one who has what is drawn or heard there.
    pub(crate) fn gave(&mut self, giver: PeerId, cells: Vec<Lack>, now: HostTime) {
        self.gave.push((giver, cells, now.plus(GAVE)));
    }

    /// (Regions) `giver` gave a place for the domain's file that names these, each with whether it is a file's manifest.
    pub(crate) fn for_the_file(&mut self, giver: PeerId, files: &[(BlobRef, bool)], store: &BlobStore) {
        for (r, file) in files {
            self.stored.insert(r.hash);
            self.fetcher.note_given(*r, *file, giver, store);
        }
    }

    /// Step 6, after a publication: note the references `view`'s applied edits write, read against the present
    /// state, with each edit's author as the member to ask first; every reference of the state at the first
    /// view; and those it brought after an import (a joiner's, or a member's that jumps ahead in the middle of a game) and
    /// after a repair that replaced the state (an `Unknown` record), which costs the rows it changed. (Regions) In a part of a world
    /// also those that came with a place, whatever way it came in: every [`LOOKS`], for what differs since the last time.
    pub(crate) fn on_view(&mut self, view: &FrameView, replica: &dyn Replica, agree: &dyn Agreement, now: HostTime) {
        let Some(own) = crate::api::snapshot_of(replica) else { return };
        // The world beside this one, while the player is in that.
        let beside = replica.looked_at().and_then(crate::api::snapshot_of);
        let store = own.blob_store().clone();
        let scan = self.scan || view.changes.iter().any(|r| matches!(r.outcome, Outcome::Unknown { .. }));
        if scan {
            self.scans += 1;
            self.scan = false;
            // Whom it comes from may hold what the others lacked.
            self.fetcher.ask_parked_again();
        }
        let snap = beside.as_ref().unwrap_or(&own);
        for rec in
            view.changes.iter().filter(|r| r.class == Class::Edit && matches!(r.outcome, Outcome::Applied { .. }))
        {
            let signed = agree.entries_at(rec.frame).and_then(|es| es.iter().find(|e| e.id() == rec.entry));
            let Some(tx) = signed.and_then(|e| pe_world::edit::Transaction::decode(&e.entry.payload)) else { continue };
            for n in pe_blobs::refs::of_transaction(snap, &tx) {
                self.note(n, Some(rec.author), &store);
            }
        }
        // After the edits: whoever made one is the one to ask for what it names.
        if scan || !own.is_whole() && self.next.is_none_or(|t| now >= t) {
            self.next = Some(now.plus(LOOKS));
            self.gave.retain(|(.., until)| now < *until);
            let came = self.names.follow_present(&own);
            self.note_came(came, &own, &store);
            let came = self.names.follow_beside(beside.as_ref());
            self.note_came(came, beside.as_ref().unwrap_or(&own), &store);
        }
    }

    /// Notes what came, of each object with whoever gave its place as the one to ask first.
    fn note_came(&mut self, came: Vec<Came>, snap: &WorldSnapshot, store: &BlobStore) {
        let places = (!self.gave.is_empty() && came.iter().any(|c| c.1.is_some())).then(|| snap.places());
        // Many things lie in one cell: who gave it is looked up once.
        let mut givers = std::collections::BTreeMap::new();
        for (n, of) in came {
            let cell = places.as_ref().zip(of).and_then(|(p, id)| p.cell(id));
            let holds = |l: &Lack, c| l.cell == c || l.within && crate::walking::lies_in(&c, &l.cell);
            // The last who did.
            let by = |c| self.gave.iter().rev().find(|g| g.1.iter().any(|l| holds(l, c))).map(|g| g.0);
            match cell.and_then(|c| *givers.entry(c).or_insert_with(|| by(c))) {
                Some(giver) => self.fetcher.note_given(n.r, n.file, giver, store),
                None => self.note(n, None, store),
            }
        }
    }

    fn note(&mut self, n: Named, hint: Option<PeerId>, store: &BlobStore) {
        match n.file {
            true => self.fetcher.note_file(n.r, hint, store),
            false => self.fetcher.note(n.r, hint, store),
        }
    }

    /// The hold-until-held seam (blobs.md 5): of `refs`, those this machine's store still lacks, each now wanted.
    pub fn missing(&mut self, refs: &[BlobRef], replica: &dyn Replica) -> Vec<BlobRef> {
        match crate::api::snapshot_of(replica) {
            Some(snap) => self.fetcher.missing(refs, snap.blob_store()),
            None => refs.to_vec(),
        }
    }

    /// End of the tick: the Bulk messages to send. First, when a want has gone a full round unanswered (at most
    /// once a `retry`), the wanted set is checked against the state ([`BlobLoop::recheck`]).
    pub(crate) fn poll(&mut self, now: HostTime, replica: &dyn Replica) -> Vec<(PeerId, Bytes)> {
        if self.fetcher.recheck_due(now) {
            self.recheck(replica, now);
        }
        self.fetcher.poll(now)
    }

    /// What neither the present state nor the agreed one names (an overwritten field, a deleted object, a prediction
    /// rolled back) is retired, and no longer served (blobs.md 4). The present alone would do for neither: it is
    /// speculative, and a prediction that overwrote a field and is later dropped would leave its old blob retired with
    /// nothing to note it again (@engine-architect L4); an agreed name can't be rolled back, and a new
    /// name is in the present. It costs what changed since the last time, however many files the world holds.
    ///
    /// (Regions) What went with its place is served as before if all of it is here, since others who come there may have nobody else to
    /// ask ([`Names::keeps`]). What wasn't here yet isn't fetched any more, until the place is back.
    pub(crate) fn recheck(&mut self, replica: &dyn Replica, now: HostTime) {
        let Some(present) = crate::api::snapshot_of(replica) else { return };
        let mut new = self.names.follow_present(&present);
        if !present.is_whole() {
            // Among them what is back with its place: wanted again, though it may be known.
            self.note_came(std::mem::take(&mut new), &present, present.blob_store());
        }
        if let Some(agreed) = crate::api::agreed_of(replica) {
            new.extend(self.names.follow_agreed(&agreed));
        }
        // An edit's names were noted with its record. One no record told of is noted here, since no later comparison
        // finds it again.
        for (n, _) in new {
            // A file always: known as a plain blob, or as another file's chunk, its own chunks weren't asked for.
            if n.file || !self.fetcher.serves(&n.r) {
                self.note(n, None, present.blob_store());
            }
        }
        let gone = self.names.take_gone();
        let store = present.blob_store();
        let is_kept =
            |h: &[u8; 32]| self.stored.contains(h) || self.names.keeps(h).any(|n| is_here(&(n.r, n.file), store));
        self.fetcher.recheck(gone, |h| self.names.holds(h) || is_kept(h), now);
        self.rechecks += 1;
    }

    /// Whether this machine serves `r` (its world named it).
    pub fn serves(&self, r: &BlobRef) -> bool {
        self.fetcher.serves(r)
    }

    /// The blobs that arrived since the last call (pe-render's stand-ins, blobs.md 6).
    pub fn take_arrived(&mut self) -> Vec<BlobRef> {
        self.fetcher.take_arrived()
    }

    pub fn stats(&self) -> Stats {
        self.fetcher.stats()
    }

    /// Blobs wanted now, and their bytes.
    pub fn wanted(&self) -> (usize, u64) {
        self.fetcher.wanted()
    }

    pub fn scans(&self) -> u64 {
        self.scans
    }

    pub fn rechecks(&self) -> u64 {
        self.rechecks
    }
}

/// Whether all bytes of it are here, with `true` of the file whose manifest it is.
pub(crate) fn is_here((r, file): &(BlobRef, bool), store: &BlobStore) -> bool {
    match file {
        true => Manifest::of(store, r).is_some_and(|m| m.chunks().all(|c| store.get(&c).is_some())),
        false => store.get(r).is_some(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use pe_seams::{Frame, FrameClock, HostTime, MemberKey};
    use pe_world::BlobRef;

    use crate::clock::LocalClock;
    use crate::sim::tests::{Hub, Port, RATE, StillHands, runner};
    use crate::sim::{Budget, Sim};
    use pe_render::present::FrameSlot;

    struct Pair {
        sims: Vec<(Sim, pe_world::BlobStore, MemberKey)>,
        ports: crate::api::Ports,
        clock: Arc<dyn FrameClock>,
        hub: Hub,
        f: u64,
    }

    impl Pair {
        /// Two members over the in-process network, each with its own blob store; A has pe-api's ports.
        fn new(seed: u64) -> Pair {
            use pe_agree::Node;
            use pe_seams::Pos;
            use pe_seams::agree::{Cut, CutRef};
            use pe_seams::test_util::TestKeys;
            let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
            let keys = TestKeys::new(seed, 2);
            let members = keys.sorted_keys();
            let line = pe_world::preset::m1_line();
            let hub = Hub::default();
            let mut sims: Vec<(Sim, pe_world::BlobStore, MemberKey)> = Vec::new();
            let mut ports_a = None;
            for i in 0..2 {
                let me = keys.key(i);
                let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
                let config = crate::genesis::world_node(line, members.clone(), genesis);
                let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
                let store = pe_world::BlobStore::default();
                let world = pe_world::preset::ball_pit_with(5, store.clone(), Pos::ORIGIN, 8);
                let replica =
                    crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
                let other = keys.key(1 - i);
                let mut sim =
                    Sim::new(Box::new(node), replica, clock.clone(), Arc::new(FrameSlot::new()), Budget::new(RATE))
                        .with_local(me, keys.nonce(i, 0), Arc::new(StillHands([0.5 - i as f32, 1.0, -0.4])))
                        .with_transport(Box::new(Port::new(me, hub.clone())), None)
                        .with_linked(vec![other]);
                if i == 0 {
                    let snap = crate::api::snapshot_of(sim.replica_for_tests()).expect("a pe-world replica");
                    let facts = crate::api::Facts { world_name: "Pit".into(), line, rate: RATE, me: Some(me) };
                    let ports = crate::api::Ports::new(snap, facts, || {});
                    sim = sim.with_api(ports.clone());
                    ports_a = Some(ports);
                }
                sims.push((sim, store, me));
            }
            Pair { sims, ports: ports_a.expect("A's ports"), clock, hub, f: 0 }
        }

        fn now(&self) -> HostTime {
            self.clock.host_time_of(Frame(self.f))
        }

        fn run(&mut self, n: u64) {
            for _ in 0..n {
                self.f += 1;
                let now = self.now();
                self.hub.now.store(now.0, Ordering::SeqCst);
                for (s, _, _) in self.sims.iter_mut() {
                    s.tick(now).expect("ticked");
                }
            }
        }

        /// A's edit, through pe-api's queue: a ball's `Renderer.mesh` (a display blob, so its entry carries
        /// only the reference) is `bytes`, which A's store holds.
        fn mesh(&mut self, bytes: &[u8]) -> BlobRef {
            use pe_api::queue::Submission;
            use pe_world::edit::{Actor, Op, Target, Transaction};
            let r = self.sims[0].1.put(bytes);
            let snap = crate::api::snapshot_of(self.sims[0].0.replica_for_tests()).expect("A's world");
            let desc = snap.component("Renderer").expect("Renderer").clone();
            let field = desc.fields().iter().position(|f| f.name == "mesh").expect("mesh") as u16;
            let ball = *snap.all().iter().find(|&&o| snap.components_on(o).contains(&desc.id())).expect("a ball");
            let mut value = r.hash.to_vec();
            value.extend_from_slice(&r.len.to_le_bytes());
            let set = Op::SetField { id: Target::Existing(ball), component: desc.id(), instance: 0, field, value };
            let tx = Transaction {
                inline: vec![],
                actor: Actor::Person,
                label: None,
                preconditions: vec![],
                ops: vec![set],
                blobs: vec![],
            };
            self.ports.queue.submit(Submission { tx, base: self.f }).expect("room in the queue");
            r
        }
    }

    /// Whether a snapshot names `r`.
    fn names(snap: Option<Arc<pe_world::WorldSnapshot>>, r: &BlobRef) -> bool {
        snap.is_some_and(|s| pe_blobs::refs::of_snapshot(&s).iter().any(|n| n.r == *r))
    }

    /// Two members over the in-process network, each with its own blob store. A puts a 1 MiB blob into its store and
    /// points a ball's `Renderer.mesh` at it through pe-api's queue. B applies the edit, wants the blob, asks A
    /// over the Bulk lane and stores the bytes A serves.
    #[test]
    fn a_display_blob_one_member_wrote_reaches_the_other_member_s_store() {
        let mut p = Pair::new(21);
        p.run(10);
        // B noted the preset's references at its first view: every one is in its store already.
        assert_eq!(p.sims[1].0.blobs().wanted(), (0, 0));
        assert_eq!(p.sims[1].0.blobs().scans(), 1);
        let mesh: Vec<u8> = (0..1usize << 20).map(|i| (i * 7 + i / 251) as u8).collect();
        let r = p.mesh(&mesh);
        let mut waited = 0;
        while p.sims[1].1.get(&r).is_none() && waited < 600 {
            p.run(1);
            waited += 1;
        }
        let sims = &mut p.sims;
        assert_eq!(sims[1].1.get(&r).as_deref(), Some(&mesh[..]), "B has A's bytes after {waited} frames");
        assert_eq!(sims[1].0.blobs().take_arrived(), vec![r]);
        let (a, b) = (sims[0].0.stats(), sims[1].0.stats());
        println!("A {:?}\nB {:?}\nafter {waited} frames", a.blobs, b.blobs);
        assert_eq!((b.blobs.fetched, b.blobs.fetched_bytes, b.blobs.faults), (1, 1 << 20, 0));
        assert_eq!((a.blobs.served, a.blobs.served_bytes, a.blobs.faults), (1, 1 << 20, 0));
        assert_eq!((a.bulk_refused, b.bulk_refused, a.unrouted, b.unrouted), (0, 0, 0, 0));
        // A, which made it, never wanted it; B wants nothing more.
        assert_eq!((a.blobs.fetched, sims[1].0.blobs().wanted()), (0, (0, 0)));
    }

    /// A file one member adds reaches the other whole, byte for byte: its manifest in the entry, its chunks after it. And
    /// the song on it is at the same place for both at each agreed frame, through a pause (world-model.md 3.2).
    #[test]
    fn a_file_one_member_adds_is_whole_at_the_other_and_plays_at_the_same_place() {
        use pe_api::queue::Submission;
        use pe_world::components::{File, Playback, file_kind, ids};
        use pe_world::edit::{Actor, Op, Row, Target, Transaction};
        use pe_world::file::{CHUNK, Manifest, take_in};
        let mut p = Pair::new(23);
        p.run(10);
        let bytes: Vec<u8> = (0..3 * CHUNK as usize + 777).map(|i| (i * 7 + i / 251 + (i >> 20)) as u8).collect();
        let (content, len) = take_in(&mut &bytes[..], &p.sims[0].1).expect("taken in");
        let manifest = p.sims[0].1.get(&content).unwrap().to_vec();
        let tx = |ops, inline: Vec<Vec<u8>>, blobs| Transaction {
            inline,
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs,
        };
        let song = Playback { duration: 600_000_000, playing: 1, ..Playback::default() };
        let rows = vec![
            Row::of(&pe_sim::Transform::at(pe_seams::Pos::ORIGIN)),
            Row::of(&File { content, len, kind: file_kind::SOUND, card: 1, _pad: [0; 3] }),
            Row::of(&song),
        ];
        let make = Op::Create { new: 0, parent: Target::Root, index: None, rows };
        p.ports
            .queue
            .submit(Submission { tx: tx(vec![make], vec![manifest], vec![content]), base: p.f })
            .expect("room");
        let whole = |s: &pe_world::BlobStore| Manifest::of(s, &content).is_some_and(|m| m.held(s) == len);
        let mut waited = 0;
        while !whole(&p.sims[1].1) && waited < 600 {
            p.run(1);
            waited += 1;
        }
        let mut out = Vec::new();
        Manifest::of(&p.sims[1].1, &content)
            .expect("the manifest came")
            .write_to(&p.sims[1].1, &mut out)
            .expect("whole");
        assert!(out == bytes, "the same bytes, after {waited} frames");
        assert_eq!(p.sims[1].0.stats().blobs.faults, 0);

        let at = |p: &Pair, i: usize| {
            let s = crate::api::agreed_of(p.sims[i].0.replica_for_tests()).expect("an agreed state");
            let id = *s.all().iter().find(|&&o| s.components_on(o).contains(&ids::PLAYBACK))?;
            let row = s.fields_of(id, ids::PLAYBACK).expect("its row");
            let field = |name: &str| match row.iter().find(|f| f.0 == name) {
                Some((_, pe_world::Value::U(v))) => *v,
                f => panic!("{name}: {f:?}"),
            };
            Some((id, field("playing"), field("position"), field("anchor")))
        };
        // Its bytes travel on the prediction, so they may be there before both have agreed on the object.
        let mut waited = 0;
        while (0..2).any(|i| at(&p, i).is_none()) && waited < 600 {
            p.run(1);
            waited += 1;
        }
        let id = at(&p, 0).expect("the song, agreed").0;
        let playing = |v: u32| {
            let (component, field, value) = (ids::PLAYBACK, 4, v.to_le_bytes().to_vec());
            Op::SetField { id: Target::Existing(id), component, instance: 0, field, value }
        };
        p.ports.queue.submit(Submission { tx: tx(vec![playing(0)], vec![], vec![]), base: p.f }).expect("room");
        let mut waited = 0;
        while (0..2).any(|i| at(&p, i).is_none_or(|s| s.1 == 1)) && waited < 600 {
            p.run(1);
            waited += 1;
        }
        let a = at(&p, 0);
        assert_eq!(a, at(&p, 1), "one row for both, after {waited} frames");
        let a = a.expect("still there");
        assert!(a.1 == 0 && a.2 > 0 && a.2 < 600_000_000, "{a:?}");
    }

    /// A name that came with no edit's record, as one a script writes does, is noted at the next recheck, and no longer
    /// served once it has gone.
    #[test]
    fn a_name_no_record_told_of_is_noted_at_the_recheck() {
        use pe_seams::test_util::TestKeys;
        use pe_world::components::Standard;
        let keys = TestKeys::new(24, 1);
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        // The same world, with a ball whose colour map is `map`.
        let with = |map: Option<BlobRef>| {
            let store = pe_world::BlobStore::default();
            let mut w = pe_world::preset::ball_pit_with(5, store, pe_seams::Pos::ORIGIN, 8);
            if let Some(color_map) = map {
                let (id, looks) = w.store().iter::<Standard>().next().map(|(id, a)| (id, *a)).expect("a ball");
                w.insert(id, Standard { color_map, ..looks }).expect("its looks");
            }
            let members = keys.sorted_keys();
            crate::world::ball_pit(w, &members, keys.key(0), RATE, clock.clone(), runner()).expect("a replica")
        };
        let r = BlobRef::of(b"what a script chose");
        let (before, after) = (with(None), with(Some(r)));
        let mut blobs = super::BlobLoop::new(pe_blobs::Params::default());
        blobs.recheck(&*before, HostTime(0));
        assert!(!blobs.serves(&r));
        blobs.recheck(&*after, HostTime(1));
        assert!(blobs.serves(&r) && blobs.fetcher.is_wanted(&r));
        blobs.recheck(&*before, HostTime(2));
        assert!(!blobs.serves(&r) && !blobs.fetcher.is_wanted(&r));
    }

    /// A recheck while a prediction has overwritten a field keeps the blob the agreed state still names
    /// (@engine-architect L4): A's mesh is X, agreed; A's next edit sets it to Y, and a recheck
    /// between that edit's prediction and its agreement still serves X, which a rollback of the edit would restore.
    #[test]
    fn a_recheck_keeps_what_the_agreed_state_names_while_a_prediction_overwrote_it() {
        let mut p = Pair::new(22);
        p.run(10);
        let x = p.mesh(&[7u8; 4000]);
        let mut waited = 0;
        while !names(crate::api::agreed_of(p.sims[0].0.replica_for_tests()), &x) && waited < 600 {
            p.run(1);
            waited += 1;
        }
        assert!(p.sims[0].0.blobs().serves(&x), "A serves X once X is agreed ({waited} frames)");
        let y = p.mesh(&[9u8; 4000]);
        let mut waited = 0;
        while !names(crate::api::snapshot_of(p.sims[0].0.replica_for_tests()), &y) && waited < 60 {
            p.run(1);
            waited += 1;
        }
        let replica = p.sims[0].0.replica_for_tests();
        let (present, agreed) = (crate::api::snapshot_of(replica), crate::api::agreed_of(replica));
        assert!(!names(present, &x), "the prediction overwrote X ({waited} frames)");
        assert!(names(agreed, &x), "the agreed state still names X");
        let now = p.now();
        p.sims[0].0.recheck_blobs(now);
        assert!(p.sims[0].0.blobs().serves(&x), "A still serves X");
        assert!(p.sims[0].0.blobs().serves(&y), "and Y");
        assert_eq!(p.sims[0].0.blobs().rechecks(), 1);
    }
}
