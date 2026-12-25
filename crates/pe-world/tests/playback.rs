//! The play position (world-model.md 3.2, `Playback`): agreed state worked out from the row and the frame, settled by
//! every write, with no clock value in any edit.

use bytes::Bytes;
use pe_core::{Frame, MemberKey, ObjectId, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, FieldPath, Outcome, Reason, SignedEntry};
use pe_sim::Transform;
use pe_world::components::{Folder, Playback, Playlist, ids};
use pe_world::content::Content;
use pe_world::edit::{Actor, Op, Row, Scope, Target, Transaction};
use pe_world::{BlobRef, BlobStore, World, perm};

const S: u64 = 1_000_000;
const POSITION: u16 = 0;
const ANCHOR: u16 = 1;
const PERIOD: u16 = 3;
const PLAYING: u16 = 4;

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

fn row<T: pe_sim::Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

/// A four-minute song, playing from its start, whatever `anchor` its author wrote.
fn song() -> Playback {
    Playback { position: 0, anchor: 77_777, duration: 240 * S, period: 0, playing: 1, _pad: 0 }
}

struct Fx {
    a: EntryBuilder,
    b: EntryBuilder,
    w: World,
    song: ObjectId,
}

/// A world at 60 frames a second, whose member A put the song in at frame 600.
fn fx() -> Fx {
    let keys = TestKeys::new(1, 2);
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys.key(0), perm::EDITOR);
    w.set_member(keys.key(1), perm::EDITOR);
    assert_eq!(w.rate().hz(), 60);
    let mut f = Fx { a: EntryBuilder::new(&keys, 0), b: EntryBuilder::new(&keys, 1), w, song: ObjectId::from_u128(0) };
    let rows = vec![row(Transform::at(Pos::ORIGIN)), row(song())];
    let o = f.by_a(600, vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }]);
    let Outcome::Applied { created, .. } = o else { panic!("{o:?}") };
    f.song = created[0];
    f
}

fn sign(b: &mut EntryBuilder, frame: u64, t: &Transaction) -> SignedEntry {
    b.next(Class::Edit, Frame(frame), Bytes::from(t.encode()))
}

impl Fx {
    fn by_a(&mut self, frame: u64, ops: Vec<Op>) -> Outcome {
        let e = sign(&mut self.a, frame, &tx(ops));
        self.w.apply_edit(Frame(frame), &e).0
    }

    fn set(&mut self, frame: u64, field: u16, value: &[u8]) -> Outcome {
        self.by_a(frame, vec![set(self.song, field, value)])
    }

    fn undo(&mut self, frame: u64, o: &Outcome) -> Outcome {
        let Outcome::Applied { inverse: Some(b), .. } = o else { panic!("{o:?}") };
        let t = Transaction::decode(b).expect("the inverse decodes");
        let e = sign(&mut self.a, frame, &t);
        self.w.apply_edit(Frame(frame), &e).0
    }

    fn row(&self) -> Playback {
        *self.w.store().get::<Playback>(self.song).expect("the song's row")
    }

    fn at(&self, frame: u64) -> u64 {
        self.row().at(frame, 60)
    }
}

fn set(id: ObjectId, field: u16, value: &[u8]) -> Op {
    let id = Target::Existing(id);
    Op::SetField { id, component: ids::PLAYBACK, instance: 0, field, value: value.to_vec() }
}

fn ok(o: &Outcome) {
    assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
}

#[test]
fn a_song_plays_from_the_frame_it_was_put_in() {
    let f = fx();
    assert_eq!(f.row().anchor, 600, "the entry's frame, not the author's");
    assert_eq!(f.at(600), 0);
    assert_eq!(f.at(600 + 60 * 30), 30 * S);
}

#[test]
fn pause_resume_and_skip_are_field_writes() {
    let mut f = fx();
    ok(&f.set(600 + 60 * 30, PLAYING, &0u32.to_le_bytes()));
    assert_eq!((f.row().position, f.row().playing), (30 * S, 0), "paused where it had got to");
    assert_eq!(f.at(1_000_000), 30 * S);
    ok(&f.set(10_000, PLAYING, &1u32.to_le_bytes()));
    assert_eq!(f.at(10_000), 30 * S, "and it goes on from there");
    assert_eq!(f.at(10_060), 31 * S);
    ok(&f.set(10_060, POSITION, &(90 * S).to_le_bytes()));
    assert_eq!((f.at(10_060), f.at(10_120)), (90 * S, 91 * S), "a skip while playing plays on");
    ok(&f.set(10_120, PERIOD, &(600 * S).to_le_bytes()));
    assert_eq!(f.at(10_120), 91 * S, "another field leaves the position alone");
}

#[test]
fn two_presses_of_pause_are_one_pause() {
    let mut f = fx();
    ok(&f.set(1_200, PLAYING, &0u32.to_le_bytes()));
    let e = sign(&mut f.b, 1_203, &tx(vec![set(f.song, PLAYING, &0u32.to_le_bytes())]));
    ok(&f.w.apply_edit(Frame(1_203), &e).0);
    assert_eq!((f.at(1_203), f.row().playing), (10 * S, 0));
}

#[test]
fn only_the_world_writes_the_anchor() {
    let mut f = fx();
    for op in [
        set(f.song, ANCHOR, &5u64.to_le_bytes()),
        Op::SetFieldIn {
            id: Target::Existing(f.song),
            component: ids::PLAYBACK,
            instance: 0,
            field: ANCHOR,
            value: 5u64.to_le_bytes().to_vec(),
            scope: Scope::Everyone,
        },
    ] {
        let Outcome::Refused { reason, .. } = f.by_a(700, vec![op]) else { panic!("a clock value was taken") };
        let field = Some(FieldPath { component: ids::PLAYBACK.0, field: ANCHOR.into() });
        assert_eq!(reason, Reason::Invalid { field });
    }
    let whole = Playback { position: 5 * S, anchor: u64::MAX, ..song() };
    ok(&f.by_a(700, vec![Op::SetRow { id: Target::Existing(f.song), row: row(whole) }]));
    assert_eq!((f.row().anchor, f.at(760)), (700, 6 * S), "a whole row takes its position, from now");
}

/// The undo of a skip goes back to where the song was when it was skipped, not to its last write (@api-eng).
#[test]
fn undoing_a_skip_or_a_pause_returns_to_where_the_song_was() {
    let mut f = fx();
    let skip = f.set(600 + 60 * 40, POSITION, &(200 * S).to_le_bytes());
    ok(&f.undo(600 + 60 * 45, &skip));
    assert_eq!(f.at(600 + 60 * 45), 40 * S);
    let gone = f.by_a(
        600 + 60 * 50,
        vec![Op::RemoveRow {
            id: Target::Existing(f.song),
            component: ids::PLAYBACK,
            instance: 0,
            tag: u128::from_le_bytes(f.w.store().row_version(ids::PLAYBACK, f.song).unwrap().tag),
        }],
    );
    assert!(f.w.store().get::<Playback>(f.song).is_none(), "{gone:?}");
    ok(&f.undo(600 + 60 * 80, &gone));
    assert_eq!(f.at(600 + 60 * 80), 45 * S, "five seconds on, when its row was removed");
}

/// A deleted song that comes back goes on from the delete: the time it was gone doesn't count (@api-eng).
#[test]
fn an_undeleted_song_goes_on_from_its_delete() {
    let mut f = fx();
    let gone = f.by_a(600 + 60 * 20, vec![Op::Delete { id: Target::Existing(f.song) }]);
    ok(&f.undo(600 + 60 * 25, &gone));
    assert_eq!((f.row().anchor, f.at(600 + 60 * 25)), (600 + 60 * 25, 20 * S));
}

/// A song deleted with its folder and brought back alone was stored, not played, so it starts from where it was put away.
/// One deleted with an ordinary parent had been playing, and goes on from the delete.
#[test]
fn a_song_undeleted_out_of_its_deleted_folder_took_no_time() {
    for (folder, position) in [(true, 30 * S), (false, 90 * S)] {
        let mut f = fx();
        f.w.register_folders();
        let mut rows = vec![row(Transform::at(Pos::ORIGIN))];
        rows.extend(folder.then(|| row(Folder::default())));
        let o = f.by_a(1_200, vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }]);
        let Outcome::Applied { created, .. } = &o else { panic!("{o:?}") };
        let parent = created[0];
        let rows = vec![row(Transform::local([0.0; 3])), row(Playback { position: 30 * S, ..song() })];
        let o = f.by_a(1_200, vec![Op::Create { new: 0, parent: Target::Existing(parent), index: None, rows }]);
        let Outcome::Applied { created, .. } = &o else { panic!("{o:?}") };
        let kept = created[0];
        ok(&f.by_a(1_200 + 60 * 60, vec![Op::Delete { id: Target::Existing(parent) }]));
        let back = 1_200 + 60 * 70;
        ok(&f.by_a(back, vec![Op::Undelete { id: kept }]));
        assert!(!f.w.inert(kept), "its parent is still gone");
        let p = f.w.store().get::<Playback>(kept).unwrap();
        assert_eq!((p.anchor, p.position), (back, position), "folder: {folder}");
    }
}

/// Saved while playing, it goes on in another world, whose frames start again.
#[test]
fn a_saved_song_goes_on_in_another_world() {
    let mut f = fx();
    f.w.set_frame(Frame(600 + 60 * 100));
    let saved = Content::from_world(&f.w, &[f.song], Pos::ORIGIN, None).expect("saved");
    let kept: Vec<Playback> = saved.items[0]
        .rows
        .iter()
        .filter(|r| r.0 == ids::PLAYBACK)
        .map(|r| bytemuck::pod_read_unaligned(&r.1))
        .collect();
    assert_eq!(kept, [Playback { position: 100 * S, anchor: 0, ..song() }]);

    let mut g = fx();
    g.w.set_member(MemberKey::LOGIC, perm::EDITOR);
    let (line, chain) = (g.w.line(), pe_core::ChainId(pe_core::Hash::ZERO));
    let draft = pe_world::Draft { author: MemberKey::LOGIC, line, chain, seq: 1 };
    assert!(saved.place(&mut g.w, Frame(9_000), Pos::ORIGIN, &draft).whole());
    let made = pe_core::ObjectId::created(line, MemberKey::LOGIC, chain, 1, 0);
    let p = g.w.store().get::<Playback>(made).expect("its row");
    assert_eq!((p.anchor, p.at(9_060, 60)), (9_000, 101 * S));
}

/// A song in a folder is stored, not played: a copy of it, a save and an undo all take the position stored, however long
/// it has lain there (@world-model). A copy of one that plays goes on in step with it.
#[test]
fn a_song_in_a_folder_takes_no_time() {
    let mut f = fx();
    f.w.register_folders();
    let o = f.by_a(
        1_200,
        vec![Op::Create {
            new: 0,
            parent: Target::Root,
            index: None,
            rows: vec![row(Transform::at(Pos::ORIGIN)), row(Folder::default())],
        }],
    );
    let Outcome::Applied { created, .. } = &o else { panic!("{o:?}") };
    let folder = Target::Existing(created[0]);
    let put = Playback { position: 30 * S, ..song() };
    let rows = vec![row(Transform::local([0.0; 3])), row(put)];
    let o = f.by_a(1_200, vec![Op::Create { new: 0, parent: folder, index: None, rows }]);
    let Outcome::Applied { created, .. } = &o else { panic!("{o:?}") };
    let (stored, playing) = (created[0], f.song);
    assert!(f.w.inert(stored));
    let hour = 1_200 + 60 * 3_600;
    f.w.set_frame(Frame(hour));
    let copy = |source| Op::Copy {
        source: Target::Existing(source),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 1,
        of: pe_world::edit::copied_mark(&[source]),
    };
    let o = f.by_a(hour, vec![copy(stored)]);
    let Outcome::Applied { created, .. } = &o else { panic!("{o:?}") };
    let p = *f.w.store().get::<Playback>(created[0]).unwrap();
    assert_eq!((p.anchor, p.at(hour + 60, 60)), (hour, 31 * S), "it starts from where it was put away");
    let saved = Content::from_world(&f.w, &[f.w.store().parent(stored).unwrap()], Pos::ORIGIN, None).expect("saved");
    let kept: Playback =
        bytemuck::pod_read_unaligned(&saved.items[1].rows.iter().find(|r| r.0 == ids::PLAYBACK).unwrap().1);
    assert_eq!((kept.position, kept.anchor), (30 * S, 0));

    ok(&f.by_a(hour, vec![set(playing, POSITION, &0u64.to_le_bytes())]));
    let o = f.by_a(hour + 120, vec![copy(playing)]);
    let Outcome::Applied { created, .. } = &o else { panic!("{o:?}") };
    let p = *f.w.store().get::<Playback>(created[0]).unwrap();
    assert_eq!(p.at(hour + 600, 60), f.at(hour + 600), "in step with its source");
}

/// Beside a `Playlist`, the playback runs over the list's cycle, and a pause in the third clip stays there.
#[test]
fn a_playlist_s_playback_settles_within_its_cycle() {
    let mut f = fx();
    let mut l = Playlist { gap: 60 * S, ..Playlist::default() };
    for k in 0..3 {
        (l.clips[k], l.lengths[k]) = (BlobRef::of(&[k as u8; 300]), 120 * S);
    }
    let start = Playback { position: l.start_of(2), duration: 0, ..song() };
    let id = Target::Existing(f.song);
    ok(&f.by_a(700, vec![Op::SetRow { id, row: row(start) }, Op::SetRow { id, row: row(l) }]));
    assert_eq!(f.row().position, 360 * S, "an anchored row keeps its position, whatever its own length");
    // 400 s on: 180 s to the end of the round, then 220 s into the next one: 40 s into the second clip.
    ok(&f.set(700 + 60 * 400, PLAYING, &0u32.to_le_bytes()));
    assert_eq!(f.row().position, 220 * S);
    assert_eq!(l.at(f.row().position), Some((1, 40 * S)));
}
