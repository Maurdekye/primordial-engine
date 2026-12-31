//! What goes between this machine and each other member, counted by what it's for (api.md 5.1, `session` with `cells`).
//! The tests for regions read it: what a far player costs is a limit of theirs, and this gives today's figure.
//!
//! [`Counted`] wraps the simulation's transport, so every message of the running game passes through it. Left out are
//! voice, which goes past the simulation, and what a join sends before the simulation has started. Messages are counted
//! at their own length, once, however often pe-net sends them; [`LinkStats::line_in`] and `line_out` say what the line
//! carried in all.
//!
//! It is also where a machine falls silent on purpose ([`Counted::falls_silent`]).

use std::collections::{BTreeMap, BTreeSet};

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
    /// [`Self::falls_silent`]: to everybody, or to these.
    silent: (bool, BTreeSet<PeerId>),
}

const OUT: usize = 0;
const IN: usize = 1;

impl Counted {
    pub fn new(inner: Box<dyn Transport + Send>) -> Counted {
        Counted { inner: crate::through::Through::new(inner), by: BTreeMap::new(), silent: Default::default() }
    }

    /// The layer below that finds a way to whoever has no link to this member. It isn't counted by itself: each message is, as one to or from whom it is for.
    pub fn through(&mut self) -> &mut crate::through::Through {
        &mut self.inner
    }

    fn count(&mut self, peer: PeerId, way: usize, lane: Lane, bytes: &[u8]) {
        self.by.entry(peer).or_default()[way].messages += weigh(lane, bytes);
    }

    /// (Regions) From now on this machine says nothing of the game to anybody (`all`), or to these, and hears nothing of it from them, as if its line were cut, though the connections stay: it can't build a script that
    /// the others run, so their worlds are no longer one. Only its word about that still goes through ([`crate::own_version`]). Or no longer so.
    pub fn falls_silent(&mut self, all: bool, to: &BTreeSet<PeerId>) {
        self.silent.0 = all;
        if self.silent.1 != *to {
            self.silent.1.clone_from(to);
        }
    }

    fn is_kept_back(&self, peer: &PeerId, lane: Lane, bytes: &[u8]) -> bool {
        let is_silent = self.silent.0 || self.silent.1.contains(peer);
        is_silent && !(lane == Lane::Repair && pe_diverge::msg::is_cant_build(bytes))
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
        if self.is_kept_back(&to, lane, &bytes) {
            return;
        }
        self.count(to, OUT, lane, &bytes);
        self.inner.send(to, lane, bytes);
    }

    fn poll(&mut self) -> Option<Received> {
        loop {
            let r = self.inner.poll()?;
            if !self.is_kept_back(&r.from, r.lane, &r.bytes) {
                self.count(r.from, IN, r.lane, &r.bytes);
                return Some(r);
            }
        }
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

    /// Whoever falls silent sends and hears nothing of the game, on no lane, but for its word about the script; and all of it again after that. Red with only one of the two ways, and with that word kept back too.
    #[test]
    fn whoever_falls_silent_still_says_why() {
        let a = MemberKey([1; 32]);
        let scripts = [([7; 32], "Door".into())].into();
        let at = pe_diverge::msg::Key::new(pe_seams::LineId(pe_seams::Hash([1; 32])), pe_seams::Frame(0));
        let word = pe_diverge::msg::Msg::CantBuild { at, root: pe_seams::Hash::ZERO, scripts }.encode().expect("small");
        let (nobody, them) = (BTreeSet::new(), BTreeSet::from([a]));
        for (silent, all_of, to) in
            [(false, false, &nobody), (true, true, &nobody), (false, false, &nobody), (true, false, &them)]
        {
            let all = || Lane::ALL.map(|lane| (lane, Bytes::from_static(b"x"))).into_iter();
            let all = || all().chain([(Lane::Repair, word.clone())]);
            let arrives = all().map(|(lane, bytes)| Received { from: a, lane, bytes, at: pe_seams::HostTime(0) });
            let mut t = Counted::new(Box::new(Wire { arrives: arrives.collect(), line: (0, 0) }));
            t.falls_silent(all_of, to);
            all().for_each(|(lane, bytes)| t.send(a, lane, bytes));
            let sent = t.inner.link(a).line_out;
            let came: Vec<Bytes> = std::iter::from_fn(|| t.poll()).map(|r| r.bytes).collect();
            let right = if silent { 1 } else { Lane::ALL.len() + 1 };
            assert_eq!(came.len(), right, "silent: {silent}");
            assert_eq!(sent, ((right - 1) + word.len() + 40 * right) as u64, "silent: {silent}");
            assert_eq!(came.last(), Some(&word));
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
