//! This player's body comes into the domain (world-model.md 8.2a): whether an `Arrive` is to be sent now, and which. It is sent
//! until the body is there: agreement may have voided one that came too late, and at a chosen place there may be no room.
//!
//! Nothing here decides where a body stands: that is the world's.

use pe_seams::{EntryRef, Frame, Pos};
use pe_world::arrive::{APART_S, Arrive, Arrived};

/// What this machine sees at a tick.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    /// The stamp that an entry would get now, and the frame the world is at.
    pub stamp: Frame,
    pub now: Frame,
    pub hz: u32,
    /// Whether the player's own body is in the world as it is shown.
    pub body: bool,
    /// The newest arrival of theirs that the world knows.
    pub row: Option<Arrived>,
    /// Whether what lies around the place is here, and the player is known to be present there.
    pub ready: bool,
}

impl Seen {
    /// The body is here.
    pub fn with_body(stamp: Frame) -> Seen {
        Seen { stamp, now: stamp, hz: 1, body: true, row: None, ready: true }
    }
}

/// One that was sent.
#[derive(Clone, Copy, Debug)]
struct Sent {
    entry: EntryRef,
    at: Frame,
}

#[derive(Debug, Default)]
pub struct Arriving {
    /// Where the player chose to come in, and what they look along there.
    chosen: Option<Pos>,
    heading: u32,
    /// The body waits: the player isn't to be seen before they come in themselves.
    waits: bool,
    sent: Option<Sent>,
}

impl Arriving {
    /// The player comes in at `place`, or without one at the arrival spot, looking along `heading`.
    pub fn choose(&mut self, place: Option<Pos>, heading: u32) {
        (self.chosen, self.heading) = (place, heading);
    }

    /// Where they chose to come in; `None` for the arrival spot.
    pub fn chosen(&self) -> Option<Pos> {
        self.chosen
    }

    /// While `on` no body comes in: the player is still elsewhere, and nobody is to see them stand here.
    pub fn wait(&mut self, on: bool) {
        self.waits = on;
    }

    pub fn waits(&self) -> bool {
        self.waits
    }

    /// Agreement voided `entry`. If it was the arrival, another one goes.
    pub fn voided(&mut self, entry: &EntryRef) {
        self.sent = self.sent.filter(|s| s.entry != *entry);
    }

    /// Agreement took the arrival that [`Self::due`] gave.
    pub fn sent(&mut self, entry: EntryRef, at: Frame) {
        self.sent = Some(Sent { entry, at });
    }

    /// What to send at this stamp, if anything.
    pub fn due(&mut self, s: &Seen) -> Option<Arrive> {
        if s.body {
            (self.sent, self.chosen) = (None, None);
            return None;
        }
        if self.waits || !s.ready {
            return None;
        }
        let hz = u64::from(s.hz);
        let last = s.row.filter(|r| r.at.0 > 0);
        if let Some(sent) = self.sent {
            if last.is_some_and(|r| r.at == sent.at) {
                // It counts, and there is no body: no room at the chosen place, or they weren't present at the arrival spot.
                (self.sent, self.chosen) = (None, None);
            } else if s.now.0 <= sent.at.0 + hz {
                return None;
            } else {
                // Refused, or lost.
                self.sent = None;
            }
        }
        // As the world judges it: one is refused within ten seconds, but for one at the arrival spot after one elsewhere.
        if let Some(r) = last
            && s.stamp.0 < r.at.0 + APART_S * hz
        {
            if r.at_spot || s.stamp <= r.at {
                return None;
            }
            self.chosen = None;
        }
        Some(Arrive::Anew { place: self.chosen, heading: self.heading })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::{Hash, ObjectId, Offset};

    const HZ: u32 = 60;

    fn at(f: u64) -> Seen {
        Seen { stamp: Frame(f), now: Frame(f - 4), hz: HZ, body: false, row: None, ready: true }
    }

    fn row(f: u64, at_spot: bool) -> Option<Arrived> {
        Some(Arrived { at: Frame(f), body: ObjectId::from_u128(7), at_spot })
    }

    fn id(n: u8) -> EntryRef {
        EntryRef(Hash([n; 32]))
    }

    fn place() -> Option<Pos> {
        Pos::ORIGIN.checked_add(Offset([4.0, 0.0, 0.0])).ok()
    }

    const SPOT: Option<Arrive> = Some(Arrive::Anew { place: None, heading: 3 });

    /// One goes out and no other while it is on its way. If it was voided the next goes at once, and if it never shows, a second
    /// after its frame. With the body here nothing goes, and with the body gone again another one.
    #[test]
    fn an_arrival_goes_until_the_body_is_here() {
        let mut a = Arriving::default();
        a.choose(None, 3);
        assert_eq!(a.due(&Seen { ready: false, ..at(100) }), None, "the place isn't here yet");
        assert_eq!(a.due(&at(100)), SPOT);
        assert_eq!(a.due(&at(101)), SPOT, "agreement didn't take it");
        a.sent(id(1), Frame(101));
        assert!((102..=165).all(|f| a.due(&at(f)).is_none()));
        let mut lost = a;
        assert_eq!(lost.due(&at(166)), SPOT, "a second after its frame");
        let mut a = lost;
        a.sent(id(2), Frame(166));
        a.voided(&id(1));
        assert_eq!(a.due(&at(170)), None, "another one was voided");
        a.voided(&id(2));
        assert_eq!(a.due(&at(171)), SPOT);
        a.sent(id(3), Frame(171));
        assert_eq!(a.due(&Seen { body: true, row: row(171, true), ..at(180) }), None);
        assert_eq!(a.due(&Seen { row: row(171, true), ..at(200) }), None, "the world would refuse it");
        assert_eq!(a.due(&Seen { row: row(171, true), ..at(171 + 599) }), None);
        assert_eq!(a.due(&Seen { row: row(171, true), ..at(171 + 600) }), SPOT);
    }

    /// Without room at the place they chose the player comes in at the arrival spot, at once. A place is chosen for one arrival.
    #[test]
    fn without_room_at_the_place_it_is_the_arrival_spot() {
        let mut a = Arriving::default();
        a.choose(place(), 3);
        assert_eq!(a.due(&at(100)), Some(Arrive::Anew { place: place(), heading: 3 }));
        a.sent(id(1), Frame(100));
        assert_eq!(a.due(&at(103)), None);
        assert_eq!(a.due(&Seen { row: row(100, false), ..at(104) }), SPOT);
        a.sent(id(2), Frame(104));
        assert_eq!(a.due(&Seen { body: true, row: row(104, true), ..at(110) }), None);
        // Another place, and the last arrival is long ago.
        a.choose(place(), 3);
        assert_eq!(a.due(&Seen { body: true, row: row(104, true), ..at(900) }), None);
        assert_eq!(a.due(&Seen { row: row(104, true), ..at(901) }), SPOT, "they had been in with a body since");
    }

    /// Nobody is seen in a domain they are only getting ready to enter.
    #[test]
    fn a_body_waits_for_its_player() {
        let mut a = Arriving::default();
        a.wait(true);
        assert!(a.waits() && a.due(&at(100)).is_none());
        a.wait(false);
        assert!(a.due(&at(101)).is_some());
    }
}
