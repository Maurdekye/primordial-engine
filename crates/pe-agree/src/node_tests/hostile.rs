//! A hostile member (M2 S1 hardening, @item:primordial-engine/m2-s1-s3-agreement-at-3-8-players-open-internet-h):
//! no member's bytes can abort an honest replica, and within the fault model (t = floor((n-1)/3)) the honest members
//! still agree and stay live. The pe-agree analogue of the review's probe-d1, which made pe-session confirm an entry
//! that the chain's order later voided and then abort.
//!
//! The hostile member runs an honest node, but a share of what it sends is altered on the way out: bytes flipped,
//! cut or padded; or decoded, a field set to an edge value (0, `u64::MAX`, off by one, random) and signed again with
//! its own key, so the alteration passes the signature check and reaches the rules behind it. It also signs entries
//! of its own: governance payloads it has no right to (it is not an admin), malformed ones, forks, gaps filled late,
//! stamps at the edges and payloads at the size limit.

use super::*;
use crate::codec::{Wire, decode, encode};
use pe_seams::agree::{ChainHead, Outgoing};
use pe_seams::{Admit, ChainId, Entry, GovState, LEAVE, MAX_PAYLOAD, ROLE_ADMIN, Remove, RemoveReason, SignedEntry};

/// The hostile member's own crafted chain: entries it signs outside its node, and those it holds back to fill a gap
/// late.
pub(super) struct Hostile {
    pub(super) who: usize,
    /// Per mille of its outgoing messages altered.
    pub(super) rate: u64,
    builder: EntryBuilder,
    held: Vec<SignedEntry>,
    /// When it last crafted (ns): at most every 50 ms. Whether it has sent its payloads at the size limit (once).
    last_craft: i64,
    sent_large: bool,
    /// Errors honest members returned for its bytes (expected: they are faults, never panics).
    pub(super) refused: usize,
    pub(super) altered: usize,
    pub(super) crafted: usize,
    /// Which attacks it makes (diagnosis): bits 0-6 the crafted kinds, bit 7 altering its own messages.
    pub(super) kinds: u32,
    /// The targeted lateness attack, instead of the rest: every `.2` ms it signs one entry of its own stamped `.1`
    /// frames before the present and sends it to the members in `.0` only.
    pub(super) late_to: Option<(Vec<usize>, u64, i64)>,
    /// With `late_to`: it sends only for the first `.0` ms of every `.0 + .1` ms (v0.1.4, @engine-architect's attacker
    /// that pauses for a hold bucket to refill).
    pub(super) late_duty: Option<(i64, i64)>,
    /// With `late_duty`: its cycle starts this many ms later (two attackers taking turns).
    pub(super) late_phase: i64,
    /// With `late_to`: its stamps advance at 1/`.0` of real time from where they start (@fable-reviewer's slow-stamp
    /// attacker), and the stamp they started from.
    pub(super) late_slow: Option<u64>,
    late_s0: Option<u64>,
}

impl Hostile {
    pub(super) fn new(keys: &TestKeys, who: usize, rate: u64) -> Hostile {
        Hostile {
            who,
            rate,
            builder: EntryBuilder::new(keys, who),
            held: Vec::new(),
            last_craft: i64::MIN / 2,
            sent_large: false,
            refused: 0,
            altered: 0,
            crafted: 0,
            kinds: u32::MAX,
            late_to: None,
            late_duty: None,
            late_phase: 0,
            late_slow: None,
            late_s0: None,
        }
    }
}

impl Sim {
    fn wild(&mut self, v: u64) -> u64 {
        match self.rng.next() % 8 {
            0 => 0,
            1 => u64::MAX,
            2 => u64::MAX - 1,
            3 => v.wrapping_add(1),
            4 => v.wrapping_sub(1),
            5 => v.wrapping_add(self.rng.next() % 100_000),
            6 => 1 << 63,
            _ => self.rng.next(),
        }
    }

    fn hash(&mut self) -> Hash {
        let mut h = [0u8; 32];
        for c in h.chunks_mut(8) {
            c.copy_from_slice(&self.rng.next().to_le_bytes());
        }
        Hash(h)
    }

    /// A member's key, a stranger's, or the hostile member's own.
    fn some_key(&mut self) -> MemberKey {
        let n = self.nodes.len() as u64;
        match self.rng.next() % (n + 1) {
            k if k < n => self.keys.key(k as usize),
            _ => MemberKey(self.hash().0),
        }
    }

    fn twist_heads(&mut self, mut heads: Vec<ChainHead>) -> Vec<ChainHead> {
        match self.rng.next() % 6 {
            0 => heads.clear(),
            1 if !heads.is_empty() => {
                let h = heads[0];
                heads.extend(std::iter::repeat_n(h, 3));
            }
            2 => heads.reverse(),
            3 => {
                let line = self.base.line;
                let author = self.some_key();
                let chain = if self.rng.next().is_multiple_of(2) {
                    ChainId::new(line, author, self.hash().0)
                } else {
                    ChainId(self.hash())
                };
                heads.push(ChainHead { chain, author, seq: self.wild(1), entry: EntryRef(self.hash()) });
            }
            _ => {
                if let Some(k) = (!heads.is_empty()).then(|| (self.rng.next() % heads.len() as u64) as usize) {
                    match self.rng.next() % 3 {
                        0 => heads[k].seq = self.wild(heads[k].seq),
                        1 => heads[k].entry = EntryRef(self.hash()),
                        _ => heads[k].author = self.some_key(),
                    }
                }
            }
        }
        heads
    }

    fn twist_entry(&mut self, i: usize, e: &SignedEntry) -> SignedEntry {
        let mut x: Entry = e.entry.clone();
        match self.rng.next() % 7 {
            0 => x.stamp = Frame(self.wild(x.stamp.0)),
            1 => x.seq = self.wild(x.seq),
            2 => x.prev = if self.rng.next().is_multiple_of(2) { None } else { Some(EntryRef(self.hash())) },
            3 => x.nonce = Some(self.hash().0),
            4 => x.class = Class::Protocol,
            5 => x.payload = self.gov_payload(),
            _ => x.domain = pe_seams::DomainId(self.wild(x.domain.0)),
        }
        if x.author == self.keys.key(i) { self.builders[i].sign(x) } else { SignedEntry { entry: x, sig: e.sig } }
    }

    /// A governance payload the hostile member has no right to sign, or a malformed one.
    fn gov_payload(&mut self) -> Bytes {
        let key = self.some_key();
        match self.rng.next() % 9 {
            0 => Remove { key, reason: RemoveReason::Admin }.encode(),
            1 => Remove { key, reason: RemoveReason::Silent }.encode(),
            2 => Remove { key, reason: RemoveReason::Departed }.encode(),
            3 => Admit::new(key, ROLE_ADMIN).encode(),
            4 => Admit {
                held: Some(pe_seams::Held { role: u32::MAX, own: Some(u32::MAX) }),
                request: Bytes::from(vec![7; 300]),
                vouches: vec![Bytes::new(); 40],
                ..Admit::by(key, pe_seams::Relation::Confidant)
            }
            .encode(),
            5 => {
                // A truncated `Remove` or `Admit`.
                let full = if self.rng.next().is_multiple_of(2) {
                    Remove { key, reason: RemoveReason::Admin }.encode()
                } else {
                    Admit::new(key, 0).encode()
                };
                let n = (self.rng.next() % full.len() as u64) as usize;
                full.slice(..n)
            }
            6 => {
                let mut p = LEAVE.to_vec();
                p.push(0);
                Bytes::from(p)
            }
            7 => Bytes::from(GovState::genesis([(key, ROLE_ADMIN)]).encode()),
            _ => Bytes::from(vec![0xff; (self.rng.next() % 64) as usize]),
        }
    }

    fn twist_wire(&mut self, i: usize, w: Wire) -> Wire {
        match w {
            Wire::FetchEntries(mut v) => {
                match self.rng.next() % 3 {
                    0 => {
                        let r = v.first().copied().unwrap_or(EntryRef(self.hash()));
                        v.extend(std::iter::repeat_n(r, 500));
                    }
                    1 => v.extend((0..50).map(|_| EntryRef(self.hash()))),
                    _ => v.clear(),
                }
                Wire::FetchEntries(v)
            }
            Wire::Entries(v) => {
                let v = v.iter().map(|e| self.twist_entry(i, e)).collect();
                Wire::Entries(v)
            }
            Wire::FetchRange { author, chain, from_seq, count } => match self.rng.next() % 4 {
                0 => Wire::FetchRange { author: self.some_key(), chain, from_seq, count },
                1 => Wire::FetchRange { author, chain: ChainId(self.hash()), from_seq, count },
                2 => Wire::FetchRange { author, chain, from_seq: self.wild(from_seq), count },
                _ => Wire::FetchRange { author, chain, from_seq, count: self.wild(count as u64) as u32 },
            },
            // (v0.1.3 P2-3) A wild next-stamp frame or wild heads under the old signature, or a stale one again.
            Wire::Heads(mut h) => match self.rng.next() % 3 {
                0 => {
                    h.next = Frame(self.wild(h.next.0));
                    Wire::Heads(h)
                }
                1 => {
                    h.chains = self.twist_heads(h.chains);
                    Wire::Heads(h)
                }
                _ => Wire::Heads(h),
            },
            // (M2 F6) A promise proof with its announcement's next or its entry twisted.
            Wire::PromiseProof { mut heads, entry } => match self.rng.next() % 3 {
                0 => {
                    heads.next = Frame(self.wild(heads.next.0));
                    Wire::PromiseProof { heads, entry }
                }
                1 => Wire::PromiseProof { entry: self.twist_entry(i, &entry), heads },
                _ => Wire::PromiseProof { heads, entry },
            },
            // (M2 F1) Frames off the grid or far away, a stranger's signer, another root under the same revision.
            Wire::FrameSig(mut f) => match self.rng.next() % 4 {
                0 => {
                    f.frame = Frame(self.wild(f.frame.0));
                    Wire::FrameSig(f)
                }
                1 => {
                    f.signer = self.some_key();
                    Wire::FrameSig(f)
                }
                2 => {
                    f.root = self.hash();
                    Wire::FrameSig(f)
                }
                _ => Wire::FrameSig(f),
            },
            // (Regions, step 3d) Another frame, a stranger's signer, other contents under the same number.
            Wire::Statement(mut x) => {
                match self.rng.next() % 4 {
                    0 => x.stated.frame = Frame(self.wild(x.stated.frame.0)),
                    1 => x.signer = self.some_key(),
                    2 => x.stated.actions = self.hash(),
                    _ => {}
                }
                Wire::Statement(x)
            }
            // (Regions, step 3) Told where nobody tells anything: a fault, whatever is in it.
            w @ (Wire::Told { .. }
            | Wire::States(_)
            | Wire::FetchStates(_)
            | Wire::Sought(_)
            | Wire::Seen(_)
            | Wire::Numbered { .. }
            | Wire::FetchNumbers { .. }
            | Wire::Counts(_)
            | Wire::FetchActs(_)
            | Wire::FetchForAll { .. }
            | Wire::ForAll(_)
            | Wire::Acts(_)) => w,
            Wire::Progress { stepped, heads, mut lateness } => match self.rng.next() % 3 {
                0 => Wire::Progress { stepped: Frame(self.wild(stepped.0)), heads, lateness },
                1 => {
                    let heads = self.twist_heads(heads);
                    Wire::Progress { stepped, heads, lateness }
                }
                // (M2 F6) Wild lateness reports: a report on another chain, a huge lateness, a repeat.
                _ => {
                    for l in lateness.iter_mut() {
                        l.frames = self.wild(l.frames.unsigned_abs()) as i64;
                    }
                    if let Some(&l) = lateness.first() {
                        lateness.extend(std::iter::repeat_n(l, 16));
                    }
                    Wire::Progress { stepped, heads, lateness }
                }
            },
            // Scale fix 5.1's relay requests and relayed messages: passed on unchanged (the relay is off here).
            w @ (Wire::RelayFor { .. } | Wire::RelayRefused { .. }) => w,
        }
    }

    fn twist_bytes(&mut self, i: usize, b: &[u8]) -> Bytes {
        let mut v = b.to_vec();
        match self.rng.next() % 10 {
            0 if !v.is_empty() => {
                let k = (self.rng.next() % v.len() as u64) as usize;
                v[k] ^= 1 << (self.rng.next() % 8);
            }
            1 => v.truncate((self.rng.next() % (v.len() as u64 + 1)) as usize),
            2 => v.extend((0..self.rng.next() % 40).map(|x| x as u8)),
            _ => match decode(b) {
                Ok(w) => v = encode(&self.twist_wire(i, w)),
                Err(_) => v.push(0),
            },
        }
        Bytes::from(v)
    }

    /// An entry the hostile member crafts on its own chain: a governance payload, a fork, a gap filled late, a stamp
    /// at an edge or a payload at the size limit.
    fn craft(&mut self, i: usize) -> Vec<SignedEntry> {
        let present = self.clock.frame_at(HostTime(self.now)).map_or(0, |f| f.0);
        let Some(mut h) = self.hostile.take() else { return Vec::new() };
        if self.now - h.last_craft < 50 * MS {
            self.hostile = Some(h);
            return Vec::new();
        }
        if let Some((_, back, every_ms)) = h.late_to.clone() {
            if self.now - h.last_craft < every_ms * MS {
                self.hostile = Some(h);
                return Vec::new();
            }
            if let Some((on, off)) = h.late_duty
                && (self.now / MS - h.late_phase).rem_euclid(on + off) >= on
            {
                self.hostile = Some(h);
                return Vec::new();
            }
            h.last_craft = self.now;
            let base = present.saturating_sub(back);
            let stamp = match h.late_slow {
                Some(d) => {
                    let s0 = *h.late_s0.get_or_insert(base);
                    s0 + base.saturating_sub(s0) / d.max(1)
                }
                None => base,
            };
            let e = h.builder.next(Class::Input, Frame(stamp), Bytes::from_static(b"late"));
            h.crafted += 1;
            self.hostile = Some(h);
            return vec![e];
        }
        h.last_craft = self.now;
        let mut out = Vec::new();
        let kind = self.rng.next() % 7;
        if h.kinds & (1 << kind) == 0 {
            self.hostile = Some(h);
            return Vec::new();
        }
        match kind {
            0 => {
                let p = self.gov_payload();
                out.push(h.builder.next(Class::Protocol, Frame(present + 2), p));
            }
            1 => {
                // A fork: two entries at the same place in the chain.
                let mut fork = h.builder.clone();
                out.push(h.builder.next(Class::Input, Frame(present + 2), Bytes::from_static(b"a")));
                out.push(fork.next(Class::Input, Frame(present + 2), Bytes::from_static(b"b")));
            }
            2 => {
                // A gap: the next entry is held back and sent later, after the one past it (probe-d1's shape: the
                // held one is back-stamped, so it voids what follows once it arrives).
                let first = h.builder.next(Class::Input, Frame(present + 40), Bytes::from_static(b"held"));
                h.held.push(first);
                out.push(h.builder.next(Class::Input, Frame(present + 2), Bytes::from_static(b"past the gap")));
            }
            3 => out.append(&mut h.held),
            4 => {
                let stamp = match self.rng.next() % 4 {
                    0 => 0,
                    1 => u64::MAX,
                    2 => present + 100_000,
                    _ => present.saturating_sub(600),
                };
                out.push(h.builder.next(Class::Edit, Frame(stamp), Bytes::from_static(b"edge")));
            }
            5 if !h.sent_large => {
                h.sent_large = true;
                for n in [MAX_PAYLOAD, MAX_PAYLOAD + 1] {
                    out.push(h.builder.next(Class::Edit, Frame(present + 2), Bytes::from(vec![3; n])));
                }
            }
            _ => {
                let e = h.builder.next(Class::Input, Frame(present + 2), Bytes::from_static(b"plain"));
                out.push(e);
            }
        }
        h.crafted += out.len();
        self.hostile = Some(h);
        let _ = i;
        out
    }

    /// The hostile member's outgoing messages, altered and padded with what it crafts (`deliver_out`'s hook).
    pub(super) fn corrupt_out(&mut self, i: usize, out: Vec<Outgoing>) -> Vec<Outgoing> {
        let rate = self.hostile.as_ref().map_or(0, |h| if h.kinds & (1 << 7) != 0 { h.rate } else { 0 });
        let mut v = Vec::with_capacity(out.len() + 4);
        let mut altered = 0;
        for o in out {
            if self.rng.next() % 1000 >= rate {
                v.push(o);
                continue;
            }
            altered += 1;
            let bytes = self.twist_bytes(i, &o.bytes);
            v.push(Outgoing { to: o.to, lane: o.lane, bytes });
            // Sometimes the real one goes too: two versions of one message.
            if self.rng.next().is_multiple_of(3) {
                v.push(o);
            }
        }
        {
            let crafted = self.craft(i);
            if !crafted.is_empty() {
                let bytes = Bytes::from(encode(&Wire::Entries(crafted)));
                let only = self.hostile.as_ref().and_then(|h| h.late_to.as_ref().map(|t| t.0.clone()));
                for j in (0..self.nodes.len()).filter(|&j| j != i && only.as_ref().is_none_or(|t| t.contains(&j))) {
                    v.push(Outgoing { to: self.keys.key(j), lane: Lane::Action, bytes: bytes.clone() });
                }
            }
        }
        if let Some(h) = self.hostile.as_mut() {
            h.altered += altered;
        }
        v
    }

    /// The final log the given members report agrees, frame by frame, below their lowest final frame: each one's log
    /// of the lowest member's final cut (`entries_at` also serves pending entries, which members may hold differently).
    /// (M2 F6) Members `who` serve the same of the honest authors' (`who`'s) entries at every frame below `below`.
    /// The hostile member's own entries may differ between them (it equivocates and crafts), and with nothing final
    /// a cut no longer evens that out: the honest authors' entries are what must agree.
    fn assert_same_final_log_of(&self, who: &[usize], below: Frame) -> usize {
        let keys: Vec<MemberKey> = who.iter().map(|&i| self.keys.key(i)).collect();
        let mut count = 0;
        for f in 0..below.0 {
            let ids = |i: usize| {
                let n = &self.nodes[i];
                let v = n.entries_at(Frame(f)).map(|v| v.to_vec()).or_else(|| n.entries_spilled(Frame(f)));
                v.map(|v| v.iter().filter(|e| keys.contains(&e.entry.author)).map(|e| e.id()).collect::<Vec<_>>())
            };
            let a = ids(who[0]);
            for &i in &who[1..] {
                assert_eq!(a, ids(i), "members {} and {i} differ at frame {f}", who[0]);
            }
            count += a.map_or(0, |v| v.len());
        }
        count
    }
}

/// A sim of n members where member `h` is hostile at `rate` per mille, and is not an admin.
fn hostile_sim(n: u32, seed: u64, h: usize, rate: u64) -> Sim {
    hostile_sim_with(n, seed, h, rate, |_| {})
}

/// [`hostile_sim`] with each member's config changed by `f` as well.
fn hostile_sim_with(n: u32, seed: u64, h: usize, rate: u64, f: impl Fn(&mut NodeConfig)) -> Sim {
    let keys = TestKeys::new(seed, n);
    let hk = keys.key(h);
    let mut s = Sim::with(n, seed, |c| {
        c.genesis_gov = GovState::genesis(c.members.iter().map(|m| (*m, if *m == hk { 0 } else { ROLE_ADMIN })));
        f(c);
    });
    s.drive_protocol = true;
    s.hostile = Some(Hostile::new(&s.keys, h, rate));
    s
}

fn honest(n: u32, h: usize) -> Vec<usize> {
    (0..n as usize).filter(|&i| i != h).collect()
}

/// Within the fault model: one hostile member at n = 4 and 7. The honest members agree, finalize past 6 s of frames
/// within 30 s, and none of their own entries is voided. Under one hostile member, finality can stand still for 12 s
/// or more (pe-agree-one-hostile-member-at-n-4-can-stall-the; about 4% of seeds are under 6 s of frames at 8 s, on
/// main as on any change that shifts the message count), so the progress bar here is an interim one: a regression in
/// progress shows in [`hostile_progress_over_160_seeds`], not in these six seeds.
#[test]
fn a_hostile_member_cannot_abort_split_or_stall_the_honest_members() {
    for (n, seeds) in [(4u32, 1..=4u64), (7, 1..=2)] {
        for seed in seeds {
            let h = (seed as usize) % n as usize;
            let mut s = hostile_sim(n, seed, h, 300);
            let who = honest(n, h);
            let low = |s: &Sim| who.iter().map(|&i| s.final_frame(i)).min().unwrap();
            // (M2 F6) The hostile member can hold the settled frame (note 3, as a silent member does); what it can't do
            // is abort an honest member or make two of them serve the honest authors' entries differently.
            let until = 8_000;
            s.run(until);
            let count = s.assert_same_final_log_of(&who, Frame(60 * 6));
            let low = low(&s);
            let hs = s.hostile.as_ref().unwrap();
            println!(
                "n {n} seed {seed} hostile {h}: final frame {low:?} at {until} ms, {count} final entries; altered {} crafted {} \
                 refused {}",
                hs.altered, hs.crafted, hs.refused
            );
            assert!(hs.altered > 100 && hs.refused > 0, "the hostile member hardly acted");
            // Each honest member signs 20 entries a second: at least 5 s of them, served alike, below 6 s.
            assert!(count >= who.len() * 100, "n {n} seed {seed}: only {count} honest entries served below 6 s");
            for &i in &who {
                let mine: Vec<_> = s
                    .voids(i)
                    .into_iter()
                    .filter(|v| s.submitted.iter().enumerate().any(|(j, sub)| j != h && sub.contains(&v.0)))
                    .collect();
                assert!(mine.is_empty(), "n {n} seed {seed}: member {i} voided honest entries: {mine:?}");
            }
        }
    }
}

/// The regression check for progress under one hostile member (until the stall ticket is fixed, a pe-agree change
/// that shifts the message count quotes these numbers against main's): over 160 seeds (n = 4 seeds 1-120, n = 7 seeds
/// 1-40), how many are under 6 s of frames at 8 s, and each seed's longest stand-still of the honest members' final
/// frame within 20 s, sampled every 100 ms from their first final cut. A stand-still still running at 20 s is printed
/// with a `+`: it is a lower bound, not a finished stall. Release: a few minutes.
/// `cargo test --release -p pe-agree --lib -- --ignored --nocapture hostile_progress_over_160_seeds`
#[test]
#[ignore = "a 160-seed sweep for a landing's numbers (release, minutes), not a pass/fail row"]
fn hostile_progress_over_160_seeds() {
    for (n, seeds) in [(4u32, 1..=120u64), (7, 1..=40)] {
        let mut rows = Vec::new();
        for seed in seeds {
            let h = (seed as usize) % n as usize;
            let mut s = hostile_sim(n, seed, h, 300);
            let who = honest(n, h);
            let (mut at_8s, mut last, mut since, mut longest) = (0, 0, None::<i64>, 0i64);
            for t in (100..=20_000i64).step_by(100) {
                s.run(t);
                let low = who.iter().map(|&i| s.final_frame(i).0).min().unwrap();
                if t == 8_000 {
                    at_8s = low;
                }
                if low > last {
                    last = low;
                    since = Some(t);
                } else if let Some(from) = since {
                    longest = longest.max(t - from);
                }
            }
            // Still standing at the window's end: the figure is a floor.
            let open = since.is_some_and(|from| longest > 0 && 20_000 - from == longest);
            rows.push((seed, at_8s, longest, open));
        }
        let under = rows.iter().filter(|(_, at, _, _)| *at < 360).count();
        let ms = |l: i64, open: bool| format!("{l}{}", if open { "+" } else { "" });
        let mut worst: Vec<(i64, u64, bool)> = rows.iter().map(|(seed, _, l, open)| (*l, *seed, *open)).collect();
        worst.sort_unstable_by(|a, b| b.cmp(a));
        let worst: Vec<String> =
            worst[..8].iter().map(|(l, seed, open)| format!("({} ms, {seed})", ms(*l, *open))).collect();
        let rows: Vec<String> =
            rows.iter().map(|(seed, at, l, open)| format!("({seed}, {at}, {})", ms(*l, *open))).collect();
        println!(
            "n {n}: {under} of {} seeds under 360 at 8 s; longest stand-still, worst first: {}",
            rows.len(),
            worst.join(" ")
        );
        println!("n {n}: (seed, final at 8 s, longest stand-still ms) {}", rows.join(" "));
    }
}

/// What the honest members `who` show over `ms`: their lowest final frame's longest stand-still, sampled every 100 ms
/// from 1 s on (a first final cut comes well inside it), so a stall before any final cut counts; that frame at the
/// end; and the p50 and p95 of (present - that frame), in frames, over the same samples.
struct Progress {
    longest_ms: i64,
    last: u64,
    p50: u64,
    p95: u64,
    /// Each member's floored proposals at 2 s (the start: lags begin at `cut_lag_s` before samples come).
    floored_at_2s: Vec<u64>,
    /// The longest stand-still from 6 s on, past the start.
    longest_after_6s: i64,
    /// From 6 s on, the time the lowest final frame had stood still for more than a second, summed (v0.1.4,
    /// @engine-architect's duty bound).
    still_total_after_6s: i64,
    /// The 100 ms steps at which the lowest final frame had stood still for more than a second (ms).
    still_steps: Vec<i64>,
}

impl Progress {
    /// The time stood still past a second after `t0` (ms).
    fn still_after(&self, t0: i64) -> i64 {
        100 * self.still_steps.iter().filter(|&&t| t > t0).count() as i64
    }
}

fn progress(s: &mut Sim, who: &[usize], ms: i64) -> Progress {
    progress_watched(s, who, ms, |_, _| {})
}

/// [`progress`], with `watch` called after every 100 ms step (the sim and the time in ms).
fn progress_watched(s: &mut Sim, who: &[usize], ms: i64, mut watch: impl FnMut(&Sim, i64)) -> Progress {
    let (mut last, mut since, mut longest, mut behind) = (0u64, 1_000i64, 0i64, Vec::new());
    let mut still_steps = Vec::new();
    let mut floored_at_2s = Vec::new();
    let mut after_6s = 0i64;
    let mut still_total = 0i64;
    for t in (100..=ms).step_by(100) {
        s.run(t);
        watch(s, t);
        if t == 2_000 {
            floored_at_2s = s.nodes.iter().map(|n| n.floored()).collect();
        }
        let low = who.iter().map(|&i| s.final_frame(i).0).min().unwrap();
        if low > last {
            last = low;
            since = t.max(1_000);
        } else if t > since {
            longest = longest.max(t - since);
            if t - since > 1_000 {
                still_steps.push(t);
            }
            if t > 6_000 {
                after_6s = after_6s.max(t - since.max(6_000));
                if t - since > 1_000 {
                    still_total += 100;
                }
            }
        }
        if t >= 1_000 {
            let present = s.clock.frame_at(HostTime(s.now)).map_or(0, |f| f.0);
            behind.push(present.saturating_sub(low));
        }
    }
    behind.sort_unstable();
    let at = |q: usize| behind.get((behind.len() * q / 100).min(behind.len().saturating_sub(1))).copied().unwrap_or(0);
    Progress {
        longest_ms: longest,
        last,
        p50: at(50),
        p95: at(95),
        floored_at_2s,
        longest_after_6s: after_6s,
        still_total_after_6s: still_total,
        still_steps,
    }
}

/// (v0.1.3) A member's cut lag follows how late the entries it receives arrive, and one author's entries move it. A
/// member that sends entries stamped 1.5 s back to two of the three honest members only, four times a second, held
/// their lag at the 1 s cap while the third stayed near none. Each high-lag leader after a low-lag one then had no cut
/// above the parent and its view timed out; at n = 4 such views alternated with certified ones, and the two-chain rule
/// committed nothing for up to 25 s in a minute (50 s in five) [V]. The leader's cut floor (agreement.md 3): lag moves
/// a cut back no further than the first grid frame above its parent. With no attack the floor is taken only at the start
/// (once a member, while its lag is still `cut_lag_s` before samples come), never after 2 s, and the honest members
/// never stand still past 0.1 s. Under the attack as here (90 frames back), never past 2 s from 6 s on; at 60-75 frames
/// back the backlog cap holds the targets far longer, floor or no floor (agreement.md 3), which this row doesn't cover.
/// Before that, the attacker's stale chain,
/// claimed ahead of what the targets hold, holds their cuts at the backlog cap until its halving memory lets the chain
/// go (agreement.md 3, the outage rule): a wait at the start, 4.4-6.5 s [V], printed and left to that rule. The halving
/// memory lapses after `halving_keep_s` (300 s), so an attacker gets that wait again about once per `halving_keep_s` [I]
/// (@fable-reviewer). Printed beside it
/// (the floor's cost, @engine-architect and @fable-reviewer): floored proposals, floor-spared views, honest entries
/// made final late, and how far finality trails the present.
#[test]
fn stale_stamps_to_some_members_cannot_stall_finality() {
    let (n, h, ms) = (4u32, 2usize, 30_000i64);
    for (attack, seeds) in [(false, vec![1u64, 90]), (true, vec![1, 3, 4, 90])] {
        for seed in seeds {
            let mut s = hostile_sim(n, seed, h, 0);
            {
                let hs = s.hostile.as_mut().unwrap();
                hs.kinds = 0;
                if attack {
                    hs.late_to = Some((vec![0, 1], 90, 250));
                }
            }
            // (M2 F6, the coordinator's ruling on the hostile fork) The attacker signs its stale entries on its own
            // node's chain, and that node signs nothing else, so the row tests stale stamps alone. With its node
            // inputting as well, the two forked the chain, and since a fork's branches reach every member, a recorded
            // equivocator holds h until an admin kicks it, as ruled.
            if attack {
                s.every_ms[h] = 0;
            }
            let who = honest(n, h);
            let p = progress(&mut s, &who, ms);
            let lags: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].cut_lag_frames()).collect();
            let floored: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].floored()).collect();
            let spared: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].floor_spared()).collect();
            let late: u64 = who.iter().map(|&a| s.nodes[0].late_finals(&s.keys.key(a))).sum();
            println!(
                "attack {attack} seed {seed}: longest stand-still {} ms ({} ms from 6 s), final {} at {ms} ms, \
                 behind p50 {} p95 {} frames, lags {lags:?}, floored {floored:?}, floor-spared {spared:?}, honest \
                 entries final late at member 0: {late}",
                p.longest_ms, p.longest_after_6s, p.last, p.p50, p.p95
            );
            if attack {
                assert!(lags[0] > 3 * lags[3], "seed {seed}: the attack didn't move member 0's lag: {lags:?}");
            } else {
                assert_eq!(floored, p.floored_at_2s, "seed {seed}: the floor taken after 2 s with no attack");
            }
            // Under the attack the start-up wait is the backlog cap's (the outage rule), printed above, not bounded here.
            if !attack {
                assert!(p.longest_ms <= 2_000, "seed {seed}: stood still {} ms", p.longest_ms);
            }
            assert!(p.longest_after_6s <= 2_000, "attack {attack} seed {seed}: from 6 s, {} ms", p.longest_after_6s);
            assert!(p.last >= 60 * 27, "attack {attack} seed {seed}: final only {} at {ms} ms", p.last);
        }
    }
}

/// The longest the honest members may stand still under the targeted stale-stamp attack, start-up included: the bound
/// the vote's hold bucket kept (agreement.md 3, v0.1.4; the measured worst then, 8.5 s at back 60 on ~100 ms links,
/// seed 4 [V], plus a margin). (M2 F6) The bucket went with the vote; the bound stays.
const STALE_STILL_MS: i64 = 10_000;

/// One cell of the targeted stale-stamp attack (n = 4, member 2 sends one entry stamped `back` frames behind the
/// present to members 0 and 1 only, every 250 ms): `slow` puts every link at about 100 ms, `edit` sets the attacker's
/// other modes. Returns the honest members' progress over `ms`.
fn stale_cell(back: u64, slow: bool, seed: u64, ms: i64, edit: impl FnOnce(&mut Hostile)) -> Progress {
    let (n, h) = (4u32, 2usize);
    let mut s = hostile_sim(n, seed, h, 0);
    // (M2 F6, as 79578e833 for the stale row) The attacker signs its stale entries on its own node's chain, and that
    // node signs nothing else, so the cell tests stale stamps alone and not a fork.
    s.every_ms[h] = 0;
    {
        let hs = s.hostile.as_mut().unwrap();
        hs.kinds = 0;
        hs.late_to = Some((vec![0, 1], back, 250));
        edit(hs);
    }
    if slow {
        s.delay = vec![(95, 105); n as usize];
    }
    progress_watched(&mut s, &honest(n, h), ms, |_, _| {})
}

/// One burst and no more: the longest stand-still from the start (the start-up and one burst) within
/// [`STALE_STILL_MS`], and from 6 s on at most a second stood still in all, so a hold regained later shows
/// (@fable-reviewer). (The F6 cleanup) Under the vote the second bound started a second after the attack's hold buckets
/// had all emptied; no bucket empties on M2, so it starts at 6 s, as it did then for a bucket that never emptied.
fn assert_one_burst(p: &Progress, what: &str) {
    assert!(p.longest_ms <= STALE_STILL_MS, "{what}: stood still {} ms", p.longest_ms);
    let after = p.still_after(6_000);
    assert!(after <= 1_000, "{what}: stood still {after} ms (past 1 s) from 6 s");
}

fn print_cell(what: &str, back: u64, slow: bool, seed: u64, p: &Progress) {
    println!(
        "{what} back {back} links {} seed {seed}: longest stand-still {} ms, {} ms from 6 s, {} ms stood still (past \
         1 s) from 6 s, final {}",
        if slow { "~100 ms" } else { "default" },
        p.longest_ms,
        p.longest_after_6s,
        p.still_total_after_6s,
        p.last
    );
}

/// v0.1.4 (@shader-lang's back-stamp sweep, @fable-reviewer's prediction): the targeted stale-stamp attack at the
/// back-stamps that stalled the honest members longest. Before the hold bucket, the attacker's chain, claimed ahead of
/// what the targets hold, held their backlog cap at the parent for as long as it kept sending: each delivery filled the
/// wait (so no halving), counted as draining, and lifted the chain back within the lag cap of the parent (so the
/// far-below clock was forgotten) [V, world-chunks' trace: 0.2-13.4 s at 120 frames on ~100 ms links]. From 6 s on the
/// honest members stood still 8-24 s at 60-75 frames on the default links, and at 90 frames on ~100 ms links nothing
/// went final at all. Now each author's time holding a leader's cap at the parent comes from a bucket. One hostile
/// author, attacking from the session's start.
#[test]
#[cfg_attr(debug_assertions, ignore = "eight 30 s runs of four members: release (--include-ignored)")]
fn stale_stamps_at_any_back_stamp_hold_a_target_no_longer_than_its_bucket() {
    for (back, slow) in [(60u64, false), (75, false), (90, true), (120, true)] {
        for seed in [1u64, 3] {
            let p = stale_cell(back, slow, seed, 30_000, |_| {});
            print_cell("STALE", back, slow, seed, &p);
            assert_one_burst(&p, &format!("back {back} slow {slow} seed {seed}"));
        }
    }
}

/// The cells the vote's hold bucket alone made worse (its lockout's red, v0.1.4): at 20 and 30 frames back the
/// attacker's chain held the cut at the parent only now and then, and without the lockout the honest members stood
/// still 1.6-6 s at a time once a refilled bucket held again [V]. (M2 F6; renamed in the F6 cleanup, from
/// `after_an_empty_a_refilled_bucket_holds_nothing_at_the_parent`) No cut has a parent now and the bucket is gone; the
/// cells stay a guard: one burst at most.
#[test]
#[cfg_attr(debug_assertions, ignore = "three 30 s runs of four members: release (--include-ignored)")]
fn the_back_20_and_30_attackers_stand_the_honest_members_still_once_at_most() {
    for (back, seed) in [(20u64, 1u64), (20, 3), (30, 1)] {
        let p = stale_cell(back, false, seed, 30_000, |_| {});
        print_cell("LOCKOUT", back, false, seed, &p);
        assert_one_burst(&p, &format!("back {back} seed {seed}"));
    }
}

/// The end of a lockout (@fable-reviewer), as it was under the vote: after `halving_keep_s` the author's claims held at
/// or below the parent again, with a full bucket, so an attacker that persisted got one episode per `halving_keep_s`.
/// (M2 F6; renamed in the F6 cleanup, from `a_persistent_attacker_gets_one_episode_per_lockout`) No cut has a leader's
/// cap or a parent now, and the bucket and its lockout are gone; h passes the attacker's stale entries as the fault
/// rule judges them. What stays is the bound: the back-20 attacker for 60 s, with `halving_keep_s` at 10 s, stands the
/// honest members still past a second nowhere [V: longest 200 ms, no stand-still past 1 s].
#[test]
#[cfg_attr(debug_assertions, ignore = "a 60 s run of four members: release (--include-ignored)")]
fn a_persistent_back_20_attacker_never_stands_the_honest_members_still() {
    let (n, h) = (4u32, 2usize);
    let mut s = hostile_sim_with(n, 1, h, 0, |c| c.halving_keep_s = 10.0);
    let hs = s.hostile.as_mut().unwrap();
    hs.kinds = 0;
    hs.late_to = Some((vec![0, 1], 20, 250));
    let p = progress_watched(&mut s, &honest(n, h), 60_000, |_, _| {});
    println!(
        "LOCKOUT END back 20 seed 1, halving_keep_s 10 s, 60 s: longest {} ms; steps stood still past 1 s {:?}",
        p.longest_ms, p.still_steps
    );
    assert!(p.longest_ms <= 1_000, "a stand-still of {} ms", p.longest_ms);
    assert!(p.still_steps.is_empty(), "stood still past a second at {:?} ms", p.still_steps);
}

/// The whole sweep (@shader-lang's back.log): back-stamps 20-120 frames, default and ~100 ms links, four seeds. The
/// integration job runs it.
#[test]
#[ignore = "56 runs of 30 s: run with --include-ignored in release"]
fn stale_stamp_sweep_at_every_back_stamp_and_link() {
    for slow in [false, true] {
        for back in [20u64, 30, 45, 60, 75, 90, 120] {
            for seed in [1u64, 3, 4, 90] {
                let p = stale_cell(back, slow, seed, 30_000, |_| {});
                print_cell("SWEEP", back, slow, seed, &p);
                assert_one_burst(&p, &format!("back {back} slow {slow} seed {seed}"));
            }
        }
    }
}

/// @engine-architect's attacker that pauses: it sends entries stamped `back` frames behind for 7 s, goes quiet for 6 s
/// and repeats, for 60 s. Under the vote it regained no hold after its start-up burst. (M2 F6, the coordinator's
/// ruling (a)) Its first stale entry breaks its stamping promise, and a breaker's horizon counts its real entries alone
/// (@engine-architect's rule (a)), so in each quiet phase it holds h at its last stale stamp, as any silent member
/// does until an admin kicks it [V: 6.2 s stand-stills at back 75, seed 1]. What M2 promises, per cell: every honest
/// member raises `BrokenPromise` for it; every stand-still past a second lies in one of its quiet phases (or the
/// second after one), with every honest member's `horizon_holder` naming it; and h moves within about a second of
/// its resuming, so nothing stands still past a second outside a quiet phase.
#[test]
#[cfg_attr(debug_assertions, ignore = "four 60 s runs of four members: release (--include-ignored)")]
fn a_promise_breaker_that_pauses_holds_h_only_while_quiet_and_is_named() {
    use pe_seams::EntrySource;
    let (on, off) = (7_000i64, 6_000i64);
    // A quiet phase, with the second after it, as the stand-stills may run on until its next entry links.
    let in_quiet = |t: i64| {
        let c = t.rem_euclid(on + off);
        c > on || (t >= on + off && c <= 1_000)
    };
    for (back, slow) in [(75u64, false), (90, true)] {
        for seed in [1u64, 3] {
            let (n, h) = (4u32, 2usize);
            let mut s = hostile_sim(n, seed, h, 0);
            s.every_ms[h] = 0;
            {
                let hs = s.hostile.as_mut().unwrap();
                hs.kinds = 0;
                hs.late_to = Some((vec![0, 1], back, 250));
                hs.late_duty = Some((on, off));
            }
            if slow {
                s.delay = vec![(95, 105); n as usize];
            }
            let who = honest(n, h);
            let a = s.keys.key(h);
            let mut holders: BTreeMap<i64, Vec<Option<MemberKey>>> = BTreeMap::new();
            let p = progress_watched(&mut s, &who, 60_000, |s, t| {
                holders.insert(t, who.iter().map(|&i| s.nodes[i].horizon_holder().map(|(k, _)| k)).collect());
            });
            print_cell("PAUSING", back, slow, seed, &p);
            let what = format!("back {back} slow {slow} seed {seed}");
            for &i in &who {
                let broke =
                    s.events[i].iter().any(|e| matches!(e, AgreeEvent::BrokenPromise { author, .. } if *author == a));
                assert!(broke, "{what}: member {i} raised no BrokenPromise for the attacker");
            }
            let outside: Vec<i64> = p.still_steps.iter().copied().filter(|&t| t > 6_000 && !in_quiet(t)).collect();
            assert!(outside.is_empty(), "{what}: stood still past a second outside a quiet phase at {outside:?} ms");
            for &t in p.still_steps.iter().filter(|&&t| t > 6_000) {
                let named = holders[&t].iter().all(|k| *k == Some(a));
                assert!(named, "{what}: at {t} ms h is held by {:?}, not the attacker", holders[&t]);
            }
            assert!(p.longest_ms <= off + 2_000, "{what}: stood still {} ms", p.longest_ms);
        }
    }
}

/// @fable-reviewer's slow-stamp attacker: its stamps start 30 frames back and advance at a half and a tenth of real
/// time, so its chain falls ever further behind. A guard: it stands nobody still with or without the bucket (at most
/// 0.2 s from 6 s [V]).
#[test]
#[cfg_attr(debug_assertions, ignore = "eight 30 s runs of four members: release (--include-ignored)")]
fn stamps_advancing_slower_than_real_time_regain_no_hold() {
    for d in [2u64, 10] {
        for slow in [false, true] {
            for seed in [1u64, 3] {
                let p = stale_cell(30, slow, seed, 30_000, |h| h.late_slow = Some(d));
                print_cell(&format!("SLOW 1/{d}"), 30, slow, seed, &p);
                assert_one_burst(&p, &format!("1/{d} slow {slow} seed {seed}"));
            }
        }
    }
}

/// Two hostile members at n = 7 (5 and 6, neither an admin), each running the targeted stale-stamp attack at the same
/// targets. With `period` set they take turns: 5 sends for `period` ms and goes quiet for `period` ms, and 6 does the
/// opposite, so each could hold while the other's bucket refills (@fable-reviewer: at a refill of half, two authors
/// could hold the cap between them all the time). Returns the progress over `ms`; per honest member, each attacker's
/// empties; whether every honest member raised `BrokenPromise` for both attackers; and the still steps past 6 s at
/// which some honest member's `horizon_holder` wasn't an attacker. (M2 F6) The attackers' nodes sign nothing else, so
/// the cell tests stale stamps and not forks (as `stale_cell`).
fn two_hostile_cell(
    seed: u64,
    targets: &[usize],
    back: u64,
    slow: bool,
    period: Option<i64>,
    ms: i64,
) -> (Progress, bool, Vec<i64>) {
    let (n, a, b) = (7u32, 5usize, 6usize);
    let keys = TestKeys::new(seed, n);
    let (ka, kb) = (keys.key(a), keys.key(b));
    let mut s = Sim::with(n, seed, |c| {
        c.genesis_gov =
            GovState::genesis(c.members.iter().map(|m| (*m, if *m == ka || *m == kb { 0 } else { ROLE_ADMIN })));
    });
    s.drive_protocol = true;
    s.every_ms[a] = 0;
    s.every_ms[b] = 0;
    let attacker = |who: usize, phase: i64| {
        let mut h = Hostile::new(&s.keys, who, 0);
        h.kinds = 0;
        h.late_to = Some((targets.to_vec(), back, 250));
        if let Some(p) = period {
            h.late_duty = Some((p, p));
            h.late_phase = phase;
        }
        h
    };
    let (ha, hb) = (attacker(a, 0), attacker(b, period.unwrap_or(0)));
    s.hostile = Some(ha);
    s.hostile2 = Some(hb);
    if slow {
        s.delay = vec![(95, 105); n as usize];
    }
    let who: Vec<usize> = (0..5).collect();
    let mut holders: BTreeMap<i64, Vec<Option<MemberKey>>> = BTreeMap::new();
    let p = progress_watched(&mut s, &who, ms, |s, t| {
        use pe_seams::EntrySource;
        holders.insert(t, who.iter().map(|&i| s.nodes[i].horizon_holder().map(|(k, _)| k)).collect());
    });
    let broke = |i: usize, k: MemberKey| {
        s.events[i].iter().any(|e| matches!(e, AgreeEvent::BrokenPromise { author, .. } if *author == k))
    };
    let all_broke = who.iter().all(|&i| broke(i, ka) && broke(i, kb));
    let attacker_held = |k: &Option<MemberKey>| *k == Some(ka) || *k == Some(kb);
    let unnamed =
        (p.still_steps.iter().copied()).filter(|&t| t > 6_000 && !holders[&t].iter().all(attacker_held)).collect();
    (p, all_broke, unnamed)
}

/// Two hostile authors at n = 7, at once or taking turns (6.5 s and 8 s). Under the vote most shapes were guards
/// (at most 0.2 s from 6 s [V], a scan of 96 shapes) and one stalled without the bucket (four of five targeted, 120
/// back on ~100 ms links, seed 4: 15.9 s). (M2 F6, the coordinator's ruling (a)) Each attacker breaks its stamping
/// promise with its first stale entry, and a breaker's horizon counts its real entries alone, so while one is quiet
/// it holds h, as any silent member does until an admin kicks it [V: 6.7 s at period 6.5 s]. So: sending at once
/// (`period` None), one burst at most, as before; taking turns, every honest member raises `BrokenPromise` for both,
/// every stand-still past a second from 6 s has an attacker as every honest member's `horizon_holder`, and none is
/// longer than a quiet phase plus 2 s.
#[test]
#[ignore = "n = 7, 60 s runs: release (--include-ignored)"]
fn two_hostile_authors_at_n_7_from_the_start_stand_members_still_one_burst_at_most() {
    let mut worst = 0i64;
    let mut shapes = Vec::new();
    for targets in [&[0usize, 1][..], &[0, 1, 2]] {
        for (back, slow) in [(75u64, false), (90, true)] {
            for seed in [1u64, 3] {
                shapes.push((targets, back, slow, seed));
            }
        }
    }
    shapes.push((&[0, 1, 2, 3], 120, true, 4));
    for (targets, back, slow, seed) in shapes {
        for period in [None, Some(6_500i64), Some(8_000)] {
            let (p, all_broke, unnamed) = two_hostile_cell(seed, targets, back, slow, period, 60_000);
            println!(
                "TWO targets {targets:?} back {back} links {} period {period:?} seed {seed}: longest {} ms, {} ms from \
                 6 s, final {}",
                if slow { "~100 ms" } else { "default" },
                p.longest_ms,
                p.longest_after_6s,
                p.last
            );
            let what = format!("targets {targets:?} back {back} period {period:?} seed {seed}");
            match period {
                None => assert_one_burst(&p, &what),
                Some(q) => {
                    assert!(all_broke, "{what}: an honest member raised no BrokenPromise for an attacker");
                    assert!(unnamed.is_empty(), "{what}: stood still with h held by no attacker at {unnamed:?} ms");
                    assert!(p.longest_ms <= q + 2_000, "{what}: stood still {} ms", p.longest_ms);
                }
            }
            worst = worst.max(p.longest_after_6s);
        }
    }
    println!("TWO worst from 6 s: {worst} ms");
}

/// One member slow to everyone, both ways (@fable-reviewer's row 5; the user's mixed connections): member 3's links to
/// and from the other three are 250-300 ms slower. Its lag is genuinely high; when it leads after a low-lag leader the
/// floor has it name a frame just above the parent with heads its whole delay old, so the others' entries in that
/// stretch become final late. Bounded: the stand-still; printed: floored proposals, floor-spared views, entries final
/// late by author, how far finality trails.
#[test]
fn a_member_slow_to_everyone_keeps_finality_moving() {
    let n = 4u32;
    for seed in [1u64, 2, 3] {
        let mut s = Sim::new(n, seed);
        s.slow_links = (0..3).flat_map(|i| [(3, i, 250, 50), (i, 3, 250, 50)]).collect();
        let who: Vec<usize> = (0..n as usize).collect();
        let p = progress(&mut s, &who, 60_000);
        let lags: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].cut_lag_frames()).collect();
        let floored: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].floored()).collect();
        let spared: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].floor_spared()).collect();
        let late: Vec<u64> = (0..n as usize).map(|a| s.nodes[0].late_finals(&s.keys.key(a))).collect();
        println!(
            "slow member seed {seed}: longest stand-still {} ms, final {}, behind p50 {} p95 {} frames, lags \
             {lags:?}, floored {floored:?}, floor-spared {spared:?}, entries final late at member 0 by author {late:?}",
            p.longest_ms, p.last, p.p50, p.p95
        );
        assert!(p.longest_ms <= 2_000, "seed {seed}: stood still {} ms", p.longest_ms);
    }
}

/// Honest slow links into some members only (@fable-reviewer's red 4): no attacker, but member 2's links to members 0
/// and 1 are about a second slow one way. Their lag doesn't rise [V]: member 2's entries reach them sooner by fetch
/// (heads in votes, from member 3), and a fetched entry is no lateness sample. So honest links don't reproduce the
/// attack's alternation here, with or without the floor; the row bounds the stand-still and prints the floor's cost
/// (floored proposals, entries final late, how far finality trails).
#[test]
fn slow_links_to_some_members_cannot_stall_finality() {
    let n = 4u32;
    for seed in [1u64, 2, 3] {
        let mut s = Sim::new(n, seed);
        s.slow_links = vec![(2, 0, 900, 100), (2, 1, 900, 100)];
        let who: Vec<usize> = (0..n as usize).collect();
        let p = progress(&mut s, &who, 30_000);
        let lags: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].cut_lag_frames()).collect();
        let floored: Vec<u64> = (0..n as usize).map(|i| s.nodes[i].floored()).collect();
        let late: Vec<u64> = (0..n as usize).map(|a| s.nodes[3].late_finals(&s.keys.key(a))).collect();
        println!(
            "slow links seed {seed}: longest stand-still {} ms, final {}, behind p50 {} p95 {} frames, lags {lags:?}, \
             floored {floored:?}, entries final late at member 3 by author {late:?}",
            p.longest_ms, p.last, p.p50, p.p95
        );
        assert!(p.longest_ms <= 2_000, "seed {seed}: stood still {} ms", p.longest_ms);
    }
}

/// Outside the fault model (n = 2 and 3, where t = 0): agreement may stop, but no member's bytes abort a replica.
#[test]
fn a_hostile_member_never_aborts_a_replica_at_two_or_three() {
    for n in [2u32, 3] {
        for seed in 1..=3u64 {
            let h = (seed as usize) % n as usize;
            let mut s = hostile_sim(n, seed, h, 500);
            s.run(5_000);
            let hs = s.hostile.as_ref().unwrap();
            println!(
                "n {n} seed {seed} hostile {h}: final frames {:?}; altered {} crafted {} refused {}",
                (0..n as usize).map(|i| s.final_frame(i)).collect::<Vec<_>>(),
                hs.altered,
                hs.crafted,
                hs.refused
            );
            assert!(hs.altered > 50);
        }
    }
}

/// (M2 F6, @engine-architect's (a) on the hole scenario; the coordinator's ruling) A faulty author's announcement that
/// an entry this member holds contradicts doesn't carry h past the hole. n = 3 (seed 696): member 2 sends no input, so
/// its node announces its old head while its stepped frame, its announced next, moves on. Member 1 hitches, holding h
/// at node 0. Meanwhile a twin of member 2's chain signs three entries at s, s + 1 and s + 2, all below member 2's
/// announced next, and node 0 is handed the first and the third (the second withheld). Node 0 raises one
/// `BrokenPromise` for member 2 and keeps h at or below s once member 1 is back; handed the second, it serves all three.
/// Red before: member 2's announcement raised h past s + 2 over the hole.
#[test]
fn a_contradicted_announcement_does_not_carry_h_past_the_hole() {
    let mut s = Sim::new(3, 696);
    s.run(1_000);
    s.every_ms[2] = 0;
    let t = s.now / MS;
    s.run(t + 300);
    let t = s.now / MS;
    s.hitch = Some((1, t, t + 1_000));
    s.run(t + 500);
    let k2 = s.keys.key(2);
    let h0 = pe_seams::EntrySource::horizon(&s.nodes[0]).expect("an h");
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let st = Frame(h0.0.max(present.0.saturating_sub(10)) + 1);
    assert!(st.0 + 2 < present.0, "s {st:?} below the present {present:?}");
    let mut twin = s.builders[2].clone();
    let lie: Vec<SignedEntry> =
        (0..3).map(|i| twin.next(Class::Input, Frame(st.0 + i), Bytes::from(vec![9u8; 8]))).collect();
    for e in [&lie[0], &lie[2]] {
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e.clone()])));
        s.nodes[0].receive(k2, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    }
    let t = s.now / MS;
    s.run(t + 1_500);
    let h = pe_seams::EntrySource::horizon(&s.nodes[0]).expect("an h");
    let broken: Vec<&AgreeEvent> =
        s.events[0].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { author, .. } if *author == k2)).collect();
    eprintln!("s {st:?}, present {present:?}: node 0's h {h:?}; {} broken promise(s)", broken.len());
    assert!(h <= st, "node 0's h {h:?} passed the hole above s {st:?}");
    assert_eq!(broken.len(), 1, "one BrokenPromise for member 2: {broken:?}");
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![lie[1].clone()])));
    s.nodes[0].receive(k2, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 200);
    let chain = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    assert_eq!(s.nodes[0].linked_seq(&chain), lie[2].entry.seq, "the hole filled: all three linked");
    for e in &lie {
        let served = s.nodes[0].entries_at(e.entry.stamp).unwrap_or(&[]).iter().any(|x| x.id() == e.id());
        assert!(served, "the late entry at {:?} is served", e.entry.stamp);
    }
}

/// (@ticket:primordial-engine/pe-agree-a-hostile-member-s-far-ahead-entry-over; red on main b6d355354) A member signs
/// one entry far past its chain's linked tip, stamped below the present, and never fills the hole below it. n = 4
/// (seed 699): member 2 goes idle and a twin of its chain signs 40 seqs ahead; nodes 0 and 1 are handed only the last.
/// Each raises `BrokenPromise` and holds its settled frame at the hole (the contradicted-announcement rule), until
/// member 0 kicks member 2. Then the settled frame moves on, and the entry, still over an open hole, is never served
/// (`entries_at`): no world steps it and no image includes it. So the import reads must not list it (read at the
/// settled frame from each chain's linked tip): a replica takes what they list as an entry it holds and its world
/// lacks (`lacked`) and serves no image at or above its stamp while it stays listed, here for good, the kick
/// notwithstanding. Red on main b6d355354: `entries_past` and `entries_past_from` both list it. An import whose head
/// on that chain is the far entry's (above this machine's tip) lists nothing of the chain either.
#[test]
fn an_entry_over_a_hole_never_filled_is_never_served_nor_listed_after_its_author_is_kicked() {
    use pe_seams::{EntrySource, Remove, RemoveReason};
    let mut s = Sim::new(4, 699);
    s.run(1_000);
    s.every_ms[2] = 0;
    let t = s.now / MS;
    s.run(t + 300);
    let k2 = s.keys.key(2);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let stamp = Frame(present.0 - 5);
    let mut twin = s.builders[2].clone();
    let far = (0..40).map(|_| twin.next(Class::Input, stamp, Bytes::from(vec![9u8; 8]))).last().expect("signed");
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![far.clone()])));
    for to in [0, 1] {
        s.nodes[to].receive(k2, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    }
    let t = s.now / MS;
    s.run(t + 1_000);
    let broken = |s: &Sim, i: usize| {
        s.events[i].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { author, .. } if *author == k2)).count()
    };
    let held = [s.nodes[0].settled_frame(), s.nodes[1].settled_frame()];
    eprintln!(
        "far seq {} stamp {stamp:?}; held at {held:?}; broken {} {}",
        far.entry.seq,
        broken(&s, 0),
        broken(&s, 1)
    );
    assert!(held.iter().all(|h| *h <= Frame(stamp.0 + 2)), "the settled frames {held:?} held at the hole");
    let now = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = Remove { key: k2, reason: RemoveReason::Admin }.encode();
    let e = s.builders[0].next_unsigned(Class::Protocol, now, payload);
    s.nodes[0].submit(e).expect("own Remove refused");
    let t = s.now / MS;
    s.run(t + 3_000);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let chain = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    let is_far = |c: &pe_seams::ChainId, q: u64| *c == far.entry.chain && q == far.entry.seq;
    for i in [0, 1] {
        let n = &s.nodes[i];
        let linked = n.linked_seq(&chain);
        let served =
            (stamp.0..=present.0).any(|f| n.entries_at(Frame(f)).unwrap_or(&[]).iter().any(|x| x.id() == far.id()));
        // An image's heads at the settled frame (F6: no final cut): each chain at its linked tip. The past reads use
        // only a head's chain, author and seq.
        let at = n.settled_frame();
        let heads: Vec<pe_seams::ChainHead> = (0..4)
            .map(|m| {
                let key = pe_log::ChainKey { author: s.keys.key(m), chain: s.builders[m].chain() };
                pe_seams::ChainHead { chain: key.chain, author: key.author, seq: n.linked_seq(&key), entry: far.id() }
            })
            .collect();
        let past = EntrySource::entries_past(n, &heads, at).expect("a past read");
        let listed = past.iter().any(|(c, q, _)| is_far(c, *q));
        let reads: Vec<pe_seams::ChainRead> = (heads.iter())
            .map(|h| pe_seams::ChainRead { chain: h.chain, author: h.author, after: h.seq, holes: Vec::new() })
            .collect();
        let from = EntrySource::entries_past_from(n, &reads, at).expect("a read from");
        let listed_from = from.iter().any(|(_, c, q, _)| is_far(c, *q));
        eprintln!(
            "node {i}: linked {linked}, settled {at:?} (present {present:?}); broken {}; served {served}; entries_past lists it {listed}, entries_past_from {listed_from}",
            broken(&s, i)
        );
        assert_eq!(broken(&s, i), 1, "node {i} raised BrokenPromise for member 2");
        assert!(linked < far.entry.seq, "node {i}: the hole stayed open (linked {linked})");
        assert!(!served, "node {i}: an entry over an open hole is never served");
        assert!(at.0 > stamp.0 + 60, "node {i}: the settled frame {at:?} moved on after the kick");
        assert!(!listed, "node {i}: entries_past lists an entry no world steps (seq {})", far.entry.seq);
        assert!(!listed_from, "node {i}: entries_past_from lists an entry no world steps (seq {})", far.entry.seq);
        let mut above = heads.clone();
        for h in above.iter_mut().filter(|h| h.chain == chain.chain) {
            h.seq = far.entry.seq;
        }
        let past = EntrySource::entries_past(n, &above, at).expect("a past read");
        assert!(
            past.iter().all(|(c, _, _)| *c != chain.chain),
            "node {i}: a head above my tip lists nothing: {past:?}"
        );
    }
}

/// (The hostile-hole item, part 2: the cheap pin closed) One equivocation at an author's next seq: the winner (the
/// lower id) stamped now, the loser (the higher id) stamped at the author's last served stamp, so no back-stamp rule
/// skips it. The loser is never served, and neither past read lists it: they list the predicted path only. n = 3
/// (seed 702): member 2 goes idle and a twin of its chain signs both copies of its next seq, handed to node 0. Red on
/// part 1 (7080fc237): both reads listed the loser at its old stamp.
#[test]
fn a_fork_s_losing_copy_stamped_at_the_chain_s_high_is_never_listed() {
    use pe_seams::EntrySource;
    let mut s = Sim::new(3, 702);
    s.run(1_000);
    s.every_ms[2] = 0;
    let t = s.now / MS;
    s.run(t + 300);
    let k2 = s.keys.key(2);
    let chain = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    let tip = s.nodes[0].linked_seq(&chain);
    let last = *s.submitted_at[2].last().expect("member 2 signed");
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let twin = s.builders[2].clone();
    let win = twin.clone().next(Class::Input, present, Bytes::from(vec![1u8; 8]));
    let lose = (2u8..)
        .map(|n| twin.clone().next(Class::Input, last, Bytes::from(vec![n; 8])))
        .find(|c| c.id() > win.id())
        .expect("a copy with the higher id");
    assert!(win.id() < lose.id() && lose.entry.stamp == last && lose.entry.seq == tip + 1);
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![win.clone(), lose.clone()])));
    s.nodes[0].receive(k2, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 300);
    let n = &s.nodes[0];
    let served = n.entries_at(last).unwrap_or(&[]).iter().any(|x| x.id() == lose.id());
    let heads: Vec<pe_seams::ChainHead> = (0..3)
        .map(|m| {
            let key = pe_log::ChainKey { author: s.keys.key(m), chain: s.builders[m].chain() };
            let seq = if m == 2 { tip } else { n.linked_seq(&key) };
            pe_seams::ChainHead { chain: key.chain, author: key.author, seq, entry: win.id() }
        })
        .collect();
    let below = Frame(present.0 + 60);
    let past = EntrySource::entries_past(n, &heads, below).expect("a past read");
    let reads: Vec<pe_seams::ChainRead> = (heads.iter())
        .map(|h| pe_seams::ChainRead { chain: h.chain, author: h.author, after: h.seq, holes: Vec::new() })
        .collect();
    let from = EntrySource::entries_past_from(n, &reads, below).expect("a read from");
    let listed = (
        past.iter().any(|(c, q, f)| *c == chain.chain && *q == lose.entry.seq && *f == lose.entry.stamp),
        from.iter().any(|(_, c, q, f)| *c == chain.chain && *q == lose.entry.seq && *f == lose.entry.stamp),
    );
    eprintln!("tip {tip}; winner at {present:?}, loser at {last:?}: served {served}, listed {listed:?}");
    assert_eq!(n.linked_seq(&chain), tip + 1, "the winner linked");
    assert!(!served, "the loser is never served");
    assert_eq!(listed, (false, false), "neither read lists the loser");
}

/// (The hostile-hole item, part 2, @fable-reviewer's low) The walk's stop is judged on the path's entry: a fork's losing
/// copy stamped below the read's bound, beside a winner stamped past it, doesn't carry the read past the fork's seq (a
/// losing copy at each seq would carry it on, seq by seq). n = 3 (seed 703): member 2 goes idle; a twin of its chain
/// signs its next seq stamped 40 frames ahead, 20 more past it, and a higher-id copy of that seq at member 2's last
/// served stamp. A read past the old tip at the present reads that seq's two copies and stops. Red where the stop looks
/// at every copy: it reads the next seq too (3).
#[test]
fn a_fork_s_losing_copy_below_the_bound_doesn_t_keep_the_read_walking() {
    let mut s = Sim::new(3, 703);
    s.run(1_000);
    s.every_ms[2] = 0;
    let t = s.now / MS;
    s.run(t + 300);
    let k2 = s.keys.key(2);
    let chain = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    let tip = s.nodes[0].linked_seq(&chain);
    let last = *s.submitted_at[2].last().expect("member 2 signed");
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let twin = s.builders[2].clone();
    let mut on = twin.clone();
    let mut es = vec![on.next(Class::Input, Frame(present.0 + 40), Bytes::from(vec![1u8; 8]))];
    es.extend((0..20).map(|i| on.next(Class::Input, Frame(present.0 + 41 + i), Bytes::from(vec![3u8; 8]))));
    let win = es[0].clone();
    let lose = (4u8..)
        .map(|n| twin.clone().next(Class::Input, last, Bytes::from(vec![n; 8])))
        .find(|c| c.id() > win.id())
        .expect("a copy with the higher id");
    es.push(lose.clone());
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es)));
    s.nodes[0].receive(k2, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 100);
    let n = &s.nodes[0];
    // Every chain named: member 2's from the old tip, the others' from their linked tips (nothing past them).
    let reads: Vec<pe_seams::ChainRead> = (0..3)
        .map(|m| {
            let key = pe_log::ChainKey { author: s.keys.key(m), chain: s.builders[m].chain() };
            let after = if m == 2 { tip } else { n.linked_seq(&key) };
            pe_seams::ChainRead { chain: key.chain, author: key.author, after, holes: Vec::new() }
        })
        .collect();
    let below = Frame(present.0 + 20);
    let count = n.past_from_read_count(&reads, below);
    eprintln!("tip {tip}, linked {}; read {count}", n.linked_seq(&chain));
    assert_eq!(n.linked_seq(&chain), tip + 21, "the winner's branch linked");
    assert_eq!(count, 2, "the read stops at the fork's seq");
}

/// (The hostile-hole item, @engine-architect's row (b) at the node) An entry past a hole that fills later: not listed
/// while the hole is open (it isn't served yet), then served and listed once its chain links to it, by `entries_past`
/// from the old tip and by `entries_past_from` from a read whose `after` stayed at it. n = 3 (seed 700): member 2 goes
/// idle and a twin of its chain signs three entries; node 0 is handed the second and third, then the first. Red on main
/// b6d355354: the open hole's entries were listed.
#[test]
fn an_entry_past_a_hole_is_listed_only_once_the_hole_fills() {
    use pe_seams::EntrySource;
    let mut s = Sim::new(3, 700);
    s.run(1_000);
    s.every_ms[2] = 0;
    let t = s.now / MS;
    s.run(t + 300);
    let k2 = s.keys.key(2);
    let chain = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    let tip = s.nodes[0].linked_seq(&chain);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let st = Frame(present.0 - 10);
    let mut twin = s.builders[2].clone();
    let es: Vec<SignedEntry> =
        (0..3).map(|i| twin.next(Class::Input, Frame(st.0 + i), Bytes::from(vec![7u8; 8]))).collect();
    let hand = |s: &mut Sim, e: &SignedEntry| {
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e.clone()])));
        s.nodes[0].receive(k2, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    };
    let heads = |s: &Sim, seq: u64| -> Vec<pe_seams::ChainHead> {
        (0..3)
            .map(|m| {
                let key = pe_log::ChainKey { author: s.keys.key(m), chain: s.builders[m].chain() };
                let seq = if m == 2 { seq } else { s.nodes[0].linked_seq(&key) };
                pe_seams::ChainHead { chain: key.chain, author: key.author, seq, entry: es[0].id() }
            })
            .collect()
    };
    let reads = |hs: &[pe_seams::ChainHead]| -> Vec<pe_seams::ChainRead> {
        (hs.iter())
            .map(|h| pe_seams::ChainRead { chain: h.chain, author: h.author, after: h.seq, holes: Vec::new() })
            .collect()
    };
    let below = Frame(present.0 + 60);
    let listed = |s: &Sim| {
        let hs = heads(s, tip);
        let past = EntrySource::entries_past(&s.nodes[0], &hs, below).expect("a past read");
        let from = EntrySource::entries_past_from(&s.nodes[0], &reads(&hs), below).expect("a read from");
        let a: Vec<u64> = past.iter().filter(|(c, _, _)| *c == chain.chain).map(|x| x.1).collect();
        let b: Vec<u64> = from.iter().filter(|(_, c, _, _)| *c == chain.chain).map(|x| x.2).collect();
        (a, b)
    };
    for e in &es[1..] {
        hand(&mut s, e);
    }
    let t = s.now / MS;
    s.run(t + 200);
    let open = listed(&s);
    eprintln!(
        "tip {tip}, entries at {:?}; hole open: linked {}, listed {open:?}",
        es.iter().map(|e| e.entry.seq).collect::<Vec<_>>(),
        s.nodes[0].linked_seq(&chain)
    );
    assert_eq!(s.nodes[0].linked_seq(&chain), tip, "the hole holds the chain at its tip");
    assert_eq!(open, (Vec::new(), Vec::new()), "nothing past the open hole is listed");
    hand(&mut s, &es[0]);
    let t = s.now / MS;
    s.run(t + 200);
    let want: Vec<u64> = es.iter().map(|e| e.entry.seq).collect();
    let filled = listed(&s);
    eprintln!("hole filled: linked {}, listed {filled:?}", s.nodes[0].linked_seq(&chain));
    assert_eq!(s.nodes[0].linked_seq(&chain), es[2].entry.seq, "the fill links all three");
    for e in &es {
        let served = s.nodes[0].entries_at(e.entry.stamp).unwrap_or(&[]).iter().any(|x| x.id() == e.id());
        assert!(served, "seq {} served at its stamp once linked", e.entry.seq);
    }
    assert_eq!(filled, (want.clone(), want), "all three listed once the hole fills");
}

/// (The hostile-hole item, @fable-reviewer's addition) A member's next seq signed with a low stamp, no hole: linking
/// voids it as back-stamped and serves it nowhere, so no past read lists it, though it sits at the linked tip. n = 3
/// (seed 701, a 0.2 s keep window): member 2 goes idle and a twin of its chain signs its next seq stamped at frame 5.
/// The kept frame passes that stamp (at once, with this window), so the void's record is gone or never kept (the trim
/// drops it by stamp) and only the stamps can judge it (@design-reviewer's M1). Red on main b6d355354: both reads listed it. Red on
/// 030ad2a91 (skip by the void's record): listed again once the record went.
#[test]
fn a_back_stamped_next_entry_is_linked_void_and_never_listed() {
    use pe_seams::EntrySource;
    let mut s = Sim::with(3, 701, |c| c.keep_s = 0.2);
    s.run(1_000);
    s.every_ms[2] = 0;
    let t = s.now / MS;
    s.run(t + 300);
    let k2 = s.keys.key(2);
    let chain = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    let tip = s.nodes[0].linked_seq(&chain);
    let mut twin = s.builders[2].clone();
    let low = twin.next(Class::Input, Frame(5), Bytes::from(vec![5u8; 8]));
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![low.clone()])));
    s.nodes[0].receive(k2, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 200);
    for _ in 0..30 {
        if EntrySource::kept_from(&s.nodes[0]) > Frame(5) {
            break;
        }
        let t = s.now / MS;
        s.run(t + 500);
    }
    let n = &s.nodes[0];
    let kept = EntrySource::kept_from(n);
    assert!(kept > Frame(5), "the kept frame {kept:?} passed the low stamp");
    let reason = EntrySource::void_reason(n, &low.id());
    let served = n.entries_at(Frame(5)).unwrap_or(&[]).iter().any(|x| x.id() == low.id());
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let heads: Vec<pe_seams::ChainHead> = (0..3)
        .map(|m| {
            let key = pe_log::ChainKey { author: s.keys.key(m), chain: s.builders[m].chain() };
            let seq = if m == 2 { tip } else { n.linked_seq(&key) };
            pe_seams::ChainHead { chain: key.chain, author: key.author, seq, entry: low.id() }
        })
        .collect();
    let reads: Vec<pe_seams::ChainRead> = (heads.iter())
        .map(|h| pe_seams::ChainRead { chain: h.chain, author: h.author, after: h.seq, holes: Vec::new() })
        .collect();
    let past = EntrySource::entries_past(n, &heads, present).expect("a past read");
    let from = EntrySource::entries_past_from(n, &reads, present).expect("a read from");
    let listed = past.iter().any(|(c, q, _)| *c == chain.chain && *q == low.entry.seq);
    let listed_from = from.iter().any(|(_, c, q, _)| *c == chain.chain && *q == low.entry.seq);
    eprintln!(
        "seq {} at frame 5 (tip was {tip}): linked {}, kept from {kept:?}, void record {reason:?}, served {served}; \
         listed {listed}, {listed_from}",
        low.entry.seq,
        n.linked_seq(&chain)
    );
    assert_eq!(n.linked_seq(&chain), low.entry.seq, "linked: no hole below it");
    assert_eq!(reason, None, "its void record went with the kept frame (kept from {kept:?})");
    assert!(!served, "never served");
    assert!(!listed, "entries_past lists no back-stamped entry");
    assert!(!listed_from, "entries_past_from lists no back-stamped entry");
}

/// (@engine-architect's Low on 0f3ee60a4) A promise-breaker kicked and admitted again is counted by its announcements
/// again: an idle re-admitted key doesn't hold h at its admission frame. n = 4 (seed 697): member 2 is idle, a twin of
/// its chain signs an entry below its announced next, and node 0 raises `BrokenPromise`; member 0 kicks member 2 and
/// member 1 admits it again. Red before: node 0's h stayed at the admission frame.
#[test]
fn a_kicked_promise_breaker_admitted_again_and_idle_does_not_hold_h() {
    use pe_seams::{Remove, RemoveReason};
    let mut s = Sim::new(4, 697);
    s.run(1_000);
    s.every_ms[2] = 0;
    let t = s.now / MS;
    s.run(t + 300);
    let k2 = s.keys.key(2);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let mut twin = s.builders[2].clone();
    let lie = twin.next(Class::Input, Frame(present.0 - 5), Bytes::from(vec![9u8; 8]));
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![lie])));
    s.nodes[0].receive(k2, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 200);
    let broken = |s: &Sim| {
        s.events[0].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { author, .. } if *author == k2)).count()
    };
    assert_eq!(broken(&s), 1, "node 0 raised BrokenPromise for member 2");
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = Remove { key: k2, reason: RemoveReason::Admin }.encode();
    let e = s.builders[0].next_unsigned(Class::Protocol, present, payload);
    s.nodes[0].submit(e).expect("own Remove refused");
    let t = s.now / MS;
    s.run(t + 500);
    let _ = admit(&mut s, 1, 2, 1);
    let at = *s.submitted_at[1].last().unwrap();
    let t = s.now / MS;
    s.run(t + 2_000);
    let h = pe_seams::EntrySource::horizon(&s.nodes[0]).expect("an h");
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    eprintln!("Admit at {at:?}, present {present:?}: node 0's h {h:?}; {} broken promise(s)", broken(&s));
    assert!(h.0 > at.0 + 60, "node 0's h {h:?} held near the admission frame {at:?} (present {present:?})");
    assert_eq!(broken(&s), 1, "the BrokenPromise stays in the record, raised once");
}

/// (M2 F6, @engine-architect on @harness-eng's back-dated scenario) An announcement promises "nothing more of mine below
/// `next`" on every chain, named or not. n = 4 (seed 698): member 3 never inputs, so its announcements name no chain;
/// a twin of its chain signs a first entry stamped 2, and every other member is handed it. Each raises one
/// `BrokenPromise` for member 3, and nobody raises one for an honest member. Red before: a chain the announcement didn't
/// name was never checked.
#[test]
fn a_back_dated_first_entry_on_an_unnamed_chain_breaks_the_promise() {
    let mut s = Sim::new(4, 698);
    s.every_ms[3] = 0;
    s.run(1_000);
    let k3 = s.keys.key(3);
    let mut twin = s.builders[3].clone();
    let lie = twin.next(Class::Input, Frame(2), Bytes::from(vec![9u8; 8]));
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![lie])));
    for i in 0..3 {
        s.nodes[i].receive(k3, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    }
    let t = s.now / MS;
    s.run(t + 300);
    for i in 0..4 {
        let broken: Vec<&AgreeEvent> =
            s.events[i].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).collect();
        eprintln!("node {i}: {broken:?}");
        if i < 3 {
            assert_eq!(broken.len(), 1, "node {i}: one BrokenPromise");
            assert!(matches!(broken[0], AgreeEvent::BrokenPromise { author, stamp: Frame(2), .. } if *author == k3));
        } else {
            assert!(broken.is_empty(), "member 3's own node raises none: {broken:?}");
        }
    }
}

/// (M2 F6, @engine-architect on the back-dated scenario) An announcement taken in before a key's kick and new `Admit`
/// judges none of the new admission's entries. n = 4 (seed 699): node 0 holds a (signed) announcement of member 2's
/// with a far next-stamp frame, then hears nothing while member 1 kicks member 2 and admits it again; it is handed
/// member 1's chain (kick and Admit at once, so member 2 is never out of its member list at a tick) and an entry of
/// member 2's stamped above the new admission but below the old announcement's next. It raises nothing. Red before:
/// the old announcement raised `BrokenPromise` against the new admission.
#[test]
fn an_announcement_from_before_a_new_admit_judges_none_of_its_entries() {
    use pe_seams::{Remove, RemoveReason};
    let mut s = Sim::new(4, 699);
    s.run(1_000);
    s.every_ms[2] = 0;
    let t = s.now / MS;
    s.run(t + 300);
    let (k1, k2) = (s.keys.key(1), s.keys.key(2));
    let line = Agreement::line(&s.nodes[0]);
    let chain2 = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    let seq2 = s.nodes[0].linked_seq(&chain2);
    let head2 = *s.submitted[2].last().expect("member 2 signed before going idle");
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let mut h = crate::codec::Heads {
        author: k2,
        next: Frame(present.0 + 400),
        back: Frame(0),
        chains: vec![pe_seams::ChainHead { chain: chain2.chain, author: k2, seq: seq2, entry: head2 }],
        sig: pe_seams::Signature([0; 64]),
    };
    h.sig = pe_seams::Signer::sign(&s.keys.signer(2), &crate::codec::heads_signing_bytes(line, &h));
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Heads(h)));
    s.nodes[0].receive(k2, Lane::Protocol, &bytes, HostTime(s.now + 300 * MS)).expect("taken");
    s.deaf = Some((0, s.now / MS, i64::MAX));
    let from = s.submitted[1].len();
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = Remove { key: k2, reason: RemoveReason::Admin }.encode();
    let e = s.builders[1].next_unsigned(Class::Protocol, present, payload);
    let e = s.nodes[1].submit(e).expect("own Remove refused");
    s.submitted[1].push(e.id());
    s.submitted_at[1].push(present);
    let t = s.now / MS;
    s.run(t + 300);
    let _ = admit(&mut s, 1, 2, 1);
    let at = *s.submitted_at[1].last().unwrap();
    let t = s.now / MS;
    s.run(t + 300);
    let chain1 = pe_log::ChainKey { author: k1, chain: s.builders[1].chain() };
    let es: Vec<SignedEntry> =
        s.submitted[1][from..].iter().map(|id| s.nodes[1].entry_by_id(&chain1, id).expect("member 1's own")).collect();
    for c in es.chunks(40) {
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(c.to_vec())));
        s.nodes[0].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    }
    let t = s.now / MS;
    s.run(t + 100);
    let mut twin = s.builders[2].clone();
    let stamp = Frame(at.0 + 5);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    assert!(stamp.0 + 100 < present.0 + 400, "the entry {stamp:?} below the old next");
    let e = twin.next(Class::Input, stamp, Bytes::from(vec![9u8; 8]));
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e])));
    s.nodes[0].receive(k2, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 100);
    let broken: Vec<&AgreeEvent> =
        s.events[0].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).collect();
    eprintln!("Admit at {at:?}, entry at {stamp:?}: {broken:?}");
    assert!(broken.is_empty(), "the old announcement judged the new admission: {broken:?}");
}

/// (M2 F6, @engine-architect on cf8c224fb's narrowing) Naming as many chains as fit hides no other: an announcement's
/// unnamed chain counts whatever it names, since an honest author names every chain it signed on since its admission. n = 4
/// (seed 700): member 3 never inputs; node 0 is handed a signed announcement of member 3's full of made-up chains, then an entry on
/// member 3's real chain stamped below that announcement's next. It raises `BrokenPromise`. Red before: with it
/// full, an unnamed chain wasn't checked.
#[test]
fn a_full_announcement_hides_no_unnamed_chain() {
    let mut s = Sim::new(4, 700);
    s.every_ms[3] = 0;
    s.run(1_000);
    let k3 = s.keys.key(3);
    let line = Agreement::line(&s.nodes[0]);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let chains = (0..crate::codec::MAX_ANN_CHAINS as u8)
        .map(|i| pe_seams::ChainHead {
            chain: pe_seams::ChainId::new(line, k3, [100 + i; 32]),
            author: k3,
            seq: 3,
            entry: EntryRef(Hash([i; 32])),
        })
        .collect();
    let mut h =
        crate::codec::Heads { author: k3, next: present, back: Frame(0), chains, sig: pe_seams::Signature([0; 64]) };
    h.chains.sort();
    h.sig = pe_seams::Signer::sign(&s.keys.signer(3), &crate::codec::heads_signing_bytes(line, &h));
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Heads(h)));
    s.nodes[0].receive(k3, Lane::Protocol, &bytes, HostTime(s.now + 300 * MS)).expect("taken");
    let mut twin = s.builders[3].clone();
    let e = twin.next(Class::Input, Frame(present.0 - 5), Bytes::from(vec![9u8; 8]));
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e])));
    s.nodes[0].receive(k3, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 100);
    let broken: Vec<&AgreeEvent> =
        s.events[0].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).collect();
    eprintln!("present {present:?}: {broken:?}");
    assert_eq!(broken.len(), 1, "one BrokenPromise: {broken:?}");
    assert!(matches!(broken[0], AgreeEvent::BrokenPromise { author, .. } if *author == k3));
}

/// (M2 F6, the coordinator's ruling on the hole scenario) A broken promise's proof is relayed like an equivocation, so
/// every member raises the same `BrokenPromise`, not only the ones that hold the lower entry. n = 4 (seed 701): member
/// 3 never inputs; node 0 alone is handed a twin of member 3's chain's first entry stamped 2, by member 1's link (so it
/// isn't relayed as first-hand). Within 100 ms nodes 1 and 2 raise the same event and hold the entry. Red before: only
/// node 0 raised it.
#[test]
fn a_broken_promise_s_proof_reaches_every_member() {
    let mut s = Sim::new(4, 701);
    s.every_ms[3] = 0;
    s.run(1_000);
    let (k1, k3) = (s.keys.key(1), s.keys.key(3));
    let mut twin = s.builders[3].clone();
    let lie = twin.next(Class::Input, Frame(2), Bytes::from(vec![9u8; 8]));
    let id = lie.id();
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![lie])));
    s.nodes[0].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 100);
    let chain = pe_log::ChainKey { author: k3, chain: s.builders[3].chain() };
    for i in 0..3 {
        let b: Vec<&AgreeEvent> =
            s.events[i].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).collect();
        eprintln!("node {i}: {} event(s), holds the entry {}", b.len(), s.nodes[i].holds_entry(&chain, &id));
        assert_eq!(b.len(), 1, "node {i}: one BrokenPromise");
        assert!(matches!(b[0], AgreeEvent::BrokenPromise { author, stamp: Frame(2), seq: 1, .. } if *author == k3));
        assert!(s.nodes[i].holds_entry(&chain, &id), "node {i} holds the proof's entry");
    }
    let own = s.events[3].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).count();
    assert_eq!(own, 0, "member 3's own node raises none");
}

/// (M2 F6) A promise proof that doesn't contradict its announcement raises nothing and faults nobody (an honest relayer
/// may judge under an admission this member hasn't folded); one whose announcement isn't the author's signature is
/// the relayer's fault. n = 3 (seed 702).
#[test]
fn a_promise_proof_that_proves_nothing_raises_nothing() {
    let mut s = Sim::new(3, 702);
    s.run(1_000);
    let (k1, k2) = (s.keys.key(1), s.keys.key(2));
    let line = Agreement::line(&s.nodes[0]);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let mut twin = s.builders[2].clone();
    let e = twin.next(Class::Input, Frame(present.0 + 10), Bytes::from(vec![9u8; 8]));
    let mut heads = crate::codec::Heads {
        author: k2,
        next: present,
        back: Frame(0),
        chains: Vec::new(),
        sig: pe_seams::Signature([0; 64]),
    };
    heads.sig = pe_seams::Signer::sign(&s.keys.signer(2), &crate::codec::heads_signing_bytes(line, &heads));
    let proof = |heads: &crate::codec::Heads| {
        Bytes::from(crate::codec::encode(&crate::codec::Wire::PromiseProof { heads: heads.clone(), entry: e.clone() }))
    };
    // Stamped at or above next: no breach.
    s.nodes[0].receive(k1, Lane::Protocol, &proof(&heads), HostTime(s.now)).expect("ignored, no fault");
    // A forged announcement.
    let mut forged = heads.clone();
    forged.next = Frame(present.0 + 100);
    let r = s.nodes[0].receive(k1, Lane::Protocol, &proof(&forged), HostTime(s.now));
    let t = s.now / MS;
    s.run(t + 50);
    let broken = s.events[0].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).count();
    eprintln!("forged: {r:?}; {broken} BrokenPromise");
    assert!(
        matches!(&r, Err(f) if f.kind == pe_seams::FaultKind::BadSignature && f.from == k1),
        "the relayer's fault: {r:?}"
    );
    assert_eq!(broken, 0, "nothing proven");
}

/// (M2 F6, @harness-eng's hole scenario on 8fdd26595) A relayed proof may name a higher entry than one that arrives
/// later; the lower one is reported too, so the record reaches the lowest frame the breach changes. n = 4 (seed 703):
/// member 3 never inputs; a twin of its chain signs entries stamped 5 and 10. Node 0 is handed only the second, and its
/// proof reaches nodes 1 and 2; then node 1 is handed the first. Every honest node reports stamp 10, then stamp 5.
/// Red before: the first report was the only one.
#[test]
fn a_lower_entry_of_a_breaker_is_reported_again() {
    let mut s = Sim::new(4, 703);
    s.every_ms[3] = 0;
    s.run(1_000);
    let (k1, k2, k3) = (s.keys.key(1), s.keys.key(2), s.keys.key(3));
    let mut twin = s.builders[3].clone();
    let e1 = twin.next(Class::Input, Frame(5), Bytes::from(vec![9u8; 8]));
    let e2 = twin.next(Class::Input, Frame(10), Bytes::from(vec![9u8; 8]));
    let wire = |e: &SignedEntry| Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e.clone()])));
    s.nodes[0].receive(k1, Lane::Action, &wire(&e2), HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 100);
    s.nodes[1].receive(k2, Lane::Action, &wire(&e1), HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 100);
    for i in 0..3 {
        let stamps: Vec<Frame> = s.events[i]
            .iter()
            .filter_map(|e| match e {
                AgreeEvent::BrokenPromise { author, stamp, .. } if *author == k3 => Some(*stamp),
                _ => None,
            })
            .collect();
        eprintln!("node {i}: {stamps:?}");
        assert_eq!(stamps, vec![Frame(10), Frame(5)], "node {i}");
    }
}

/// (M2 F6 plan 2.5; the coordinator's go on @harness-eng's twin-flood measurement) Another member's `Progress`
/// receipts claim a gap as a vote's heads did, so a member that never had a record of a chain's far end fetches it
/// from a member that holds it. n = 3 (seed 704): a twin of member 2's chain (member 2's own node never holds its
/// entries, so the author can't serve them) signs 300 entries, two a frame; node 0 is handed all of them and node 1 the
/// first 200 only: the state a tail shed unverified past a sender's bound leaves, with no hole recorded and nothing
/// announced. Within 3 s node 1 holds and links all 300. Red before: no member's heads reached the gap claim since
/// the votes went, so node 1 stayed at 200.
#[test]
fn a_tail_one_member_never_recorded_is_fetched_from_one_that_holds_it() {
    let mut s = Sim::new(3, 704);
    s.every_ms[2] = 0;
    s.run(1_000);
    let (k0, k1, k2) = (s.keys.key(0), s.keys.key(1), s.keys.key(2));
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let base = present.0.saturating_sub(160);
    let mut twin = s.builders[2].clone();
    let flood: Vec<SignedEntry> =
        (0..300u64).map(|i| twin.next(Class::Input, Frame(base + i / 2), Bytes::from(vec![7u8; 8]))).collect();
    for (to, from, n) in [(0usize, k1, 300usize), (1, k0, 200)] {
        for c in flood[..n].chunks(40) {
            let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(c.to_vec())));
            s.nodes[to].receive(from, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
        }
    }
    let chain = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    let top = flood.last().unwrap().entry.seq;
    let t0 = s.now / MS;
    let mut at = None;
    while s.now / MS < t0 + 3_000 {
        let t = s.now / MS;
        s.run(t + 50);
        if at.is_none() && (0..2).all(|i| s.nodes[i].linked_seq(&chain) == top) {
            at = Some(s.now / MS - t0);
        }
    }
    let linked: Vec<u64> = (0..2).map(|i| s.nodes[i].linked_seq(&chain)).collect();
    eprintln!("top {top}: linked {linked:?}; both at the top after {at:?} ms");
    assert_eq!(linked, vec![top, top], "both members link the whole flood");
    for e in &flood {
        assert!(s.nodes[1].holds_entry(&chain, &e.id()), "node 1 lacks seq {}", e.entry.seq);
    }
}

/// (@engine-architect's M1 on 2f8142ba2) A lying receipt about an author whose link keeps coming back is still given
/// up: the author's return restarts the ask's time, not its try count. n = 3 (seed 705): member 2 is idle, and its link
/// to node 0 drops for 0.5 s every 1.5 s; member 1 sends node 0 one `Progress` whose receipt claims member 2's chain
/// at seq 50, which nobody holds. Within 30 s node 0 gives the claim up. Red before: the count restarted with the time,
/// and the claim was asked about forever.
#[test]
fn a_lying_receipt_about_a_flapping_author_is_given_up() {
    let mut s = Sim::new(3, 705);
    s.every_ms[2] = 0;
    s.run(1_000);
    let (k1, k2) = (s.keys.key(1), s.keys.key(2));
    let t0 = s.now / MS;
    for i in 0..30 {
        let a = t0 + 500 + i * 1_500;
        s.links_down.push((2, 0, a, a + 500));
    }
    let key = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    let head = pe_seams::ChainHead { chain: key.chain, author: k2, seq: 50, entry: EntryRef(Hash([5; 32])) };
    let stepped = s.clock.frame_at(HostTime(s.now)).unwrap();
    let w = crate::codec::Wire::Progress { stepped, heads: vec![head], lateness: Vec::new() };
    let bytes = Bytes::from(crate::codec::encode(&w));
    s.nodes[0].receive(k1, Lane::Protocol, &bytes, HostTime(s.now)).expect("taken");
    assert_eq!(s.nodes[0].vote_claim(&key), Some(50), "the receipt claims the gap");
    s.run(t0 + 30_000);
    let claims = s.nodes[0].vote_claims();
    eprintln!("claim now {:?}; (live, given up) {claims:?}", s.nodes[0].vote_claim(&key));
    assert_eq!(s.nodes[0].vote_claim(&key), None, "the lying claim is still asked about");
    assert!(claims.1 >= 1, "given up: {claims:?}");
}

/// A member that says without end that it holds what nobody does, ten times a second as `Progress` goes: node 0 asks for it five
/// times, then not at all for ten seconds, and so on. Red with a claim that counts again as soon as it is made again, and
/// with one given up for good.
#[test]
fn a_lying_receipt_made_again_and_again_costs_five_asks_a_round() {
    let mut s = Sim::new(3, 706);
    s.every_ms = vec![0; 3];
    s.run(1_000);
    let (k1, k2) = (s.keys.key(1), s.keys.key(2));
    let chain = s.builders[2].chain();
    let head = pe_seams::ChainHead { chain, author: k2, seq: 50, entry: EntryRef(Hash([5; 32])) };
    let asked = |s: &Sim| s.tally[0].get("fetch-entries").map_or(0, |t| t.0);
    assert_eq!(asked(&s), 0, "nothing is missing before");
    let (t0, mut at, mut before) = (s.now / MS, Vec::new(), 0);
    while s.now / MS < t0 + 62_000 {
        let stepped = s.clock.frame_at(HostTime(s.now)).unwrap();
        let w = crate::codec::Wire::Progress { stepped, heads: vec![head], lateness: Vec::new() };
        let bytes = Bytes::from(crate::codec::encode(&w));
        s.nodes[0].receive(k1, Lane::Protocol, &bytes, HostTime(s.now)).expect("taken");
        for _ in 0..5 {
            s.run(s.now / MS + 20);
            let n = asked(&s);
            if n > before {
                at.push(s.now / MS - t0);
            }
            before = n;
        }
    }
    let pauses: Vec<i64> = at.windows(2).map(|w| w[1] - w[0]).collect();
    eprintln!("asked at {at:?} ms");
    // The fifth ask waits as long as the ones before it did, and then the pause begins.
    let rounds: Vec<usize> = pauses.split(|p| *p > 10_000).map(|r| r.len() + 1).collect();
    assert_eq!(rounds, vec![5, 5, 5], "five asks a round: {at:?}");
}

/// (M2 F6, the twin-flood split; @engine-architect's check) Every entry that becomes served reports its stamp as a
/// change, on every path that links it: arrival, admission from the deferred queue (over its author's allowance), and
/// a relink when a hole fills. Otherwise a replica already past that frame never learns of it. n = 3 (seed 706):
/// member 2 is idle; a twin of its chain signs 300 entries ten a frame up to the present, node 0 is handed all but seq
/// 150 at once (most wait in the deferred queue), and seq 150 a second later. After each 10 ms step, the change node 0
/// reports must be at or below the stamp of every entry it linked in that step.
#[test]
fn every_entry_that_links_late_reports_its_stamp_as_a_change() {
    let mut s = Sim::new(3, 706);
    s.every_ms[2] = 0;
    s.run(1_000);
    let (k1, k2) = (s.keys.key(1), s.keys.key(2));
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let base = present.0.saturating_sub(30);
    let mut twin = s.builders[2].clone();
    let flood: Vec<SignedEntry> =
        (0..300u64).map(|i| twin.next(Class::Input, Frame(base + i / 10), Bytes::from(vec![7u8; 8]))).collect();
    let hand = |s: &mut Sim, es: &[SignedEntry]| {
        for c in es.chunks(40) {
            let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(c.to_vec())));
            s.nodes[0].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
        }
    };
    let held: Vec<SignedEntry> = flood.iter().filter(|e| e.entry.seq != 150).cloned().collect();
    let late = flood.iter().find(|e| e.entry.seq == 150).cloned().unwrap();
    let chain = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    let _ = s.nodes[0].take_changed_from();
    hand(&mut s, &held);
    let stamp = |seq: u64| flood[(seq - 1) as usize].entry.stamp;
    let mut bad = Vec::new();
    let mut deferred_seen = 0usize;
    let t0 = s.now / MS;
    while s.now / MS < t0 + 3_000 {
        if s.now / MS >= t0 + 1_000 && !s.nodes[0].holds_entry(&chain, &late.id()) {
            hand(&mut s, std::slice::from_ref(&late));
        }
        let before = s.nodes[0].linked_seq(&chain);
        deferred_seen = deferred_seen.max(s.nodes[0].deferred_entries());
        let t = s.now / MS;
        s.run(t + 10);
        let after = s.nodes[0].linked_seq(&chain);
        let changed = s.nodes[0].take_changed_from();
        if after > before {
            let low = (before + 1..=after).map(stamp).min().unwrap();
            if changed.is_none_or(|c| c > low) {
                bad.push((s.now / MS - t0, before, after, low, changed));
            }
        }
    }
    let top = s.nodes[0].linked_seq(&chain);
    eprintln!("linked {top} of 300; deferred up to {deferred_seen}; unreported links: {bad:?}");
    assert_eq!(top, 300, "the whole chain links");
    assert!(deferred_seen > 0, "nothing waited in the deferred queue: the row doesn't bite");
    assert!(bad.is_empty(), "links whose stamp no change reported: {bad:?}");
}

/// (M2 F6, @harness-eng's hostile flood row; the coordinator's ruling) A fork whose branches go to different honest
/// members ends with both on the fork rule's choice (the lower id) and an equivocation recorded on both. n = 3 (seed
/// 707): member 2 is idle; a twin of its chain signs seqs 1-3, then two seq 4s (the original and an altered copy), then
/// seqs 5-10 after the original. Nodes 0 and 1 are handed seqs 1-3 and 5-10; node 0 also gets the original seq 4,
/// node 1 the altered one. Run once with each copy the lower id (@engine-architect's M1 on b8d714418): if the original
/// wins, both serve all ten; if the altered one does (the dead end the ruling is about), both serve seqs 1-3 and it.
/// Each ends holding both branches. Red before: the member holding one branch never learned of the fork.
#[test]
fn a_fork_split_between_two_members_ends_with_both_on_the_rule_s_choice() {
    for altered_wins in [false, true] {
        let mut s = Sim::new(3, 707);
        s.every_ms[2] = 0;
        s.run(1_000);
        let (k0, k1, k2) = (s.keys.key(0), s.keys.key(1), s.keys.key(2));
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        let base = present.0.saturating_sub(20);
        let mut a = s.builders[2].clone();
        let early: Vec<SignedEntry> =
            (0..3u64).map(|i| a.next(Class::Input, Frame(base + i), Bytes::from(vec![1u8; 8]))).collect();
        let b = a.clone();
        let orig = a.next(Class::Input, Frame(base + 3), Bytes::from(vec![2u8; 8]));
        // The altered copy's payload is chosen so that the wanted copy has the lower id.
        let alt = (3u8..=255)
            .map(|x| b.clone().next(Class::Input, Frame(base + 3), Bytes::from(vec![x; 8])))
            .find(|e| (e.id() < orig.id()) == altered_wins)
            .expect("a payload with the wanted order");
        let late: Vec<SignedEntry> =
            (4..10u64).map(|i| a.next(Class::Input, Frame(base + i), Bytes::from(vec![1u8; 8]))).collect();
        let hand = |s: &mut Sim, to: usize, from: MemberKey, es: Vec<SignedEntry>| {
            let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es)));
            s.nodes[to].receive(from, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
        };
        let mut to0 = early.clone();
        to0.push(orig.clone());
        to0.extend(late.iter().cloned());
        let mut to1 = early.clone();
        to1.push(alt.clone());
        to1.extend(late.iter().cloned());
        hand(&mut s, 0, k1, to0);
        hand(&mut s, 1, k0, to1);
        let t = s.now / MS;
        s.run(t + 2_000);
        let served = |s: &Sim, i: usize| -> Vec<EntryRef> {
            (base..present.0 + 1)
                .flat_map(|f| {
                    let es = s.nodes[i].entries_at(Frame(f)).unwrap_or(&[]);
                    es.iter().filter(|e| e.entry.author == k2).map(|e| e.id()).collect::<Vec<_>>()
                })
                .collect()
        };
        let want: Vec<EntryRef> = if altered_wins {
            early.iter().map(|e| e.id()).chain([alt.id()]).collect()
        } else {
            early.iter().chain([&orig]).chain(late.iter()).map(|e| e.id()).collect()
        };
        let chain = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
        for i in 0..2 {
            let eq = s.events[i]
                .iter()
                .filter(|e| matches!(e, AgreeEvent::Equivocation { author, .. } if *author == k2))
                .count();
            let v = served(&s, i);
            eprintln!("altered wins {altered_wins}: node {i} serves {}, {eq} equivocation(s)", v.len());
            assert!(eq >= 1, "node {i}: no equivocation recorded");
            assert_eq!(v, want, "node {i} serves the rule's choice");
            for e in [&orig, &alt] {
                assert!(s.nodes[i].holds_entry(&chain, &e.id()), "node {i} lacks a branch");
            }
        }
    }
}

/// (@engine-architect's M2 on b8d714418) A fork's branches cross each link a bounded number of times: a member forwards
/// the first two once, and after that a branch only when it becomes the rule's choice, not every branch held at every
/// new one. n = 3 (seed 708): a twin of idle member 2's chain signs 50 variants of seq 1, handed to node 0 one message
/// at a time. Node 0 forwards 2 plus one per later variant that took the lowest id so far. Red before: every new
/// variant re-sent all held (2 + 3 + ... + 50 = 1,274 entries).
#[test]
fn a_fork_with_many_variants_is_forwarded_a_bounded_number_of_times() {
    let mut s = Sim::new(3, 708);
    s.every_ms[2] = 0;
    s.run(1_000);
    let (k1, k2) = (s.keys.key(1), s.keys.key(2));
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let b = s.builders[2].clone();
    let variants: Vec<SignedEntry> =
        (0..50u8).map(|x| b.clone().next(Class::Input, Frame(present.0 - 2), Bytes::from(vec![x; 8]))).collect();
    let mut low: Option<EntryRef> = None;
    let mut want = 0u64;
    for (n, e) in variants.iter().enumerate() {
        let new_low = low.is_none_or(|l| e.id() < l);
        if n == 1 {
            want += 2;
        } else if n > 1 && new_low {
            want += 1;
        }
        if new_low {
            low = Some(e.id());
        }
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e.clone()])));
        s.nodes[0].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
        let t = s.now / MS;
        s.run(t + 20);
    }
    let _ = k2;
    let got = s.nodes[0].forks_forwarded;
    eprintln!("node 0 forwarded {got} entries for 50 variants (want {want})");
    assert_eq!(got, want, "forwarded beyond the first two and each new choice");
}

/// (M2 F6, @harness-eng's hostile row, seed 13; the coordinator's ruling) Every fork is found by every member that links
/// past it, however many there are. n = 3 (seed 709): a twin of idle member 2's chain signs 80 entries, forked at every
/// 4th seq: the original (the lower id, so the chain goes on along it) goes to node 0, an altered copy to node 1, and
/// the entries after it chain on the original. Every 5th seq reaches both nodes 0.5 s late, so a node often holds the
/// next entry before it has linked up to its own branch. Both record one `Equivocation` per fork, at the same seqs, and
/// both serve exactly the originals. Red before: a fork found only when an entry's missing predecessor was asked for
/// as it arrived, which a node not yet linked there never did, so the two served different sets.
#[test]
fn many_forks_split_across_members_are_each_found_by_both() {
    let mut s = Sim::new(3, 709);
    s.every_ms[2] = 0;
    s.run(1_000);
    let (k0, k1, k2) = (s.keys.key(0), s.keys.key(1), s.keys.key(2));
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let base = present.0.saturating_sub(50);
    let mut a = s.builders[2].clone();
    let (mut orig, mut alts) = (Vec::new(), Vec::new());
    for i in 0..80u64 {
        let stamp = Frame(base + i / 2);
        if (i + 1) % 4 == 0 {
            // Of two copies, the lower id is the original, which the chain goes on along.
            let b = a.clone();
            let (p1, p2) = (Bytes::from(vec![1u8; 8]), Bytes::from(vec![2u8; 8]));
            let c1 = b.clone().next(Class::Input, stamp, p1.clone());
            let c2 = b.clone().next(Class::Input, stamp, p2.clone());
            let (keep, other) = if c1.id() < c2.id() { (p1, c2) } else { (p2, c1) };
            orig.push(a.next(Class::Input, stamp, keep));
            alts.push(other);
        } else {
            orig.push(a.next(Class::Input, stamp, Bytes::from(vec![1u8; 8])));
        }
    }
    let to = |node: usize| -> Vec<SignedEntry> {
        orig.iter()
            .map(|e| {
                if node == 1 && e.entry.seq % 4 == 0 {
                    alts.iter().find(|x| x.entry.seq == e.entry.seq).unwrap().clone()
                } else {
                    e.clone()
                }
            })
            .collect()
    };
    let hand = |s: &mut Sim, node: usize, from: MemberKey, es: Vec<SignedEntry>| {
        for c in es.chunks(20) {
            let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(c.to_vec())));
            s.nodes[node].receive(from, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
        }
    };
    let (on_time, late): (Vec<usize>, Vec<usize>) = (0..80).partition(|i| (i + 1) % 5 != 0);
    for (node, from) in [(0usize, k1), (1, k0)] {
        let es = to(node);
        hand(&mut s, node, from, on_time.iter().map(|&i| es[i].clone()).collect());
    }
    let t = s.now / MS;
    s.run(t + 500);
    for (node, from) in [(0usize, k1), (1, k0)] {
        let es = to(node);
        hand(&mut s, node, from, late.iter().map(|&i| es[i].clone()).collect());
    }
    let t = s.now / MS;
    s.run(t + 3_000);
    let served = |s: &Sim, i: usize| -> Vec<EntryRef> {
        (base..present.0 + 1)
            .flat_map(|f| {
                let es = s.nodes[i].entries_at(Frame(f)).unwrap_or(&[]);
                es.iter().filter(|e| e.entry.author == k2).map(|e| e.id()).collect::<Vec<_>>()
            })
            .collect()
    };
    let want: Vec<EntryRef> = orig.iter().map(|e| e.id()).collect();
    let mut seqs = Vec::new();
    for i in 0..2 {
        let eq: Vec<u64> = s.events[i]
            .iter()
            .filter_map(|e| match e {
                AgreeEvent::Equivocation { author, seq, .. } if *author == k2 => Some(*seq),
                _ => None,
            })
            .collect();
        let v = served(&s, i);
        eprintln!("node {i}: serves {} of 80, equivocations at {eq:?}", v.len());
        seqs.push(eq);
        assert_eq!(v, want, "node {i} serves exactly the originals");
    }
    let forks: Vec<u64> = (1..=20).map(|k| 4 * k).collect();
    for (i, eq) in seqs.iter().enumerate() {
        let mut eq = eq.clone();
        eq.sort();
        eq.dedup();
        assert_eq!(eq, forks, "node {i}: one equivocation per fork");
    }
}

/// (@engine-architect on 74a96fdf8) The link-stop ask alone finds a fork: a member that links its own branch at a seq
/// while it already holds the next entry, which names the other branch, asks for that branch by id. n = 3 (seed 710):
/// a twin of idle member 2's chain signs seqs 1-2, two seq 3s and seqs 4-6 after the original, stamped ahead of the present (a
/// broken promise's proof may still go out, carrying seq 1, never seq 3). Node 0 is handed seq 1, the altered seq 3 and seqs 4-6 first, and seq 2
/// 100 ms later, so seq 4 arrives before node 0 has linked to seq 3 and asks for nothing then, and seq 2's successor is
/// its own branch only. Node 1 holds the original chain through seq 6; its receipt names seq 6, which node 0 holds too. Node 0 ends
/// holding the original seq 3 and records the fork. Red with the link-stop ask off.
#[test]
fn a_fork_is_found_when_linking_stops_at_the_member_s_own_branch() {
    let mut s = Sim::new(3, 710);
    s.every_ms[2] = 0;
    s.run(1_000);
    let (k0, k1, k2) = (s.keys.key(0), s.keys.key(1), s.keys.key(2));
    let p = s.clock.frame_at(HostTime(s.now)).unwrap().0;
    let mut a = s.builders[2].clone();
    let e1 = a.next(Class::Input, Frame(p + 20), Bytes::from(vec![1u8; 8]));
    let e2 = a.next(Class::Input, Frame(p + 20), Bytes::from(vec![1u8; 8]));
    let b = a.clone();
    let orig = a.next(Class::Input, Frame(p + 21), Bytes::from(vec![2u8; 8]));
    let alt = b.clone().next(Class::Input, Frame(p + 21), Bytes::from(vec![3u8; 8]));
    let e4 = a.next(Class::Input, Frame(p + 21), Bytes::from(vec![1u8; 8]));
    let e5 = a.next(Class::Input, Frame(p + 22), Bytes::from(vec![1u8; 8]));
    let e6 = a.next(Class::Input, Frame(p + 22), Bytes::from(vec![1u8; 8]));
    let hand = |s: &mut Sim, to: usize, from: MemberKey, es: Vec<SignedEntry>| {
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es)));
        s.nodes[to].receive(from, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    };
    hand(&mut s, 1, k0, vec![e1.clone(), e2.clone(), orig.clone(), e4.clone(), e5.clone(), e6.clone()]);
    hand(&mut s, 0, k1, vec![e1, alt.clone(), e4, e5, e6]);
    let t = s.now / MS;
    s.run(t + 100);
    hand(&mut s, 0, k1, vec![e2]);
    let t = s.now / MS;
    s.run(t + 1_000);
    let chain = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    let eq = s.events[0]
        .iter()
        .filter(|e| matches!(e, AgreeEvent::Equivocation { author, seq: 3, .. } if *author == k2))
        .count();
    let broken = s.events[0].iter().filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. })).count();
    eprintln!(
        "node 0: holds the original {}, {eq} equivocation(s) at 3, {broken} broken promise(s)",
        s.nodes[0].holds_entry(&chain, &orig.id())
    );
    assert!(s.nodes[0].holds_entry(&chain, &orig.id()), "node 0 never fetched the other branch");
    assert!(eq >= 1, "node 0 recorded no fork at seq 3");
}

/// (M2 F6, @logic-eng's D item 9) `horizon_holder` names the member that holds h still, with its own horizon, which is
/// h: n = 3 (seed 711), member 2 goes silent at 1 s. A second later member 0's h stands at member 2's and the holder is
/// member 2; before, with everyone heard, it named whoever was lowest at h.
#[test]
fn the_horizon_holder_is_the_silent_member() {
    let mut s = Sim::new(3, 711);
    s.run(1_000);
    let before = pe_seams::EntrySource::horizon_holder(&s.nodes[0]);
    let h = pe_seams::EntrySource::horizon(&s.nodes[0]);
    assert_eq!(before.map(|(_, f)| f), h, "the holder's own horizon is h");
    s.mute = Some((2, s.now / MS, i64::MAX));
    let t = s.now / MS;
    s.run(t + 1_000);
    let holder = pe_seams::EntrySource::horizon_holder(&s.nodes[0]);
    let h = pe_seams::EntrySource::horizon(&s.nodes[0]);
    eprintln!("before {before:?}; after the silence: holder {holder:?}, h {h:?}");
    assert_eq!(holder.map(|(k, _)| k), Some(s.keys.key(2)), "the silent member holds h");
    assert_eq!(holder.map(|(_, f)| f), h, "at h");
}

/// (M2 F6, the coordinator's ruling on void reasons) An entry already served that loses a fork is void as `Fork`, never
/// `Late`: n = 3 (seed 712). Node 0 serves a twin's seq 3 (the higher id), then is handed the other seq 3 (the lower).
/// Its served entry is now void with reason `Fork`, reported once as `Voided`, and `void_reason` says so to the replica.
#[test]
fn a_served_entry_that_loses_a_fork_is_void_as_fork() {
    let mut s = Sim::new(3, 712);
    s.every_ms[2] = 0;
    s.run(1_000);
    let (k1, k2) = (s.keys.key(1), s.keys.key(2));
    let p = s.clock.frame_at(HostTime(s.now)).unwrap().0;
    let mut a = s.builders[2].clone();
    let e1 = a.next(Class::Input, Frame(p + 20), Bytes::from(vec![1u8; 8]));
    let e2 = a.next(Class::Input, Frame(p + 20), Bytes::from(vec![1u8; 8]));
    let c1 = a.clone().next(Class::Input, Frame(p + 21), Bytes::from(vec![2u8; 8]));
    let c2 = a.clone().next(Class::Input, Frame(p + 21), Bytes::from(vec![3u8; 8]));
    let (low, high) = if c1.id() < c2.id() { (c1, c2) } else { (c2, c1) };
    let hand = |s: &mut Sim, es: Vec<SignedEntry>| {
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es)));
        s.nodes[0].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    };
    hand(&mut s, vec![e1, e2, high.clone()]);
    let t = s.now / MS;
    s.run(t + 100);
    let at = high.entry.stamp;
    let served = |s: &Sim, id: EntryRef| s.nodes[0].entries_at(at).unwrap_or(&[]).iter().any(|e| e.id() == id);
    assert!(served(&s, high.id()), "the higher copy served before the fork is known");
    hand(&mut s, vec![low.clone()]);
    let t = s.now / MS;
    s.run(t + 100);
    let reason = pe_seams::EntrySource::void_reason(&s.nodes[0], &high.id());
    let voided: Vec<&AgreeEvent> = s.events[0]
        .iter()
        .filter(|e| matches!(e, AgreeEvent::Voided { entry, author, .. } if *entry == high.id() && *author == k2))
        .collect();
    eprintln!("void reason {reason:?}; events {voided:?}");
    assert!(served(&s, low.id()) && !served(&s, high.id()), "the lower copy won");
    assert_eq!(reason, Some(pe_seams::agree::VoidReason::Fork));
    assert_eq!(voided.len(), 1, "reported once");
    // (Part 2, @engine-architect's slot row) The refork moved the path at its seq: the path's id there is the winner
    // now (its `path_high` slot cut and set again), so a by-chain reader whose cursor sits there reads the chain again.
    let (chain, author, seq) = (low.entry.chain, low.entry.author, low.entry.seq);
    let at = |s: &Sim, q: u64| pe_seams::EntrySource::path_id(&s.nodes[0], &chain, &author, q);
    assert_eq!(at(&s, seq), pe_seams::PathAt::Entry(low.id()), "the winner is the path's entry");
    assert_ne!(at(&s, seq), pe_seams::PathAt::Entry(high.id()), "no longer the loser");
}

/// (S2 v1.33, @fable-reviewer; part 2) Two copies at seq s arrive above a hole, the higher id first, then the hole
/// fills: the lower copy links. Above the hole the path doesn't reach s (`Beyond`); once it links, the path's entry at s
/// is the lower copy, never the higher.
#[test]
fn two_copies_above_a_hole_count_as_a_fork_once_the_hole_fills() {
    let mut s = Sim::new(3, 714);
    s.every_ms[2] = 0;
    s.run(1_000);
    let k1 = s.keys.key(1);
    let p = s.clock.frame_at(HostTime(s.now)).unwrap().0;
    let mut a = s.builders[2].clone();
    let hole = a.next(Class::Input, Frame(p + 20), Bytes::from(vec![1u8; 8]));
    let c1 = a.clone().next(Class::Input, Frame(p + 21), Bytes::from(vec![2u8; 8]));
    let c2 = a.clone().next(Class::Input, Frame(p + 21), Bytes::from(vec![3u8; 8]));
    let (low, high) = if c1.id() < c2.id() { (c1, c2) } else { (c2, c1) };
    let hand = |s: &mut Sim, es: Vec<SignedEntry>| {
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es)));
        s.nodes[0].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    };
    let (chain, seq) = (low.entry.chain, low.entry.seq);
    hand(&mut s, vec![high.clone()]);
    hand(&mut s, vec![low.clone()]);
    let author = low.entry.author;
    let at = |s: &Sim| pe_seams::EntrySource::path_id(&s.nodes[0], &chain, &author, seq);
    assert_eq!(at(&s), pe_seams::PathAt::Beyond, "above the hole: the path doesn't reach s");
    hand(&mut s, vec![hole]);
    let t = s.now / MS;
    s.run(t + 100);
    assert_eq!(at(&s), pe_seams::PathAt::Entry(low.id()), "the lower copy is the path's, once the hole fills");
    let served =
        |s: &Sim, id: EntryRef| s.nodes[0].entries_at(low.entry.stamp).unwrap_or(&[]).iter().any(|e| e.id() == id);
    assert!(served(&s, low.id()) && !served(&s, high.id()), "the lower copy links");
}

/// (S2 v1.33; part 2) A back-stamped entry voids at link (`voided_on`), but it is no branch change: it stays the path's
/// entry at its seq, so a by-chain reader of the lacked note doesn't read the chain again for it.
#[test]
fn a_back_stamp_is_no_branch_change() {
    let mut s = Sim::new(3, 713);
    s.every_ms[2] = 0;
    s.run(1_000);
    let k1 = s.keys.key(1);
    let p = s.clock.frame_at(HostTime(s.now)).unwrap().0;
    let mut a = s.builders[2].clone();
    let e1 = a.next(Class::Input, Frame(p + 20), Bytes::from(vec![1u8; 8]));
    let e2 = a.next(Class::Input, Frame(p + 10), Bytes::from(vec![2u8; 8]));
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e1, e2.clone()])));
    s.nodes[0].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 100);
    let chain = e2.entry.chain;
    let reason = pe_seams::EntrySource::void_reason(&s.nodes[0], &e2.id());
    assert_eq!(reason, Some(pe_seams::agree::VoidReason::BackStamped));
    assert_eq!(pe_seams::EntrySource::voided_on(&s.nodes[0], &chain, 0, e2.entry.seq), 1, "void at link");
    let at = pe_seams::EntrySource::path_id(&s.nodes[0], &chain, &e2.entry.author, e2.entry.seq);
    assert_eq!(at, pe_seams::PathAt::Entry(e2.id()), "no branch change: still the path's entry");
}

/// (The split-on-proof item, design 34 3.3 and @engine-architect's fifth row) A proof now removes its author, so no
/// honest member may ever be proven to break its promise. n = 3 (seed 731) for 24 s, each member stamping its inputs
/// as pe-app does: at its present plus a lead that rises to 30 frames and falls back (a stamp-ahead lead shedding, as
/// when the shown present steps back), never below its chain's last stamp; member 1's replica falls 60 frames behind
/// and catches up twice; member 2 is kicked at 8 s and admitted again at 10 s (a rejoin), then stamps on. Every entry is
/// signed (nothing pe-app stamps is refused) and no member raises `BrokenPromise` or `Equivocation` against anyone.
///
/// No row for a restart (@fable-reviewer): a new process starts with no chain head and a chain nonce of its own, each
/// session has a fresh line its announcements are signed over, and a restarted game whose old membership is still
/// open is refused at the join (pe-app's `STILL_COUNTED`), so it only comes back behind a new `Admit`: the rejoin
/// here. The highest next-stamp frame a node announced (`announced_next`) lives in memory only: if restarting in place
/// (`Rechain`) is ever built, it must be saved and restored, or a restarted honest game can stamp below a promise it
/// made before the restart and be split off. No row for a rate change or a deep re-run either: the remembered frame
/// holds whatever the rate, and a re-run signs nothing.
#[test]
fn no_honest_member_is_ever_proven_to_break_its_promise() {
    let mut s = Sim::new(3, 731);
    s.every_ms = vec![0, 0, 0];
    let mut last: [Option<Frame>; 3] = [None; 3];
    let mut kicked_at = None;
    for step in 0..480i64 {
        let ms = step * 50;
        s.behind[1] = if (ms / 4_000) % 2 == 1 { 60 } else { 0 };
        if ms == 8_000 {
            let present = s.clock.frame_at(HostTime(s.now)).unwrap();
            let payload = Remove { key: s.keys.key(2), reason: RemoveReason::Admin }.encode();
            let e =
                s.builders[0].next_unsigned(Class::Protocol, Frame(present.0.max(last[0].map_or(0, |f| f.0))), payload);
            last[0] = Some(e.stamp);
            s.nodes[0].submit(e).expect("own kick refused");
            kicked_at = Some(present);
        }
        if ms == 10_000 {
            // As pe-app writes it: at the frame's stamp, never below the chain's last.
            let present = s.clock.frame_at(HostTime(s.now)).unwrap();
            let stamp = Frame(present.0.max(last[0].map_or(0, |f| f.0)));
            let payload = crate::node::Admit::new(s.keys.key(2), ROLE_ADMIN | 1).encode();
            let e = s.builders[0].next_unsigned(Class::Protocol, stamp, payload);
            s.nodes[0].submit(e).expect("own Admit refused");
            last[0] = Some(stamp);
        }
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        for (i, last) in last.iter_mut().enumerate() {
            if i == 2 && (8_000..10_500).contains(&ms) {
                continue;
            }
            let lead = (ms / 50 % 60).min(60 - ms / 50 % 60) as u64;
            let stamp = Frame((present.0 + lead).max(last.map_or(0, |f| f.0)));
            let e = s.builders[i].next_unsigned(Class::Input, stamp, Bytes::from(vec![i as u8; 8]));
            let r = s.nodes[i].submit(e);
            assert!(r.is_ok(), "member {i} at {ms} ms: {stamp:?} refused {:?}", r.err());
            *last = Some(stamp);
        }
        s.run(ms + 50);
    }
    assert!(kicked_at.is_some());
    for i in 0..3 {
        let proofs: Vec<_> = s.events[i]
            .iter()
            .filter(|e| matches!(e, AgreeEvent::BrokenPromise { .. } | AgreeEvent::Equivocation { .. }))
            .collect();
        assert!(proofs.is_empty(), "member {i} holds a proof against an honest member: {proofs:?}");
    }
}
