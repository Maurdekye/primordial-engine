//! (Regions, step 4; [`crate::standstill`]) Whether something the player built, changed or deleted is gone after all began anew: it counted in their
//! own world, but was refused in the version of the place that counts, for example because the thing lies elsewhere there. The edits themselves are
//! signed, and everybody has them. So it goes by what each of them did in this player's world just before, compared with the world once all
//! places are in.

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;

use pe_seams::{Class, EntryRef, Frame, MemberKey, ObjectId, SignedEntry};
use pe_sim::ComponentId;
use pe_world::branch::decode_edit;
use pe_world::edit::{Op, Target};
use pe_world::here::Found;
use pe_world::{Version, WorldSnapshot};

/// What is there of an edit's in a world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Did {
    /// The object is here.
    Made(ObjectId),
    Deleted(ObjectId),
    /// It wrote this row last.
    Wrote(ObjectId, ComponentId),
    /// It lies in that object, or in none.
    Put(ObjectId, Option<ObjectId>),
}

impl Did {
    fn of(&self) -> ObjectId {
        match *self {
            Did::Made(id) | Did::Deleted(id) | Did::Wrote(id, _) | Did::Put(id, _) => id,
        }
    }

    /// `by`: the edit.
    fn is_so(&self, w: &WorldSnapshot, by: EntryRef) -> bool {
        match *self {
            Did::Made(id) => w.exists(id),
            Did::Deleted(id) => matches!(w.find(id), Found::Gone { by: b } if b == by),
            Did::Wrote(id, c) => {
                let Version { entry, .. } = w.row_version_of(id, c);
                w.exists(id) && entry == by
            }
            Did::Put(id, parent) => w.exists(id) && w.parent(id) == parent,
        }
    }
}

/// This player's edits that haven't settled yet, with the frame of each. They are kept as they come: a standstill lasts for minutes, and by then the
/// log has them on the disk only (@chunks-reviewer).
#[derive(Debug, Default)]
pub struct Own {
    all: VecDeque<(Frame, SignedEntry)>,
    /// All before this frame is in.
    to: Frame,
}

impl Own {
    /// Once a second at least. `entries` gives those of a frame that is still in memory; all before `settled` can go.
    pub fn look<'a>(
        &mut self,
        me: &MemberKey,
        (settled, frame): (Frame, Frame),
        entries: impl Fn(Frame) -> &'a [SignedEntry],
    ) {
        for f in self.to.max(settled).0..frame.0 {
            let own = entries(Frame(f)).iter().filter(|e| e.entry.author == *me && e.entry.class == Class::Edit);
            self.all.extend(own.map(|e| (Frame(f), e.clone())));
        }
        self.to = self.to.max(frame);
        while self.all.front().is_some_and(|(f, _)| *f < settled) {
            self.all.pop_front();
        }
    }

    /// Those before `frame`, in order.
    pub fn before(&self, frame: Frame) -> impl Iterator<Item = &SignedEntry> {
        self.all.iter().filter(move |(f, _)| *f < frame).map(|(_, e)| e)
    }
}

/// This player's edits that nothing has settled of yet, each with what there was of it before all began anew.
#[derive(Debug, Default)]
pub struct Before(Vec<(EntryRef, Vec<Did>)>);

impl Before {
    /// `entries`: all from where all was settled here last, in order. `world`: this player's, just before.
    pub fn of<'a>(me: &MemberKey, entries: impl IntoIterator<Item = &'a SignedEntry>, world: &WorldSnapshot) -> Before {
        let mut all = Vec::new();
        for e in entries.into_iter().filter(|e| e.entry.author == *me && e.entry.class == Class::Edit) {
            let Some((tx, from)) = decode_edit(e) else { continue };
            let made = |k: u32| ObjectId::created(from.line, *me, from.chain, from.seq, k);
            let id = |t: &Target| match *t {
                Target::Existing(id) => Some(id),
                Target::New(k) => Some(made(k)),
                Target::Root => None,
            };
            let did = tx.ops.iter().filter_map(|op| match op {
                Op::Create { new, .. } | Op::Copy { new, .. } => Some(Did::Made(made(*new))),
                Op::Undelete { id } | Op::Bring { id, .. } => Some(Did::Made(*id)),
                Op::Delete { id: t } => Some(Did::Deleted(id(t)?)),
                Op::SetRow { id: t, row } => Some(Did::Wrote(id(t)?, row.component)),
                Op::SetField { id: t, component, .. }
                | Op::SetFieldIn { id: t, component, .. }
                | Op::SetLink { id: t, component, .. }
                | Op::SetAsset { id: t, component, .. } => Some(Did::Wrote(id(t)?, *component)),
                Op::Reparent { id: t, parent, .. } => Some(Did::Put(id(t)?, id(parent))),
                // That a row is gone says nothing of who took it, and what concerns scripts everybody has whole.
                _ => None,
            });
            // What somebody changed again since, or what never counted here, isn't gone now.
            let by = from.entry;
            let mut did: Vec<Did> = did.filter(|d| d.is_so(world, by)).collect();
            did.dedup();
            if !did.is_empty() {
                all.push((by, did));
            }
        }
        Before(all)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// How many of them are gone, wholly or in part, from `world` as it is once all places are in. `since`: all entries since just before, in
    /// order: what somebody did to the same thing after that isn't lost, and neither is what they deleted.
    pub fn gone<'a>(&self, since: impl IntoIterator<Item = &'a SignedEntry>, world: &WorldSnapshot) -> usize {
        let (mut touched, mut ids) = (BTreeSet::new(), BTreeSet::new());
        for e in since.into_iter().filter(|e| e.entry.class == Class::Edit) {
            let Some((tx, from)) = decode_edit(e) else { continue };
            ids.insert(from.entry);
            tx.ops.iter().for_each(|op| op.changes(|id| _ = touched.insert(id)));
        }
        let is_gone = |by: EntryRef, d: &Did| {
            let later = matches!(world.find(d.of()), Found::Gone { by } if ids.contains(&by));
            !later && !touched.contains(&d.of()) && !d.is_so(world, by)
        };
        self.0.iter().filter(|(by, did)| did.iter().any(|d| is_gone(*by, d))).count()
    }
}

/// From just before F until all places are in.
pub struct Compares {
    pub before: Before,
    /// The first frame whose entries aren't in `before`, and F.
    pub since: Frame,
    pub from: Frame,
}

/// This player's world on the last tick before F, for [`Before`].
#[derive(Clone)]
pub struct Last {
    pub world: Arc<WorldSnapshot>,
    pub at: Frame,
    /// Up to where all was settled.
    pub settled: Frame,
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use pe_seams::Outcome;
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_sim::Transform;
    use pe_world::components::RigidBody;
    use pe_world::edit::{Actor, Row, Transaction};
    use pe_world::{BlobStore, World, perm};

    use super::*;

    fn edit(b: &mut EntryBuilder, ops: Vec<Op>) -> SignedEntry {
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        b.next(Class::Edit, Frame(1), Bytes::from(tx.encode()))
    }

    /// The world after `all`, without those that it refuses.
    fn after(from: &World, all: &[&SignedEntry], refuses: &[&SignedEntry]) -> Arc<WorldSnapshot> {
        let mut w = from.clone();
        for e in all.iter().filter(|e| refuses.iter().all(|r| r.id() != e.id())) {
            let (outcome, _) = w.apply_edit(Frame(1), e);
            assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
        }
        w.snapshot(Frame(1))
    }

    /// Ten minutes in which nothing settles, and only the last minute is still in memory: all of the player's own edits are there, once each, and
    /// nobody else's. What has settled goes. Red if they are read from memory at the end.
    #[test]
    fn a_player_s_edits_are_kept_until_they_settle() {
        let keys = TestKeys::new(1, 2);
        let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
        let mut own = Own::default();
        let all: Vec<Vec<SignedEntry>> = (0..36_000u64)
            .map(|f| if f % 600 == 0 { vec![edit(&mut b, vec![]), edit(&mut a, vec![])] } else { Vec::new() })
            .collect();
        let seqs = |own: &Own, to: u64| own.before(Frame(to)).map(|e| e.entry.seq).collect::<Vec<_>>();
        let me = keys.key(0);
        for frame in (0..=36_000).step_by(60) {
            let entries = |f: Frame| if f.0 + 3_600 < frame { &[][..] } else { &all[f.0 as usize][..] };
            own.look(&me, (Frame(1_000), Frame(frame)), entries);
        }
        assert_eq!(seqs(&own, 36_000), (3..=60).collect::<Vec<_>>());
        assert_eq!(seqs(&own, 1_201), [3]);
        own.look(&me, (Frame(35_000), Frame(36_000)), |_| &[]);
        assert_eq!(seqs(&own, 36_000), [60]);
    }

    /// One edit of each kind is refused in the version that counts, and only those count as gone: not what counted there too, what the player
    /// had changed again, what never counted here, or what somebody changed or deleted afterwards. Red with nothing asked of who did it.
    #[test]
    fn only_what_counted_here_and_is_refused_there_is_gone() {
        let keys = TestKeys::new(1, 2);
        let mut w = World::new(1, BlobStore::default());
        for i in 0..2 {
            w.set_member(keys.key(i), perm::EDITOR);
        }
        let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
        let make =
            || Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![Row::of(&Transform::IDENTITY)] };
        let set = |x: ObjectId| Op::SetRow { id: Target::Existing(x), row: Row::of(&RigidBody::STATIC_DEFAULT) };
        let delete = |x: ObjectId| Op::Delete { id: Target::Existing(x) };
        // Four things that are there from before.
        let old: Vec<SignedEntry> = (0..4).map(|_| edit(&mut b, vec![make()])).collect();
        for e in &old {
            drop(w.apply_edit(Frame(1), e));
        }
        let of = |e: &SignedEntry| ObjectId::created(e.entry.line, e.entry.author, e.entry.chain, e.entry.seq, 0);
        let [p, q, r, s] = [&old[0], &old[1], &old[2], &old[3]].map(of);
        let made = edit(&mut a, vec![make()]);
        let stays = edit(&mut a, vec![make()]);
        let deleted = edit(&mut a, vec![delete(p)]);
        let first = edit(&mut a, vec![set(q)]);
        let again = edit(&mut a, vec![set(q)]);
        let put = Op::Reparent { id: Target::Existing(r), parent: Target::Existing(s), index: None, keep_world: true };
        let put = edit(&mut a, vec![put]);
        let theirs = edit(&mut b, vec![make()]);
        let all = [&made, &stays, &deleted, &first, &again, &put, &theirs];
        let here = after(&w, &all, &[]);
        let me = keys.key(0);
        let before = Before::of(&me, all.map(|e| e as &SignedEntry), &here);
        let gone = |refuses: &[&SignedEntry]| before.gone([], &after(&w, &all, refuses));
        assert_eq!(gone(&[]), 0);
        for (one, n) in [(&made, 1), (&stays, 1), (&deleted, 1), (&first, 0), (&again, 1), (&put, 1), (&theirs, 0)] {
            assert_eq!(gone(&[one]), n, "{:?}", one.entry.seq);
        }
        assert_eq!(gone(&[&made, &deleted, &again, &put]), 4);

        // What never counted here isn't gone either.
        let without = Before::of(&me, all.map(|e| e as &SignedEntry), &after(&w, &all, &[&made]));
        assert_eq!(without.gone([], &after(&w, &all, &[&made])), 0);

        // Somebody deletes what was made, and changes the row that was written.
        let later = [edit(&mut b, vec![delete(of(&made))]), edit(&mut b, vec![set(q)])];
        let then = after(&w, &all.into_iter().chain(&later).collect::<Vec<_>>(), &[]);
        assert_eq!(before.gone(&later, &then), 0);
        assert_eq!(before.gone([], &then), 2, "it goes by what was signed since");
    }
}
