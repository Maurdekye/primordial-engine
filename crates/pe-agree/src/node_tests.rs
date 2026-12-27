//! Nodes on a simulated network: members submit entries, cuts become final, and every member reports the same final
//! log and the same verdicts at the same cuts.

use std::collections::BTreeMap;

use bytes::Bytes;
use pe_seams::agree::{AgreeEvent, Agreement, Cut, CutRef, VoidReason};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, EntryRef, EntrySource, Frame, FrameClock, GovTable, Hash, HostTime, Lane, LineId, MemberKey, SignedEntry,
};

use crate::core::Timing;
use crate::{Node, NodeConfig};

const MS: i64 = 1_000_000;
const SEC: i64 = 1_000_000_000;

/// The world's frame clock at a rate in Hz.
#[derive(Clone, Copy)]
struct Clock(u32);

impl FrameClock for Clock {
    fn rate_hz(&self) -> u32 {
        self.0
    }
    fn frame_at(&self, now: HostTime) -> Option<Frame> {
        (now.0 >= 0).then_some(Frame((now.0 as i128 * self.0 as i128 / SEC as i128) as u64))
    }
    fn host_time_of(&self, frame: Frame) -> HostTime {
        HostTime(((frame.0 as i128 * SEC as i128 + self.0 as i128 - 1) / self.0 as i128) as i64)
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % ((hi - lo).max(1) as u64)) as i64
    }
}

struct Sim {
    /// scale-eval: per sender, (kind -> (messages, bytes)) of everything put on the network.
    tally: Vec<BTreeMap<&'static str, (u64, u64)>>,
    /// The largest `Wire::Entries` message each member put on the network, in bytes (P2-2).
    largest_entries: Vec<usize>,
    /// scale-eval: per member, ns spent in receive and act.
    cpu: Vec<u64>,
    /// Of `cpu`, the time in the node's own `tick` calls (not the driver's rooting).
    tick_cpu: Vec<u64>,
    keys: TestKeys,
    nodes: Vec<Node>,
    builders: Vec<EntryBuilder>,
    net: BTreeMap<(i64, u64), (usize, usize, Lane, Bytes)>,
    seq: u64,
    now: i64,
    rng: Rng,
    delay: Vec<(i64, i64)>,
    /// Every member's stamp lags its present by this many frames (a slow or lying author).
    stamp_lag: Vec<u64>,
    /// Per member, per-frame entries are stamped this many frames ahead of its present (stamp-ahead, pe-app's side).
    stamp_lead: Vec<u64>,
    /// Submit an entry every this many ms (0: never).
    every_ms: Vec<i64>,
    events: Vec<Vec<AgreeEvent>>,
    submitted: Vec<Vec<EntryRef>>,
    /// The frame each per-frame entry was submitted at (parallel to `submitted` for per-frame members).
    submitted_at: Vec<Vec<Frame>>,
    /// (member, from ms, until ms): every message to or from it sent in that window is lost.
    partition: Option<(usize, i64, i64)>,
    /// A member cut off for good (as if crashed): every message to or from it is lost.
    cut_off: Option<usize>,
    /// Mail to a key with no node here (sender, key, bytes): an admitted key never started (join alignment rows).
    to_strangers: Vec<(usize, MemberKey, Bytes)>,
    /// Members down for good from a moment on (ms; `i64::MAX` never): every message to or from one sent after it is
    /// lost, as `cut_off` for several members and from a time (scale.rs).
    down_from: Vec<i64>,
    /// (from, to, from ms, until ms): one direction of one link is down; what `from` sends `to` then is lost.
    link_down: Option<(usize, usize, i64, i64)>,
    /// (from, to, extra ms, jitter ms): one direction of one link is slower by extra plus up to jitter ms.
    slow_link: Option<(usize, usize, i64, i64)>,
    /// More slow directions, as `slow_link`.
    slow_links: Vec<(usize, usize, i64, i64)>,
    /// A joiner whose messages a member still in the old epoch may refuse as no member's ("not a member"): counted in
    /// `early_refused`, not asserted against.
    early_joiner: Option<usize>,
    early_refused: u64,
    /// More links down, as `link_down` (scale fix 5.1's dead-link gates: both directions of a pair).
    links_down: Vec<(usize, usize, i64, i64)>,
    /// (member, per mille): each message to or from it is lost with this chance (no_relay.rs's lossy member).
    loss: Option<(usize, i64)>,
    /// (member, first arrival ns): when each entry first reached the watched member in a `Wire::Entries` message.
    arrivals: Option<(usize, BTreeMap<EntryRef, i64>)>,
    /// (member, bytes per second): its downlink carries at most this, first come first served (no_relay.rs's
    /// congested member); and when that downlink is next free, ns.
    downlink: Option<(usize, i64)>,
    down_free: i64,
    /// (member, from ms, until ms): everything it sends then is lost (it can receive but not send).
    mute: Option<(usize, i64, i64)>,
    /// (member, from ms, until ms): everything sent to it then is lost (it can send but not receive).
    deaf: Option<(usize, i64, i64)>,
    /// Sign what `take_protocol` offers, as pe-app's driver does each frame (silence votes, departures).
    drive_protocol: bool,
    /// Per member: the protocol payloads it signed through `drive_protocol`, with their stamps.
    protocol: Vec<Vec<(EntryRef, Bytes, Frame)>>,
    /// The world's frame clock.
    clock: Clock,
    /// (hands, edits): entries a member submits each frame, on one chain (overrides `every_ms` when set).
    per_frame: Vec<Option<(u32, u32)>>,
    /// The frame each member last submitted its per-frame entries for.
    last_frame: Vec<Option<Frame>>,
    /// (member, from ms, until ms): everything it sends in that window is held and sent at its end (a stalled uplink
    /// flushing).
    stall: Option<(usize, i64, i64)>,
    /// (from ms, until ms): everything every member sends in that window is held and delivered at its end, as a
    /// reliable transport flushes its queue when a dark path returns (pe-net), unlike `blackout_until`, which drops.
    stall_all: Option<(i64, i64)>,
    /// (period ms, length ms, from ms, until ms, member): repeated stalls, each held and flushed at its end like
    /// `stall_all`; only that member's uplink when a member is given, else every member's.
    stall_every: Option<(i64, i64, i64, i64, Option<usize>)>,
    /// (member, from ms, until ms): the member hitches, as a process that is paused does: it doesn't tick, and what is
    /// sent to it in that window arrives at its end.
    hitch: Option<(usize, i64, i64)>,
    /// A member whose entries peers may refuse as over the budget (the run counts the errors instead of failing).
    flooder: Option<usize>,
    /// Errors `receive` returned (only with a flooder).
    refused: usize,
    /// The payload size of the per-frame hand entries and edits, bytes (24 by default; real hand poses are 55-75 B).
    payload_bytes: usize,
    /// A member whose every outgoing message is held until [`Sim::release`].
    holding: Option<usize>,
    /// With `holding`: only this lane is held, the others pass (pe-app's Hub `hold_lane`).
    hold_lane: Option<Lane>,
    held: Vec<(usize, usize, Lane, Bytes)>,
    /// Every message sent before this time (ns) is lost.
    blackout_until: i64,
    /// Per member: frames its hand entries were paced (backlogged), and frames the old rule (entries beyond the final
    /// cut over the burst) would have paced.
    paced_frames: Vec<usize>,
    old_rule_frames: Vec<usize>,
    /// Count range refetches each member sends for this chain (decodes protocol messages; off by default).
    count_ranges: Option<pe_seams::ChainId>,
    range_asks: Vec<usize>,
    /// Per member: also submit one edit every this many frames, on the per-frame chain (0: never).
    edit_every: Vec<u64>,
    /// Per member: the edits submitted through `edit_every`, with their stamps.
    edits: Vec<Vec<(EntryRef, Frame)>>,
    /// Per member: not started yet (a joiner before its join): it neither acts nor receives, and what is sent to it is
    /// lost.
    absent: Vec<bool>,
    /// The configuration every member started from (a joiner's template).
    base: NodeConfig,
    /// Time each `receive` took (off unless set): (receiver, its present less its final frame, lane, ns).
    receive_cost: Option<Vec<(usize, u64, Lane, u64)>>,
    /// Per member: its replica steps this many frames behind its present, so it roots (and votes) a cut only once its
    /// present is that far past the cut's frame (a member that can't simulate in real time; default path only).
    behind: Vec<u64>,
    /// Per member: if set, the stepped frame it reports in `Progress` is its present plus this (a false or stale
    /// report), whatever it really steps (`behind`).
    reported: Vec<Option<i64>>,
    /// (member, chain, last seq, last entry): that member's odd per-frame entries go on this second chain under its key
    /// (as after a restart), signed here and sent straight to every peer, since its own node keeps one chain.
    second_chain: Option<(usize, pe_seams::ChainId, u64, Option<EntryRef>)>,
    /// A member whose outgoing messages are altered and padded with what it crafts (hostile.rs).
    hostile: Option<hostile::Hostile>,
    /// A second hostile member (v0.1.4, two authors at n = 7): its messages go through the same hook, with it swapped
    /// into `hostile` for the call.
    hostile2: Option<hostile::Hostile>,
    /// v0.1.3 P2-4's delivery tests: loss, duplication, reordering and delay spikes on every link.
    impair: Impair,
    /// Per member: the `Admit` it was let in by ([`admit`]), which its node is told as pe-app tells a joiner's.
    let_in: Vec<Option<Frame>>,
    /// (author, receiver or every member, from ms, until ms): every `Wire::Entries` message that author sends holding
    /// only its own entries in that window is lost (a lost tail, or a hole one member sees past).
    lose_own: Option<(usize, Option<usize>, i64, i64)>,
    /// (Sender, receiver, message): whether this one is lost.
    #[allow(clippy::type_complexity)]
    drop_if: Option<Box<dyn Fn(usize, usize, &crate::codec::Wire) -> bool>>,
}

/// Impairments on every link (v0.1.3 design note, test 1: random order, 5 % duplicates, 10 % loss).
#[derive(Clone, Copy, Default)]
struct Impair {
    /// Each message is lost with this chance, per mille.
    loss_pm: i64,
    /// Each message that isn't lost also arrives a second time, with its own delay, with this chance, per mille.
    dup_pm: i64,
    /// Each copy is delayed by a further 0 to this many ms, uniformly (a reorder window).
    reorder_ms: i64,
    /// (period ms, length ms, extra ms): a message sent in the first `length` ms of each period is `extra` ms later.
    spike: Option<(i64, i64, i64)>,
}

/// (The hostile-hole item, part 2) Every test that runs a Sim ends by checking `path_high`'s invariant on each node,
/// unless it is already failing.
impl Drop for Sim {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.check_path_slots();
        }
    }
}

impl Sim {
    fn new(n: u32, seed: u64) -> Sim {
        Sim::with(n, seed, |_| {})
    }

    fn with(n: u32, seed: u64, f: impl Fn(&mut NodeConfig)) -> Sim {
        Sim::with_each(n, seed, |_, c| f(c))
    }

    /// Each member's config set apart (a member with different settings).
    fn with_each(n: u32, seed: u64, f: impl Fn(usize, &mut NodeConfig)) -> Sim {
        Sim::build(n, n, seed, f)
    }

    /// `n` keys, of which only the first `present` are genesis members; the others are joiners, absent until
    /// [`Sim::join`] starts them.
    fn with_joiners(n: u32, present: u32, seed: u64) -> Sim {
        Sim::build(n, present, seed, |_, _| {})
    }

    fn build(n: u32, present: u32, seed: u64, f: impl Fn(usize, &mut NodeConfig)) -> Sim {
        let keys = TestKeys::new(seed, n);
        let line = LineId::origin();
        let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
        let mut members: Vec<MemberKey> = (0..present as usize).map(|i| keys.key(i)).collect();
        members.sort();
        let mut cfg = NodeConfig::new(line, members, genesis);
        // The product's timing (pe-app runs `NodeConfig`'s default): never a copy of its numbers. The sims capped the
        // view timeout at 5 s where the product caps it at 10 s, which flattered every row whose views time out.
        cfg.timing = Timing::default();
        let nodes = (0..n as usize)
            .map(|i| {
                let mut cfg = cfg.clone();
                f(i, &mut cfg);
                Node::new(cfg, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0))
            })
            .collect();
        let builders = (0..n as usize).map(|i| EntryBuilder::new(&keys, i)).collect();
        Sim {
            tally: vec![BTreeMap::new(); n as usize],
            largest_entries: vec![0; n as usize],
            cpu: vec![0; n as usize],
            tick_cpu: vec![0; n as usize],
            nodes,
            builders,
            net: BTreeMap::new(),
            partition: None,
            cut_off: None,
            to_strangers: Vec::new(),
            down_from: vec![i64::MAX; n as usize],
            link_down: None,
            slow_link: None,
            slow_links: Vec::new(),
            early_joiner: None,
            early_refused: 0,
            links_down: Vec::new(),
            loss: None,
            arrivals: None,
            downlink: None,
            down_free: 0,
            mute: None,
            deaf: None,
            drive_protocol: false,
            protocol: vec![Vec::new(); n as usize],
            clock: Clock(60),
            per_frame: vec![None; n as usize],
            last_frame: vec![None; n as usize],
            stall: None,
            stall_all: None,
            stall_every: None,
            hitch: None,
            flooder: None,
            refused: 0,
            payload_bytes: 24,
            holding: None,
            hold_lane: None,
            held: Vec::new(),
            blackout_until: 0,
            paced_frames: vec![0; n as usize],
            old_rule_frames: vec![0; n as usize],
            count_ranges: None,
            range_asks: vec![0; n as usize],
            edit_every: vec![0; n as usize],
            edits: vec![Vec::new(); n as usize],
            absent: (0..n).map(|i| i >= present).collect(),
            base: cfg,
            receive_cost: None,
            behind: vec![0; n as usize],
            reported: vec![None; n as usize],
            second_chain: None,
            hostile: None,
            hostile2: None,
            impair: Impair::default(),
            let_in: vec![None; n as usize],
            lose_own: None,
            drop_if: None,
            seq: 0,
            now: 0,
            rng: Rng(seed),
            delay: vec![(5, 30); n as usize],
            stamp_lag: vec![0; n as usize],
            stamp_lead: vec![0; n as usize],
            every_ms: vec![50; n as usize],
            events: vec![Vec::new(); n as usize],
            submitted: vec![Vec::new(); n as usize],
            submitted_at: vec![Vec::new(); n as usize],
            keys,
        }
    }

    fn deliver_out(&mut self, i: usize, out: Vec<pe_seams::agree::Outgoing>) {
        let out = if self.hostile.as_ref().is_some_and(|h| h.who == i) {
            self.corrupt_out(i, out)
        } else if self.hostile2.as_ref().is_some_and(|h| h.who == i) {
            std::mem::swap(&mut self.hostile, &mut self.hostile2);
            let out = self.corrupt_out(i, out);
            std::mem::swap(&mut self.hostile, &mut self.hostile2);
            out
        } else {
            out
        };
        for o in out {
            if let Some(c) = self.count_ranges
                && o.lane == Lane::Protocol
                && matches!(crate::codec::decode(&o.bytes), Ok(crate::codec::Wire::FetchRange { chain, .. }) if chain == c)
            {
                self.range_asks[i] += 1;
            }
            // A key with no node here (admitted, never started) is offline: its mail is lost.
            let Some(j) = (0..self.nodes.len()).find(|&j| self.keys.key(j) == o.to) else {
                self.to_strangers.push((i, o.to, o.bytes.clone()));
                continue;
            };
            if let Some((k, a, b)) = self.partition
                && (i == k || j == k)
                && self.now >= a * MS
                && self.now < b * MS
            {
                continue;
            }
            if let Some((a, b, from, until)) = self.link_down
                && i == a
                && j == b
                && self.now >= from * MS
                && self.now < until * MS
            {
                continue;
            }
            if self
                .links_down
                .iter()
                .any(|&(a, b, from, until)| i == a && j == b && self.now >= from * MS && self.now < until * MS)
            {
                continue;
            }
            if let Some((k, pm)) = self.loss
                && (i == k || j == k)
                && self.rng.range(0, 1000) < pm
            {
                continue;
            }
            if self.impair.loss_pm > 0 && self.rng.range(0, 1000) < self.impair.loss_pm {
                continue;
            }
            if let Some((a, to, from, until)) = self.lose_own
                && i == a
                && to.is_none_or(|t| t == j)
                && self.now >= from * MS
                && self.now < until * MS
                && let Ok(crate::codec::Wire::Entries(es)) = crate::codec::decode(&o.bytes)
                && es.iter().all(|e| e.entry.author == self.keys.key(a))
            {
                continue;
            }
            if let Some(lost) = &self.drop_if
                && crate::codec::decode(&o.bytes).is_ok_and(|w| lost(i, j, &w))
            {
                continue;
            }
            let within = |w: Option<(usize, i64, i64)>, k: usize| {
                // Saturating: a window open to i64::MAX (ms) would wrap negative and never apply.
                w.is_some_and(|(m, a, b)| m == k && self.now >= a.saturating_mul(MS) && self.now < b.saturating_mul(MS))
            };
            if within(self.mute, i) || within(self.deaf, j) {
                continue;
            }
            if self.cut_off.is_some_and(|k| i == k || j == k)
                || self.now >= self.down_from[i].saturating_mul(MS)
                || self.now >= self.down_from[j].saturating_mul(MS)
                || self.now < self.blackout_until
                || self.absent[j]
            {
                continue;
            }
            if self.holding == Some(i) && self.hold_lane.is_none_or(|l| l == o.lane) {
                self.held.push((i, j, o.lane, o.bytes));
                continue;
            }
            let mut sent = self.now;
            if let Some((k, a, b)) = self.stall
                && i == k
                && self.now >= a * MS
                && self.now < b * MS
            {
                sent = b * MS;
            }
            if let Some((a, b)) = self.stall_all
                && self.now >= a * MS
                && self.now < b * MS
            {
                sent = b * MS;
            }
            if let Some((period, len, from, until, who)) = self.stall_every
                && who.is_none_or(|k| k == i)
                && self.now >= from * MS
                && self.now < until * MS
                && (self.now - from * MS) % (period * MS) < len * MS
            {
                sent = self.now - (self.now - from * MS) % (period * MS) + len * MS;
            }
            let (a, b) = self.delay[i];
            let (c, d) = self.delay[j];
            let mut at = sent + (self.rng.range(a, b) + self.rng.range(c, d)) / 2 * MS;
            if let Some((x, y, extra, jitter)) = self.slow_link
                && i == x
                && j == y
            {
                at += (extra + self.rng.range(0, jitter)) * MS;
            }
            for (x, y, extra, jitter) in self.slow_links.clone() {
                if i == x && j == y {
                    at += (extra + self.rng.range(0, jitter)) * MS;
                }
            }
            if let Some((k, rate)) = self.downlink
                && j == k
            {
                let start = at.max(self.down_free);
                self.down_free = start + o.bytes.len() as i64 * 1_000_000_000 / rate.max(1);
                at = self.down_free;
            }
            self.count(i, &o.bytes);
            let copies = if self.impair.dup_pm > 0 && self.rng.range(0, 1000) < self.impair.dup_pm { 2 } else { 1 };
            for copy in 0..copies {
                let mut at = at;
                if copy > 0 {
                    // The duplicate takes its own delay from the send.
                    at = sent + (self.rng.range(a, b) + self.rng.range(c, d)) / 2 * MS;
                }
                if self.impair.reorder_ms > 0 {
                    at += self.rng.range(0, self.impair.reorder_ms) * MS;
                }
                if let Some((period, len, extra)) = self.impair.spike
                    && (sent / MS) % period < len
                {
                    at += extra * MS;
                }
                self.seq += 1;
                self.net.insert((at, self.seq), (i, j, o.lane, o.bytes.clone()));
            }
        }
    }

    /// The design's horizon rule (v0.1.3, section 2): no entry with an effect can still arrive stamped below a
    /// member's horizon. Every entry each member submitted that another doesn't hold yet must be stamped at or above
    /// that one's horizon. `held` remembers what each member was once seen holding, since old entries leave memory.
    /// Returns how many (member, entry) pairs not held yet it checked, so a run shows the check had something to check.
    fn assert_horizon_holds(&self, held: &mut [std::collections::HashSet<EntryRef>]) -> usize {
        let mut unheld = 0;
        for (j, held) in held.iter_mut().enumerate() {
            if self.absent[j] {
                continue;
            }
            let Some(h) = self.nodes[j].horizon() else { continue };
            for i in 0..self.nodes.len() {
                let key = pe_log::ChainKey { author: self.keys.key(i), chain: self.builders[i].chain() };
                for (id, stamp) in self.submitted[i].iter().zip(&self.submitted_at[i]) {
                    if held.contains(id) {
                        continue;
                    }
                    if self.nodes[j].holds_entry(&key, id) {
                        held.insert(*id);
                        continue;
                    }
                    unheld += 1;
                    assert!(
                        *stamp >= h,
                        "at {} ms member {j}'s horizon {h:?} passed member {i}'s entry at {stamp:?}, not held there",
                        self.now / MS
                    );
                }
            }
        }
        unheld
    }

    /// scale-eval: tally one message member `i` puts on the network.
    fn count(&mut self, i: usize, bytes: &Bytes) {
        use crate::codec::{Wire, decode};
        let me = self.keys.key(i);
        let k: &'static str = match decode(bytes) {
            Ok(Wire::Entries(es)) => {
                self.largest_entries[i] = self.largest_entries[i].max(bytes.len());
                if es.iter().all(|e| e.entry.author == me) { "entries-own" } else { "entries-relay/fetched" }
            }
            Ok(Wire::FetchEntries(_)) | Ok(Wire::FetchRange { .. }) => "fetch-entries",
            Ok(Wire::Progress { .. }) => "progress",
            Ok(Wire::RelayFor { on: true, .. }) => "relay-for-on",
            Ok(Wire::RelayFor { on: false, .. }) => "relay-for-off",
            Ok(Wire::RelayRefused { .. }) => "relay-refused",
            Ok(_) => "other",
            Err(_) => "undecodable",
        };
        let t = self.tally[i].entry(k).or_insert((0, 0));
        t.0 += 1;
        t.1 += bytes.len() as u64;
    }

    /// Send everything the held member queued, each with a fresh delay.
    fn release(&mut self) {
        self.holding = None;
        for (i, j, lane, bytes) in std::mem::take(&mut self.held) {
            let (a, b) = self.delay[i];
            let (c, d) = self.delay[j];
            let at = self.now + (self.rng.range(a, b) + self.rng.range(c, d)) / 2 * MS;
            self.seq += 1;
            self.net.insert((at, self.seq), (i, j, lane, bytes));
        }
    }

    fn act(&mut self, i: usize) {
        if let Some(at) = self.let_in[i] {
            self.nodes[i].let_in(at);
        }
        let now = HostTime(self.now);
        let clock = self.clock;
        if let Some((hands, edits)) = self.per_frame[i] {
            // A flooder signs past its own budget (`submit` would refuse it `OverRate`).
            self.nodes[i].own_unbudgeted = self.flooder == Some(i);
            let present = clock.frame_at(now).unwrap();
            if self.now > 0 && self.last_frame[i] != Some(present) {
                self.last_frame[i] = Some(present);
                // Counted only: since v0.1.3 P2-2 pe-app signs every frame's hands whatever its backlog (the
                // coordinator's ruling after @fable-reviewer), so nothing here holds them back.
                // Through the seam, as pe-app reads it.
                let over = Agreement::backlogged(&self.nodes[i]);
                if over {
                    self.paced_frames[i] += 1;
                }
                if self.nodes[i].unfinal_own() > self.nodes[i].burst() {
                    self.old_rule_frames[i] += 1;
                }
                let stamp = Frame(present.0 + self.stamp_lead[i]);
                for k in 0..hands + edits {
                    let class = if k < hands { Class::Input } else { Class::Edit };
                    if let Some((m, chain, seq, prev)) = &mut self.second_chain
                        && *m == i
                        && k % 2 == 1
                    {
                        *seq += 1;
                        let e = pe_seams::Entry {
                            line: LineId::origin(),
                            author: self.keys.key(i),
                            chain: *chain,
                            seq: *seq,
                            prev: *prev,
                            nonce: (*seq == 1).then(|| self.keys.nonce(i, 1)),
                            domain: pe_seams::DomainId(0),
                            stamp,
                            class,
                            payload: Bytes::from(vec![i as u8; self.payload_bytes]),
                            places: Vec::new(),
                        };
                        *prev = Some(e.id());
                        let e = self.builders[i].sign(e);
                        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e])));
                        let out = (0..self.nodes.len())
                            .filter(|&j| j != i)
                            .map(|j| pe_seams::agree::Outgoing {
                                to: self.keys.key(j),
                                lane: Lane::Action,
                                bytes: bytes.clone(),
                            })
                            .collect();
                        self.deliver_out(i, out);
                        continue;
                    }
                    let e =
                        self.builders[i].next_unsigned(class, stamp, Bytes::from(vec![i as u8; self.payload_bytes]));
                    let s = self.nodes[i].submit(e).expect("own per-frame entry refused");
                    self.submitted[i].push(s.id());
                    self.submitted_at[i].push(stamp);
                }
                if self.edit_every[i] > 0 && present.0.is_multiple_of(self.edit_every[i]) {
                    let e = self.builders[i].next_unsigned(
                        Class::Edit,
                        stamp,
                        Bytes::from(vec![i as u8; self.payload_bytes]),
                    );
                    let s = self.nodes[i].submit(e).expect("own edit refused");
                    self.submitted[i].push(s.id());
                    self.submitted_at[i].push(stamp);
                    self.edits[i].push((s.id(), stamp));
                }
            }
        } else if self.every_ms[i] > 0 && self.now > 0 && (self.now / MS) % self.every_ms[i] == 0 {
            let present = clock.frame_at(now).unwrap();
            let stamp = Frame(present.0.saturating_sub(self.stamp_lag[i]));
            let e = self.builders[i].next_unsigned(Class::Input, stamp, Bytes::from(vec![i as u8; 8]));
            if let Ok(s) = self.nodes[i].submit(e) {
                self.submitted[i].push(s.id());
                self.submitted_at[i].push(stamp);
            } else {
                // Refused locally (too late): the builder's chain moved on without it, so start a fresh chain.
                self.builders[i] = EntryBuilder::new(&self.keys, i);
                self.every_ms[i] = 0;
            }
        }
        // pe-app's driver: what agreement asks this member to sign (silence votes, departures), at the frame's stamp.
        if self.drive_protocol
            && self.now > 0
            && self.now < self.down_from[i].saturating_mul(MS)
            && let Some(payload) = Agreement::take_protocol(&mut self.nodes[i])
        {
            let present = clock.frame_at(now).unwrap();
            let stamp = Frame(present.0 + self.stamp_lead[i]);
            let saved = self.builders[i].clone();
            let e = self.builders[i].next_unsigned(Class::Protocol, stamp, payload.clone());
            if let Ok(s) = self.nodes[i].submit(e) {
                self.submitted[i].push(s.id());
                self.submitted_at[i].push(stamp);
                self.protocol[i].push((s.id(), payload, stamp));
            } else {
                self.builders[i] = saved;
            }
        }
        // The replica's stepped frame, as pe-app reports it (F3 S2): `behind` frames below the present, or a false one.
        let present = clock.frame_at(now).unwrap().0;
        let stepped = match self.reported[i] {
            Some(off) => Frame(present.saturating_add_signed(off)),
            None => Frame(present.saturating_sub(self.behind[i])),
        };
        Agreement::stepped(&mut self.nodes[i], stepped);
        let t0 = std::time::Instant::now();
        let out = self.nodes[i].tick(now, &clock);
        self.tick_cpu[i] += t0.elapsed().as_nanos() as u64;
        self.deliver_out(i, out);
        // (M2 F6) No vote: nothing to root or vote on.
        let t0 = std::time::Instant::now();
        let out = self.nodes[i].tick(now, &clock);
        self.tick_cpu[i] += t0.elapsed().as_nanos() as u64;
        self.deliver_out(i, out);
        let ev = self.nodes[i].events();
        self.events[i].extend(ev);
        // h as pe-app's driver reads it at every tick (@neon-reviewer's Low 1 on 2c0d018c0): `horizon_high`, and so
        // `Sim::passed`, never rests on an incidental read of h elsewhere.
        let _ = EntrySource::horizon(&self.nodes[i]);
    }

    fn run(&mut self, until_ms: i64) {
        let end = until_ms * MS;
        while self.now < end {
            let step = self.now + MS;
            while let Some((&k, _)) = self.net.iter().next() {
                if k.0 > step {
                    break;
                }
                let (from, to, lane, bytes) = self.net.remove(&k).unwrap();
                if self.absent[to] {
                    continue;
                }
                if let Some((h, a, b)) = self.hitch
                    && h == to
                    && k.0 >= a * MS
                    && k.0 < b * MS
                {
                    self.seq += 1;
                    self.net.insert((b * MS, self.seq), (from, to, lane, bytes));
                    continue;
                }
                if let Some((w, seen)) = self.arrivals.as_mut()
                    && *w == to
                    && let Ok(crate::codec::Wire::Entries(es)) = crate::codec::decode(&bytes)
                {
                    for e in es {
                        seen.entry(e.id()).or_insert(k.0);
                    }
                }
                let fk = self.keys.key(from);
                let started = std::time::Instant::now();
                let r = self.nodes[to].receive(fk, lane, &bytes, HostTime(k.0));
                self.cpu[to] += started.elapsed().as_nanos() as u64;
                if let Some(log) = self.receive_cost.as_mut() {
                    let ns = started.elapsed().as_nanos() as u64;
                    let present = self.clock.frame_at(HostTime(k.0)).map_or(0, |f| f.0);
                    // No final cut is made since M2 F6 (its read went in the cut retirement): the lag counts from
                    // frame 0, as the read's `None` did.
                    log.push((to, present, lane, ns));
                }
                // A message an honest member relayed for the hostile member (scale fix 5.1's bridge) is charged to the
                // relayer by design ("a relay can't get its origin blamed"), but it is the hostile member's bytes.
                let relayed_hostile = false;
                let early_joiner = self.early_joiner == Some(from)
                    && r.as_ref().is_err_and(|f| f.kind == pe_seams::agree::FaultKind::NotMember);
                if let Some(h) = self.hostile.as_mut().filter(|h| (h.who == from || relayed_hostile) && r.is_err()) {
                    h.refused += 1;
                } else if early_joiner {
                    self.early_refused += 1;
                } else if self.flooder.is_some() && r.is_err() {
                    self.refused += 1;
                } else {
                    assert!(r.is_ok(), "honest bytes refused: {r:?}");
                }
            }
            self.now = step;
            for i in 0..self.nodes.len() {
                let hitched = self.hitch.is_some_and(|(h, a, b)| h == i && self.now >= a * MS && self.now < b * MS);
                if !self.absent[i] && !hitched {
                    let t0 = std::time::Instant::now();
                    self.act(i);
                    self.cpu[i] += t0.elapsed().as_nanos() as u64;
                }
            }
        }
    }

    /// (The hostile-hole item, part 2) `path_high`'s invariant on every node ([`Node::check_path_slots`]).
    fn check_path_slots(&self) {
        for (i, n) in self.nodes.iter().enumerate() {
            if let Err(m) = n.check_path_slots() {
                panic!("node {i}: path_high's invariant broken: {m}");
            }
        }
    }

    /// (M2 F6) Member `i`'s settled frame (what "final" became).
    fn final_frame(&self, i: usize) -> Frame {
        self.nodes[i].settled_frame()
    }

    /// The final log every member reports agrees, frame by frame, below the lowest final frame: each member's log of
    /// the lowest member's final cut (`entries_at` also serves pending entries, which members may hold differently).
    /// (M2 F6) Members `who` serve the same entries at every frame below `below` (from memory, or the spill below what
    /// they keep). Returns how many entries that is.
    fn assert_same_served_below(&self, who: &[usize], below: Frame) -> usize {
        let log = |i: usize, f: u64| {
            let n = &self.nodes[i];
            n.entries_at(Frame(f))
                .map(|v| v.to_vec())
                .or_else(|| n.entries_spilled(Frame(f)))
                .map(|v| v.iter().map(|e| e.id()).collect::<Vec<_>>())
        };
        let mut count = 0;
        for f in 0..below.0 {
            let a = log(who[0], f);
            for &i in &who[1..] {
                assert_eq!(a, log(i, f), "members {} and {i} differ at frame {f}", who[0]);
            }
            count += a.map_or(0, |v| v.len());
        }
        count
    }

    fn assert_same_final_log(&self) -> usize {
        // (M2 F6) Below the lowest settled frame, every member serves the same entries (from memory, or the spill below
        // what it keeps).
        let low = (0..self.nodes.len()).map(|i| self.final_frame(i)).min().unwrap();
        let log = |i: usize, f: u64| {
            let n = &self.nodes[i];
            n.entries_at(Frame(f))
                .map(|v| v.to_vec())
                .or_else(|| n.entries_spilled(Frame(f)))
                .map(|v| v.iter().map(|e| e.id()).collect::<Vec<_>>())
        };
        let mut count = 0;
        for f in 0..low.0 {
            let a = log(0, f);
            for i in 1..self.nodes.len() {
                let b = log(i, f);
                assert_eq!(a, b, "members 0 and {i} differ at frame {f}");
            }
            count += a.map_or(0, |v| v.len());
        }
        count
    }

    fn voids(&self, i: usize) -> Vec<(EntryRef, VoidReason, CutRef)> {
        self.events[i]
            .iter()
            .filter_map(|e| match e {
                AgreeEvent::Voided { entry, reason, cut, .. } => Some((*entry, *reason, *cut)),
                _ => None,
            })
            .collect()
    }

    /// The submitted entries member `i` linked with a stamp below the settled frame h it had already given out, with
    /// that h, in link order: h passed each one while it was in flight, so each changed a settled frame, a deep change
    /// for the replica (under the vote, a final cut passing it: void as `Late` before S3 v1.20, then final at its
    /// stamp). h waits on every member's chains, so honest runs pass none. (The F6 cleanup) Read from the node's
    /// link-time record, not from `CutFinal`, which F6 never raises: the old reading was always empty.
    fn passed(&self, i: usize) -> Vec<(EntryRef, Frame)> {
        let mine: std::collections::HashSet<EntryRef> = self.submitted.iter().flatten().copied().collect();
        self.nodes[i].linked_below_h.iter().filter(|(id, _)| mine.contains(id)).copied().collect()
    }
}

#[test]
fn four_members_agree_on_the_final_log() {
    for seed in 1..=3 {
        let mut s = Sim::new(4, seed);
        s.run(4_000);
        let n = s.assert_same_final_log();
        // Each member submits 20 entries a second; nearly all of the first ~3.5 s are final.
        assert!(n >= 4 * 60, "seed {seed}: only {n} final entries");
        for i in 0..4 {
            assert!(s.voids(i).is_empty(), "seed {seed}: honest entries voided: {:?}", s.voids(i));
        }
    }
}

#[test]
fn two_members_agree_on_the_final_log() {
    let mut s = Sim::new(2, 9);
    s.run(4_000);
    assert!(s.assert_same_final_log() >= 2 * 60);
}

#[test]
fn a_late_author_is_final_at_the_same_cut_everywhere() {
    // Member 3 stamps its entries 60 frames (1 s) in the past, and is that far behind (M2 F6: an honest late author
    // announces the frame it will stamp from, so h never passes a stamp it will still use). Each entry is applied at its
    // stamp alike at every member, and nothing is voided.
    let mut s = Sim::new(4, 5);
    s.stamp_lag[3] = 60;
    s.behind[3] = 60;
    s.run(4_000);
    s.assert_same_final_log();
    late_author_final_alike(&s, 3);
}

/// (M2 F6) Every member serves the same of `author`'s entries below the lowest settled frame, each at its stamp, and
/// none of anyone's entries are void.
fn late_author_final_alike(s: &Sim, author: usize) {
    let theirs: std::collections::BTreeSet<EntryRef> = s.submitted[author].iter().copied().collect();
    let low = (0..s.nodes.len()).map(|i| s.final_frame(i)).min().unwrap();
    let served = |i: usize| -> Vec<EntryRef> {
        (0..low.0)
            .filter_map(|f| {
                let n = &s.nodes[i];
                n.entries_at(Frame(f)).map(|v| v.to_vec()).or_else(|| n.entries_spilled(Frame(f)))
            })
            .flatten()
            .map(|e| e.id())
            .filter(|id| theirs.contains(id))
            .collect()
    };
    let s0 = served(0);
    assert!(!s0.is_empty(), "the lagging author's entries should be settled");
    for i in 0..s.nodes.len() {
        assert_eq!(s.voids(i), Vec::new(), "member {i} voided entries");
        assert_eq!(served(i), s0, "member {i} serves the lagging author's entries differently");
    }
}

#[test]
fn a_crashed_member_does_not_stop_the_others() {
    let mut s = Sim::new(4, 2);
    // Member 1 never acts: its outbox is never drained and nothing reaches it.
    let crashed = 1;
    s.every_ms[crashed] = 0;
    let end = 5_000 * MS;
    while s.now < end {
        let step = s.now + MS;
        while let Some((&k, _)) = s.net.iter().next() {
            if k.0 > step {
                break;
            }
            let (from, to, lane, bytes) = s.net.remove(&k).unwrap();
            if to == crashed {
                continue;
            }
            let _ = s.nodes[to].receive(s.keys.key(from), lane, &bytes, HostTime(k.0));
        }
        s.now = step;
        for i in (0..4).filter(|&i| i != crashed) {
            s.act(i);
        }
    }
    // (M2 F6, note 3) A crashed present member holds every settled frame still (until an admin kicks it); the live
    // members serve each other's entries on, the same at each.
    let live: Vec<usize> = (0..4).filter(|&i| i != crashed).collect();
    let n = s.assert_same_served_below(&live, Frame(60 * 4));
    assert!(n >= 3 * 60, "the live members served only {n} entries below 4 s");
}

#[test]
fn garbage_bytes_are_a_fault_never_a_panic() {
    let mut s = Sim::new(2, 1);
    let k = s.keys.key(1);
    for b in [&b""[..], &b"\x01"[..], &b"\x06\xff\xff\xff\xff"[..], &[0x02; 200][..]] {
        assert!(s.nodes[0].receive(k, Lane::Protocol, b, HostTime(0)).is_err());
    }
    let stranger = pe_seams::MemberKey([9; 32]);
    // (M2 F6, the keep rule) A stranger's bytes are dropped unread: no fault, and no panic.
    assert!(s.nodes[0].receive(stranger, Lane::Protocol, b"\x04", HostTime(0)).is_ok());
}

#[cfg(feature = "mutants")]
#[test]
fn no_signature_check_holds_a_forged_entry() {
    use crate::codec::{Wire, encode};
    use crate::mutants::Mutation;
    for mutated in [false, true] {
        let keys = TestKeys::new(8, 3);
        let line = LineId::origin();
        let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
        let mut cfg = NodeConfig::new(line, keys.sorted_keys(), genesis);
        if mutated {
            cfg.mutation = Some(Mutation::NoSignatureCheck);
        }
        let mut node = Node::new(cfg, Box::new(keys.signer(0)), Box::new(keys.clone()), HostTime(0));
        // Member 2 signs an entry claiming member 1 as its author.
        let mut b1 = EntryBuilder::new(&keys, 1);
        let b2 = EntryBuilder::new(&keys, 2);
        let forged = b2.sign(b1.next_unsigned(Class::Input, Frame(1), Bytes::from_static(b"f")));
        let bytes = encode(&Wire::Entries(vec![forged]));
        let r = node.receive(keys.key(2), Lane::Action, &bytes, HostTime(0));
        assert_eq!(r.is_ok(), mutated);
    }
}

#[test]
fn a_leader_naming_its_present_passes_honest_entries_in_flight() {
    // The regression case behind cut_lag_s (coordinator), now on h (the F6 cleanup): a settled frame given out at the
    // present passes the stamps of entries still in flight, each a deep change for the replica. h waits on every
    // member's chains, so the same run passes none. The control plants h at the present (`Node::h_at_present`) and
    // shows `Sim::passed` sees it, so the rows that read it empty aren't vacuous.
    for planted in [false, true] {
        let mut s = Sim::new(4, 1);
        for n in &mut s.nodes {
            n.h_at_present = planted;
        }
        s.run(4_000);
        assert!(s.voids(0).is_empty(), "planted {planted}: {:?}", s.voids(0));
        let passed = s.passed(0).len();
        eprintln!("planted {planted}: member 0 linked {passed} submitted entries below its h");
        assert_eq!(passed > 0, planted, "planted {planted}: {passed} entries passed in flight");
    }
}

#[test]
fn the_cut_lag_adapts_to_slow_links() {
    // Links of 150-250 ms one way: the 0.25 s starting lag is too short for the slowest; once measured, the lag
    // covers the slowest recent lateness (at least the 95th percentile) plus the margin and no honest entry is void.
    let mut s = Sim::new(4, 12);
    s.delay.fill((150, 250));
    s.run(8_000);
    s.assert_same_final_log();
    let lag = s.nodes[0].cut_lag_frames();
    assert!((15..=25).contains(&lag), "lag {lag} frames");
    let after_warmup: Vec<_> = s.voids(0).into_iter().filter(|v| v.2.frame.0 > 4 * 60).collect();
    assert!(after_warmup.is_empty(), "{after_warmup:?}");
    assert!(s.final_frame(0).0 > 6 * 60);
}

#[test]
fn the_cut_lag_holds_a_spike_s_lateness_for_its_window() {
    // v0.1.2's option A (@coordinator-opus, 2026-11-30): with no stamp-ahead, a spike's entries arrive late by the
    // whole spike. The lag takes the largest lateness of the last 3 s, so once the spike's first late entry arrives
    // the cuts stay back for the spike and the calm just after it; once the window has passed, the lag falls back.
    // (Entries already in flight when a spike starts aren't covered by any lag: at n = 2 the abstention rule holds
    // the cuts for them.) The spike is
    // short (150 ms), a few of the 256 samples, below the 5 % the old 95th percentile would have noticed.
    let mut s = Sim::new(2, 12);
    s.delay.fill((20, 20));
    s.run(4_000);
    let calm = s.nodes[0].cut_lag_frames();
    s.delay.fill((300, 300));
    s.run(4_150);
    s.delay.fill((20, 20));
    s.run(5_000);
    let held = s.nodes[0].cut_lag_frames();
    assert!(held >= 18, "300 ms is 18 frames: the lag {held} must cover it within the window (calm {calm})");
    s.run(9_000);
    let after = s.nodes[0].cut_lag_frames();
    assert!(after <= calm + 2, "the window has passed: lag {after}, calm {calm}");
    s.assert_same_final_log();
    let after_warmup: Vec<_> = s.voids(0).into_iter().filter(|v| v.2.frame.0 > 2 * 60).collect();
    assert!(after_warmup.is_empty(), "{after_warmup:?}");
}

/// (S1 finding 3) A verifier that counts its calls: an entry's signature check is the costly part of taking it in.
#[derive(Clone)]
struct CountingVerifier {
    keys: TestKeys,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl pe_seams::Verifier for CountingVerifier {
    fn verify(&self, key: &MemberKey, msg: &[u8], sig: &pe_seams::Signature) -> bool {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        pe_seams::Verifier::verify(&self.keys, key, msg, sig)
    }
}

#[test]
fn an_entry_is_verified_once_and_an_exact_copy_of_a_held_one_not_at_all() {
    // S1 finding 3 (@shader-lang's runs, C on the laptop after a one-way outage): ~93 % of what C took in were exact
    // copies of entries it held, and every entry, copies included, had its signature verified twice (`hold_with`'s
    // check, then the log's insert checked again). The two verifies filled the ingest budget, so its queue grew without
    // bound. Now an entry is verified once, an exact copy (the same id, which commits to every field, and the same
    // signature bytes) not at all, and a copy whose signature differs is still verified and refused if bad.
    use crate::codec::{Wire, encode};
    let keys = TestKeys::new(8, 3);
    let line = LineId::origin();
    let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
    let mut cfg = NodeConfig::new(line, keys.sorted_keys(), genesis);
    sized(&mut cfg);
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let verifier = CountingVerifier { keys: keys.clone(), calls: calls.clone() };
    let mut node = Node::new(cfg, Box::new(keys.signer(0)), Box::new(verifier), HostTime(0));
    let count = || calls.load(std::sync::atomic::Ordering::SeqCst);
    let mut b = EntryBuilder::new(&keys, 1);
    let e = b.next(Class::Input, Frame(1), Bytes::from_static(b"x"));
    let before = count();
    node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e.clone()])), HostTime(0)).expect("taken");
    assert_eq!(node.held_entries(), 1, "the entry is held");
    assert_eq!(count() - before, 1, "a new entry: one verify");
    // Its exact copy, from its author and relayed by another member: no verify, nothing new.
    let before = count();
    node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e.clone()])), HostTime(0)).expect("taken");
    node.receive(keys.key(2), Lane::Action, &encode(&Wire::Entries(vec![e.clone()])), HostTime(0)).expect("taken");
    assert_eq!(count() - before, 0, "an exact copy of a held entry: no verify");
    assert_eq!(node.held_entries(), 1, "still one entry");
    // A copy whose signature bytes differ is no exact copy: verified, and refused as a bad signature.
    let mut forged = e.clone();
    forged.sig.0[0] ^= 1;
    let before = count();
    let r = node.receive(keys.key(2), Lane::Action, &encode(&Wire::Entries(vec![forged])), HostTime(0));
    assert_eq!(count() - before, 1, "a copy with other signature bytes is verified");
    assert!(
        r.is_err() || node.events().iter().any(|ev| matches!(ev, AgreeEvent::Refused { .. })),
        "a bad signature is refused: {r:?}"
    );
}

#[test]
fn a_flooding_author_is_delayed_and_shed_past_its_allowance_never_refused() {
    // v0.1.3 P2-2 (hard condition 1a; the coordinator's ruling (c)): 2,000 entries packed eight a frame arrive in one
    // instant. The burst is held, the rest waits up to the author's honest allowance (its stamps at the rate) and the
    // rest is shed, its place kept as a hole: none is refused. Then, as time passes, the rate admits what waits, with no
    // cap on what is held beyond the final cut. Red before: past the pending cap and the queue, entries were refused
    // RateExceeded, and what was held stopped at the pending cap.
    use crate::codec::{Wire, encode};
    let keys = TestKeys::new(8, 3);
    let line = LineId::origin();
    let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
    let mut cfg = NodeConfig::new(line, keys.sorted_keys(), genesis);
    sized(&mut cfg);
    let budget = cfg.rate_budget(60);
    let burst = budget.burst as usize;
    let mut node = Node::new(cfg, Box::new(keys.signer(0)), Box::new(keys.clone()), HostTime(0));
    let mut b = EntryBuilder::new(&keys, 1);
    let mut ok = 0;
    for i in 0..2000u64 {
        let e = b.next(Class::Input, Frame(i / 8), Bytes::from_static(b"x"));
        if node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(0)).is_ok() {
            ok += 1;
        }
    }
    let (held, waiting, shed) = (node.held_entries(), node.deferred_entries(), node.shed_entries() as usize);
    eprintln!("2,000 at once: {held} held, {waiting} waiting, {shed} shed");
    assert_eq!(ok, 2000, "none refused");
    assert!(node.events().iter().all(|e| !matches!(e, AgreeEvent::Refused { .. })), "refused");
    assert_eq!(held, burst);
    assert_eq!(held + waiting + shed, 2000, "every entry held, waiting or shed");
    assert!(shed > 0, "a flood packed past the rate was never shed: the test doesn't bite");
    // Over time the rate admits what waits, with no cap on entries held beyond the final cut (none is final here).
    for i in 1..=200i64 {
        let e = b.next(Class::Input, Frame(600 + i as u64), Bytes::from_static(b"x"));
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(i * 100 * MS));
    }
    assert!(node.held_entries() > held + waiting / 2, "what waited wasn't admitted: {}", node.held_entries());
}

#[test]
fn votes_carry_heads_and_the_leader_fetches_what_it_lacks() {
    // Member 3 sends its entries only to member 2 and relays are off, so leaders other than 2 learn of them from
    // member 2's votes (heads beyond the cut) and fetch them: they become final anyway (bounded progress).
    let mut s = Sim::with(4, 21, |c| c.relay = false);
    s.every_ms = vec![0, 0, 0, 50];
    let end = 4_000 * MS;
    while s.now < end {
        let step = s.now + MS;
        while let Some((&k, _)) = s.net.iter().next() {
            if k.0 > step {
                break;
            }
            let (from, to, lane, bytes) = s.net.remove(&k).unwrap();
            // Member 3's entries (its own sends and its fetch answers) reach member 2 only.
            if from == 3 && to != 2 && lane == Lane::Action {
                continue;
            }
            let _ = s.nodes[to].receive(s.keys.key(from), lane, &bytes, HostTime(k.0));
        }
        s.now = step;
        for i in 0..4 {
            s.act(i);
        }
    }
    let n = s.assert_same_final_log();
    assert!(n >= 40, "only {n} of member 3's entries final");
}

/// One node of three, fed by hand; with its rate burst.
/// The pending cap these scenarios are sized for: four seconds of the author's rate (1,020 at 60 Hz, 1,920 at
/// 120 Hz), the default until the friend test's stopgap raised it to forty (@coordinator-opus). Tests of
/// what happens at and past the cap pin it, so they reach the cap within seconds.
const SIZED_BACKLOG_S: f64 = 4.0;

/// Pins the pending cap to [`SIZED_BACKLOG_S`].
fn sized(c: &mut NodeConfig) {
    c.backlog_s = SIZED_BACKLOG_S;
}

/// The rate budget at `rate_hz` with the pending cap pinned to [`SIZED_BACKLOG_S`].
fn sized_budget(rate_hz: u32) -> crate::RateBudget {
    let mut c = NodeConfig::new(LineId::origin(), Vec::new(), genesis_cut());
    sized(&mut c);
    c.rate_budget(rate_hz)
}

/// (M2 F5) `present_roles` is the fold's table at its end, sorted by key: at genesis, the genesis roles, the same keys
/// as the present set.
#[test]
fn present_roles_is_the_fold_s_table_at_its_end() {
    let (keys, node, _) = lone_node(4711);
    let roles = Agreement::present_roles(&node);
    let ks: Vec<MemberKey> = roles.iter().map(|(k, _)| *k).collect();
    assert_eq!(ks, keys.sorted_keys(), "{roles:?}");
    assert_eq!(ks, Agreement::present(&node), "the same keys as the present set");
}

/// (M2 F5/F6) A node awaiting its base knows no roles and no present set; after `rebase` both are the base's table.
#[test]
fn a_node_awaiting_its_base_knows_no_roles_until_it_rebases() {
    let keys = TestKeys::new(4712, 3);
    let line = LineId::origin();
    let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
    let cfg = NodeConfig::new(line, keys.sorted_keys(), genesis);
    let mut node = Node::awaiting_base(cfg, Box::new(keys.signer(2)), Box::new(keys.clone()), HostTime(0));
    assert!(Agreement::present_roles(&node).is_empty(), "no roles before the base");
    assert!(Agreement::present(&node).is_empty(), "no present set before the base");
    let table = GovTable::of_rights(Frame(240), keys.sorted_keys().into_iter().map(|k| (k, 1)));
    node.rebase(crate::JoinBase { frame: Frame(240), table: table.clone(), heads: Vec::new() });
    assert_eq!(Agreement::present_table(&node), table, "the base's table after the rebase");
    assert_eq!(Agreement::present(&node), keys.sorted_keys());
}

fn lone_node(seed: u64) -> (TestKeys, Node, usize) {
    lone_node_with(seed, |_| {})
}

fn lone_node_with(seed: u64, f: impl Fn(&mut NodeConfig)) -> (TestKeys, Node, usize) {
    let keys = TestKeys::new(seed, 3);
    let line = LineId::origin();
    let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
    let mut cfg = NodeConfig::new(line, keys.sorted_keys(), genesis);
    f(&mut cfg);
    let burst = cfg.rate_budget(60).burst as usize;
    let node = Node::new(cfg, Box::new(keys.signer(0)), Box::new(keys.clone()), HostTime(0));
    (keys, node, burst)
}

#[test]
fn a_forged_entry_never_spends_the_claimed_authors_budget() {
    // @design-reviewer's Medium 1: member 2 sends 1000 entries that claim member 1 with bad signatures. They are
    // refused as member 2's fault, and member 1's own burst still passes in full.
    use crate::codec::{Wire, encode};
    let (keys, mut node, burst) = lone_node(8);
    let mut forger = EntryBuilder::new(&keys, 1);
    for i in 0..1000u64 {
        let mut e = forger.next(Class::Input, Frame(i / 4), Bytes::from_static(b"f"));
        e.sig = pe_seams::Signature([7; 64]);
        assert!(node.receive(keys.key(2), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(0)).is_err());
    }
    let faults: Vec<_> =
        node.events().into_iter().filter_map(|e| if let AgreeEvent::Fault(f) = e { Some(f) } else { None }).collect();
    assert_eq!(faults.len(), 1000);
    assert!(faults.iter().all(|f| f.from == keys.key(2) && f.author.is_none()));
    let mut real = EntryBuilder::new(&keys, 1);
    let ok = (0..burst as u64)
        .filter(|i| {
            let e = real.next(Class::Input, Frame(*i / 4), Bytes::from_static(b"x"));
            node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), HostTime(0)).is_ok()
        })
        .count();
    assert_eq!(ok, burst);
}

#[test]
fn a_member_cut_off_for_two_seconds_catches_up_on_the_final_log() {
    // M1 requirement (coordinator): n = 4, member 3 silent (it submits and receives nothing), member 1
    // loses every message for 2 s. The line resumes, and every member then has the same final log.
    let mut s = Sim::new(4, 13);
    s.partition = Some((1, 2_000, 4_000));
    s.cut_off = Some(3);
    s.every_ms[3] = 0;
    s.run(10_000);
    // (M2 F6) Member 3 is silent, so nothing settles (note 3); members 0-2 serve the same below 8 s once member 1 is
    // back.
    let n = s.assert_same_served_below(&[0, 1, 2], Frame(60 * 8));
    assert!(n >= 100, "only {n} served entries");
}

#[test]
fn a_member_cut_off_while_the_others_go_on_catches_up_on_the_final_log() {
    let mut s = Sim::new(4, 14);
    s.partition = Some((1, 1_000, 3_000));
    s.run(3_000);
    let behind = s.final_frame(1);
    s.run(7_000);
    assert!(s.final_frame(1).0 > behind.0 + 60, "member 1 stuck at {behind:?}");
    let n = s.assert_same_final_log();
    assert!(n >= 100, "only {n} final entries");
}

// The rate budget follows the world's frame rate (@design-reviewer's Low 1 on pe-app step 2; design agreed with
// @engine-architect).

fn genesis_cut() -> Cut {
    Cut { at: CutRef { line: LineId::origin(), height: 0, frame: Frame(0) }, heads: Vec::new() }
}

#[test]
fn the_budget_follows_the_worlds_rate() {
    use crate::RateBudget;
    let cfg = NodeConfig::new(LineId::origin(), Vec::new(), genesis_cut());
    let b = |per_s, burst, backlog| RateBudget { per_s, burst, backlog };
    // The pending cap is forty seconds of the rate, the friend test's stopgap (@coordinator-opus).
    assert_eq!(cfg.rate_budget(30), b(150.0, 75, 6_000), "30 Hz: the rate's and the burst's floors");
    assert_eq!(cfg.rate_budget(60), b(255.0, 127, 10_200));
    assert_eq!(cfg.rate_budget(90), b(367.5, 183, 14_700));
    assert_eq!(cfg.rate_budget(120), b(480.0, 240, 19_200));
}

/// One change to a node's settings.
type Change = Box<dyn Fn(&mut NodeConfig)>;

#[test]
fn the_consensus_hash_covers_exactly_the_must_match_settings() {
    // For the M1 interim's genesis record (coordinator).
    let keys = TestKeys::new(3, 2);
    let base = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut());
    let h = base.consensus_hash();
    let changes: Vec<(&str, Change)> = vec![
        ("frame_tolerance_s", Box::new(|c| c.frame_tolerance_s = 0.2)),
        ("entries_per_frame", Box::new(|c| c.entries_per_frame = 4)),
        ("extra_per_s", Box::new(|c| c.extra_per_s = 31)),
        ("budget_slack", Box::new(|c| c.budget_slack = 1.5)),
        ("burst_s", Box::new(|c| c.burst_s = 0.6)),
        ("backlog_s", Box::new(|c| c.backlog_s = 5.0)),
        ("min_rate_per_s", Box::new(|c| c.min_rate_per_s = 151)),
        ("min_burst", Box::new(|c| c.min_burst = 61)),
        ("min_backlog", Box::new(|c| c.min_backlog = 601)),
        ("defer_bytes", Box::new(|c| c.defer_bytes += 1)),
        ("cut_interval_s", Box::new(|c| c.cut_interval_s = 0.2)),
        ("silence_s", Box::new(|c| c.silence_s = 20.0)),
        ("voter_rule", Box::new(|c| c.voter_rule = crate::node::VoterRule::SelfOnly)),
        ("merge_window_s", Box::new(|c| c.merge_window_s = 60.0)),
        ("history_budget_bytes", Box::new(|c| c.history_budget_bytes += 1)),
        ("sig_every", Box::new(|c| c.sig_every = 60)),
        ("state_every", Box::new(|c| c.state_every = 18)),
        ("parts_only", Box::new(|c| c.parts_only = true)),
        ("cadence", Box::new(|c| c.timing.cadence_ns += 1)),
        ("min timeout", Box::new(|c| c.timing.min_timeout_ns += 1)),
        ("max timeout", Box::new(|c| c.timing.max_timeout_ns += 1)),
    ];
    for (what, f) in changes {
        let mut c = base.clone();
        f(&mut c);
        assert_ne!(c.consensus_hash(), h, "{what} must change the hash");
    }
    let locals: Vec<(&str, Change)> = vec![
        ("cut_lag_s", Box::new(|c| c.cut_lag_s = 0.5)),
        ("fetch_retry_ns", Box::new(|c| c.fetch_retry_ns += 1)),
        ("keep_s", Box::new(|c| c.keep_s = 1.0)),
        ("keep_bytes", Box::new(|c| c.keep_bytes = 1)),
        ("body_bytes", Box::new(|c| c.body_bytes = 1)),
        ("relay", Box::new(|c| c.relay = !c.relay)),
        // Carried by the genesis record itself, not the hash (@engine-architect).
        ("line", Box::new(|c| c.line = LineId(Hash::of("l", b"other")))),
        ("members", Box::new(|c| c.members.truncate(1))),
        ("non_voters", Box::new(|c| c.non_voters = vec![c.members[0]])),
        ("genesis frame", Box::new(|c| c.genesis.at.frame = Frame(5))),
        ("genesis_gov", Box::new(|c| c.genesis_gov = pe_seams::GovState::default())),
        ("genesis_table", Box::new(|c| c.genesis_table = pe_seams::GovTable::joining_as(pe_seams::JOINS_AS))),
    ];
    for (what, f) in locals {
        let mut c = base.clone();
        f(&mut c);
        assert_eq!(c.consensus_hash(), h, "{what} must not change the hash");
    }
}

/// Four members on one world clock, each submitting `hands` inputs and `edits` edits every frame on one chain, for
/// 10 s.
fn per_frame_run(rate: u32, hands: u32, edits: u32, seed: u64) -> Sim {
    let mut s = Sim::new(4, seed);
    s.clock = Clock(rate);
    s.per_frame = vec![Some((hands, edits)); 4];
    s.run(10_000);
    s
}

/// No member refused, faulted or voided an honest entry, and the final log agrees and covers at least 8 of the 10 s.
fn assert_all_honest_entries_pass(s: &Sim, per_frame: u32, what: &str) {
    for i in 0..4 {
        for e in &s.events[i] {
            assert!(
                !matches!(e, AgreeEvent::Refused { .. } | AgreeEvent::Fault(_)),
                "{what}: member {i} refused an honest entry: {e:?}"
            );
        }
        let voids = s.voids(i);
        assert!(voids.is_empty(), "{what}: {} honest entries voided, first {:?}", voids.len(), voids.first());
    }
    let n = s.assert_same_final_log();
    let want = 4 * per_frame as usize * s.clock.0 as usize * 8;
    assert!(n >= want, "{what}: only {n} final entries (want at least {want})");
}

#[test]
fn two_hands_per_frame_pass_at_30_60_and_120_hz() {
    for rate in [30, 60, 120] {
        let s = per_frame_run(rate, 2, 0, rate as u64);
        assert_all_honest_entries_pass(&s, 2, &format!("{rate} Hz"));
    }
}

#[test]
fn two_hands_and_an_edit_per_frame_pass_at_30_60_and_120_hz() {
    // pe-app paces its edit queue to at most one entry per frame on the same chain as the hands (@engine-architect): 90/s against the 150 floor at 30 Hz, 180 against 255 at 60 Hz, 360 against 480 at 120 Hz.
    for rate in [30, 60, 120] {
        let s = per_frame_run(rate, 2, 1, 1_000 + rate as u64);
        assert_all_honest_entries_pass(&s, 3, &format!("{rate} Hz, with an edit"));
    }
}

#[test]
fn a_flooder_at_twice_the_budget_is_held_to_it() {
    // One author sends 960 entries a second at 120 Hz, twice its budget, evenly: the burst and then the rate pass.
    let f = flood_at_twice_the_budget(|_| {});
    // Held: the burst and then the rate, never more; the rest waits up to the author's honest allowance and is shed
    // past it (v0.1.3 P2-2), none refused. With no peer here, nothing asks the shed hole again.
    assert_eq!(f.held + f.waiting + f.shed, f.sent, "every entry held, waiting or shed");
    assert!(!f.refused, "refused");
    let (burst, rate) = (f.burst, f.rate);
    assert!((f.first_s - (burst + rate)).abs() <= 2, "first second: {} passed, want {}", f.first_s, burst + rate);
    assert!(f.held <= burst + 3 * rate + 2, "three seconds: {} passed, more than {}", f.held, burst + 3 * rate);
    assert!(f.shed > 0, "a flood at twice the budget was never shed");
}

/// The control (`RateLimitRemoved`): with no per-author budget the same flood is held whole, past the burst and the
/// rate, and nothing is shed.
#[cfg(feature = "mutants")]
#[test]
fn without_the_rate_limit_a_flooder_at_twice_the_budget_is_held_whole() {
    let f = flood_at_twice_the_budget(|c| c.mutation = Some(crate::mutants::Mutation::RateLimitRemoved));
    eprintln!("RateLimitRemoved: {} of {} held, {} waiting, {} shed", f.held, f.sent, f.waiting, f.shed);
    assert!(f.held > f.burst + 3 * f.rate + 2, "the control didn't bite: {} held", f.held);
    assert_eq!(f.shed, 0, "the control didn't bite: {} shed", f.shed);
}

/// What [`flood_at_twice_the_budget`] saw: entries sent, held at the end and after the first second, waiting and shed,
/// whether any was refused, and the author's burst and rate per second.
struct Flood {
    sent: i64,
    held: i64,
    first_s: i64,
    waiting: i64,
    shed: i64,
    refused: bool,
    burst: i64,
    rate: i64,
}

/// One author floods a lone node at twice its budget for 3 s at 120 Hz, evenly; `f` adjusts the node's config.
fn flood_at_twice_the_budget(f: impl Fn(&mut NodeConfig)) -> Flood {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node_with(8, f);
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(120);
    let clock = Clock(120);
    let _ = node.tick(HostTime(0), &clock);
    let sent_per_s = 2 * budget.per_s as i64;
    let mut b = EntryBuilder::new(&keys, 1);
    let mut first_s = 0;
    for i in 0..3 * sent_per_s {
        let at = HostTime(i * SEC / sent_per_s);
        let e = b.next(Class::Input, clock.frame_at(at).unwrap(), Bytes::from_static(b"x"));
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
        if i + 1 == sent_per_s {
            first_s = node.held_entries() as i64;
        }
    }
    Flood {
        sent: 3 * sent_per_s,
        held: node.held_entries() as i64,
        first_s,
        waiting: node.deferred_entries() as i64,
        shed: node.shed_entries() as i64,
        refused: node.events().iter().any(|e| matches!(e, AgreeEvent::Refused { .. })),
        burst: budget.burst as i64,
        rate: budget.per_s as i64,
    }
}

#[test]
fn a_flooding_member_cannot_starve_two_hands_per_frame() {
    flood_run(false);
}

/// P2-2's needed-entry rule at n = 2 and 3 (@fable-reviewer and the coordinator on F2): with the author's own claim
/// excluded, at n = 2 no other voter can claim the flooder's chain.
#[test]
fn a_flooding_member_cannot_starve_two_hands_per_frame_at_n_2() {
    flood_run_n(2, false);
}

#[test]
fn a_flooding_member_cannot_starve_two_hands_per_frame_at_n_3() {
    flood_run_n(3, false);
}

#[test]
fn a_flood_split_over_two_chains_cannot_starve_two_hands_per_frame() {
    // @design-reviewer's M1 on a3ee509d: the budget is the author's, across its chains. A flood split over two chains,
    // each within the author's rate alone, must not hold finality back (a guard kept from R3' (c), reverted).
    flood_run(true);
}

fn flood_run(two_chains: bool) {
    flood_run_n(4, two_chains);
}

/// [`flood_run`] with `n` members, the last of them the flooder.
fn flood_run_n(n: usize, two_chains: bool) {
    // The last member submits twice its budget every frame at 120 Hz (8 entries a frame); the others send two hands each.
    // Peers hold the flood to its budget and shed it past its honest allowance (v0.1.3 P2-2: never refused), never an
    // honest entry, and the honest entries all become final.
    let rate = 120;
    let budget = sized_budget(rate);
    let flood = (2.0 * budget.per_s / rate as f64).ceil() as u32;
    let mut s = Sim::with(n as u32, 77, sized);
    s.clock = Clock(rate);
    let fl = n - 1;
    s.per_frame = vec![Some((2, 0)); n];
    s.per_frame[fl] = Some((flood, 0));
    s.flooder = Some(fl);
    if two_chains {
        let chain = pe_seams::ChainId::new(LineId::origin(), s.keys.key(fl), s.keys.nonce(fl, 1));
        s.second_chain = Some((fl, chain, 0, None));
    }
    s.run(10_000);
    let k3 = s.keys.key(fl);
    eprintln!(
        "n {n}, two chains {two_chains}: final frames {:?}; refused {:?}; deferred {:?}; shed {:?}",
        (0..n).map(|i| s.final_frame(i).0).collect::<Vec<_>>(),
        (0..fl)
            .map(|i| s.events[i].iter().filter(|e| matches!(e, AgreeEvent::Refused { .. })).count())
            .collect::<Vec<_>>(),
        (0..fl).map(|i| s.nodes[i].deferred_entries()).collect::<Vec<_>>(),
        (0..fl).map(|i| s.nodes[i].shed_entries()).collect::<Vec<_>>()
    );
    for i in 0..fl {
        let mut refused = 0;
        for e in &s.events[i] {
            match e {
                AgreeEvent::Refused { author, .. } => {
                    assert_eq!(*author, k3, "member {i} refused an honest entry: {e:?}");
                    refused += 1;
                }
                AgreeEvent::Fault(f) => assert!(f.author == Some(k3) || f.from == k3, "honest fault: {f:?}"),
                _ => {}
            }
        }
        // Since v0.1.3 P2-2 nothing is refused: the flood waits past its budget and is shed past its allowance.
        assert_eq!(refused, 0, "member {i} refused the flood (P2-2: shed, never refused)");
        assert!(s.nodes[i].shed_entries() > 0, "member {i} never shed the flood");
        // A flood at twice the budget on one chain is implausible over a long enough span, holes or not, so it holds
        // no cuts. Split over two chains, each within the budget alone, no pair of one chain shows it.
        if !two_chains {
            assert!(s.nodes[i].implausible(&k3) > 0, "member {i} never found the flood implausible");
        }
    }
    // (M2 F6) Every honest entry submitted in the first 8 s is served alike at every member, none void. (The flood's
    // shed tail leaves holes in its chain, so it holds the settled frame: memory and the display, not the served set.)
    // While the flood goes on, members shed different parts of its tail and refetch them later, so only the honest
    // authors' entries are compared, across the honest members (the flooder serves its whole tail itself).
    let low = Frame(8 * rate as u64);
    let k_fl = s.keys.key(fl);
    for f in 0..low.0 {
        let honest_at = |i: usize| {
            let node = &s.nodes[i];
            let v = node.entries_at(Frame(f)).map(|v| v.to_vec()).or_else(|| node.entries_spilled(Frame(f)));
            v.unwrap_or_default().iter().filter(|e| e.entry.author != k_fl).map(|e| e.id()).collect::<Vec<_>>()
        };
        for i in 1..n {
            assert_eq!(honest_at(0), honest_at(i), "members 0 and {i} serve honest entries differently at frame {f}");
        }
    }
    let mut final_ids = std::collections::HashSet::new();
    for f in 0..low.0 {
        let node = &s.nodes[0];
        let v = node.entries_at(Frame(f)).map(|v| v.to_vec()).or_else(|| node.entries_spilled(Frame(f)));
        final_ids.extend(v.unwrap_or_default().iter().map(|e| e.id()));
    }
    for i in 0..fl {
        let first_8s = |(_, f): &(&EntryRef, &Frame)| f.0 < 8 * rate as u64;
        let honest: Vec<EntryRef> =
            s.submitted[i].iter().zip(&s.submitted_at[i]).filter(first_8s).map(|(id, _)| *id).collect();
        let missing = honest.iter().filter(|id| !final_ids.contains(id)).count();
        assert_eq!(missing, 0, "member {i}: {missing} honest entries not final");
        assert!(s.voids(0).iter().all(|v| !honest.contains(&v.0)));
    }
    eprintln!(
        "flood at 120 Hz, n {n}: {} receive errors, the flooder's final entries: {} of {}",
        s.refused,
        s.submitted[fl].iter().filter(|id| final_ids.contains(id)).count(),
        s.submitted[fl].len()
    );
}

/// Member 0's uplink stalls for `stall_ms` from 3 s at 120 Hz with two hands per frame, then sends everything at once.
/// Returns the sim, the refusals per member, and how long after the stall member 0's entries are all final again:
/// the first whole second from which every entry it submitted (up to 2 s before the run's end) is final.
fn stall_run(stall_ms: i64, run_ms: i64) -> (Sim, [usize; 4], Option<i64>) {
    stall_run_seeded(stall_ms, run_ms, 31)
}

fn stall_run_seeded(stall_ms: i64, run_ms: i64, seed: u64) -> (Sim, [usize; 4], Option<i64>) {
    stall_run_with(stall_ms, run_ms, seed, true)
}

fn stall_run_with(stall_ms: i64, run_ms: i64, seed: u64, paced: bool) -> (Sim, [usize; 4], Option<i64>) {
    let rate = 120;
    // Sized for the four-second pending cap: a 10 s stall's 2,400 entries overflow its 1,920.
    let mut s = Sim::with(4, seed, sized);
    if !paced {
        // Overflow refusals are expected from an unpaced author's long stall: counted, not failed on.
        s.flooder = Some(0);
    }
    s.clock = Clock(rate);
    s.per_frame = vec![Some((2, 0)); 4];
    let end = 3_000 + stall_ms;
    s.stall = Some((0, 3_000, end));
    s.run(run_ms);
    let k0 = s.keys.key(0);
    let mut refused = [0usize; 4];
    for (i, r) in refused.iter_mut().enumerate() {
        for e in &s.events[i] {
            match e {
                AgreeEvent::Refused { author, .. } => {
                    assert_eq!(*author, k0, "member {i} refused another member's entry: {e:?}");
                    *r += 1;
                }
                AgreeEvent::Fault(f) => assert!(f.author == Some(k0) || f.from == k0, "fault not about 0: {f:?}"),
                _ => {}
            }
        }
    }
    s.assert_same_final_log();
    let low = (0..4).map(|i| s.final_frame(i)).min().unwrap();
    let mut final_ids = std::collections::HashSet::new();
    for f in 0..low.0 {
        final_ids.extend(s.nodes[1].entries_at(Frame(f)).unwrap().iter().map(|e| e.id()));
    }
    // Submitted ids are in order, two per frame from frame 1.
    // Member 0's entries submitted in [from_ms, to_ms).
    let between = |from_ms: i64, to_ms: i64| {
        let (a, b) = (rate as i64 * from_ms / 1_000, rate as i64 * to_ms / 1_000);
        s.submitted[0]
            .iter()
            .zip(&s.submitted_at[0])
            .filter(move |(_, f)| (f.0 as i64) >= a && (f.0 as i64) < b)
            .map(|(id, _)| *id)
    };
    let recovered = (0..(run_ms - 2_000 - end) / 1_000).find(|n| {
        let mut window = between(end + n * 1_000, run_ms - 2_000).peekable();
        window.peek().is_some() && window.all(|id| final_ids.contains(&id))
    });
    let per_s: Vec<usize> = (0..run_ms / 1_000)
        .map(|sec| between(sec * 1_000, (sec + 1) * 1_000).filter(|id| final_ids.contains(id)).count())
        .collect();
    // Never lost (@design-reviewer's Low 3): every peer's chain for member 0 links through every entry member 0 made
    // up to 2 s before the end, void or not. That is chain completeness, which "lost" depends on.
    let cutoff = rate as u64 * (run_ms as u64 - 2_000) / 1_000;
    let made = s.submitted_at[0].iter().filter(|f| f.0 < cutoff).count() as u64;
    let (key0, _) = s.nodes[0].own_head().expect("member 0 made entries");
    for i in 1..4 {
        let linked = s.nodes[i].linked_seq(&key0);
        assert!(linked >= made, "member {i} links member 0's chain through {linked}, short of {made}: entries lost");
    }
    let first_refusal = s.events[1].iter().position(|e| matches!(e, AgreeEvent::Refused { .. }));
    eprintln!("member 0 final per second {per_s:?}; final frame {low:?}; first refusal at event {first_refusal:?}");
    (s, refused, recovered)
}

#[test]
fn a_stalled_uplink_flushing_a_second_of_hands_at_120_hz() {
    // A 1 s stall flushes 240 hand entries, inside the full burst of 240: nothing is refused. The entries stamped
    // during the stall are late by then and void at the same cut everywhere; that is the stall, not the budget.
    let (s, refused, recovered) = stall_run(1_000, 10_000);
    assert_eq!(refused, [0; 4]);
    assert!(recovered.is_some_and(|n| n <= 1), "member 0 not final again within 1 s of the stall: {recovered:?}");
    eprintln!("stall 1 s at 120 Hz: refused {refused:?}, voided at member 1: {}", s.voids(1).len());
}

#[test]
fn a_stalled_uplink_flushing_three_seconds_of_hands_at_120_hz() {
    // @design-reviewer's Low 1: VR Wi-Fi stalls for 2-3 s. A 3 s stall flushes 720 entries into a
    // burst of 240; every peer refuses part of it and reports a RateExceeded fault against an honest member. The
    // member's entries after the stall must still become final, soon.
    let (s, refused, recovered) = stall_run(3_000, 14_000);
    let faults: Vec<usize> =
        (0..4).map(|i| s.events[i].iter().filter(|e| matches!(e, AgreeEvent::Fault(_))).count()).collect();
    eprintln!(
        "stall 3 s at 120 Hz: refused {refused:?}, faults {faults:?}, voided at member 1: {}, final again {recovered:?} s after",
        s.voids(1).len()
    );
    assert!(recovered.is_some_and(|n| n <= 2), "member 0 not final again within 2 s of the stall: {recovered:?}");
}

#[test]
fn an_honest_member_is_final_again_soon_after_a_stall_of_1_3_or_10_s() {
    // The coordinator's acceptance: the rate limiter may delay a valid entry but never lose one. An
    // honest member whose uplink stalls 1 s, 3 s or 10 s at 120 Hz (two hands a frame) has its entries final again
    // within a stated time of the stall's end, over several seeds, and a stall the queue absorbs reports no fault.
    for stall in [1_000, 3_000, 10_000] {
        for seed in [31, 32, 33] {
            let (s, refused, recovered) = stall_run_seeded(stall, 3_000 + stall + 5_000, seed);
            let faults: usize =
                (0..4).map(|i| s.events[i].iter().filter(|e| matches!(e, AgreeEvent::Fault(_))).count()).sum();
            eprintln!(
                "stall {stall} ms seed {seed}: refused {refused:?}, faults {faults}, final again {recovered:?} s after"
            );
            assert!(recovered.is_some_and(|n| n <= 2), "stall {stall} ms seed {seed}: not final again within 2 s");
            if stall <= 3_000 {
                assert_eq!(faults, 0, "stall {stall} ms seed {seed}: faults for a stall the queue absorbs");
            }
        }
    }
}

#[test]
fn an_unpaced_author_flushing_a_stall_is_delayed_never_lost() {
    // What pe-agree adds by itself, for an author that doesn't stop making hand entries (or whose transport flushes
    // everything after a stall): a 3 s stall's 720 entries wait in the queue rather than being refused, with no
    // fault; a 10 s stall's 2,400 overflow the queue, the latest leave or are refused, and the range refetch brings
    // them back, so the author's entries are final again, later.
    let (s, refused, recovered) = stall_run_with(3_000, 3_000 + 3_000 + 5_000, 31, false);
    let faults: usize = (0..4).map(|i| s.events[i].iter().filter(|e| matches!(e, AgreeEvent::Fault(_))).count()).sum();
    eprintln!("unpaced 3 s: refused {refused:?}, faults {faults}, final again {recovered:?} s after");
    assert_eq!(faults, 0, "a stall the queue absorbs reports no fault");
    assert!(recovered.is_some_and(|n| n <= 2), "unpaced 3 s: not final again within 2 s");
    let (_, refused, recovered) = stall_run_with(10_000, 3_000 + 10_000 + 14_000, 31, false);
    eprintln!("unpaced 10 s: refused {refused:?}, final again {recovered:?} s after");
    assert!(recovered.is_some_and(|n| n <= 11), "unpaced 10 s: not final again within 11 s");
}

#[test]
fn a_queue_past_the_cap_refuses_nothing_and_sheds_only_past_the_honest_allowance() {
    // v0.1.3 P2-2 (hard condition 1a; the coordinator's ruling (c)): nothing over the budget is refused or dropped as
    // an action. Member 1's entries are stamped two a frame at 60 Hz (120/s against 255/s), member 2 packs as many into
    // about 1 s of stamps; both arrive in one instant, 60 s in. Member 1, within what it can honestly have made, waits
    // whole; member 2 waits up to its allowance (its stamps since its newest held entry, at the rate) and the rest is
    // shed, its place kept as a hole that the range refetch asks for again. Red before: past the pending cap and the
    // queue, member 1's overflow was dropped and member 2's refused RateExceeded.
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(60);
    let (burst, total) = (budget.burst as usize, budget.burst as usize + budget.backlog + 100);
    let at = HostTime(60 * SEC);
    let _ = node.tick(at, &clock);
    let refused = |node: &mut Node| node.events().iter().filter(|e| matches!(e, AgreeEvent::Refused { .. })).count();
    let mut within = EntryBuilder::new(&keys, 1);
    for i in 0..total as u64 {
        let e = within.next(Class::Input, Frame(i / 2), Bytes::from_static(b"x"));
        assert!(node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), at).is_ok());
    }
    assert_eq!(node.held_entries(), burst);
    assert_eq!(node.deferred_entries(), total - burst, "every entry of an author within its rate waits");
    assert_eq!(node.shed_entries(), 0);
    assert_eq!(refused(&mut node), 0, "an author within its rate was refused");
    let mut packed = EntryBuilder::new(&keys, 2);
    for i in 0..total as u64 {
        let e = packed.next(Class::Input, Frame(3_000 + i / 20), Bytes::from_static(b"x"));
        let _ = node.receive(keys.key(2), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
    }
    let waiting2 = node.deferred_entries() - (total - burst);
    eprintln!("packed author: {} held, {waiting2} waiting, {} shed", burst, node.shed_entries());
    assert_eq!(refused(&mut node), 0, "an author over its rate is never refused (P2-2)");
    assert!(node.shed_entries() > 0, "the packed author never passed its allowance: the test doesn't bite");
    assert_eq!(burst + waiting2 + node.shed_entries() as usize, total, "every entry held, waiting or shed");
}

#[test]
#[ignore = "about 2 min in release (10 in debug): run with --release --include-ignored"]
fn a_stall_of_25_s_keeps_an_honest_authors_backlog_waiting_without_blame() {
    // F3 K2 (@coordinator-opus). The 10 s blackout failed on a loaded machine (@integrator-2's
    // f5-929efbc0 log): its finality trailed about 24 s, and it refused 224 of the other's entries as RateExceeded.
    // pe-app keeps making hand entries past the pending cap (F3 S1: hands are never held), so a receiver whose
    // finality stands still long enough holds the cap and a full queue of an honest author's entries. n = 2 at 60 Hz,
    // two hands a frame, member 0 never paced; everything member 1 sends is held for 25 s from 3 s (its votes too),
    // while member 0's entries keep reaching it: they pass 2,040 beyond its final cut (cap plus queue). Then member 1
    // dropped the overflow with no fault; since P2-2 (no pending cap) it holds them all. Finality resumes once its
    // messages flow.
    // [V, release, seed 61] Before: 2,060 blame events (member 1 refused the overflow as RateExceeded). Now: none, and
    // 994 stall drops. In both, 2,584 of member 0's entries (stamps from 14.8 s on; 2,503 with K8 too) end void as
    // Late: the overflow's entries come back by range only after the cuts have passed their stamps. That is not this
    // fix's; it is the same with or without it (a known prototype limit, @coordinator-opus).
    let mut s = Sim::with(2, 61, sized);
    s.per_frame = vec![Some((2, 0)); 2];
    s.run(3_000);
    s.holding = Some(1);
    s.run(28_000);
    // v0.1.3 P2-2: there is no pending cap any more, so member 0's entries past the old cap plus queue (2,040 beyond the
    // final cut) are simply held, within its rate budget: nothing of an honest author waits, is shed or is refused.
    // The premise is that member 1 holds more than that many beyond its final cut when the stall ends.
    let key0 = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
    // No final cut is made since M2 F6 (its read went in the cut retirement): beyond it is the whole linked chain,
    // as the read's `None` gave.
    let beyond = s.nodes[1].linked_seq(&key0);
    let waiting = s.nodes[1].deferred_entries();
    s.release();
    s.run(48_000);
    for i in 0..2 {
        for e in &s.events[i] {
            assert!(!matches!(e, AgreeEvent::Refused { .. } | AgreeEvent::Fault(_)), "member {i}: {e:?}");
        }
    }
    s.assert_same_final_log();
    let low = (0..2).map(|i| s.final_frame(i)).min().unwrap();
    let late = s.passed(1).len();
    eprintln!("member 1: {beyond} beyond its final cut, {waiting} waiting; final {low:?}; {late} entries passed late");
    assert!(
        beyond > 2_040,
        "member 1 held only {beyond} beyond its final cut, within the old cap: the test doesn't bite"
    );
    assert_eq!(s.nodes[1].shed_entries(), 0, "an honest author's backlog was shed");
    assert!(low.0 > 45 * 60, "finality didn't resume: {low:?}");
}

/// Member 1 heard at 0 s, then silent until 600 s, when its link comes back: the node, its key set, a builder of its
/// chain at frame 0, and the clock.
fn back_after_ten_minutes() -> (TestKeys, Node, EntryBuilder, Clock) {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let _ = node.tick(HostTime(0), &clock);
    let mut b = EntryBuilder::new(&keys, 1);
    let first = b.next(Class::Input, Frame(0), Bytes::from_static(b"x"));
    assert!(node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![first])), HostTime(0)).is_ok());
    let back = HostTime(600 * SEC);
    let _ = node.tick(back, &clock);
    let _ = node.receive(keys.key(1), Lane::Protocol, &encode(&Wire::FetchEntries(Vec::new())), back);
    (keys, node, b, clock)
}

/// (M3 A8, piece 1d) Ten minutes of a player's hands, 72,000 entries stamped before its return, sent as fast as this
/// member takes them: held within about 20 s, at 16 times the author's rate, not 2 min at 2 x. A second, shorter silence
/// in the middle doesn't slow it (@diverge-eng): the mark only rises, and the backlog lies below it either way.
#[test]
fn ten_minutes_of_backlog_is_checked_within_seconds_and_a_short_drop_does_not_slow_it() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, mut b, clock) = back_after_ten_minutes();
    let mut left: std::collections::VecDeque<SignedEntry> = (0..72_000u64)
        .map(|i| b.next(Class::Input, Frame((1 + i / 2).min(35_999)), Bytes::from_static(b"x")))
        .collect();
    let mut held_at = None;
    for tick in 1..=60 * 120u64 {
        // The link drops for a second, 5 s after the return.
        if (300..360).contains(&tick) {
            continue;
        }
        let at = HostTime(600 * SEC + tick as i64 * SEC / 60);
        // As the range asks do: more only while the queue has room.
        while node.unchecked_state().0 < 2_000 && !left.is_empty() {
            let es: Vec<SignedEntry> = (0..100).filter_map(|_| left.pop_front()).collect();
            let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(es)), at);
        }
        let _ = node.tick(at, &clock);
        if node.held_entries() >= 72_001 {
            held_at = Some(tick as f64 / 60.0);
            break;
        }
    }
    eprintln!("ten minutes of backlog held {held_at:?} s after the return; {:?}", node.unchecked_state());
    assert!(held_at.is_some_and(|s| s < 25.0), "held at {held_at:?} s");
    assert!(node.events().iter().all(|e| !matches!(e, AgreeEvent::Refused { .. })), "refused");
}

/// (M3 A8, 1d; @diverge-eng: 1c's return depends on it) A returner's new action, on a chain of its own, is held at once
/// although thousands of its backlog wait unchecked. On its old chain it waits its turn, since order holds within a chain.
#[test]
fn a_returner_s_new_action_goes_ahead_of_its_backlog() {
    new_action_behind_a_flush(i64::MAX);
}

/// (@diverge-eng) The same under a tick's ingest budget (1 ms here), as every session has: most of the flush waits before
/// any check, in the queue the budget leaves, and the new action goes ahead of it there too. In one queue it waited for
/// the whole flush, seconds of it.
#[test]
fn a_returner_s_new_action_goes_ahead_of_a_flush_the_tick_s_budget_holds_back() {
    new_action_behind_a_flush(1_000_000);
}

fn new_action_behind_a_flush(ingest_budget_ns: i64) {
    use crate::codec::{Wire, encode};
    let (keys, mut node, mut old, clock) = back_after_ten_minutes();
    node.set_ingest_budget_for_test(ingest_budget_ns);
    let at = HostTime(600 * SEC);
    // Past the check budget's burst, so thousands wait.
    let backlog: Vec<SignedEntry> =
        (0..30_000u64).map(|i| old.next(Class::Input, Frame(1 + i / 2), Bytes::from_static(b"x"))).collect();
    for es in backlog.chunks(200) {
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(es.to_vec())), at);
    }
    let waiting = node.unchecked_state().0 + node.ingest_queued();
    assert!(waiting > 1_000, "only {waiting} waiting: the test doesn't bite");
    let nonce = keys.nonce(1, 1);
    let now = pe_seams::Entry {
        line: LineId::origin(),
        author: keys.key(1),
        chain: pe_seams::ChainId::new(LineId::origin(), keys.key(1), nonce),
        seq: 1,
        prev: None,
        nonce: Some(nonce),
        domain: pe_seams::DomainId(0),
        stamp: Frame(36_000),
        class: Class::Input,
        payload: Bytes::from_static(b"now"),
        places: Vec::new(),
    }
    .sign(&keys.signer(1));
    let late = old.next(Class::Input, Frame(36_000), Bytes::from_static(b"old chain"));
    let (now_id, late_id) = (now.id(), late.id());
    let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![now, late])), at);
    let _ = node.tick(at, &clock);
    assert!(
        node.holds(&now_id),
        "the new chain's action waits behind {} of the backlog",
        node.unchecked_state().0 + node.ingest_queued()
    );
    assert!(!node.holds(&late_id), "the old chain's order holds");
}

/// (M3 A8, 1d; @diverge-eng) The same after two absences with little delivered between them: more of the backlog waits than
/// the allowance of the longer one takes, in the author's own queue at the token rate. A new action on a new chain, whose
/// id sorts after the old one's, is still held within a second while the backlog drains.
#[test]
fn a_new_action_goes_ahead_of_a_backlog_past_the_allowance() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let _ = node.tick(HostTime(0), &clock);
    let mut old = EntryBuilder::new(&keys, 1);
    // 40 s of a chain at 4 entries a frame, just under the rate budget.
    let made: Vec<SignedEntry> =
        (0..9_600u64).map(|i| old.next(Class::Input, Frame(i / 4), Bytes::from_static(b"x"))).collect();
    let send = |node: &mut Node, es: &[SignedEntry], at: HostTime| {
        for es in es.chunks(200) {
            let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(es.to_vec())), at);
        }
    };
    send(&mut node, &made[..1], HostTime(0));
    // Back at 20 s for one message, then dark again until 40 s.
    let _ = node.tick(HostTime(20 * SEC), &clock);
    send(&mut node, &made[1..100], HostTime(20 * SEC));
    let back = HostTime(40 * SEC);
    let _ = node.tick(back, &clock);
    send(&mut node, &made[100..], back);
    let waiting = node.deferred_entries();
    assert!(waiting > 2_000, "only {waiting} waiting: the test doesn't bite");
    let new = (1..100u32)
        .map(|n| keys.nonce(1, n))
        .map(|nonce| pe_seams::Entry {
            line: LineId::origin(),
            author: keys.key(1),
            chain: pe_seams::ChainId::new(LineId::origin(), keys.key(1), nonce),
            seq: 1,
            prev: None,
            nonce: Some(nonce),
            domain: pe_seams::DomainId(0),
            stamp: Frame(2_400),
            class: Class::Input,
            payload: Bytes::from_static(b"now"),
            places: Vec::new(),
        })
        .find(|e| e.chain > made[0].entry.chain)
        .expect("a chain id that sorts after the old one's")
        .sign(&keys.signer(1));
    let id = new.id();
    send(&mut node, &[new], back);
    let mut held_after = None;
    for tick in 0..=60i64 {
        let _ = node.tick(HostTime(back.0 + tick * SEC / 60), &clock);
        if node.holds(&id) {
            held_after = Some(tick);
            break;
        }
    }
    let left = node.deferred_entries();
    eprintln!("{waiting} waiting at the return; the new action held after {held_after:?} ticks, {left} still waiting");
    assert!(held_after.is_some(), "the new action waits behind {left} of the backlog");
    assert!(left > 1_000, "the backlog was through already: the test doesn't bite");
}

/// (@world-chunks) One member's backlog, more than the tick's budget takes, never holds up another member's live actions:
/// each is held within two ticks of coming in, with thousands of the backlog waiting all along.
#[test]
fn a_backlog_does_not_hold_up_another_member_s_actions() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, mut old, clock) = back_after_ten_minutes();
    node.set_ingest_budget_for_test(1_000_000);
    let mut live = EntryBuilder::new(&keys, 2);
    let (mut late, mut made) = (Vec::new(), 0u64);
    for t in 0..30i64 {
        let at = HostTime(600 * SEC + t * SEC / 60);
        for _ in 0..5 {
            let es: Vec<SignedEntry> = (made..made + 200)
                .map(|i| old.next(Class::Input, Frame(1 + i / 2), Bytes::from_static(b"x")))
                .collect();
            made += 200;
            let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(es)), at);
        }
        if t % 3 == 0 {
            let e = live.next(Class::Input, Frame(36_000 + t as u64), Bytes::from_static(b"live"));
            late.push((t, e.id()));
            let _ = node.receive(keys.key(2), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
        }
        let _ = node.tick(at, &clock);
        late.retain(|(_, id)| !node.holds(id));
        assert!(late.iter().all(|(came, _)| t < came + 2), "waiting since {late:?} at tick {t}");
    }
    let waiting = node.ingest_queued() + node.unchecked_state().0;
    assert!(waiting > 2_000, "only {waiting} of the backlog waits: the test doesn't bite");
}

/// (@world-chunks) Two members come back at once, and each tick's budget takes one entry of their backlogs, with a message
/// coming in between: they are checked in turn, not always the same one first.
#[test]
fn two_backlogs_are_checked_in_turn() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let _ = node.tick(HostTime(0), &clock);
    let mut back: Vec<EntryBuilder> = [1, 2].map(|i| EntryBuilder::new(&keys, i)).into();
    for (i, b) in back.iter_mut().enumerate() {
        let first = b.next(Class::Input, Frame(0), Bytes::from_static(b"x"));
        assert!(node.receive(keys.key(i + 1), Lane::Action, &encode(&Wire::Entries(vec![first])), HostTime(0)).is_ok());
    }
    let at = HostTime(600 * SEC);
    let _ = node.tick(at, &clock);
    for i in [1, 2] {
        let _ = node.receive(keys.key(i), Lane::Protocol, &encode(&Wire::FetchEntries(Vec::new())), at);
    }
    // Each sender's check budget is spent, so what they send waits in a queue each.
    for i in [1, 2] {
        while node.may_verify(keys.key(i), keys.key(i), true, at) {}
    }
    node.set_ingest_budget_for_test(1_000_000_000_000);
    let mut ids: Vec<Vec<EntryRef>> = Vec::new();
    for (i, b) in back.iter_mut().enumerate() {
        let es: Vec<SignedEntry> =
            (0..300u64).map(|k| b.next(Class::Input, Frame(1 + k / 2), Bytes::from_static(b"x"))).collect();
        ids.push(es.iter().map(SignedEntry::id).collect());
        // A message holds at most MAX_FETCH entries.
        for es in es.chunks(100) {
            let sent = encode(&Wire::Entries(es.to_vec()));
            assert!(node.receive(keys.key(i + 1), Lane::Action, &sent, at).is_ok());
        }
    }
    let held = |node: &Node| [0, 1].map(|i| ids[i].iter().filter(|id| node.holds(id)).count());
    // Nothing is left between ticks, and a tick takes the one entry it always does.
    node.set_ingest_budget_for_test(-2);
    let before = held(&node);
    assert_eq!((before, node.unchecked_state().0), ([0, 0], 600), "all of both waits");
    for t in 1..=40i64 {
        let at = HostTime(at.0 + t * SEC / 60);
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(Vec::new())), at);
        let _ = node.tick(at, &clock);
    }
    let after = held(&node);
    let took = [after[0] - before[0], after[1] - before[1]];
    assert!(took.iter().all(|n| *n >= 15), "not in turn: {took:?} in 40 ticks");
}

/// (@world-chunks) An absence buys its own length at the backlog's rate, once: after 2 s of silence a member that keeps
/// asking for what lies below the mark, or keeps sending entries stamped there, is back at the ordinary rate, not at 16
/// times one author's for the rest of the session.
#[test]
fn an_absence_buys_its_own_length_at_the_faster_rate_once() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let _ = node.tick(HostTime(0), &clock);
    let first = EntryBuilder::new(&keys, 1).next(Class::Input, Frame(0), Bytes::from_static(b"x"));
    let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![first])), HostTime(0));
    let back = HostTime(2 * SEC);
    let _ = node.tick(back, &clock);
    let _ = node.receive(keys.key(1), Lane::Protocol, &encode(&Wire::FetchEntries(Vec::new())), back);
    let peer = keys.key(1);
    let b = node.config().rate_budget(60);
    let (mut served, mut checked) = (0usize, 0usize);
    for i in 0..600i64 {
        let at = HostTime(back.0 + i * SEC / 10);
        served += node.may_serve(peer, usize::MAX, true, at);
        checked += (0..1_000).filter(|_| node.may_verify(peer, peer, true, at)).count();
    }
    // A minute at the ordinary rates, the 2 s bought, and each bucket's burst, twice (the two buckets).
    let ordinary_serves = 60.0 * 6.0 * b.per_s + 2.0 * 3.0 * b.per_s + 2.0 * 1_024.0;
    let burst = 2.0 * (b.per_s * 40.0 + b.burst as f64);
    let ordinary_checks = 60.0 * 2.0 * b.per_s + 2.0 * b.per_s + burst;
    eprintln!(
        "in a minute: served {served} (at most {ordinary_serves}), checked {checked} (at most {ordinary_checks})"
    );
    assert!((served as f64) <= ordinary_serves, "served {served}");
    assert!((checked as f64) <= ordinary_checks + 1.0, "checked {checked}");
}

/// (M3 A8, 1d) A member serves what an asker missed of an absence at 16 times one author's rate, and anything newer at
/// the ordinary rate: each has a budget of its own.
#[test]
fn what_an_absence_missed_is_served_faster_than_the_rest() {
    let (keys, mut node, _, _) = back_after_ten_minutes();
    let (asker, at) = (keys.key(1), HostTime(600 * SEC));
    let per_s = node.config().rate_budget(60).per_s;
    let served = |node: &mut Node, missed: bool| -> f64 {
        let _ = node.may_serve(asker, usize::MAX, missed, at); // the burst
        (1..=100).map(|i| node.may_serve(asker, usize::MAX, missed, HostTime(at.0 + i * SEC / 20))).sum::<usize>()
            as f64
            / 5.0
    };
    let (ordinary, missed) = (served(&mut node, false), served(&mut node, true));
    eprintln!("served a second: {ordinary} ordinarily, {missed} of what an absence missed; one author's rate {per_s}");
    assert!((ordinary / per_s - 6.0).abs() < 0.2, "2 x three members");
    assert!((missed / per_s - 16.0).abs() < 0.5);
}

#[test]
fn an_outage_allowance_is_the_silence_at_the_authors_rate_and_no_more() {
    // F3 K8 (@coordinator-opus): an outage's backlog is admitted outside the token budget, bounded by
    // the silence this member measured itself, at the author's rate, never by the author's claim. Member 1 is heard at
    // 0 s, then nothing until 2 s, when it sends 2,000 entries stamped before then at once: the burst passes on
    // tokens (refilled over the silence), 2 s x 255/s less that burst = 383 more on the allowance, the queue takes its cap, and the rest (packed into fewer
    // stamps than the rate allows) is refused as before. Then entries stamped after the mark get no allowance.
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node_with(8, sized);
    let clock = Clock(60);
    let budget = sized_budget(60);
    let (burst, cap) = (budget.burst as usize, budget.backlog);
    let allowance = (2.0 * budget.per_s - budget.burst as f64).ceil() as usize;
    let _ = node.tick(HostTime(0), &clock);
    let mut b = EntryBuilder::new(&keys, 1);
    let first = b.next(Class::Input, Frame(0), Bytes::from_static(b"x"));
    assert!(node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![first])), HostTime(0)).is_ok());
    let at = HostTime(2 * SEC);
    let _ = node.tick(at, &clock);
    for i in 0..2_000u64 {
        let e = b.next(Class::Input, Frame(i / 20), Bytes::from_static(b"x"));
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
    }
    assert_eq!(node.outage_admitted() as usize, allowance);
    assert_eq!(node.held_entries(), 1 + burst + allowance);
    // v0.1.3 P2-2: the rest waits up to the author's honest allowance and is shed past it, never refused.
    let _ = cap;
    assert_eq!(
        node.held_entries() + node.deferred_entries() + node.shed_entries() as usize,
        2_001,
        "every entry held, waiting or shed"
    );
    assert!(node.shed_entries() > 0, "a flood packed into few stamps waited whole");
    assert!(node.events().iter().all(|e| !matches!(e, AgreeEvent::Refused { .. })), "refused");
    // The allowance is spent; and stamps after the mark never had one.
    let later = HostTime(2 * SEC + 100 * MS);
    let _ = node.tick(later, &clock);
    let held = node.held_entries();
    let e = b.next(Class::Input, Frame(130), Bytes::from_static(b"x"));
    let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), later);
    assert_eq!(node.outage_admitted() as usize, allowance);
    assert!(node.held_entries() <= held + 1);
}

#[test]
fn a_short_gap_right_after_a_return_keeps_what_is_left_of_the_allowance() {
    // S1 finding 1 [V: @shader-lang's one-way-out run on a7b6ca6ba, C's dbg lines]: after 30 s of silence C's link
    // came back and set an allowance of 7,521; a second message came 310 ms later, past `outage_silence_s`, and that
    // new silence's allowance (0) replaced what was left, so the whole backlog went at the token rate (about 200
    // frames a second, 14 s on B in the timed run). Here: member 1 is heard at 0 s, then nothing until 2 s, when one
    // message comes; its backlog (stamped before 2 s) follows 310 ms later. It is admitted on the 2 s silence's
    // allowance in full.
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node_with(8, sized);
    let clock = Clock(60);
    let budget = sized_budget(60);
    let allowance = (2.0 * budget.per_s - budget.burst as f64).ceil() as usize;
    let _ = node.tick(HostTime(0), &clock);
    let mut b = EntryBuilder::new(&keys, 1);
    let first = b.next(Class::Input, Frame(0), Bytes::from_static(b"x"));
    assert!(node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![first])), HostTime(0)).is_ok());
    let back = HostTime(2 * SEC);
    let _ = node.tick(back, &clock);
    // A gap just past the silence threshold, then the backlog, packed at the author's rate into the outage's frames.
    let later = HostTime(2 * SEC + 310 * MS);
    let _ = node.tick(later, &clock);
    let backlog = allowance + budget.burst as usize;
    let mut stamped = Vec::new();
    for i in 0..backlog as u64 {
        stamped.push(b.next(Class::Input, Frame(1 + i * 119 / backlog as u64), Bytes::from_static(b"x")));
    }
    // The return: any message from member 1 on its own link sets the mark and the 2 s silence's allowance (a fetch
    // here; in the run, a frame signature, and its heads 310 ms later).
    let _ = node.receive(keys.key(1), Lane::Protocol, &encode(&Wire::FetchEntries(Vec::new())), back);
    for e in stamped {
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), later);
    }
    eprintln!(
        "allowance {allowance}, burst {}; admitted on the allowance {}, held {}, waiting {}",
        budget.burst,
        node.outage_admitted(),
        node.held_entries(),
        node.deferred_entries()
    );
    assert_eq!(node.deferred_entries(), 0, "the backlog waited for tokens: the 310 ms gap cancelled its allowance");
    assert_eq!(node.held_entries(), 1 + backlog);
}

#[test]
fn going_quiet_again_and_again_buys_no_more_than_the_rate() {
    // F3 K8's abuse bound (@coordinator-opus, for @design-reviewer): member 1 goes quiet for 0.5 s, then
    // floods 300 entries stamped before then, six times over. The tokens refill by the burst over each silence, and
    // the allowance is the silence at the rate less that burst, so in all it gets no more than the rate over the time
    // plus one burst (and a rounding entry per silence).
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(60);
    let mut b = EntryBuilder::new(&keys, 1);
    let mut stamp = 0u64;
    let cycles = 6i64;
    for c in 0..=cycles {
        let at = HostTime(c * 500 * MS);
        let _ = node.tick(at, &clock);
        let present = clock.frame_at(at).unwrap().0;
        for _ in 0..300 {
            let e = b.next(Class::Input, Frame(stamp.min(present.saturating_sub(1))), Bytes::from_static(b"x"));
            stamp += 1;
            let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
        }
    }
    let elapsed_s = cycles as f64 * 0.5;
    let bound = (budget.per_s * elapsed_s) as usize + budget.burst as usize + cycles as usize;
    eprintln!("held {} of member 1's, bound {bound}; {} on the allowance", node.held_entries(), node.outage_admitted());
    assert!(node.held_entries() < budget.backlog, "the pending cap is what held it");
    assert!(node.held_entries() <= bound, "held {} past the rate's {bound}", node.held_entries());
}

#[test]
fn an_author_sending_through_a_relay_while_silent_on_the_link_gets_no_allowance() {
    // @design-reviewer's Medium on K8: at n = 3, author A (member 1) is silent on its link to this
    // member R for 2 s but sends at 200/s through B (member 2), which relays; R charges them to A's tokens. Then A
    // floods R directly with entries stamped during the "silence". The silence is the shorter of the link's and A's
    // budget's, so A gets no allowance: in all, no more than the rate over the time plus one burst.
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node(8);
    let clock = Clock(60);
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(60);
    let _ = node.tick(HostTime(0), &clock);
    let mut a = EntryBuilder::new(&keys, 1);
    let direct = a.next(Class::Input, Frame(0), Bytes::from_static(b"x"));
    assert!(node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![direct])), HostTime(0)).is_ok());
    for i in 1..400i64 {
        let at = HostTime(i * 5 * MS);
        let _ = node.tick(at, &clock);
        let e = a.next(Class::Input, clock.frame_at(at).unwrap(), Bytes::from_static(b"x"));
        let _ = node.receive(keys.key(2), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
    }
    let at = HostTime(2 * SEC);
    let _ = node.tick(at, &clock);
    let present = clock.frame_at(at).unwrap();
    for _ in 0..1_000 {
        let e = a.next(Class::Input, Frame(present.0 - 1), Bytes::from_static(b"x"));
        let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
    }
    let bound = (budget.per_s * 2.0) as usize + budget.burst as usize + 2;
    eprintln!("held {} of A's, bound {bound}; {} on the allowance", node.held_entries(), node.outage_admitted());
    assert_eq!(node.outage_admitted(), 0, "a relayed author got an outage allowance");
    assert!(node.held_entries() <= bound, "held {} past the rate's {bound}", node.held_entries());
}

/// n = 2 at 60 Hz, two hands a frame each; member 0 paced as pe-app's S1 (`floored`). Everything both send is held
/// for `dark_ms` from 3 s and flushed at its end, as pe-net's reliable streams do when a dark path returns. Returns the
/// sim and how long after the flush member 1 still had member 0's entries waiting for their budget (ms, sampled every
/// 10 ms up to 3 s).
fn outage_flush_run(dark_ms: i64, seed: u64) -> (Sim, i64) {
    // Sized for the four-second pending cap: the outage allowance is at most the cap (1,020).
    let mut s = Sim::with(2, seed, sized);
    s.per_frame = vec![Some((2, 0)); 2];
    s.run(3_000);
    let end = 3_000 + dark_ms;
    s.stall_all = Some((3_000, end));
    s.run(end);
    let mut waited = 0;
    for t in (end + 10..=end + 3_000).step_by(10) {
        s.run(t);
        if s.nodes[1].deferred_entries() > 0 {
            waited = t - end;
        }
    }
    (s, waited)
}

#[test]
fn a_ten_second_outages_backlog_is_admitted_at_once_not_at_the_token_rate() {
    // F3 K8 (@coordinator-opus). At the token rate a 10 s outage's flush waited about 2-3 s in the queue
    // (127 burst, then 255/s), and each tick's batch rolled the receiver's replica back by the outage's length:
    // 6.2-6.6 s without a view at 500 balls (@engine-architect). Now the backlog takes the outage
    // allowance and is held as it arrives. Within the pending cap at S1's floor (about 700 entries against 1,020), so
    // the K2 path doesn't come into it. [V, release, seed 71] Without the allowance: entries waited 2,780 ms after the
    // flush. With it: 551 admitted on the allowance, 30 ms.
    let (s, waited) = outage_flush_run(10_000, 71);
    let admitted = s.nodes[1].outage_admitted();
    eprintln!("10 s outage: member 1 admitted {admitted} on the allowance; entries waited {waited} ms after the flush");
    assert!(admitted > 300, "the allowance didn't carry the backlog: {admitted}");
    assert!(waited <= 100, "member 0's backlog waited {waited} ms for its budget");
    for i in 0..2 {
        for e in &s.events[i] {
            assert!(!matches!(e, AgreeEvent::Refused { .. } | AgreeEvent::Fault(_)), "member {i}: {e:?}");
        }
    }
    s.assert_same_final_log();
}

#[test]
fn a_25_second_outage_at_the_hand_floor_voids_nothing_and_blames_no_one() {
    // @coordinator-opus's check: does K8 shrink K2's known limit (a long stall voids the overflow as
    // Late) for outages under the 30 s close? An outage alone at S1's floor stays under the cap plus the queue
    // (about 60 entries a second against 2,040 at 60 Hz, so about 33 s), so it voids nothing; what reached the limit
    // was the stall going on after the link returned while the receiver worked through a token-paced flush.
    // [V, release, seed 72] Without the allowance: 77 stall drops (the queue overflowed), entries still waiting 3 s
    // after the flush, none void. With it: 1,020 admitted on the allowance (its cap, the pending cap), no stall drops,
    // the rest waited 2,150 ms, none void. This sim has no replica, so it can't show the receiver falling behind
    // re-simulating a token-paced flush (@engine-architect's k8-inproc does).
    let (s, waited) = outage_flush_run(25_000, 72);
    let late = s.passed(1).iter().filter(|v| s.submitted[0].contains(&v.0)).count();
    eprintln!(
        "25 s outage: member 1 admitted {} on the allowance, {} shed; waited {waited} ms; {late} of member 0's entries void as late",
        s.nodes[1].outage_admitted(),
        s.nodes[1].shed_entries()
    );
    assert_eq!(s.nodes[1].shed_entries(), 0, "an honest outage's backlog was shed (P2-2)");
    for i in 0..2 {
        for e in &s.events[i] {
            assert!(!matches!(e, AgreeEvent::Refused { .. } | AgreeEvent::Fault(_)), "member {i}: {e:?}");
        }
    }
    assert_eq!(late, 0, "member 0's entries voided as late");
    s.assert_same_final_log();
}

/// R3' (@engine-architect, coordinator): at n = 2, one member that can't simulate in real
/// time (`behind`) votes each cut late, so finality stalls and the other's entries pile up at it past the pending cap.
/// It defers them and takes them in as finality frees slots, seconds after they arrived. Returns the sim, the largest
/// lateness member 1 reported on member 0's chain while it was behind, in frames, and the most entries it deferred.
fn deferral_run_with(behind_ms: i64, seed: u64, f: impl Fn(&mut NodeConfig)) -> (Sim, i64, usize) {
    let mut s = Sim::with(2, seed, f);
    s.per_frame = vec![Some((2, 0)); 2];
    // Every frame's hands, backlogged or not (v0.1.3 P2-2: no backlog gate).
    s.run(3_000);
    s.behind[1] = (behind_ms * s.clock.0 as i64 / 1_000) as u64;
    let (mut lead, mut deferred) = (0, 0);
    for t in (3_100..=3_000 + 2 * behind_ms).step_by(100) {
        s.run(t);
        deferred = deferred.max(s.nodes[1].deferred_entries());
        let r = Agreement::own_lateness(&s.nodes[0]);
        lead = lead.max(r.iter().map(|l| l.frames).max().unwrap_or(0));
    }
    s.behind[1] = 0;
    s.run(3_000 + 2 * behind_ms + 10_000);
    (s, lead, deferred)
}

#[test]
fn a_receivers_own_deferral_is_no_lateness_of_the_author() {
    // The sample is taken at the frame the entry arrived in (`Node::frame_of` of the time pe-net handed to receive),
    // not at the present when it is taken in from the author's queue: the outage-backlog bug again, reached through
    // the pending cap (A's stamp-ahead lead reached its 3 s clamp in R3').
    // [V, seed 81, 12 s behind] Member 1 deferred up to 336 of member 0's entries. Sampled at admission, it reported
    // them up to 164 frames (2.7 s) late; sampled at arrival, at most 1 frame, the network's 5-30 ms.
    // Since v0.1.3 P2-2 nothing defers at a pending cap: the run defers through the token budget instead, set below
    // member 0's two entries a frame (3 x 60 x 0.4 + 30 = 102/s against 120/s; the rate's floor lowered to match).
    let (s, lead, deferred) = deferral_run_with(12_000, 81, |c| {
        sized(c);
        c.budget_slack = 0.4;
        c.min_rate_per_s = 60;
    });
    let counts = s.nodes[1].lateness_counts();
    eprintln!(
        "member 1 deferred up to {deferred} of member 0's entries; largest lateness report {lead} frames; counts {:?}; final {:?} {:?}",
        counts.get(&s.keys.key(0)),
        s.final_frame(0),
        s.final_frame(1)
    );
    assert!(deferred > 0, "member 1 never deferred member 0's entries: the run doesn't bite");
    assert!(lead <= 3, "member 1 reported member 0's entries {lead} frames late: its own deferral counted");
    for i in 0..2 {
        for e in &s.events[i] {
            assert!(!matches!(e, AgreeEvent::Refused { .. } | AgreeEvent::Fault(_)), "member {i}: {e:?}");
        }
    }
    s.assert_same_final_log();
}

#[test]
fn at_the_default_pending_cap_a_member_12_s_behind_defers_none_of_the_others_entries() {
    // The friend test's stopgap (@coordinator-opus, agreed with @world-chunks): the run
    // above at the default pending cap, forty seconds of the author's rate (10,200 at 60 Hz). With F3 S2 member 1's
    // final cut trails it by its lag, so member 0's entries beyond that cut come to about the lag at member 0's rate
    // (12 s at 120 a second, about 1,440): past the four seconds' 1,020, at which member 1 deferred them (the run
    // above), and well inside 10,200, so member 1 holds every one as it arrives.
    let (s, _, deferred) = deferral_run_with(12_000, 81, |_| {});
    let late = s.passed(1).iter().filter(|v| s.submitted[0].contains(&v.0)).count();
    eprintln!(
        "default cap, member 1 12 s behind: deferred up to {deferred} of member 0's entries; {late} void as late"
    );
    assert_eq!(deferred, 0, "member 1 deferred member 0's entries under the default cap");
    assert_eq!(late, 0, "member 0's entries voided as late at member 1");
    for i in 0..2 {
        for e in &s.events[i] {
            assert!(!matches!(e, AgreeEvent::Refused { .. } | AgreeEvent::Fault(_)), "member {i}: {e:?}");
        }
    }
    s.assert_same_final_log();
}

#[test]
fn finality_recovers_when_a_slow_member_returns_and_both_sides_defer() {
    // R3' rerun on main 01c77bfa (@engine-architect, coordinator): with (c)'s cap hold,
    // finality never came back after B caught up. Both leaders capped their cuts at the first stamp waiting in their own
    // queue, below a block the core had already certified, so no proposal could extend it, and a capped leader spares
    // its view rather than failing it. Here both members defer each other's entries at the pending cap (member 1 sends
    // at full rate, member 0 at the 30 Hz floor) while member 1 is 20 s behind, then member 1 returns.
    // [V, release, seed 81] With the hold: final frame 162 for good. Without it: within 600 frames of the present
    // about 8 s after the return (cuts void the deferred entries as late: agreement.md's known limit).
    let mut s = Sim::with(2, 81, sized);
    s.per_frame = vec![Some((2, 0)); 2];
    s.run(3_000);
    s.behind[1] = 20 * s.clock.0 as u64;
    s.run(33_000);
    // Since v0.1.3 P2-2 there is no pending cap, so neither side defers the other's entries for their number any more;
    // the run still checks that finality comes back once member 1 does.
    s.behind[1] = 0;
    s.run(48_000);
    let p = s.clock.frame_at(HostTime(s.now)).unwrap().0;
    for i in 0..2 {
        assert!(s.final_frame(i).0 + 600 > p, "member {i}: final frame {:?} at present {p}", s.final_frame(i));
    }
    s.assert_same_final_log();
}

// @design-reviewer's review of the stall fix.

#[test]
fn pacing_never_holds_back_a_healthy_member_at_the_lag_cap() {
    // Medium 1: three entries a frame at 120 Hz (the most the budget allows) with the cut lag pinned at its cap, no
    // stall. Entries beyond the final cut run to about 400, over the burst of 244, so the old rule (unfinal_own >
    // burst) paces a healthy member; the unacknowledged backlog must not.
    for seed in [41, 42] {
        let mut s = Sim::with(4, seed, |c| {
            c.cut_lag_floor_s = c.cut_lag_cap_s;
        });
        s.clock = Clock(120);
        s.per_frame = vec![Some((2, 1)); 4];
        s.run(8_000);
        s.assert_same_final_log();
        eprintln!("seed {seed}: paced frames {:?}, old rule would pace {:?}", s.paced_frames, s.old_rule_frames);
        assert!(s.old_rule_frames.iter().all(|n| *n > 0), "the old rule never tripped: the test doesn't bite");
        assert_eq!(s.paced_frames, vec![0; 4], "a healthy member was paced");
    }
}

/// Seen in an ordinary session: a player back from two minutes asked for what it missed again before the answers were there,
/// each time from a little further on, so no two were alike. Every ask was answered, and the queue to it grew to 22 MB,
/// seven eighths of it repeats. While enough is on its way it gets no more: by range, by id or from disk. A live entry goes
/// out all the same, an ask left unanswered costs the asker nothing of its allowance, and once there is room the next one is
/// answered. Red with every ask answered.
#[test]
fn a_player_with_enough_answers_on_their_way_gets_no_more_until_there_is_room() {
    use crate::codec::{MAX_FETCH, Wire, decode, encode};
    let mut s = Sim::new(4, 51);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 4];
    s.run(4_000);
    let (key, _) = s.nodes[0].own_head().expect("entries");
    let (k3, clock) = (s.keys.key(3), s.clock);
    let at = |f: u64| s.nodes[1].entries_at(Frame(f)).unwrap_or(&[]);
    let id = (0..400).flat_map(at).find(|e| e.entry.author == key.author).expect("held").id();
    let range = |from_seq| {
        encode(&Wire::FetchRange { author: key.author, chain: key.chain, from_seq, count: MAX_FETCH as u32 })
    };
    let node = &mut s.nodes[1];
    let mut now = s.now;
    // One round of ten asks, no two alike, with `owed` on its way as the driver says: how many messages answer them.
    let mut round = |node: &mut Node, owed: Option<u64>| {
        now += 5 * SEC;
        let at = HostTime(now);
        let _ = node.tick(at, &clock);
        // Through the seam, as pe-app tells it: the provided default takes nothing in.
        let seam: &mut dyn Agreement = node;
        seam.answers_owed(owed.map(|b| (k3, b)).into_iter().collect());
        for n in 0..9 {
            node.receive(k3, Lane::Protocol, &range(1 + n), at).expect("taken");
        }
        node.receive(k3, Lane::Protocol, &encode(&Wire::FetchEntries(vec![id])), at).expect("taken");
        let answers = |o: &pe_seams::agree::Outgoing| {
            let of = |es: &[SignedEntry]| es.iter().any(|e| e.entry.author == key.author);
            o.to == k3 && matches!(decode(&o.bytes), Ok(Wire::Entries(es)) if of(&es))
        };
        (node.tick(at, &clock).iter().filter(|o| answers(o)).count(), at)
    };
    let held = |node: &Node| Agreement::stats(node).answers_held;
    let most = crate::node::ANSWERS_OWED_MOST;
    let (none, at) = round(node, Some(most + 1));
    assert_eq!((none, held(node)), (0, 10));
    let burst = node.config().rate_budget(120).burst as usize;
    assert_eq!(node.may_serve(k3, usize::MAX, false, at), burst, "its allowance is whole");
    // Right at the limit there's room for one more, and that one counts at once.
    assert_eq!((round(node, Some(most)).0, held(node)), (1, 19));
    // The figures are replaced as a whole: a player no longer named, on a new link say, has nothing on its way.
    assert!(round(node, None).0 > 1, "answered again");
    // A live entry isn't an answer.
    let _ = round(node, Some(u64::MAX / 2));
    let at = HostTime(s.now + 25 * SEC);
    let _ = s.nodes[1].tick(at, &clock);
    let own = s.builders[1].next_unsigned(Class::Input, clock.frame_at(at).expect("now"), Bytes::from_static(b"live"));
    s.nodes[1].submit(own).expect("submitted");
    let me = s.keys.key(1);
    let live = s.nodes[1].tick(at, &clock).into_iter().any(|o| {
        o.to == k3 && matches!(decode(&o.bytes), Ok(Wire::Entries(es)) if es.iter().any(|e| e.entry.author == me))
    });
    assert!(live, "the live entry goes out");
}

#[test]
fn a_member_repeating_range_refetches_gets_bounded_entries_back() {
    // Medium 2 and its later Low 1: a member asking for 256 entries every millisecond, cycling over three authors'
    // chains, gets back at most one author's burst plus 2 x the sum of the present members' rate budgets (row 5's
    // ruling, coordinator: before it, one author's rate, which a re-fetch of history couldn't catch up
    // with), whatever it asks.
    let mut s = Sim::new(4, 51);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 4];
    s.run(4_000);
    let asks: Vec<Vec<u8>> = (0..3)
        .map(|i| {
            let (key, _) = s.nodes[i].own_head().unwrap();
            crate::codec::encode(&crate::codec::Wire::FetchRange {
                author: key.author,
                chain: key.chain,
                from_seq: 1,
                count: crate::codec::MAX_FETCH as u32,
            })
        })
        .collect();
    let k3 = s.keys.key(3);
    let clock = s.clock;
    let mut served = 0usize;
    let secs = 2;
    for ms in 0..secs * 1_000 {
        let at = HostTime(s.now + ms * MS);
        s.nodes[1].receive(k3, Lane::Protocol, &asks[ms as usize % 3], at).unwrap();
        for o in s.nodes[1].tick(at, &clock) {
            if o.to == k3
                && let Ok(crate::codec::Wire::Entries(es)) = crate::codec::decode(&o.bytes)
            {
                served += es.len();
            }
        }
    }
    let b = s.nodes[1].config().rate_budget(120);
    let bound = b.burst as usize + (2.0 * b.per_s * 4.0 * secs as f64).ceil() as usize;
    eprintln!("served {served} entries in {secs} s against a bound of {bound} (asked for {})", 256 * secs * 1_000);
    assert!(served > 0, "nothing served");
    assert!(served <= bound, "served {served} entries, over {bound}");
}

#[test]
fn backlogged_answers_through_the_agreement_trait() {
    // pe-app reads `Agreement::backlogged()` through the seam. The provided default is `false`, so a missing or
    // misspelled override in `impl Agreement for Node` would compile silently and only show as "never paces" on two
    // machines (@design-reviewer). Member 0's uplink stalls from 1 s; 1.5 s in, its backlog is past
    // the burst.
    let mut s = Sim::new(4, 31);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 4];
    s.stall = Some((0, 1_000, 3_000));
    s.run(2_500);
    assert!(s.nodes[0].backlogged(), "member 0 not backlogged 1.5 s into its stall: the test doesn't bite");
    let a: &dyn Agreement = &s.nodes[0];
    assert!(a.backlogged(), "Agreement::backlogged doesn't reach Node::backlogged");
}

// The cut grid (@engine-architect): every cut's frame is a multiple of the world's cut interval in
// frames, so the replica's live root serves every vote.

// Entries made during an outage (@item:primordial-engine/pe-agree-entries-made-during-an-outage-must-not-b; coordinator): "delayed, never lost" holds for edits whatever the cause.

/// Two members at 120 Hz, two hands a frame and an edit every 10 frames each, lose every message for `dark_ms` from
/// 3 s. Returns the sim and the frames the blackout started and ended at.
fn outage_run(dark_ms: i64, run_ms: i64, seed: u64) -> (Sim, Frame, Frame) {
    outage_run_with(2, dark_ms, run_ms, seed, |_| {})
}

fn outage_run_with(n: u32, dark_ms: i64, run_ms: i64, seed: u64, f: impl Fn(&mut NodeConfig)) -> (Sim, Frame, Frame) {
    let mut s = Sim::with(n, seed, f);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); n as usize];
    s.edit_every = vec![10; n as usize];
    s.run(3_000);
    let from = s.clock.frame_at(HostTime(s.now)).unwrap();
    s.blackout_until = s.now + dark_ms * MS;
    s.run(3_000 + dark_ms);
    let until = s.clock.frame_at(HostTime(s.now)).unwrap();
    s.run(run_ms);
    (s, from, until)
}

/// Entries stamped in [from, until) that member `i` made final below an earlier final frame ([`Sim::passed`]), as
/// (hands, edits). Before S3 v1.20 these were the Late voids; the outage rules exist to keep them at none.
fn outage_voids(s: &Sim, i: usize, from: Frame, until: Frame) -> (usize, usize) {
    let edits: Vec<EntryRef> = s.edits.iter().flatten().map(|e| e.0).collect();
    let stamped: Vec<EntryRef> = (0..s.nodes.len())
        .flat_map(|a| s.submitted[a].iter().zip(&s.submitted_at[a]))
        .filter(|(_, f)| **f >= from && **f < until)
        .map(|(e, _)| *e)
        .collect();
    let late: Vec<EntryRef> = s.passed(i).into_iter().filter(|v| stamped.contains(&v.0)).map(|v| v.0).collect();
    let e = late.iter().filter(|v| edits.contains(v)).count();
    (late.len() - e, e)
}

#[test]
fn no_entry_made_during_a_ten_second_outage_is_voided_as_late() {
    // The repro, @shader-lang's blackout test in pe-agree's sim (0-151 Late voids per run at n = 2).
    for seed in [61, 62, 63, 64] {
        let (s, from, until) = outage_run(10_000, 30_000, seed);
        s.assert_same_final_log();
        let firsts: Vec<Option<CutRef>> = (0..2)
            .map(|i| {
                s.events[i].iter().find_map(|e| match e {
                    AgreeEvent::CutFinal { cut, .. } if cut.frame > until => Some(*cut),
                    _ => None,
                })
            })
            .collect();
        let v: Vec<(usize, usize)> = (0..2).map(|i| outage_voids(&s, i, from, until)).collect();
        let edits_final = (0..2)
            .map(|a| {
                s.edits[a]
                    .iter()
                    .filter(|(e, f)| s.nodes[0].entries_at(*f).is_some_and(|v| v.iter().any(|x| x.id() == *e)))
                    .count()
            })
            .collect::<Vec<_>>();
        eprintln!(
            "seed {seed}: dark {from:?}..{until:?}; first final after {firsts:?}; Late voids (hands, edits) {v:?}; edits final {edits_final:?} of {:?}; final frames {:?}",
            s.edits.iter().map(|e| e.len()).collect::<Vec<_>>(),
            (0..2).map(|i| s.final_frame(i)).collect::<Vec<_>>()
        );
        assert_eq!(v, vec![(0, 0); 2], "seed {seed}: entries made during the outage were voided as late");
        // An outage's backlog, flushed at once, is never an implausible chain (@fable-reviewer's trap 3).
        for i in 0..2 {
            assert_eq!(
                Agreement::stats(&s.nodes[i]).implausible,
                0,
                "seed {seed}: member {i} found an outage implausible"
            );
        }
    }
}

/// Four members at 120 Hz, two hands a frame and an edit every 10 frames each; what member 3 sends member 0 is lost
/// for 10 s from 3 s, so member 0 learns of member 3's entries only from the others' heads. Returns the sim and
/// member 3's entries passed (void as Late before S3 v1.20) at member 0, (hands, edits), among those stamped while the
/// link was down.
fn one_link_run(seed: u64, f: impl Fn(&mut NodeConfig)) -> (Sim, (usize, usize)) {
    let mut s = Sim::with(4, seed, f);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 4];
    s.edit_every = vec![10; 4];
    s.link_down = Some((3, 0, 3_000, 13_000));
    s.run(3_000);
    let from = s.clock.frame_at(HostTime(s.now)).unwrap();
    s.run(13_000);
    let until = s.clock.frame_at(HostTime(s.now)).unwrap();
    s.run(20_000);
    s.assert_same_final_log();
    let edits: Vec<EntryRef> = s.edits[3].iter().map(|e| e.0).collect();
    let stamped: Vec<EntryRef> = s.submitted[3]
        .iter()
        .zip(&s.submitted_at[3])
        .filter(|(_, f)| **f >= from && **f < until)
        .map(|(e, _)| *e)
        .collect();
    let late: Vec<EntryRef> = s.passed(0).into_iter().filter(|v| stamped.contains(&v.0)).map(|v| v.0).collect();
    let e = late.iter().filter(|v| edits.contains(v)).count();
    (s, (late.len() - e, e))
}

#[test]
fn a_leader_missing_one_members_entries_caps_its_cut_below_them() {
    for seed in [71, 72, 73] {
        let (s, v) = one_link_run(seed, |_| {});
        eprintln!(
            "seed {seed}: member 3's Late voids (hands, edits) {v:?}; final frames {:?}",
            (0..4).map(|i| s.final_frame(i)).collect::<Vec<_>>()
        );
        assert_eq!(v, (0, 0), "seed {seed}: member 3's entries voided as late");
    }
}

#[test]
fn no_entry_made_during_a_ten_second_outage_of_four_members_is_voided_as_late() {
    for seed in [81, 82, 83] {
        let (s, from, until) = outage_run_with(4, 10_000, 30_000, seed, |_| {});
        s.assert_same_final_log();
        let v: Vec<(usize, usize)> = (0..4).map(|i| outage_voids(&s, i, from, until)).collect();
        eprintln!(
            "n = 4 seed {seed}: Late voids (hands, edits) {v:?}; final frames {:?}",
            (0..4).map(|i| s.final_frame(i)).collect::<Vec<_>>()
        );
        assert_eq!(v, vec![(0, 0); 4], "seed {seed}: entries made during the outage were voided as late");
    }
}

/// n = 2 at 120 Hz with two hands a frame each; what member 1 sends member 0 takes `extra` ms more, plus up to
/// `jitter`. Returns the sim and the longest time member 0's final frame stood still after the first 3 s, in ms.
fn slow_link_run(extra: i64, jitter: i64, seed: u64) -> (Sim, i64) {
    slow_link_run_with(extra, jitter, seed, |_| {})
}

fn slow_link_run_with(extra: i64, jitter: i64, seed: u64, f: impl Fn(&mut NodeConfig)) -> (Sim, i64) {
    slow_link_run_observed(extra, jitter, seed, f, |_, _| {})
}

/// [`slow_link_run_with`], with `seen` called after every 100 ms step (the sim and the time in ms).
fn slow_link_run_observed(
    extra: i64,
    jitter: i64,
    seed: u64,
    f: impl Fn(&mut NodeConfig),
    mut seen: impl FnMut(&Sim, i64),
) -> (Sim, i64) {
    let mut s = Sim::with(2, seed, f);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 2];
    // B also makes an edit every 10 frames (@design-reviewer's L2): does an edit survive the slow link?
    s.edit_every = vec![0, 10];
    s.slow_link = Some((1, 0, extra, jitter));
    let (mut last, mut since, mut worst) = (Frame(0), 3_000, 0);
    for t in (100..=33_000).step_by(100) {
        s.run(t);
        seen(&s, t);
        let f = s.final_frame(0);
        if f > last {
            last = f;
            since = t;
        } else if t > 3_000 {
            worst = worst.max(t - since);
        }
    }
    s.assert_same_final_log();
    (s, worst)
}

/// n = 2 with one slow direction (B -> A, or A -> B when `rev`) and no lead, for 30 s: the mean of (present -
/// final frame) after 5 s, the longest stand-still of the final frame after 5 s (ms), and the first final (ms).
fn one_way_run(rate: u32, seed: u64, delay: i64, rev: bool) -> (f64, i64, i64) {
    let mut s = Sim::new(2, seed);
    s.clock = Clock(rate);
    s.per_frame = vec![Some((2, 0)); 2];
    s.slow_link = Some(if rev { (0, 1, delay, 0) } else { (1, 0, delay, 0) });
    let (mut last, mut since, mut worst, mut lag_sum, mut n, mut first) = (Frame(0), 5_000, 0, 0.0, 0, None);
    for t in (100..=30_000).step_by(100) {
        s.run(t);
        let f = s.final_frame(0);
        if f.0 > 0 && first.is_none() {
            first = Some(t);
        }
        if t > 5_000 {
            lag_sum += t as f64 / 1000.0 - f.0 as f64 / rate as f64;
            n += 1;
            if f > last {
                since = t;
            } else {
                worst = worst.max(t - since);
            }
        }
        last = f;
    }
    s.assert_same_final_log();
    (lag_sum / n as f64, worst, first.unwrap_or(i64::MAX))
}

#[test]
fn an_asymmetric_link_never_alternates_certified_and_timed_out_views_for_good() {
    // The finality-stall item (@coordinator-opus): n = 2, B -> A +1.2 s,
    // A -> B fast, no lead. B gets A's proposals and votes at once, so it forms each certificate first and enters the
    // next view at once; A, who needs B's vote over the slow link, proposes 1.2 s later. With the backoff reset by
    // every certificate and the timeout based only on succeeded views, B's ~1.1 s timeout expired first in every
    // other view: views alternated certified and timed out, and at 60 Hz 4 of these 12 seeds stood still 23.9 s.
    // With the backoff halved at commits and the proposal wait in the timeout, every stand-still stays within 8.5 s
    // and the mean lag within 6.5 s (ruling; measured 8.4 s and 6.14 s at worst). (The first sample of the proposal wait is unclamped, by ruling: a
    // slow first view is real information, so one seed's first final moves from 6.3 s to 8.8 s.)
    let mut out = Vec::new();
    for (rate, seeds) in [(60u32, 301..=312u64), (120, 301..=306)] {
        for seed in seeds {
            let (lag, worst, first) = one_way_run(rate, seed, 1_200, false);
            eprintln!(
                "{rate} Hz seed {seed}: mean lag {lag:.2} s; stood still at most {worst} ms; first final {first} ms"
            );
            out.push((rate, seed, lag, worst));
        }
    }
    for (rate, seed, lag, worst) in out {
        assert!(worst <= 8_500, "{rate} Hz seed {seed}: the final frame stood still {worst} ms");
        assert!(lag <= 6.5, "{rate} Hz seed {seed}: mean lag {lag:.2} s");
    }
}

fn one_way_sweep(rev: bool) {
    // One-way delays from 0.3 to 3 s, at 60 and 120 Hz (rulings): no stand-still past
    // 5 x delay + 8 s (measured at worst: 0.7 s at 0.6 s, 18.0 s at 2 s, 22.1 s at 3 s).
    // Past the lag cap without a lead, the slow member abstains twice per final and each abstention costs a slow round
    // trip (agreement.md 3, the known limit past stamp-ahead's clamp), so the bound grows with the delay.
    let mut out = Vec::new();
    for delay in [300i64, 600, 2_000, 3_000] {
        for rate in [60u32, 120] {
            for seed in [301u64, 302] {
                let (lag, worst, _) = one_way_run(rate, seed, delay, rev);
                eprintln!(
                    "rev {rev} {delay} ms {rate} Hz seed {seed}: mean lag {lag:.2} s; stood still at most {worst} ms"
                );
                out.push((delay, rate, seed, worst));
            }
        }
    }
    for (delay, rate, seed, worst) in out {
        assert!(worst <= 5 * delay + 8_000, "rev {rev} {delay} ms {rate} Hz seed {seed}: stood still {worst} ms");
    }
}

#[test]
fn one_way_delays_up_to_3_s_from_b_never_stall_finality() {
    one_way_sweep(false);
}

#[test]
fn one_way_delays_up_to_3_s_from_a_never_stall_finality() {
    one_way_sweep(true);
}

#[test]
fn an_outages_backlog_is_never_sampled_as_lateness() {
    // @design-reviewer (@item:primordial-engine/pe-agree-an-outage-s-backlog-must-not-be-sampled): after
    // a total blackout each member re-pushes its backlog, which can arrive before any vote or timeout claims it. It
    // was sampled with its whole outage age: the first lateness report read 22 s, and pe-app's stamp lead jumped to its
    // 3 s clamp. After the return, the reports and the cut lag must stay near the link's real delay (5-30 ms here).
    for (rate, seed) in [(120u32, 501u64), (120, 502), (60, 503)] {
        let mut s = Sim::new(2, seed);
        s.clock = Clock(rate);
        s.per_frame = vec![Some((2, 0)); 2];
        s.run(6_000);
        // The path goes dark for 10 s, and the transport delivers what was sent meanwhile when it returns.
        s.stall_all = Some((6_000, 16_000));
        s.run(16_000);
        let (mut report, mut lag) = (i64::MIN, 0u64);
        for t in (16_100..=30_000).step_by(100) {
            s.run(t);
            for i in 0..2 {
                for r in Agreement::own_lateness(&s.nodes[i]) {
                    report = report.max(r.frames);
                }
                lag = lag.max(s.nodes[i].cut_lag_frames());
            }
        }
        let counts = s.nodes[0].lateness_counts().get(&s.keys.key(1)).copied().unwrap_or_default();
        let ms = |f: i64| f * 1000 / rate as i64;
        eprintln!(
            "{rate} Hz seed {seed}: after the return, highest report {} ms, highest cut lag {} ms; B's arrivals at A {counts:?}",
            ms(report),
            ms(lag as i64)
        );
        assert!(ms(report) <= 100, "{rate} Hz seed {seed}: a report read {} ms after the blackout", ms(report));
        assert!(ms(lag as i64) <= 150, "{rate} Hz seed {seed}: the cut lag reached {} ms", ms(lag as i64));
        s.assert_same_final_log();
    }
}

/// Repeated short stalls (coordinator: the outage mark's threshold, 1 s against 0.3 s). Measurement
/// only: n = 2, 60 Hz, 30 s, hands on both and an edit from B every 10 frames; stalls of `len` ms every `period` ms
/// from 3 s to 27 s, held and flushed. Returns (late voids, edits voided, longest stand-still of member 0's final
/// frame after 3 s in ms, mean of present minus final at member 0 from 3 s in ms, highest report in ms, highest cut
/// lag in ms).
///
/// Measured [V, release, main 4dcc0574 + this setting] (seeds 601-604; mark 1 s -> 0.3 s):
/// - 0.5 s every 3 s, both uplinks: late voids 0 -> 0; stand-still 600 -> 600 ms; mean final lag 583 -> 366 ms;
///   report 466-483 -> 16 ms; cut lag 466-483 -> 66 ms.
/// - 0.8 s every 2 s, both: 0 -> 0; 900 -> 900 ms; 1,100-1,116 -> 516-533 ms; 766-783 -> 16 ms; 783 -> 66 ms.
/// - 0.5 s every 3 s, B only: 0 -> 0; 500-600 -> 500-600 ms; 416-433 -> 350-366 ms; 466-483 -> 16 ms.
/// - 0.8 s every 2 s, B only: 0 -> 0; 900 -> 800-900 ms; 716-733 -> 500 ms; 766-783 -> 16 ms.
/// - 0.3 s every 1.5 s, both (at the threshold, so no mark either way): 0 -> 0; reports 266-283 ms both.
fn repeated_stall_run(silence_s: Option<f64>, period: i64, len: i64, who: Option<usize>, seed: u64) -> [i64; 6] {
    let mut s = Sim::with(2, seed, |c| {
        if let Some(x) = silence_s {
            c.outage_silence_s = x;
        }
    });
    s.clock = Clock(60);
    s.per_frame = vec![Some((2, 0)); 2];
    s.edit_every = vec![0, 10];
    s.stall_every = Some((period, len, 3_000, 27_000, who));
    let ms = |f: i64| f * 1000 / 60;
    let (mut last, mut since, mut worst) = (Frame(0), 3_000, 0);
    let (mut lag_sum, mut lag_n, mut report, mut cut_lag) = (0i64, 0i64, i64::MIN, 0u64);
    for t in (100..=30_000).step_by(100) {
        s.run(t);
        let f = s.final_frame(0);
        if f > last {
            last = f;
            since = t;
        } else if t > 3_000 {
            worst = worst.max(t - since);
        }
        if t > 3_000 {
            let present = s.clock.frame_at(HostTime(t * MS)).unwrap();
            lag_sum += present.0 as i64 - f.0 as i64;
            lag_n += 1;
            for i in 0..2 {
                for r in Agreement::own_lateness(&s.nodes[i]) {
                    report = report.max(r.frames);
                }
                cut_lag = cut_lag.max(s.nodes[i].cut_lag_frames());
            }
        }
    }
    s.assert_same_final_log();
    let late = s.passed(0).len() as i64;
    let edits: Vec<EntryRef> = s.edits[1].iter().map(|e| e.0).collect();
    let edit_voids = s.voids(0).iter().filter(|v| edits.contains(&v.0)).count() as i64;
    [late, edit_voids, worst, ms(lag_sum / lag_n.max(1)), ms(report), ms(cut_lag as i64)]
}

#[test]
fn a_half_second_dropout_is_not_sampled_as_lateness() {
    // The outage mark at 0.3 s (coordinator): a 0.5 s dropout of both uplinks, every 3 s, is an outage.
    // Its flushed backlog must not reach the reports or the cut lag (at 1 s, they read 466-483 ms), and at n = 2 the
    // stalls' entries wait rather than void.
    for seed in [601, 602] {
        let [late, edits, _, _, report, lag] = repeated_stall_run(None, 3_000, 500, None, seed);
        assert_eq!((late, edits), (0, 0), "seed {seed}: late voids");
        assert!(report <= 100, "seed {seed}: a report read {report} ms after a 0.5 s dropout");
        assert!(lag <= 150, "seed {seed}: the cut lag reached {lag} ms after a 0.5 s dropout");
    }
}

#[test]
#[ignore = "measurement (the outage mark's threshold): cargo test -p pe-agree --release --lib -- --ignored repeated_stalls --nocapture"]
fn repeated_stalls_at_two_outage_thresholds() {
    for (period, len, who) in
        [(3_000, 500, None), (2_000, 800, None), (3_000, 500, Some(1)), (2_000, 800, Some(1)), (1_500, 300, None)]
    {
        for silence in [1.0, 0.3] {
            let mut rows = Vec::new();
            for seed in [601, 602, 603, 604] {
                rows.push(repeated_stall_run(Some(silence), period, len, who, seed));
            }
            let col = |k: usize| rows.iter().map(|r| r[k].to_string()).collect::<Vec<_>>().join("/");
            eprintln!(
                "stall {len} ms every {period} ms ({}), mark {silence} s: late voids {}, edits voided {}, stand-still max {} ms, mean final lag {} ms, report max {} ms, cut lag max {} ms",
                who.map_or("both".to_string(), |k| format!("member {k} only")),
                col(0),
                col(1),
                col(2),
                col(3),
                col(4),
                col(5)
            );
        }
    }
}

#[test]
fn a_slow_link_above_the_lag_cap_still_finalizes() {
    // @fable-reviewer's concern (coordinator): at n = 2, a sustained one-way delay from B to A above
    // the lag means every cut A leads omits a fresh B entry, so B abstains in every view A leads, each time for a
    // new entry. The final frame must keep advancing, fixed delay and jittering.
    // The first two are above the lag cap (1 s); the third, below it, must void no edit.
    for (extra, jitter) in [(1_200, 0), (900, 600), (500, 400)] {
        for seed in [101, 102] {
            let (s, worst) = slow_link_run(extra, jitter, seed);
            let voids = s.voids(0).len();
            let edits: Vec<EntryRef> = s.edits[1].iter().map(|e| e.0).collect();
            let edit_voids = s.voids(0).iter().filter(|v| edits.contains(&v.0)).count();
            let final_s = s.final_frame(0).0 as f64 / 120.0;
            eprintln!(
                "B -> A +{extra} ms (+0-{jitter} ms) seed {seed}: final stood still at most {worst} ms; final at {final_s:.1} s of 33; voids {voids}, of them edits {edit_voids} of {}",
                edits.len()
            );
            assert!(final_s >= 25.0, "finality stalled: final at {final_s:.1} s");
            if extra + jitter < 1_000 {
                assert_eq!(edit_voids, 0, "an edit voided on a link below the lag cap");
            }
            assert!(worst <= 8_000, "the final frame stood still {worst} ms");
        }
    }
}

#[test]
fn below_four_members_the_cut_floor_never_moves_a_cut() {
    // v0.1.3's cut floor reaches only as far as the quorum lag ([`Node::quorum_lag_frames`]); at n = 2 that is the other
    // member's lag, the same as the lag itself, so no cut is floored. Before that bound, two members on lossy links took
    // the floor, 282 times over pe-app's two lossy rows, and finalized later: p95 trail 3.0 -> 3.5 s at 10 % loss,
    // 9.5 -> 14.2 s over 120 s [V].
    let (slow, _) = slow_link_run(1_200, 0, 103);
    let mut lossy = Sim::new(2, 105);
    lossy.per_frame = vec![Some((2, 0)); 2];
    lossy.loss = Some((1, 100));
    lossy.run(30_000);
    // n = 3 (t = 0): the floor is off. With one lossy member it moved cuts 6-64 times a member in a minute, for mixed
    // results (longest stand-still 0.5/1.1/1.3 s against 1.2/2.1/0.8 s off) [V], and defends nothing there.
    let mut three = Sim::new(3, 1);
    three.per_frame = vec![Some((2, 0)); 3];
    three.loss = Some((2, 100));
    three.run(30_000);
    for (what, s) in [("slow link", &slow), ("lossy member", &lossy), ("n = 3, lossy member", &three)] {
        let floored: Vec<u64> = s.nodes.iter().map(|n| n.floored()).collect();
        assert!(floored.iter().all(|&f| f == 0), "{what}: floored proposals {floored:?}");
    }
}

#[test]
fn votes_tell_a_slow_member_how_late_its_entries_arrive() {
    // Stamp-ahead (agreement.md 3; @item:primordial-engine/pe-app-stamps-a-slow-member-s-entries-ahead-by-i): A's votes
    // and timeouts carry how late B's entries reach A, so B's driver can stamp its own entries ahead. B -> A is slow
    // (+1.2 s fixed, +0.9-1.5 s jittered); A -> B is fast. B reads A's report with `own_lateness`, near the one-way
    // delay and over a recent seq of its chain; A reads B's, near zero.
    for (extra, jitter) in [(1_200, 0), (900, 600)] {
        for seed in [103, 104] {
            // How far B's latest report from A trails B's chain, once a second from 5 s: the largest.
            let mut trail = 0u64;
            let (s, _) = slow_link_run_observed(
                extra,
                jitter,
                seed,
                |_| {},
                |s, t| {
                    if t >= 5_000 && t % 1_000 == 0 {
                        let made = s.submitted[1].len() as u64;
                        if let Some(r) = Agreement::own_lateness(&s.nodes[1]).first() {
                            trail = trail.max(made.saturating_sub(r.seq));
                        }
                    }
                },
            );
            let (a, b) = (s.keys.key(0), s.keys.key(1));
            let on_b = Agreement::own_lateness(&s.nodes[1]);
            assert_eq!(on_b.len(), 1, "seed {seed}: B has no single report: {on_b:?}");
            assert_eq!(on_b[0].reporter, a);
            let ms = on_b[0].frames * 1000 / 120;
            let made = s.submitted[1].len() as u64;
            let counts = s.nodes[0].lateness_counts().get(&b).copied().unwrap_or_default();
            let on_a = Agreement::own_lateness(&s.nodes[0]);
            eprintln!(
                "B -> A +{extra} ms (+0-{jitter} ms) seed {seed}: A reports B's p95 {ms} ms over seq {} of {made}; B reports A's {:?} frames; B's arrivals at A {counts:?}",
                on_b[0].seq,
                on_a.iter().map(|r| r.frames).collect::<Vec<_>>()
            );
            assert!(
                ms >= extra && ms <= extra + jitter + 300,
                "seed {seed}: A reports {ms} ms for a {extra}+{jitter} ms link"
            );
            // The window is recent, at every sample, not only the last. The report's seq is its p95 entry's, within A's
            // last CHAIN_LATENESS_SAMPLES of B's chain. Behind B's newest entry by at most that window, plus what B makes
            // while its entries cross the link (extra + jitter) and while A goes without a vote or timeout to carry a new
            // report (under 2 s on this link [I]): about 930-1,010 entries at B's ~252 a second. Measured once a second
            // (seed 103, +1.2 s), the trail is a sawtooth of 324-731 entries [V]: the old bound, 600 at the end sample
            // only (593), passed by luck of where the run ended (pre-existing).
            let rate = made * 1_000 / 33_000;
            let bound = crate::node::CHAIN_LATENESS_SAMPLES as u64 + rate * (extra + jitter + 2_000) as u64 / 1_000;
            assert!(trail <= bound, "seed {seed}: the report trailed B's chain by {trail} entries (bound {bound})");
            assert_eq!(on_a.len(), 1, "seed {seed}: A has no single report: {on_a:?}");
            assert_eq!(on_a[0].reporter, b);
            assert!(
                on_a[0].frames * 1000 / 120 <= 300,
                "seed {seed}: B reports A's entries {} frames late",
                on_a[0].frames
            );
            assert!(
                counts.sampled > counts.backlog + counts.fetched,
                "seed {seed}: most of B's arrivals unsampled: {counts:?}"
            );
        }
    }
}

#[test]
fn a_rising_lead_never_reads_as_a_longer_delay() {
    // @design-reviewer's M1 on 0238ca46: B raises its stamp lead once, by 0.5 s, on a slow B -> A link. A report
    // corrected by the lead its seq's entry was stamped with (pe-app's `reported + lead(seq)`) must never exceed the
    // link's top delay: with the window's newest seq it read as the delay plus the step until the old samples aged out,
    // and the lead would ratchet up.
    const STEP: u64 = 60;
    for (extra, jitter) in [(1_200, 0), (900, 600)] {
        for seed in [105, 106] {
            let mut s = Sim::new(2, seed);
            s.clock = Clock(120);
            s.per_frame = vec![Some((2, 0)); 2];
            s.edit_every = vec![0, 10];
            s.slow_link = Some((1, 0, extra, jitter));
            s.run(10_000);
            // Every entry of B's chain after this seq is stamped STEP frames ahead.
            let step_seq = s.submitted[1].len() as u64;
            s.stamp_lead[1] = STEP;
            let (mut worst, mut newer) = (i64::MIN, 0usize);
            for t in (10_100..=20_000).step_by(100) {
                s.run(t);
                let r = Agreement::own_lateness(&s.nodes[1]);
                assert_eq!(r.len(), 1, "seed {seed}: B has no single report at {t} ms: {r:?}");
                let lead = if r[0].seq > step_seq { STEP as i64 } else { 0 };
                newer += (lead > 0) as usize;
                worst = worst.max(r[0].frames + lead);
            }
            let worst_ms = worst * 1000 / 120;
            eprintln!(
                "B -> A +{extra} ms (+0-{jitter} ms) seed {seed}: corrected delay at most {worst_ms} ms after a {STEP}-frame step; {newer} of 100 reports past the step"
            );
            // A guard that the window rolled past the step (votes, and so reports, are sparser on this link since the
            // backoff fix).
            assert!(newer >= 30, "seed {seed}: the reports never moved past the step ({newer})");
            assert!(
                worst_ms <= extra + jitter + 50,
                "seed {seed}: corrected delay {worst_ms} ms on a {extra}+{jitter} ms link"
            );
        }
    }
}

#[test]
fn a_falling_delay_shows_through_a_lead_that_is_too_large() {
    // @engine-architect's Medium on 0238ca46 and @design-reviewer's fall case: B stamps 1.2 s ahead on a 1.2 s link,
    // then the link's delay drops to 0.3 s. B's entries now arrive before their stamps; the report must say so
    // (negative), so the corrected delay follows the link down within a window, and pe-app can shed the lead. A
    // report clamped at 0 would read as 1.2 s for good.
    const LEAD: u64 = 144;
    for seed in [107, 108] {
        let mut s = Sim::new(2, seed);
        s.clock = Clock(120);
        s.per_frame = vec![Some((2, 0)); 2];
        s.edit_every = vec![0, 10];
        s.slow_link = Some((1, 0, 1_200, 0));
        s.run(6_000);
        let lead_seq = s.submitted[1].len() as u64;
        s.stamp_lead[1] = LEAD;
        let corrected = |s: &Sim| {
            let r = Agreement::own_lateness(&s.nodes[1]);
            assert_eq!(r.len(), 1, "seed {seed}: B has no single report: {r:?}");
            let lead = if r[0].seq > lead_seq { LEAD as i64 } else { 0 };
            (r[0].frames + lead) * 1000 / 120
        };
        s.run(10_000);
        let settled = corrected(&s);
        s.slow_link = Some((1, 0, 300, 0));
        // Entries sent just before the drop still take 1.2 s, and their lateness is real: the report can follow only
        // once they have arrived, within a window (128 of B's entries, about 0.5 s of them) after that. Entries sent
        // after the drop overtake them but wait for them in the chain, so they read late too: about 1.2 + 0.53 s, and
        // the 100 ms step (1.8 s measured on seed 107; within 1.7 s while pacing wrongly held B's hands on the slow
        // link, @item:primordial-engine/pe-agree-on-a-slow-not-stalled-link-backlogged-r).
        let (mut followed, mut after) = (None, Vec::new());
        for t in (10_100..=14_000).step_by(100) {
            s.run(t);
            let ms = corrected(&s);
            if followed.is_none() && ms <= 350 {
                followed = Some(t - 10_000);
            }
            if followed.is_some() {
                after.push(ms);
            }
        }
        eprintln!(
            "seed {seed}: corrected delay {settled} ms at a 1.2 s link with a 1.2 s lead; at 0.3 s from {followed:?} ms after the drop, then {after:?} ms"
        );
        assert!((1_150..=1_250).contains(&settled), "seed {seed}: settled at {settled} ms");
        // 2.0 s on seed 107 since v0.1.3's leader rule (1.8 s before).
        assert!(
            followed.is_some_and(|ms| ms <= 2_100),
            "seed {seed}: the report didn't follow the delay down: {followed:?}"
        );
        assert!(after.iter().all(|ms| *ms <= 350), "seed {seed}: the report went back up: {after:?}");
    }
}

// Membership change by epochs, Leave only (agreement.md 8; @item:primordial-engine/m1-leave-a-member-leaves-gracefully-and-the-rest).

/// Member `i` signs its `Leave` now and makes no more entries.
fn leave(s: &mut Sim, i: usize) -> EntryRef {
    s.per_frame[i] = None;
    s.every_ms[i] = 0;
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = Bytes::from(pe_seams::leave_payload(&Agreement::closed_ends(&s.nodes[i])));
    let e = s.builders[i].next_unsigned(Class::Protocol, present, payload);
    let e = s.nodes[i].submit(e).expect("own Leave refused");
    s.submitted[i].push(e.id());
    s.submitted_at[i].push(present);
    e.id()
}

#[test]
fn submit_refuses_an_own_entry_stamped_below_the_chains_last_stamp() {
    // S3 v1.7 BelowOwnStamp: an honest member never signs an entry that would be void as back-stamped.
    let mut s = Sim::new(2, 141);
    s.every_ms = vec![0, 0];
    let a = s.builders[0].next_unsigned(Class::Edit, Frame(10), Bytes::from_static(b"a"));
    s.nodes[0].submit(a).expect("first");
    let b = s.builders[0].next_unsigned(Class::Edit, Frame(9), Bytes::from_static(b"b"));
    assert_eq!(s.nodes[0].submit(b).err(), Some(pe_seams::agree::SubmitError::BelowOwnStamp));
}

#[test]
fn submit_refuses_an_own_entry_stamped_below_the_frame_its_driver_reported_as_stepped() {
    // (The split-on-proof item, @engine-architect's precondition) The next-stamp frame this member announces counts the
    // driver's stepped frame, so `submit` refuses below it, even on a chain's first entry; at it, it signs.
    let mut s = Sim::new(2, 141);
    s.every_ms = vec![0, 0];
    Agreement::stepped(&mut s.nodes[0], Frame(10));
    let saved = s.builders[0].clone();
    let a = s.builders[0].next_unsigned(Class::Edit, Frame(9), Bytes::from_static(b"a"));
    assert_eq!(s.nodes[0].submit(a).err(), Some(pe_seams::agree::SubmitError::BelowOwnStamp));
    s.builders[0] = saved;
    let a = s.builders[0].next_unsigned(Class::Edit, Frame(10), Bytes::from_static(b"a"));
    s.nodes[0].submit(a).expect("at the stepped frame");
}

/// (The split-on-proof item, @engine-architect's precondition) An honest member whose driver stamps below the frame it
/// reported as stepped never breaks its announced promise: n = 3, member 0's driver reports a stepped frame 30 frames
/// ahead of its present (as when the shown present steps back, the pull-ahead plan's 1.11) and tries to stamp each
/// entry at its present. `submit` refuses each of those, the entries stamped again at the reported frame are signed,
/// and no member raises `BrokenPromise` for member 0. Red without the guard: the entries below the announced
/// next-stamp frame are signed, and members 1 and 2 raise `BrokenPromise` for an honest member, which a proof's
/// automatic removal would end the session of.
#[test]
fn a_driver_stamping_below_its_reported_stepped_frame_breaks_no_promise() {
    let mut s = Sim::new(3, 523);
    s.every_ms[0] = 0;
    s.reported[0] = Some(30);
    s.run(1_000);
    let (mut refused, mut signed) = (0, 0);
    for _ in 0..20 {
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        let saved = s.builders[0].clone();
        let e = s.builders[0].next_unsigned(Class::Input, present, Bytes::from(vec![0u8; 8]));
        match s.nodes[0].submit(e) {
            Ok(e) => {
                s.submitted[0].push(e.id());
                s.submitted_at[0].push(present);
            }
            Err(why) => {
                assert_eq!(why, pe_seams::agree::SubmitError::BelowOwnStamp);
                refused += 1;
                s.builders[0] = saved;
                // The caller stamps again, at the frame it reported.
                let at = Frame(present.0 + 30);
                let e = s.builders[0].next_unsigned(Class::Input, at, Bytes::from(vec![0u8; 8]));
                let e = s.nodes[0].submit(e).expect("at the reported stepped frame");
                s.submitted[0].push(e.id());
                s.submitted_at[0].push(at);
                signed += 1;
            }
        }
        let t = s.now / MS;
        s.run(t + 100);
    }
    let t = s.now / MS;
    s.run(t + 1_000);
    let k0 = s.keys.key(0);
    for i in 1..3 {
        let broken: Vec<_> = s.events[i]
            .iter()
            .filter(|e| matches!(e, AgreeEvent::BrokenPromise { author, .. } if *author == k0))
            .collect();
        assert!(broken.is_empty(), "member {i} raised BrokenPromise for honest member 0: {broken:?}");
    }
    assert_eq!((refused, signed), (20, 20), "every entry at the present refused and signed at the reported frame");
}

/// n = 2, B -> A +`delay` ms, A -> B fast, two hands a frame at 60 Hz for 30 s; B stamps `lead_ms` ahead.
fn slow_return_run(seed: u64, delay: i64, lead_ms: u64, stall: Option<(usize, i64, i64)>) -> Sim {
    let mut s = Sim::new(2, seed);
    s.per_frame = vec![Some((2, 0)); 2];
    s.slow_link = Some((1, 0, delay, 0));
    s.stamp_lead[1] = lead_ms * 60 / 1_000;
    s.stall = stall;
    s
}

#[test]
fn a_slow_link_that_keeps_flowing_never_paces_its_fast_member() {
    // @item:primordial-engine/pe-agree-on-a-slow-not-stalled-link-backlogged-r (@engine-architect's stamp-ahead
    // measurement): B's votes name A's entries a slow round trip late, so with a fixed grace A (the fast uplink) counted
    // them as a backlog. Before the fix, in this sim [V]: with no lead, A was paced on 748-890 of its 1,800 frames at
    // D = 1.2 s and 383-562 at 0.9 s; with B stamping ahead by D + 0.1 s (pe-app's case), A on 640-970 and B, whose
    // entries then arrive in time, on 660-750 at 1.2 s. Each member now allows each peer's ack delay, less how late that
    // peer reports its entries (agreement.md 3, pacing): only the return path.
    for seed in [301u64, 302] {
        // No lead: A is never paced; B, whose entries arrive late against their stamps, still is at 0.9 s.
        for delay in [300i64, 900] {
            let mut s = slow_return_run(seed, delay, 0, None);
            s.run(30_000);
            eprintln!("B -> A +{delay} ms, no lead, seed {seed}: paced frames (A, B) {:?} of 1,800", s.paced_frames);
            assert_eq!(s.paced_frames[0], 0, "+{delay} ms seed {seed}: the fast member was paced");
        }
        // With the lead, B's entries arrive in time: neither member is paced.
        for delay in [900i64, 1_200] {
            let mut s = slow_return_run(seed, delay, delay as u64 + 100, None);
            s.run(30_000);
            eprintln!(
                "B -> A +{delay} ms, lead {} ms, seed {seed}: paced frames (A, B) {:?}",
                delay + 100,
                s.paced_frames
            );
            assert_eq!(s.paced_frames, vec![0, 0], "+{delay} ms with a lead, seed {seed}: a member was paced");
        }
    }
}

#[test]
fn a_stalled_uplink_still_paces_on_a_slow_link() {
    // The control for the ack delay: B -> A +1.2 s with B's lead, then A's uplink stalls from 10 to 14 s. The delay
    // sampled before the stall stays, so A is paced within it, from about the grace (0.4 s) plus the ack delay (about
    // 1.3 s) plus the burst (127 entries, about 1 s) into it: a stall can't be told sooner over a slow return path.
    for seed in [301u64, 302] {
        let mut s = slow_return_run(seed, 1_200, 1_300, Some((0, 10_000, 14_000)));
        s.run(10_000);
        let before = s.paced_frames[0];
        s.run(14_000);
        let during = s.paced_frames[0] - before;
        eprintln!("seed {seed}: A paced on {before} frames before the stall, {during} in its 4 s (240 frames)");
        assert_eq!(before, 0, "seed {seed}: paced before the stall");
        assert!(during >= 60, "seed {seed}: A paced on only {during} frames of its stall");
    }
}

/// The no-lead stand-still run (B -> A +1.2 s, no lead) for `seed`, with `f` applied to each node's configuration: the
/// longest the final frame stood still after 5 s, and A's paced and near-cap frames.
fn no_lead_stand_still(seed: u64, f: impl Fn(&mut NodeConfig)) -> (i64, usize) {
    // Sized as when a four-second pending cap existed, which A came near about 8.5 s in before S2.
    let mut s = Sim::with(2, seed, |c| {
        sized(c);
        f(c)
    });
    s.per_frame = vec![Some((2, 0)); 2];
    s.slow_link = Some((1, 0, 1_200, 0));
    let (mut last, mut since, mut worst) = (Frame(0), 5_000, 0);
    for t in (100..=30_000).step_by(100) {
        s.run(t);
        let f = s.final_frame(0);
        if t > 5_000 {
            if f > last {
                since = t;
            } else {
                worst = worst.max(t - since);
            }
        }
        last = f;
    }
    (worst, s.paced_frames[0])
}

#[test]
fn a_no_lead_stand_still_stays_bounded_and_never_paces_a_flowing_link() {
    // @coordinator-opus. Past the lead's clamp (B -> A +1.2 s, no lead) finality stands still for seconds
    // (agreement.md 3). With A paced only by its unacknowledged backlog, A's entries beyond the final cut reached B's
    // per-author pending cap (1,020 at 60 Hz) about 8.5 s in; B deferred them, couldn't hold A's cuts and couldn't vote,
    // so the stand-still fed itself: 21.5 s on 4 of these 12 seeds [V], against at most 8.4 s while the old rule
    // happened to pace A. A now also paces near the cap: the stand-still stays within the paced bound, and A is paced
    // there only (never by its backlog on this flowing link). Since v0.1.3 P2-2 there is no pending cap, so nothing
    // can feed a stand-still that way: it stays within the bound, and A is never paced on this flowing link.
    for seed in 301..=312u64 {
        let (worst, paced) = no_lead_stand_still(seed, |_| {});
        eprintln!("seed {seed}: final stood still at most {worst} ms; A paced on {paced} frames");
        assert!(worst <= 8_500, "seed {seed}: the final frame stood still {worst} ms");
        assert_eq!(paced, 0, "seed {seed}: A paced by its backlog on a flowing link");
    }
}

// Membership change by epochs, Admit (agreement.md 8; pe-seams gov; coordinator).

/// Member `i` signs an `Admit` of member `j`'s key with `role`.
fn admit(s: &mut Sim, i: usize, j: usize, role: u32) -> EntryRef {
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = crate::node::Admit::new(s.keys.key(j), role).encode();
    // One of a member already lets nobody in.
    if Agreement::present_roles(&s.nodes[i]).iter().all(|(k, _)| *k != s.keys.key(j)) {
        s.let_in[j] = Some(present);
    }
    let e = s.builders[i].next_unsigned(Class::Protocol, present, payload);
    let e = s.nodes[i].submit(e).expect("own Admit refused");
    s.submitted[i].push(e.id());
    s.submitted_at[i].push(present);
    e.id()
}

impl Sim {
    /// The final logs of `who` agree frame by frame from `from` up to their lowest final frame; how many entries.
    fn assert_same_final_log_among(&self, who: &[usize], from: Frame) -> usize {
        let low = who.iter().map(|&i| self.final_frame(i)).min().unwrap();
        let ids =
            |i: usize, f: u64| self.nodes[i].entries_at(Frame(f)).map(|v| v.iter().map(|e| e.id()).collect::<Vec<_>>());
        let mut count = 0;
        for f in from.0..low.0 {
            let a = ids(who[0], f);
            for &i in &who[1..] {
                assert_eq!(a, ids(i, f), "members {} and {i} differ at frame {f}", who[0]);
            }
            count += a.map_or(0, |v| v.len());
        }
        count
    }

    fn faults(&self, i: usize) -> usize {
        self.events[i].iter().filter(|e| matches!(e, AgreeEvent::Fault(_))).count()
    }
}

/// [`crate::node::past_by_chain`] on a log built by hand (@shader-lang's rows on 0e35326cc): a hole past a held head
/// (seq head + 1 missing, head + 2 held) still lists head + 2, where a walk from the head (`next_of`) finds nothing;
/// a chain the heads don't name counts from its start; and a key that uses a named chain id under another author (a
/// forger's) is skipped, as a cut skips it. (The hostile-hole item) With a chain's linked tip given, as a node gives
/// it, nothing past the tip is listed, by either read: A linked through seq 1 lists no seq 3 past the hole, from the
/// head, inside a hole range or past a read's `after`.
#[test]
fn the_by_chain_read_crosses_a_hole_counts_an_unnamed_chain_and_skips_a_forged_chain_id() {
    use pe_log::{ChainKey, ChainLog};
    let keys = TestKeys::new(9, 3);
    let mut log = ChainLog::new(LineId::origin());
    let mut a = EntryBuilder::new(&keys, 0);
    let mut b = EntryBuilder::new(&keys, 1);
    let x = |stamp: u64| Frame(stamp);
    // A's chain: seq 1 (the head the cut names), seq 2 missing (a hole), seq 3 at stamp 20.
    let (a1, _a2, a3) = (
        a.next(Class::Input, x(10), Bytes::from_static(b"a")),
        a.next(Class::Input, x(15), Bytes::from_static(b"a")),
        a.next(Class::Input, x(20), Bytes::from_static(b"a")),
    );
    for e in [&a1, &a3] {
        log.insert((*e).clone(), &keys).unwrap();
    }
    // B's chain, which the cut doesn't name: seq 1 at 12 and seq 2 at 40 (above `below`).
    let (b1, b2) =
        (b.next(Class::Input, x(12), Bytes::from_static(b"b")), b.next(Class::Input, x(40), Bytes::from_static(b"b")));
    for e in [&b1, &b2] {
        log.insert((*e).clone(), &keys).unwrap();
    }
    // A forger (B) signs an entry under A's chain id, stamped low.
    let mut forged = b.next(Class::Input, x(41), Bytes::from_static(b"f")).entry;
    forged.chain = a1.entry.chain;
    forged.seq = 2;
    forged.stamp = x(11);
    let forged = b.sign(forged);
    log.insert(forged.clone(), &keys).unwrap();
    let a_key = ChainKey::of(&a1);
    let head = pe_seams::ChainHead { chain: a1.entry.chain, author: a1.entry.author, seq: 1, entry: a1.id() };
    assert!(log.next_of(&a_key, Some(a1.id())).is_empty(), "next_of stops at the hole");
    let past = crate::node::past_by_chain(&log, &[head], x(30), |_| u64::MAX, |_, _, _| None, |_| true);
    let mut want = vec![(a3.entry.chain, 3, x(20)), (b1.entry.chain, 1, x(12))];
    want.sort();
    assert_eq!(
        past, want,
        "A's seq 3 past the hole, B's unnamed chain from its start (seq 2 at 40 above 30); the forged key skipped"
    );
    // A linked only through seq 1: seq 3 isn't served yet, so no read lists it.
    let tip = |k: &ChainKey| if *k == a_key { 1 } else { u64::MAX };
    let past = crate::node::past_by_chain(&log, &[head], x(30), tip, |_, _, _| None, |_| true);
    assert_eq!(past, vec![(b1.entry.chain, 1, x(12))], "nothing of A's past its linked tip");
    let author = a1.entry.author;
    for holes in [Vec::new(), vec![(2, 4)]] {
        let read = pe_seams::ChainRead { chain: a1.entry.chain, author, after: 1, holes: holes.clone() };
        let from = crate::node::past_from(&log, &[read], x(30), tip, |_, _, _| None, |_| true);
        assert!(from.iter().all(|(_, c, _, _)| *c != a1.entry.chain), "holes {holes:?}: nothing of A's: {from:?}");
    }
}

/// (The hostile-hole item; @design-reviewer's rule) The past reads skip a back-stamped entry by the stamps: one stamped
/// below its chain's high through its predecessor. Not its predecessor's stamp alone (@fable-reviewer's case: seq 2
/// void at 5, then seq 3 at 6, above its predecessor but below the high of 10), and with the predecessor pruned, by the
/// pruned entries' high (seq 4 at 11 below the pruned 12; seq 5 at 13 listed).
#[test]
fn the_past_reads_skip_an_entry_below_its_chain_s_high_through_its_predecessor_pruned_or_not() {
    use pe_log::{ChainKey, ChainLog};
    let keys = TestKeys::new(9, 1);
    let mut log = ChainLog::new(LineId::origin());
    let mut a = EntryBuilder::new(&keys, 0);
    let x = |stamp: u64| Frame(stamp);
    let es: Vec<pe_seams::SignedEntry> =
        [10u64, 5, 6, 12].iter().map(|&f| a.next(Class::Input, x(f), Bytes::from_static(b"a"))).collect();
    for e in &es {
        log.insert(e.clone(), &keys).unwrap();
    }
    let key = ChainKey::of(&es[0]);
    let all = |_: &ChainKey| u64::MAX;
    let seqs = |past: Vec<(pe_seams::ChainId, u64, Frame)>| past.into_iter().map(|p| p.1).collect::<Vec<_>>();
    let past = crate::node::past_by_chain(&log, &[], x(100), all, |_, _, _| None, |_| true);
    assert_eq!(seqs(past), vec![1, 4], "seq 2 (5) and seq 3 (6) are below the high of 10");
    let read = pe_seams::ChainRead { chain: es[0].entry.chain, author: es[0].entry.author, after: 0, holes: vec![] };
    let from: Vec<u64> =
        crate::node::past_from(&log, &[read], x(100), all, |_, _, _| None, |_| true).iter().map(|p| p.2).collect();
    assert_eq!(from, vec![1, 4], "the by-chain read the same");
    // Seqs 1 to 4 pruned (on disk): the floor is 4, the pruned high 12. Seq 5 at 11 is back-stamped by the pruned high;
    // seq 6 at 13 is not.
    for e in &es {
        assert!(log.prune(&key, &e.id()));
    }
    let more: Vec<pe_seams::SignedEntry> =
        [11u64, 13].iter().map(|&f| a.next(Class::Input, x(f), Bytes::from_static(b"a"))).collect();
    for e in &more {
        log.insert(e.clone(), &keys).unwrap();
    }
    let head = pe_seams::ChainHead { chain: es[0].entry.chain, author: es[0].entry.author, seq: 4, entry: es[3].id() };
    let past = crate::node::past_by_chain(&log, &[head], x(100), all, |_, _, _| None, |_| true);
    assert_eq!(seqs(past), vec![6], "seq 5 (11) below the pruned high of 12; seq 6 (13) listed");
}

/// (The hostile-hole item; @fable-reviewer's joiner case, 2026-12-17) A joiner's log holds nothing below its base's
/// heads, so a walk back from the entry right past a head can't reach the chain's high. With the base head held, the
/// node seeds that high from it at its re-base and voids a back-stamped next entry as it links; the past reads take the
/// same high from the node's path and leave the entry out. Red on 13cf8db03 (the walk alone): both reads listed it.
/// With the base head not held the node knows no high either, serves the entry, and the reads list it: consistent
/// with what it serves.
#[test]
fn a_joiner_s_reads_leave_out_a_back_stamped_entry_right_past_its_base_head() {
    use pe_seams::EntrySource;
    for held in [true, false] {
        let keys = TestKeys::new(4713, 3);
        let line = LineId::origin();
        let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
        let cfg = NodeConfig::new(line, keys.sorted_keys(), genesis);
        let mut node = Node::awaiting_base(cfg, Box::new(keys.signer(2)), Box::new(keys.clone()), HostTime(0));
        let mut a = EntryBuilder::new(&keys, 0);
        let es: Vec<pe_seams::SignedEntry> =
            (0..10u64).map(|i| a.next(Class::Input, Frame(300 + i), Bytes::from_static(b"a"))).collect();
        let low = a.next(Class::Input, Frame(280), Bytes::from_static(b"low"));
        let now = HostTime(7_000_000_000);
        let send = |node: &mut Node, e: &pe_seams::SignedEntry| {
            let bytes = crate::codec::encode(&crate::codec::Wire::Entries(vec![e.clone()]));
            node.receive(keys.key(0), Lane::Action, &bytes, now).expect("taken");
        };
        if held {
            send(&mut node, &es[9]);
        }
        let head =
            pe_seams::ChainHead { chain: es[9].entry.chain, author: es[9].entry.author, seq: 10, entry: es[9].id() };
        let table = GovTable::of_rights(Frame(240), keys.sorted_keys().into_iter().map(|k| (k, 1)));
        node.rebase(crate::JoinBase { frame: Frame(240), table, heads: vec![head] });
        send(&mut node, &low);
        let key = pe_log::ChainKey::of(&low);
        let linked = node.linked_seq(&key);
        let served = node.entries_at(Frame(280)).unwrap_or(&[]).iter().any(|x| x.id() == low.id());
        let reason = EntrySource::void_reason(&node, &low.id());
        let past = EntrySource::entries_past(&node, &[head], Frame(1_000)).expect("a past read");
        let read = pe_seams::ChainRead { chain: head.chain, author: head.author, after: 10, holes: Vec::new() };
        let from = EntrySource::entries_past_from(&node, &[read], Frame(1_000)).expect("a read from");
        let (listed, listed_from) = (past.iter().any(|p| p.1 == 11), from.iter().any(|p| p.2 == 11));
        eprintln!(
            "base head held {held}: linked {linked}, void {reason:?}, served {served}; listed {listed}, {listed_from}"
        );
        assert_eq!(linked, 11, "head held {held}: linked past the head");
        if held {
            assert_eq!(reason, Some(pe_seams::agree::VoidReason::BackStamped), "judged by the base head's stamp");
            assert!(!served, "never served");
            assert!(!listed && !listed_from, "neither read lists it");
        } else {
            assert_eq!((served, listed, listed_from), (true, true, true), "no high known: served and listed");
        }
    }
}

/// (M3 A8, 1c-1; @neon-reviewer) A joiner held a kick, stamped below the base it then starts from, before it had one: the
/// image it takes lacks the kick, and nothing in that image's heads shows it. The node names the kick's frame as a change
/// of who is a member, once, so the joiner's replica signs nothing without it. A base whose heads name the kick, and a
/// later re-base that folds it again, name nothing. Red with a re-base that reports none: the joiner signed frames that
/// lack the kick.
#[test]
fn a_joiner_told_of_a_kick_before_its_base_names_it_when_it_starts_without_it() {
    use pe_seams::EntrySource;
    for in_the_image in [false, true] {
        let keys = TestKeys::new(4714, 3);
        let line = LineId::origin();
        let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
        let cfg = NodeConfig::new(line, keys.sorted_keys(), genesis);
        let mut node = Node::awaiting_base(cfg, Box::new(keys.signer(2)), Box::new(keys.clone()), HostTime(0));
        let mut a = EntryBuilder::new(&keys, 0);
        let mut es: Vec<pe_seams::SignedEntry> =
            (0..5u64).map(|i| a.next(Class::Input, Frame(100 + i), Bytes::from_static(b"a"))).collect();
        let kick = pe_seams::Remove { key: keys.key(1), reason: pe_seams::RemoveReason::Admin }.encode();
        es.push(a.next(Class::Protocol, Frame(200), kick));
        let bytes = crate::codec::encode(&crate::codec::Wire::Entries(es.clone()));
        node.receive(keys.key(0), Lane::Action, &bytes, HostTime(5_000_000_000)).expect("taken");
        assert_eq!(node.take_members_from(), None, "nothing is linked before the base");
        let last = &es[if in_the_image { 5 } else { 4 }];
        let head = pe_seams::ChainHead {
            chain: last.entry.chain,
            author: last.entry.author,
            seq: last.entry.seq,
            entry: last.id(),
        };
        let table = GovTable::of_rights(Frame(240), keys.sorted_keys().into_iter().map(|k| (k, 1)));
        node.rebase(crate::JoinBase { frame: Frame(240), table: table.clone(), heads: vec![head] });
        let changed = node.take_changed_from().expect("a new base is a change");
        let want = (!in_the_image).then_some(Frame(200));
        assert_eq!(node.take_members_from(), want, "the kick in the image: {in_the_image}");
        assert!(want.is_none_or(|w| changed <= w), "with the change it came with: {changed:?}");
        let known = node.member_changes().expect("a node can tell");
        assert_eq!(known.contains(&(es[5].entry.chain, 6)), !in_the_image, "{known:?}");
        node.rebase(crate::JoinBase { frame: Frame(230), table, heads: vec![head] });
        assert_eq!(node.take_members_from(), None, "folded again, the kick is no news");
    }
}

/// The short set's bound (@fable-reviewer's Low 1 on 57f74a198): a spill-less node nobody takes changes from, its
/// hold at its byte cap, marks every frame its trim removes short. That set must stay bounded (1,024 frames), and
/// each frame in it still answers `None`; past the bound every frame below `kept_from` answers `None`, as any could be
/// one dropped unrecorded, until two takes rotate the overflow flag out.
#[test]
fn a_node_nobody_takes_from_keeps_its_short_set_bounded() {
    let mut s = Sim::with(2, 406, |c| c.keep_s = 0.2);
    s.clock = Clock(120);
    s.per_frame = vec![Some((1, 0)), Some((1, 0))];
    s.nodes[0].held_cap = 1;
    s.run(12_000);
    let short = &s.nodes[0].held_short;
    let len = short.iter().map(|set| set.len()).sum::<usize>();
    eprintln!("dropped {}, short frames {len}", s.nodes[0].held_below_dropped());
    assert!(s.nodes[0].held_below_dropped() > 1_024, "the cap dropped more than the bound's worth of frames");
    for f in short.iter().flatten() {
        assert!(pe_seams::EntrySource::entries_held(&s.nodes[0], *f).is_none(), "{f:?}: None");
    }
    assert!(len <= 1_024, "the short set stays bounded: {len} frames");
    assert!(s.nodes[0].held_short_over[0], "past the bound, the slot's overflow flag is set");
    let kept = pe_seams::EntrySource::kept_from(&s.nodes[0]);
    for f in (0..kept.0).map(Frame) {
        let v = pe_seams::EntrySource::entries_held(&s.nodes[0], f);
        assert!(v.is_none(), "{f:?} below kept_from {kept:?}: None past the bound: {v:?}");
    }
    let _ = s.nodes[0].take_changed_from();
    assert!(s.nodes[0].held_short_over[1], "the first take moves the flag to the previous slot");
    let _ = s.nodes[0].take_changed_from();
    assert_eq!(s.nodes[0].held_short_over, [false; 2], "the second take clears it");
}

/// The hold's fill rate at a realistic rate (piece (b) of the pe-app refresh row ruling; @fable-reviewer): three
/// members at 120 Hz, each signing two hand entries a frame of 96 payload bytes (the hold counts 200 more an entry),
/// with no spill and no take, as a node whose replica imports while nothing covers the frames its trim removes. The
/// trim then hands the hold every final frame: about 3 x 2 x 296 x 120 = 213,120 bytes a second, so the 4 MiB cap
/// covers about 20 s of import. Printed for the pe-app join row to compare with the app's real import time; asserted
/// only within a factor of the estimate, and that nothing is dropped meanwhile. A joiner with a spill holds only the
/// frames below its join cut, far less.
#[test]
fn the_hold_fills_at_about_213_kb_a_second_at_three_members_so_its_cap_covers_about_20_s_of_import() {
    let mut s = Sim::with(3, 407, |c| c.keep_s = 0.2);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 3];
    s.payload_bytes = 96;
    s.run(2_000);
    // Both slots emptied: what the hold has from here on is what the trim handed it since.
    let _ = s.nodes[0].take_changed_from();
    let _ = s.nodes[0].take_changed_from();
    let (b0, t0) = (s.nodes[0].held_bytes, s.now);
    assert_eq!(b0, 0, "both slots empty after two takes");
    let next = s.now / MS + 10_000;
    s.run(next);
    let secs = (s.now - t0) as f64 / 1e9;
    let rate = s.nodes[0].held_bytes as f64 / secs;
    let covers = crate::node::HELD_BELOW_BYTES as f64 / rate;
    eprintln!(
        "hold: {} bytes in {secs:.1} s = {rate:.0} B/s; the 4 MiB cap covers {covers:.1} s",
        s.nodes[0].held_bytes
    );
    assert_eq!(s.nodes[0].held_below_dropped(), 0, "nothing dropped in 10 s");
    let want = 3.0 * 2.0 * 296.0 * 120.0;
    assert!(rate > want * 0.8 && rate < want * 1.2, "{rate:.0} B/s, estimated {want:.0}");
}

/// A spill-less member with a short keep window (@shader-lang's edge 2 on 0e04bef6c): its trim removes frames as fast
/// as cuts go final, so a late entry of B's is filed final and trimmed in one call, whether its stamp was already
/// below `kept_from` or the call's trim raised `kept_from` past it. Every frame the trim removes is held, so each of
/// B's entries stamped below A's `kept_from` since A's last take is readable at A's next advance.
#[test]
fn a_member_without_a_spill_holds_every_frame_its_trim_removes_until_the_report_is_read() {
    use pe_seams::EntrySource;
    let mut s = Sim::with(2, 405, |c| c.keep_s = 0.2);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)), None];
    s.every_ms = vec![0, 20];
    s.stamp_lag = vec![0, 60];
    // B's replica is as far behind as its stamps: `submit` refuses an entry below the stepped frame it reports.
    s.behind = vec![0, 60];
    s.run(3_000);
    let _ = s.nodes[0].take_changed_from();
    let from = s.submitted[1].len();
    let next = s.now / MS + 300;
    s.run(next);
    let kept = EntrySource::kept_from(&s.nodes[0]);
    // (M2 F6) Only what A has linked of B's chain: nothing is final, so an entry still in flight wasn't trimmed yet.
    let key = pe_log::ChainKey { author: s.keys.key(1), chain: s.builders[1].chain() };
    let linked = s.nodes[0].linked_seq(&key) as usize;
    let mut below = 0;
    for (k, (id, at)) in s.submitted[1][from..].iter().zip(&s.submitted_at[1][from..]).enumerate() {
        if *at >= kept || from + k + 1 > linked {
            continue;
        }
        below += 1;
        let v = EntrySource::entries_held(&s.nodes[0], *at);
        assert!(
            v.as_ref().is_some_and(|v| v.iter().any(|e| e.id() == *id)),
            "B's entry at {at:?} (kept_from {kept:?}): {v:?}"
        );
    }
    eprintln!("A's kept_from {kept:?}; B's entries since the take stamped below it: {below}");
    assert!(below > 0, "some of B's entries stamped below A's kept_from");
    assert_eq!((s.nodes[0].held_below_dropped(), s.faults(0)), (0, 0), "{:?}", s.events[0]);
}

/// A member with a spill (@fable-reviewer's Medium on 0e04bef6c): a frame below `kept_from` that its spill no longer
/// covers (below the spill's `low` once its cap dropped a segment) answers `None` from `entries_held`, never the
/// part still in memory, so a note across it counts a miss instead of passing silently.
#[test]
fn a_frame_a_spill_no_longer_covers_answers_none_from_entries_held() {
    use pe_seams::EntrySource;
    let mut s = Sim::with(2, 406, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 2];
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes
        .into_iter()
        .map(|n| {
            let spill = crate::spill::Spill::create_with(
                crate::store::SimFs::new(),
                std::path::Path::new("spill"),
                4_096,
                1_024,
            )
            .unwrap();
            n.with_spill(Box::new(spill))
        })
        .collect();
    s.run(8_000);
    let kept = EntrySource::kept_from(&s.nodes[0]);
    let f = Frame(10);
    assert!(f < kept, "frame 10 below kept_from {kept:?}");
    assert!(EntrySource::entries_spilled(&s.nodes[0], f).is_none(), "the small spill dropped frame 10");
    assert_eq!(EntrySource::entries_held(&s.nodes[0], f), None, "None, never the part still in memory");
}

// The epoch-certificate fetch (agreement.md 8; @item:primordial-engine/pe-agree-a-member-that-missed-its-epoch-s-reconf).

#[test]
fn a_long_catch_up_reaches_the_node_range_by_range_not_in_one_burst() {
    // The ranged catch-up's downstream cost (coordinator, point 4): each commit becomes a CutFinal the node judges in
    // order. Member 1 of 3 is dark for 60 s (about 600 cuts with entries); back, its finals must come range by range,
    // a bounded number per step, and it must be level with the others soon. Prints the slowest 1 ms step for the record.
    let mut s = Sim::new(3, 504);
    s.clock = Clock(120);
    s.per_frame = vec![Some((2, 0)); 3];
    s.partition = Some((1, 3_000, 63_000));
    s.run(63_000);
    let finals = |s: &Sim| s.events[1].iter().filter(|e| matches!(e, AgreeEvent::CutFinal { .. })).count();
    let (mut seen, mut most, mut slowest) = (finals(&s), 0usize, std::time::Duration::ZERO);
    let mut level_at = None;
    // The slowest step's time in member 1's own ticks, and the most of any single step (the node's share).
    let (mut worst_at, mut worst_tick, mut tick_most) = (0i64, 0u64, 0u64);
    for t in 63_001..=78_000 {
        let w = std::time::Instant::now();
        let tick0 = s.tick_cpu[1];
        s.run(t);
        let took = w.elapsed();
        let tick = s.tick_cpu[1] - tick0;
        tick_most = tick_most.max(tick);
        if took > slowest {
            (worst_at, worst_tick) = (t - 63_000, tick);
        }
        slowest = slowest.max(took);
        let now = finals(&s);
        most = most.max(now - seen);
        seen = now;
        if level_at.is_none() && s.final_frame(1).0 + 120 >= s.final_frame(0).0 {
            level_at = Some(t - 63_000);
        }
    }
    eprintln!(
        "catch-up: level {level_at:?} ms after the return; at most {most} finals in one 1 ms step; slowest step          {slowest:?} (all three members, this build)"
    );
    eprintln!(
        "slowest step at +{worst_at} ms, {} ms of it in member 1's ticks; member 1's slowest ticks in one step: {} ms",
        worst_tick / 1_000_000,
        tick_most / 1_000_000
    );
    let level = level_at.expect("member 1 never came level with member 0");
    assert!(level <= 10_000, "member 1 level only {level} ms after its return");
    // One ranged answer (64 KiB) holds about 85 of these proposals; a step can take one in and adopt the tip above it.
    assert!(most <= 200, "{most} finals reached the node in one step");
    // On the lowest final cut, not `entries_at`: member 1 holds its own pending backlog at dark-time frames.
    s.assert_same_final_log();
}

/// F3 S2 (@item:primordial-engine/f3-s2-pe-agree-cuts-follow-what-voters-hold-and-h): at n = 2 a member whose replica
/// steps 8 s or 15 s behind used to stall finality for good. The leader named cuts near the present, the slow member
/// could root each only once it had stepped there, and every view timed out first. With `Progress`, the leader names
/// no frame beyond the q-th stepped frame, so finality goes on at the slow member's pace.
#[test]
fn at_n_2_finality_follows_a_member_stepping_behind() {
    for behind in [480, 900] {
        let mut s = Sim::new(2, 51);
        s.per_frame = vec![Some((2, 0)); 2];
        s.behind[1] = behind;
        s.run(30_000);
        let present = 30 * 60;
        for i in 0..2 {
            let f = s.final_frame(i).0;
            println!("behind {behind}: member {i} final {f} (present {present})");
            assert!(f + behind + 120 >= present, "member {i} final {f}, the slow member steps at {}", present - behind);
        }
        s.assert_same_final_log();
    }
}

/// The present frame of the sim's clock.
fn present_frame(s: &Sim) -> u64 {
    s.clock.frame_at(HostTime(s.now)).unwrap().0
}

/// F3 S2 follow-up (@coordinator-opus): a member that falls behind gradually (as a slow machine does, at
/// about 67 % speed for 20 s, to 400 frames behind) and then catches up. Returns, per 100 ms after 5 s, member 0's
/// final frame's distance behind the slow member's stepped frame, the longest the final frame stood still, and the sim
/// once it has run 10 s past the catch-up.
fn slow_stretch_run(seed: u64, f: impl Fn(&mut NodeConfig)) -> (Vec<i64>, i64, Sim) {
    let mut s = Sim::with(2, seed, f);
    s.per_frame = vec![Some((2, 0)); 2];
    let (mut trail, mut last, mut since, mut worst) = (Vec::new(), Frame(0), 5_000, 0);
    let mut step = |s: &mut Sim, t: i64, trail: &mut Vec<i64>| {
        s.run(t);
        let fin = s.final_frame(0);
        if t > 5_000 {
            let stepped = present_frame(s).saturating_sub(s.behind[1]);
            trail.push(stepped as i64 - fin.0 as i64);
            if fin > last {
                since = t;
            } else {
                worst = worst.max(t - since);
            }
        }
        last = fin;
    };
    for t in (100..=3_000).step_by(100) {
        step(&mut s, t, &mut trail);
    }
    // 20 s at two frames lost per 100 ms (40 of 60 frames a second stepped), then back at four a 100 ms.
    for t in (3_100..=23_000).step_by(100) {
        s.behind[1] += 2;
        step(&mut s, t, &mut trail);
    }
    for t in (23_100..=33_000).step_by(100) {
        s.behind[1] = s.behind[1].saturating_sub(4);
        step(&mut s, t, &mut trail);
    }
    (trail, worst, s)
}

#[test]
fn finality_trails_a_member_through_a_slow_stretch_and_catches_up_after() {
    // With S2 the final frame trails the slow member's stepped frame by about the cut lag throughout, never stands
    // still, and is back near the present once the member has caught up.
    for seed in [53, 54] {
        let (trail, worst, s) = slow_stretch_run(seed, |_| {});
        let p = present_frame(&s);
        let max = trail.iter().copied().max().unwrap();
        eprintln!(
            "seed {seed}: final behind the slow member's stepped frame at most {max} frames; stood still at most {worst} ms; final {:?} {:?} at present {p}",
            s.final_frame(0),
            s.final_frame(1)
        );
        assert!(max <= 120, "seed {seed}: the final frame fell {max} frames behind the slow member's stepped frame");
        assert!(worst <= 500, "seed {seed}: the final frame stood still {worst} ms");
        for i in 0..2 {
            assert!(s.final_frame(i).0 + 120 >= p, "member {i}: final {:?} at present {p}", s.final_frame(i));
            assert!(s.voids(i).is_empty(), "member {i}: voids {:?}", s.voids(i));
        }
        s.assert_same_final_log();
    }
}

#[test]
fn hitches_cost_finality_about_their_length_and_no_more() {
    // F3 S2 follow-up: a member that hitches (a 1 s stall every 3 s, then catches up in half a second) pulls the
    // final frame back by about the hitch, and finality never stands still much longer than one.
    for seed in [55, 56] {
        let mut s = Sim::new(2, seed);
        s.per_frame = vec![Some((2, 0)); 2];
        let (mut lag_max, mut last, mut since, mut worst) = (0, Frame(0), 5_000, 0);
        for t in (100..=30_000).step_by(100) {
            let phase = t % 3_000;
            if t > 3_000 && (100..=1_000).contains(&phase) {
                s.behind[1] += 6;
            } else if t > 3_000 && (1_100..=1_500).contains(&phase) {
                s.behind[1] = s.behind[1].saturating_sub(12);
            }
            s.run(t);
            let fin = s.final_frame(0);
            if t > 5_000 {
                lag_max = lag_max.max(present_frame(&s) - fin.0);
                if fin > last {
                    since = t;
                } else {
                    worst = worst.max(t - since);
                }
            }
            last = fin;
        }
        eprintln!("seed {seed}: final lag at most {lag_max} frames; stood still at most {worst} ms");
        assert!(lag_max <= 60 + 120, "seed {seed}: final lag {lag_max} frames for 60-frame hitches");
        assert!(worst <= 2_000, "seed {seed}: the final frame stood still {worst} ms");
        for i in 0..2 {
            assert!(s.voids(i).is_empty(), "member {i}: voids {:?}", s.voids(i));
        }
        s.assert_same_final_log();
    }
}

#[test]
fn a_false_low_report_from_one_member_of_four_holds_no_cut_back() {
    // F3 S2 follow-up: the cap is the q-th highest report (q = 3 at n = 4), so one member reporting far behind (a lie,
    // or a stale report it stopped refreshing) can't hold the others' finality back; it would take a blocking set,
    // which could stall by not voting anyway.
    let run = |lie: Option<i64>| {
        let mut s = Sim::new(4, 57);
        s.per_frame = vec![Some((2, 0)); 4];
        s.reported[3] = lie;
        s.run(20_000);
        s.assert_same_final_log();
        (0..3).map(|i| s.final_frame(i).0).min().unwrap()
    };
    let (honest, low) = (run(None), run(Some(-100_000)));
    eprintln!(
        "the others' lowest final frame: {honest} honest, {low} with member 3 reporting itself 100,000 frames behind"
    );
    assert!(low + 30 >= honest, "{low} against {honest}");
}

#[test]
fn a_false_high_report_is_clamped_and_costs_only_what_the_cap_saved() {
    // F3 S2 follow-up: a member 480 frames behind that reports itself far ahead lifts the cap. The report is clamped
    // to the receiver's present plus the frame tolerance (a cut beyond that isn't votable anyway), so a wild value
    // can't stay for good; and the cost is only liveness, as before S2: no fault, no void, one final log. [V, seed 58]
    // Nothing becomes final in 15 s: the leaders name cuts the lying member can't root yet, as before S2. A member
    // that lies can stall a quorum it belongs to, which it could also do by not voting.
    // (The split-on-proof item) Since `submit` refuses an entry below the reported stepped frame, the lying member signs
    // nothing: its driver's every stamp is below its own report.
    let mut s = Sim::new(2, 58);
    s.per_frame = vec![Some((2, 0)), None];
    s.every_ms[1] = 0;
    s.behind[1] = 480;
    s.reported[1] = Some(i64::MAX / 2);
    s.run(15_000);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let e = s.builders[1].next_unsigned(Class::Input, present, Bytes::from(vec![1u8; 8]));
    assert_eq!(s.nodes[1].submit(e).err(), Some(pe_seams::agree::SubmitError::BelowOwnStamp));
    let p = present_frame(&s);
    let r = s.nodes[0].reported_stepped(&s.keys.key(1)).expect("member 1 reported");
    eprintln!(
        "member 0 holds member 1's report at {r:?}, present {p}; final {:?} {:?}",
        s.final_frame(0),
        s.final_frame(1)
    );
    // At most the present at receipt plus the frame tolerance (0.1 s, 6 frames at 60 Hz), so at most p + 6.
    assert!(r.0 <= p + 6, "the report {r:?} wasn't clamped to the present {p} plus the tolerance");
    for i in 0..2 {
        for e in &s.events[i] {
            assert!(!matches!(e, AgreeEvent::Fault(_)), "member {i}: {e:?}");
        }
        assert!(s.voids(i).is_empty(), "member {i}: voids {:?}", s.voids(i));
    }
    s.assert_same_final_log();
}

/// F3 S2: at n = 4 one member stepping 8 s behind doesn't slow the others' finality. The q-th stepped frame (q = 3) is
/// a healthy member's.
#[test]
fn at_n_4_one_member_stepping_behind_leaves_the_others_final_lag_unchanged() {
    let run = |behind: u64| {
        let mut s = Sim::new(4, 52);
        s.per_frame = vec![Some((2, 0)); 4];
        s.behind[3] = behind;
        s.run(20_000);
        s.assert_same_final_log();
        (0..3).map(|i| s.final_frame(i).0).min().unwrap()
    };
    let (healthy, one_slow) = (run(0), run(480));
    println!("the others' lowest final frame: {healthy} all healthy, {one_slow} with one member 480 frames behind");
    assert!(one_slow + 30 >= healthy, "{one_slow} against {healthy}");
}

/// M1 redo F4 (@item:primordial-engine/m1-redo-f4-pe-agree-s-cost-per-received-entry-gr), a measurement: n = 2, two
/// hands a frame each, and member 1's replica `d` frames behind its present (a member that can't simulate in real
/// time: it votes each cut late, so the finality lag grows while cuts are still named near the present). Prints each member's mean `receive` time on the Action lane by its finality lag, in
/// 60-frame buckets. Run with `--ignored --nocapture`, release.
#[test]
#[ignore]
fn receive_cost_by_finality_lag() {
    for d in [0, 60, 240, 480] {
        let mut s = Sim::new(2, 51);
        s.per_frame = vec![Some((2, 0)); 2];
        s.behind[1] = d;
        s.receive_cost = Some(Vec::new());
        s.run(30_000);
        let log = s.receive_cost.take().unwrap();
        let mut buckets: BTreeMap<(usize, u64), (u64, u64)> = BTreeMap::new();
        for (to, lag, lane, ns) in log {
            if lane == Lane::Action {
                let b = buckets.entry((to, lag / 60)).or_default();
                b.0 += 1;
                b.1 += ns;
            }
        }
        for ((to, sec), (n, ns)) in buckets {
            println!(
                "behind {d:>4} frames  member {to}  lag {:>4}-{:<4} frames  {n:>6} msgs  mean {:>8} ns",
                sec * 60,
                sec * 60 + 59,
                ns / n.max(1)
            );
        }
        println!("behind {d} frames: final frames {:?} {:?}", s.final_frame(0), s.final_frame(1));
    }
}

/// Scale fix 5.1: no relay, dead and lossy links.
mod no_relay;
/// Agreement at 3 to 8 members (M2 S1/S3).
mod scale;
/// What agreement costs each member as n grows (design-reviewer's scale evaluation; measurements run by hand), and
/// silent authors' lateness reports (scale fix 5.3).
mod scale_eval;
mod stamp_ahead;

/// A member that closes its chain and starts another (M3 A8, 1c-2).
mod chains;
mod claims;
/// Frame signatures through the node (M2 F1, S3 v1.26).
mod frame_sigs;
/// A hostile member (M2 S1 hardening).
mod hostile;
/// Claims count only as far as they are plausible (agreement.md 3).
mod plausible;
mod promise_wait;
mod promises;
/// `Remove` (S3 v1.13).
mod remove;
/// A member back from a new game (M3 A8, 1i).
mod returns;
// v0.1.3 part 2, P2-1: no entry is late.
mod stamps;
// Regions, step 3d: statements about parts of a world.
mod stating;
// Regions, step 5: entries numbered for each receiver.
mod numbers;
// Regions, step 5: chains of which a member gets only what concerns it.
mod gaps;

mod slow_ticks;
// Regions, step 4: what somebody did apart from the others.
mod holding;
// Regions, step 3: what members tell each other of things that come near them.
mod telling;
// M2 F5 piece B: the announcements a joiner picks its donor by.
mod donor;
// v0.1.3 part 2, P2-2: admission never drops.
mod admission;
// v0.1.3 part 2, P2-4: delivery through loss, duplicates and reordering.
mod delivery;
// v0.1.3, the 40 s dark member's B2: the outage allowance is the author's.
mod outage;
// A member's own chain after a re-base (M3 A8).
mod own_chain;
// A re-base ahead, at a world taken (M3 A8, 1c-4).
mod base_ahead;
// Chains a joiner waits to get in one piece (M3 A8, 1c-4).
mod held_chains;

mod keeps;
// Forks settled by entry id (M2 F4b, the design note's 5.4).
mod forks;
// v0.1.3 (the on-time ticks after a 5-min return, (i)): a trim bounded per tick serves every frame as before.
mod staged;
// v0.1.3 ((i-2)): a final cut read out over several ticks finalizes as one read out at once.
mod sliced;
// The trim (pe-log's in-memory chains): linked entries leave memory once on disk.
mod trim;
// M3 A8 1f: what the log on disk is kept for.
mod log_floor;

/// The old full read, for the rows below: every entry past the head stamped below `below`, the whole tail scanned.
fn past_by_chain_full(
    log: &pe_log::ChainLog,
    heads: &[pe_seams::ChainHead],
    below: Frame,
) -> Vec<(pe_seams::ChainId, u64, Frame)> {
    let mut out = Vec::new();
    for key in log.keys() {
        let named = heads.iter().find(|h| h.chain == key.chain);
        if named.is_some_and(|h| h.author != key.author) {
            continue;
        }
        let from = named.map_or(0, |h| h.seq);
        out.extend(
            log.after(&key, from)
                .into_iter()
                .filter(|e| e.entry.stamp < below)
                .map(|e| (key.chain, e.entry.seq, e.entry.stamp)),
        );
    }
    out.sort();
    out.dedup();
    out
}

/// (M2 F6, `past_by_chain`'s early stop, @engine-architect) Over random logs of two chains with forks and holes whose
/// stamps never go down along their seqs, the early-stopping read equals the full scan at every `below`. With some
/// entries back-stamped (a dip below an earlier seq's stamp), it lists a subset, and every entry it leaves out is one of
/// those: never served.
#[test]
fn the_early_stopping_past_read_equals_the_full_scan_and_drops_only_back_stamped_entries() {
    use pe_log::ChainLog;
    for seed in 1..=30u64 {
        let keys = TestKeys::new(seed, 2);
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let dips = seed % 3 == 0;
        let mut log = ChainLog::new(LineId::origin());
        let mut back = std::collections::HashSet::new();
        for who in 0..2 {
            let mut b = EntryBuilder::new(&keys, who);
            let mut stamp = 1u64;
            let mut high = 0u64;
            for seq in 1..=60u64 {
                stamp += rnd(3);
                let mut at = stamp;
                if dips && rnd(10) == 0 && stamp > 5 {
                    at = stamp - 1 - rnd(3);
                }
                // A fork now and then: a sibling at the same seq, stamped no lower than the previous seq's.
                if rnd(12) == 0 {
                    let mut twin = b.clone();
                    let f = twin.next(Class::Input, Frame(at.max(high)), Bytes::from(vec![9u8, seq as u8]));
                    let _ = log.insert(f, &keys);
                }
                let e = b.next(Class::Input, Frame(at), Bytes::from(vec![who as u8, seq as u8]));
                if at < high {
                    back.insert((e.entry.chain, seq));
                }
                high = high.max(at);
                // A hole now and then: an entry not held.
                if rnd(15) != 0 {
                    let _ = log.insert(e, &keys);
                }
            }
        }
        for below in [0u64, 5, 20, 40, 70, 200] {
            let fast = crate::node::past_by_chain(&log, &[], Frame(below), |_| u64::MAX, |_, _, _| None, |_| true);
            let full = past_by_chain_full(&log, &[], Frame(below));
            if dips {
                assert!(fast.iter().all(|r| full.contains(r)), "seed {seed}, below {below}: a subset");
                for r in full.iter().filter(|r| !fast.contains(r)) {
                    assert!(back.contains(&(r.0, r.1)), "seed {seed}, below {below}: {r:?} left out, not back-stamped");
                }
            } else {
                assert_eq!(fast, full, "seed {seed}, below {below}");
            }
        }
    }
}

/// (M2 F6, `past_by_chain`'s early stop) On a chain of 10,000 entries, a read below frame 50 reads the entries past the
/// head up to the first seq stamped at or above 50, plus that seq, not the tail: the donor's history ask costs its
/// answer (@vdw-physics' prof180: 16-19 ms a call from the full scan).
#[test]
fn the_early_stopping_past_read_costs_its_answer_not_the_chain_s_tail() {
    use pe_log::ChainLog;
    let keys = TestKeys::new(4, 1);
    let mut log = ChainLog::new(LineId::origin());
    let mut b = EntryBuilder::new(&keys, 0);
    for seq in 1..=10_000u64 {
        let e = b.next(Class::Input, Frame(seq), Bytes::from_static(b"x"));
        log.insert(e, &keys).unwrap();
    }
    let (past, read) = crate::node::past_by_chain_counted(&log, &[], Frame(50), |_| u64::MAX, |_, _, _| None, |_| true);
    assert_eq!(past.len(), 49, "seqs 1..=49 are stamped below 50");
    assert!(read <= past.len() + 1, "read {read} entries for an answer of {}", past.len());
}

/// (S2 v1.33, `past_from`) Over the random logs of the early-stop row (two chains, forks and holes), read from the
/// heads `past_from` equals `past_by_chain`; and read in steps, each from where the last stopped (a cursor at the
/// highest seq returned, the seqs it passed over as hole ranges, as pe-replica's note keeps them), the union is the
/// same list.
#[test]
fn the_read_from_where_the_last_stopped_adds_up_to_the_read_from_the_heads() {
    use pe_log::ChainLog;
    use pe_seams::ChainRead;
    for seed in 1..=30u64 {
        let keys = TestKeys::new(seed, 2);
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let mut log = ChainLog::new(LineId::origin());
        let mut later = Vec::new();
        let mut heads = Vec::new();
        for who in 0..2 {
            let mut b = EntryBuilder::new(&keys, who);
            let mut stamp = 1u64;
            for seq in 1..=60u64 {
                stamp += rnd(3);
                if rnd(12) == 0 {
                    let mut twin = b.clone();
                    let f = twin.next(Class::Input, Frame(stamp), Bytes::from(vec![9u8, seq as u8]));
                    later.push(f);
                }
                let e = b.next(Class::Input, Frame(stamp), Bytes::from(vec![who as u8, seq as u8]));
                if seq == 5 {
                    heads.push(pe_seams::ChainHead {
                        chain: e.entry.chain,
                        author: e.entry.author,
                        seq,
                        entry: e.id(),
                    });
                }
                // Some entries come later, as a fetch links them; the rest now.
                if rnd(3) == 0 {
                    later.push(e);
                } else {
                    let _ = log.insert(e, &keys);
                }
            }
        }
        let below = Frame(70);
        let mut reads: Vec<ChainRead> = (heads.iter())
            .map(|h| ChainRead { chain: h.chain, author: h.author, after: h.seq, holes: Vec::new() })
            .collect();
        let mut got = std::collections::BTreeSet::new();
        let step = |log: &ChainLog, reads: &mut Vec<ChainRead>| {
            let past = crate::node::past_from(log, reads, below, |_| u64::MAX, |_, _, _| None, |_| true);
            for &(author, chain, _, _) in &past {
                if !reads.iter().any(|r| r.chain == chain && r.author == author) {
                    reads.push(ChainRead { chain, author, after: 0, holes: Vec::new() });
                }
            }
            for r in reads.iter_mut() {
                let found: std::collections::BTreeSet<u64> =
                    (past.iter()).filter(|p| p.0 == r.author && p.1 == r.chain).map(|p| p.2).collect();
                let mut holes = Vec::new();
                let mut open = |from: u64, to: u64| {
                    let mut at = from;
                    for &s in found.range(from..to) {
                        if s > at {
                            holes.push((at, s));
                        }
                        at = s + 1;
                    }
                    if at < to {
                        holes.push((at, to));
                    }
                };
                for &(from, to) in &r.holes {
                    open(from, to);
                }
                if let Some(&top) = found.range(r.after + 1..).next_back() {
                    open(r.after + 1, top + 1);
                    r.after = top;
                }
                r.holes = holes;
            }
            past.into_iter().map(|(_, c, s, f)| (c, s, f))
        };
        got.extend(step(&log, &mut reads));
        for chunk in later.chunks(7) {
            for e in chunk {
                let _ = log.insert(e.clone(), &keys);
            }
            got.extend(step(&log, &mut reads));
        }
        let whole: std::collections::BTreeSet<_> =
            crate::node::past_by_chain(&log, &heads, below, |_| u64::MAX, |_, _, _| None, |_| true)
                .into_iter()
                .collect();
        assert_eq!(got, whole, "seed {seed}");
        let from: Vec<ChainRead> = (heads.iter())
            .map(|h| ChainRead { chain: h.chain, author: h.author, after: h.seq, holes: Vec::new() })
            .collect();
        let mut from_heads: Vec<_> = crate::node::past_from(&log, &from, below, |_| u64::MAX, |_, _, _| None, |_| true)
            .into_iter()
            .map(|(_, c, s, f)| (c, s, f))
            .collect();
        from_heads.sort();
        assert_eq!(
            from_heads,
            crate::node::past_by_chain(&log, &heads, below, |_| u64::MAX, |_, _, _| None, |_| true),
            "seed {seed}: from the heads"
        );
    }
}

/// (S2 v1.33) A read from far along a chain of 10,000, with a hole range near its start, reads the range and the seqs
/// past its start up to the stop, not the chain: the note's per-call cost is what's new.
#[test]
fn the_read_from_where_the_last_stopped_costs_its_answer() {
    use pe_log::ChainLog;
    let keys = TestKeys::new(4, 1);
    let mut log = ChainLog::new(LineId::origin());
    let mut b = EntryBuilder::new(&keys, 0);
    for seq in 1..=10_000u64 {
        let e = b.next(Class::Input, Frame(seq), Bytes::from_static(b"x"));
        log.insert(e, &keys).unwrap();
    }
    let read = pe_seams::ChainRead { chain: b.chain(), author: keys.key(0), after: 9_000, holes: vec![(10, 20)] };
    let (past, n) = crate::node::past_from_counted(&log, &[read], Frame(9_050), |_| u64::MAX, |_, _, _| None, |_| true);
    let seqs: Vec<u64> = past.iter().map(|p| p.2).collect();
    let want: Vec<u64> = (10..20).chain(9_001..9_050).collect();
    assert_eq!(seqs, want);
    assert!(n <= past.len() + 1, "read {n} entries for an answer of {}", past.len());
}

/// (S2 v1.33) A read naming a chain under another author skips it, as a head does; the same chain read under its own
/// author is listed, with that author.
#[test]
fn a_read_naming_another_author_skips_the_chain() {
    use pe_log::ChainLog;
    let keys = TestKeys::new(5, 2);
    let mut log = ChainLog::new(LineId::origin());
    let mut b = EntryBuilder::new(&keys, 0);
    for seq in 1..=10u64 {
        log.insert(b.next(Class::Input, Frame(seq), Bytes::from_static(b"x")), &keys).unwrap();
    }
    let mut read = pe_seams::ChainRead { chain: b.chain(), author: keys.key(1), after: 0, holes: Vec::new() };
    assert_eq!(
        crate::node::past_from(&log, std::slice::from_ref(&read), Frame(50), |_| u64::MAX, |_, _, _| None, |_| true),
        vec![]
    );
    read.author = keys.key(0);
    let past = crate::node::past_from(&log, &[read], Frame(50), |_| u64::MAX, |_, _, _| None, |_| true);
    assert_eq!(past.len(), 10);
    assert!(past.iter().all(|p| p.0 == keys.key(0)));
}

/// (S2 v1.33, the trim) Past a start below a chain's floor, one item stands for the pruned entries: at the lowest stamp
/// they can carry, as `past_by_chain`'s, but at the floor's seq, so a reader that starts past it next time doesn't
/// creep through the pruned seqs one read at a time (@engine-architect).
#[test]
fn a_read_below_the_floor_stands_one_item_at_the_floor_for_the_pruned_entries() {
    use pe_log::{ChainKey, ChainLog};
    let keys = TestKeys::new(6, 1);
    let mut log = ChainLog::new(LineId::origin());
    let mut b = EntryBuilder::new(&keys, 0);
    let es: Vec<_> = (1..=100u64).map(|seq| b.next(Class::Input, Frame(10 + seq), Bytes::from_static(b"x"))).collect();
    for e in &es {
        log.insert(e.clone(), &keys).unwrap();
    }
    let key = ChainKey { author: keys.key(0), chain: b.chain() };
    for e in &es[..60] {
        assert!(log.prune(&key, &e.id()));
    }
    assert_eq!(log.floor(&key), 60);
    let read = pe_seams::ChainRead { chain: b.chain(), author: keys.key(0), after: 5, holes: Vec::new() };
    let past = crate::node::past_from(&log, &[read], Frame(200), |_| u64::MAX, |_, _, _| None, |_| true);
    let low = log.low_stamp(&key, 6).expect("a low stamp");
    assert_eq!(past.first(), Some(&(keys.key(0), b.chain(), 60, low)), "one stand-in, at the floor");
    assert_eq!(past.len(), 1 + 40, "the stand-in and seqs 61..=100");
    let heads = [pe_seams::ChainHead { chain: b.chain(), author: keys.key(0), seq: 5, entry: es[4].id() }];
    let lowest = |v: &[(pe_seams::ChainId, u64, Frame)]| v.iter().map(|p| p.2).min();
    let by_heads = crate::node::past_by_chain(&log, &heads, Frame(200), |_| u64::MAX, |_, _, _| None, |_| true);
    assert_eq!(lowest(&by_heads), Some(low), "the same lowest stamp as the read from the heads");
}

/// (@design-reviewer's M1 row, @engine-architect) A far stamp buys no queue room. A lone node at 120 Hz; an author
/// spends its tokens at the present, then sends, in one go, three times 10 s of its rate stamped 60 s ahead. What waits
/// is at most its burst plus 10 s of its rate (the allowance's span counted to the present plus `stamp_ahead_s`); the
/// rest is shed. Red before: the span ran to the raw stamp, so all of it waited.
#[test]
fn a_far_stamped_batch_buys_no_more_queue_room_than_the_bound() {
    use crate::codec::{Wire, encode};
    let (keys, mut node, _) = lone_node(9);
    let clock = Clock(120);
    let at = HostTime(SEC);
    let _ = node.tick(at, &clock);
    let present = clock.frame_at(at).unwrap();
    let budget = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut()).rate_budget(120);
    let mut b = EntryBuilder::new(&keys, 1);
    let send = |node: &mut Node, es: Vec<pe_seams::SignedEntry>| {
        for c in es.chunks(64) {
            let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(c.to_vec())), at);
        }
    };
    let spent: Vec<pe_seams::SignedEntry> =
        (0..budget.burst).map(|_| b.next(Class::Input, present, Bytes::from_static(b"x"))).collect();
    send(&mut node, spent);
    let far = present.0 + 60 * 120;
    let room = budget.per_s as usize * 10;
    let n = 3 * room;
    let es: Vec<pe_seams::SignedEntry> =
        (0..n).map(|i| b.next(Class::Input, Frame(far + (i / 4) as u64), Bytes::from_static(b"x"))).collect();
    send(&mut node, es);
    let (waiting, shed) = (node.deferred_entries(), node.shed_entries());
    let bound = 2 * budget.burst as usize + room;
    eprintln!("sent {n} stamped 60 s ahead: {waiting} waiting, {shed} shed (bound {bound})");
    assert!(waiting <= bound, "{waiting} waiting, more than the bound {bound}: a far stamp bought queue room");
    assert!(shed > 0, "nothing shed");
}
