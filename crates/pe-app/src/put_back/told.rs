//! (Regions, step 4) What the other players read while an admin puts a place back: whoever is in that place, and whoever holds something
//! that comes back with it and loses it. They know from the call of each portion ([`pe_world::called`]), and what the place is
//! called and whose version it is from the label of the edit before it, if they have that.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use pe_seams::{CellKey, EntryRef, Frame, MemberKey, ObjectId, SignedEntry};
use pe_world::called::Calls;

/// How the label of a portion's edit begins.
const LABEL: &str = "Put back: ";

/// The label of the edits that put back `what`, "the place around X as Y had it", as it was `ago`.
pub(super) fn label(what: &str, ago: &str) -> String {
    let mut s = format!("{LABEL}{what}, {ago}");
    s.truncate(s.floor_char_boundary(pe_world::edit::MAX_LABEL));
    s
}

/// A call as it was read from the entries.
#[derive(Clone, Debug)]
pub struct Called {
    pub at: Frame,
    pub who: MemberKey,
    pub calls: Calls,
    /// All entries of that frame: the edit is among them.
    with: Arc<[SignedEntry]>,
}

impl Called {
    /// The calls among `entries`, all those of frame `at`.
    pub fn of(at: Frame, entries: &[SignedEntry]) -> Vec<Called> {
        let calls = entries.iter().filter_map(|e| Some((e.entry.author, pe_world::called::of(&e.entry)?)));
        let mut calls = calls.peekable();
        let with: Arc<[SignedEntry]> = if calls.peek().is_some() { entries.into() } else { [].into() };
        calls.map(|(who, calls)| Called { at, who, calls, with: with.clone() }).collect()
    }

    /// What the label of its edit says is put back. That is what others typed, so nothing in it begins a line of its own.
    fn what(&self) -> Option<String> {
        let edit = self.with.iter().find(|e| e.id() == self.calls.by)?;
        let label = pe_world::edit::Transaction::decode(&edit.entry.payload)?.label?;
        let own_line = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
        Some(label.strip_prefix(LABEL)?.chars().map(|c| if own_line(c) { ' ' } else { c }).collect())
    }
}

/// The moment of [`Told::step`].
pub struct At<'a> {
    pub frame: Frame,
    pub hz: u64,
    pub me: MemberKey,
    pub is_admin: &'a dyn Fn(&MemberKey) -> bool,
    /// Whether this player is present in a cell.
    pub is_in: &'a dyn Fn(&CellKey) -> bool,
}

/// What was said of the one who puts something back now.
#[derive(Default)]
struct Said {
    last: Frame,
    place: bool,
    lost: bool,
}

/// What this player has read of it.
#[derive(Default)]
pub struct Told {
    /// The calls of the last seconds, by the edits they name: the entries are read more than once.
    seen: VecDeque<(Frame, EntryRef)>,
    /// What this player held in the last seconds, each with the frame at which they had it last: the calls are read some ticks after they
    /// count.
    held: BTreeMap<ObjectId, Frame>,
    /// By who puts something back, and what.
    said: BTreeMap<(MemberKey, Option<String>), Said>,
}

/// A call from longer ago than this, s, was read late, or before this player came: nothing is said of it.
const NEW_FOR: u64 = 10;
/// Whoever put nothing back for so long, s, begins anew.
const OVER: u64 = 60;

impl Told {
    /// The lines for `calls`. `holds`: what this player holds now. Each is said once for all portions.
    pub fn step(&mut self, now: &At<'_>, calls: Vec<Called>, holds: Vec<ObjectId>) -> Vec<String> {
        let is_new = |f: Frame| f.0 + NEW_FOR * now.hz > now.frame.0;
        self.held.extend(holds.iter().map(|x| (*x, now.frame)));
        self.held.retain(|_, f| is_new(*f));
        self.seen.retain(|(f, _)| is_new(*f));
        self.said.retain(|_, s| s.last.0 + OVER * now.hz > now.frame.0);
        let mut out = Vec::new();
        for c in calls {
            // One of a frame that isn't stepped yet hasn't taken anything out of a hand. It is read again.
            if c.at >= now.frame || !is_new(c.at) || self.seen.iter().any(|(_, by)| *by == c.calls.by) {
                continue;
            }
            self.seen.push_back((c.at, c.calls.by));
            if c.who == now.me || !(now.is_admin)(&c.who) {
                continue;
            }
            let what = c.what();
            // Without its edit it counts as what they are putting back already.
            let last =
                || self.said.iter().filter(|(k, _)| k.0 == c.who).max_by_key(|(_, s)| s.last).map(|(k, _)| k.clone());
            let of = what.is_none().then(last).flatten().unwrap_or_else(|| (c.who, what.clone()));
            let said = self.said.entry(of).or_default();
            said.last = said.last.max(c.at);
            // Held until then: the hand can have been empty for a moment here before the call counted.
            let until_then = |x: &ObjectId| self.held.get(x).is_some_and(|f| f.0 + now.hz / 4 >= c.at.0);
            let lost = !said.lost && c.calls.ids.iter().any(|x| until_then(x) && !holds.contains(x));
            let place = !said.place && c.calls.cells.iter().any(now.is_in);
            if !lost && !place {
                continue;
            }
            (said.lost, said.place) = (said.lost || lost, true);
            let who = crate::leave::player(c.who);
            let what = what.as_deref().unwrap_or("a place to how it was");
            out.push(match lost {
                true => format!("What you held went back to its old place: {who} is putting back {what}."),
                false => format!("{} is putting back {what}.", crate::leave::capitalized(who)),
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{Class, Hash};

    use super::*;

    const ME: MemberKey = MemberKey([2; 32]);
    /// Small numbers are no ids: a call that names one is none.
    const OTHER: ObjectId = ObjectId::from_u128(5 << 70);
    const THING: ObjectId = ObjectId::from_u128(77 << 70);

    fn keys() -> TestKeys {
        TestKeys::new(3, 1)
    }

    /// An admin.
    fn sam() -> MemberKey {
        keys().key(0)
    }

    fn edit(label: &str) -> bytes::Bytes {
        let tx = pe_world::edit::Transaction {
            actor: pe_world::edit::Actor::Person,
            label: Some(label.into()),
            preconditions: vec![],
            ops: vec![],
            blobs: vec![],
            inline: vec![],
        };
        tx.encode().into()
    }

    /// Sam's call at frame `at`, behind an edit that says it is about `what`, or behind one that isn't here.
    fn called(at: u64, n: u8, x: i128, what: Option<&str>) -> Called {
        let (keys, frame) = (keys(), Frame(at));
        let mut chain = EntryBuilder::new(&keys, 0);
        let with: Arc<[SignedEntry]> =
            what.iter().map(|w| chain.next(Class::Edit, frame, edit(&label(w, "just now")))).collect();
        let by = with.first().map_or(EntryRef(Hash([n; 32])), |e| e.id());
        let cells = vec![CellKey { level: 5, c: [x, 0, 0] }];
        Called { at: frame, who: sam(), calls: Calls { by, cells, ids: vec![OTHER, THING] }, with }
    }

    /// The step after `frame`.
    fn at(frame: u64) -> At<'static> {
        At { frame: Frame(frame + 1), hz: 60, me: ME, is_admin: &|m| *m == sam(), is_in: &|c| c.c[0] == 0 }
    }

    /// Whoever is in the place reads it once, however many portions there are and however often an entry is read, and again if it is put
    /// back once more later. Whoever is elsewhere reads nothing, nor does the one who does it, and nothing is said for somebody who
    /// isn't an admin or of what was long ago.
    #[test]
    fn whoever_is_in_the_place_reads_once_that_it_is_put_back() {
        let what = Some("the place around Gate as Ana had it");
        let mut t = Told::default();
        let lines = t.step(&at(1000), vec![called(1000, 1, 0, what), called(1000, 1, 0, what)], vec![]);
        let name = crate::leave::capitalized(crate::leave::player(sam()));
        assert_eq!(lines, [format!("{name} is putting back the place around Gate as Ana had it, just now.")]);
        assert!(t.step(&at(1001), vec![called(1000, 1, 0, what)], vec![]).is_empty(), "read again");
        assert!(t.step(&at(1300), vec![called(1300, 2, 0, what)], vec![]).is_empty(), "the next portion");
        assert!(t.step(&at(9000), vec![called(1300, 3, 0, what)], vec![]).is_empty(), "long ago");
        assert_eq!(t.step(&at(9001), vec![called(9001, 4, 0, None)], vec![]).len(), 1, "once more");
        let none = |now: At<'_>, c: Called| Told::default().step(&now, vec![c], vec![]).is_empty();
        assert!(none(at(1000), called(1000, 1, 3, what)), "elsewhere");
        assert!(none(At { me: sam(), ..at(1000) }, called(1000, 1, 0, what)), "their own");
        assert!(none(At { is_admin: &|_| false, ..at(1000) }, called(1000, 1, 0, what)), "no admin");
    }

    /// What a player held until a moment ago and has lost by it is said wherever they are, also after the line for the place, once.
    #[test]
    fn whoever_loses_what_they_held_reads_why() {
        let mut t = Told::default();
        assert!(t.step(&at(999), vec![], vec![THING]).is_empty());
        // The call is read some ticks after it counted.
        assert!((1000..1015).all(|f| t.step(&at(f), vec![], vec![]).is_empty()));
        let lines = t.step(&at(1015), vec![called(1000, 1, 3, Some("a place as Ana had it"))], vec![]);
        let sam = crate::leave::player(sam());
        let want =
            format!("What you held went back to its old place: {sam} is putting back a place as Ana had it, just now.");
        assert_eq!(lines, [want]);
        assert!(t.step(&at(1020), vec![called(1020, 2, 0, None)], vec![]).is_empty(), "they know");
        let mut t = Told::default();
        assert_eq!(t.step(&at(1000), vec![called(1000, 1, 0, None)], vec![THING]).len(), 1);
        assert_eq!(t.step(&at(1100), vec![called(1100, 2, 0, None)], vec![THING]).len(), 0, "they have it still");
        assert_eq!(t.step(&at(1110), vec![called(1105, 3, 0, None)], vec![]).len(), 1, "after the place's line");
        let mut t = Told::default();
        assert!(t.step(&at(999), vec![called(1000, 1, 3, None)], vec![THING]).is_empty(), "read before it counts");
        assert_eq!(t.step(&at(1015), vec![called(1000, 1, 3, None)], vec![]).len(), 1);
        let mut t = Told::default();
        assert!(t.step(&at(900), vec![], vec![THING]).is_empty());
        let lines = t.step(&at(1015), vec![called(1000, 1, 0, None)], vec![]);
        assert!(lines.len() == 1 && !lines[0].starts_with("What you held"), "they had put it down long before");
    }

    /// Whoever puts a place back and then at once back to how it was before does two things, and both are said. Red with only the admin
    /// looked at.
    #[test]
    fn putting_it_back_the_other_way_is_said_too() {
        let mut t = Told::default();
        let (ana, before) = (Some("the place around Gate as Ana had it"), Some("the place around Gate as it was here"));
        assert_eq!(t.step(&at(1000), vec![called(1000, 1, 0, ana)], vec![]).len(), 1);
        assert_eq!(t.step(&at(1300), vec![called(1300, 1, 0, before)], vec![]).len(), 1);
        assert!(t.step(&at(1310), vec![called(1310, 2, 0, None)], vec![]).is_empty(), "the edit isn't here");
        assert!(t.step(&at(1320), vec![called(1320, 1, 0, before)], vec![]).is_empty(), "the next portion");
    }

    /// The place has the name of a thing in it, which anybody can give. Red with the label shown as it came.
    #[test]
    fn a_name_makes_no_line_of_its_own() {
        let lines = Told::default().step(&at(1000), vec![called(1000, 1, 0, Some("a\nb\u{2028}c"))], vec![]);
        assert!(lines[0].ends_with("is putting back a b c, just now."), "{lines:?}");
    }

    /// What is put back is read from the edit that the call names, and from no other. Without that edit the call counts all the same.
    #[test]
    fn a_call_says_what_the_edit_it_names_says() {
        let keys = keys();
        let mut chain = EntryBuilder::new(&keys, 0);
        let mut edit = |label: &str| chain.next(Class::Edit, Frame(9), edit(label));
        let (other, own, plain) =
            (edit(&label("another", "just now")), edit(&label("a place", "just now")), edit("Tidy up"));
        let mut call = |by: EntryRef| {
            let c = Calls { by, ..called(9, 1, 0, None).calls };
            chain.next(Class::Input, Frame(9), pe_world::Input::Calls(c).encode().into())
        };
        let (a, b) = (call(own.id()), call(plain.id()));
        let read = |all: &[pe_seams::SignedEntry]| {
            let all = Called::of(Frame(9), all);
            all.into_iter().map(|c| (c.who, c.what())).collect::<Vec<_>>()
        };
        let me = keys.key(0);
        let all = [other, own, plain, a.clone(), b];
        assert_eq!(read(&all), [(me, Some("a place, just now".into())), (me, None)]);
        assert_eq!(read(&[a]), [(me, None)]);
    }

    #[test]
    fn a_long_label_is_cut_at_a_letter() {
        let l = label(&"\u{fc}".repeat(300), "just now");
        assert!(l.len() <= pe_world::edit::MAX_LABEL && l.starts_with(LABEL));
    }
}
