//! What goes between this machine and each other member, counted by what it's for (api.md 5.1, `session` with `cells`).
//! The tests for regions read it: what a far player costs is a limit of theirs, and this gives today's figure.
//!
//! [`Counted`] wraps the simulation's transport, so every message of the running game passes through it. Left out are
//! voice, which goes past the simulation, and what a join sends before the simulation has started. Messages are counted
//! at their own length, once, however often pe-net sends them; [`LinkStats::line_in`] and `line_out` say what the line
//! carried in all.

use std::collections::BTreeMap;

use bytes::Bytes;
use pe_seams::world_api::{KindBytes, MemberTraffic, WayTraffic};
use pe_seams::{Lane, LinkStats, NetEvent, PeerId, Received, Transport};

/// One way's bytes of one message, by what they are for.
fn weigh(lane: Lane, bytes: &[u8]) -> KindBytes {
    let len = bytes.len() as u64;
    let mut k = KindBytes::default();
    match lane {
        Lane::Protocol | Lane::Action if bytes.starts_with(crate::join::TAG) => k.world = len,
        Lane::Protocol | Lane::Action => {
            let w = pe_agree::codec::weigh(bytes);
            (k.statements, k.actions, k.hands) = (w.statements, w.actions, w.hands);
        }
        Lane::Pose => k.shown = len,
        Lane::Repair => k.world = len,
        Lane::Bulk => k.files = len,
    }
    k
}

/// What the line has carried one way, over every connection there has been to a member.
#[derive(Default)]
struct Line {
    before: u64,
    now: u64,
}

impl Line {
    /// `bytes` on the connection there is: a new one counts from 0 again.
    fn saw(&mut self, bytes: u64) {
        if bytes < self.now {
            self.before += self.now;
        }
        self.now = bytes;
    }
}

#[derive(Default)]
struct Way {
    messages: KindBytes,
    line: Line,
}

impl Way {
    fn told(&self) -> WayTraffic {
        WayTraffic { messages: self.messages, line: self.line.before + self.line.now }
    }
}

/// The simulation's transport, with everything counted that passes.
pub struct Counted {
    inner: crate::through::Through,
    by: BTreeMap<PeerId, [Way; 2]>,
}

const OUT: usize = 0;
const IN: usize = 1;

impl Counted {
    pub fn new(inner: Box<dyn Transport + Send>) -> Counted {
        Counted { inner: crate::through::Through::new(inner), by: BTreeMap::new() }
    }

    /// The layer below that finds a way to whoever has no link to this member. It isn't counted by itself: each message is, as one to or from whom it is for.
    pub fn through(&mut self) -> &mut crate::through::Through {
        &mut self.inner
    }

    fn count(&mut self, peer: PeerId, way: usize, lane: Lane, bytes: &[u8]) {
        self.by.entry(peer).or_default()[way].messages += weigh(lane, bytes);
    }

    /// Everything so far, by member.
    pub fn told(&self) -> Vec<MemberTraffic> {
        let told = |(k, w): (&PeerId, &[Way; 2])| MemberTraffic {
            member: (*k).into(),
            sent: w[OUT].told(),
            received: w[IN].told(),
        };
        self.by.iter().map(told).collect()
    }
}

impl Transport for Counted {
    fn send(&mut self, to: PeerId, lane: Lane, bytes: Bytes) {
        self.count(to, OUT, lane, &bytes);
        self.inner.send(to, lane, bytes);
    }

    fn poll(&mut self) -> Option<Received> {
        let r = self.inner.poll()?;
        self.count(r.from, IN, r.lane, &r.bytes);
        Some(r)
    }

    fn link(&self, peer: PeerId) -> LinkStats {
        self.inner.link(peer)
    }

    /// The simulation asks once a tick, so what a connection carried last is missed by a tick at most when it ends.
    fn events(&mut self) -> Vec<NetEvent> {
        for (peer, w) in &mut self.by {
            let link = self.inner.link(*peer);
            w[OUT].line.saw(link.line_out);
            w[IN].line.saw(link.line_in);
        }
        self.inner.events()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use pe_seams::MemberKey;

    use super::*;

    #[derive(Default)]
    struct Wire {
        arrives: VecDeque<Received>,
        line: (u64, u64),
    }

    impl Transport for Wire {
        fn send(&mut self, _: PeerId, _: Lane, bytes: Bytes) {
            self.line.1 += bytes.len() as u64 + 40;
        }
        fn poll(&mut self) -> Option<Received> {
            self.arrives.pop_front()
        }
        fn link(&self, _: PeerId) -> LinkStats {
            LinkStats { line_in: self.line.0, line_out: self.line.1, ..LinkStats::default() }
        }
        /// A connection that ends after each tick.
        fn events(&mut self) -> Vec<NetEvent> {
            self.line = (0, 0);
            Vec::new()
        }
    }

    /// Each way and each member apart, by lane and by what an agreement message holds; the line's total goes on over a
    /// new connection.
    #[test]
    fn what_passes_is_counted_by_member_way_and_kind() {
        let (a, b) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let from =
            |from, lane, bytes: &'static [u8]| Received { from, lane, bytes: bytes.into(), at: pe_seams::HostTime(0) };
        let arrives = [from(a, Lane::Pose, b"12345"), from(b, Lane::Repair, b"123")].into();
        let mut t = Counted::new(Box::new(Wire { arrives, line: (0, 0) }));
        // More than the next connection: that is how a new one is told from one that goes on.
        t.send(a, Lane::Bulk, Bytes::from_static(b"1234567890"));
        t.events();
        t.send(a, Lane::Protocol, Bytes::from([crate::join::TAG, b"x"].concat()));
        t.events();
        assert_eq!(std::iter::from_fn(|| t.poll()).count(), 2, "what arrives still arrives");
        let told = t.told();
        let [to_a, to_b] = &told[..] else { panic!("{told:?}") };
        assert_eq!((to_a.member, to_b.member), (a.into(), b.into()));
        assert_eq!(to_a.sent.messages, KindBytes { files: 10, world: 8, ..Default::default() });
        assert_eq!(to_a.received.messages, KindBytes { shown: 5, ..Default::default() });
        assert_eq!(to_b.received.messages, KindBytes { world: 3, ..Default::default() });
        assert_eq!(to_b.sent.messages, KindBytes::default());
        assert_eq!(to_a.sent.line, 50 + 48, "two connections");
    }
}
