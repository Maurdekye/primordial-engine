//! The order systems run in within a frame (logic.md 3.5), from the fields each one reads and writes.
//!
//! Every system of every active script is a node, and so is the physics step (PHYSICS). For each field:
//! - its writers form a chain by key, the oldest first, so each sees the one before and the last write stands. A
//!   writer pinned as the field's last (a field hook, later) comes after the others whatever its key;
//! - each pure reader runs after every writer of the field, so it sees the write that stands;
//! - a `prev` read runs before every writer, so it sees the value from before this step's writes.
//!
//! A declared stage is a hard edge: before PHYSICS for `pre_physics`, after it for `post_physics`. Every other edge is
//! soft. A soft edge the declared stages can never meet (from a later side to an earlier one: post to pre, PHYSICS to
//! pre, post to PHYSICS) is reported as a [`Break`] at once and left out of the graph, so it never pulls the systems
//! of one stage into a cycle with each other (@fable-reviewer's review). The order is Tarjan's strongly connected
//! components, then Kahn's sort of the condensed graph, taking the
//! component with the lowest key first. A component that is a cycle runs its lowest-keyed member with no hard edge
//! into it from inside the cycle first, drops that member's incoming edges from the cycle (each one reported as a
//! [`Break`]), and sorts the rest again the same way. Hard edges only run into or out of PHYSICS, so they can't form a
//! cycle on their own, and such a member always exists. PHYSICS has the highest key, so an unrelated system runs before
//! it (`pre_physics`).
//!
//! A system without a declared stage runs `pre_physics` when it sorts before PHYSICS, otherwise `post_physics`. The
//! result is a pure function of the nodes and the pins. It doesn't depend on the order the nodes are given in, because
//! keys are distinct and every choice goes by key.
//!
//! **Pinned breaks** (the user's 2026-11-29 ruling: where a cycle breaks is the player's to choose): a [`Pin`] names one
//! system's read of one field, where a cycle through it is cut. Pins apply one at a time, in the order given (the
//! world's row order, @fable-reviewer's F2). A pin applies only when its read lies on a cycle: some writer of the field
//! and the reader are in one strongly connected component of the graph as the earlier pins left it. Then each such
//! writer's read edge into the reader is dropped (reported as a [`Break`]), and a pinned `prev` edge takes its place:
//! the reader runs before that writer and reads the field one step late. A pin whose read is on no cycle is
//! [`PinUse::Unused`], kept for when one forms. A cycle that remains is broken by the default rule, which never picks
//! a member with a pinned edge into it from inside the cycle (F1). If every member has one, a pinned edge is dropped
//! instead: the highest pin's among those whose drop frees their member, else the highest pin's. That pin is
//! [`PinUse::NotHonoured`].

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

/// The order's version, in the runner's identity (pe-logic `identity`): bumped whenever the same world could order
/// differently, such as a change to this sort, to where a script's age comes from, to the physics step's field table, or
/// to what counts as a read or a write. Two runners whose orders differ never share an identity. Version 2: field grain
/// (manifest v3), and a system with any `reads:` entry reads Transform. Version 3: the physics step's table names the
/// Transform fields it writes (chunk, pos, rot), not the whole component. Version 4: a system declared `physics: true`
/// feeds the physics step, so it runs before PHYSICS. Version 5: pins per field, a pin cuts every read of the writers
/// it selects, the first pin to select a writer decides it, and kept pins (logic.md 3.5). Version 6: a script the world
/// has stopped has no place in it.
pub const ORDER_VERSION: u32 = 6;

/// Which side of the physics step a system runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    Pre,
    Post,
}

/// One system as the order sees it. `K` is its key (the script's age, then the system's index), `F` a field.
#[derive(Clone, Debug)]
pub struct Node<K, F> {
    pub key: K,
    /// The declared stage, if any: a hard constraint.
    pub stage: Option<Side>,
    /// Fields it reads and doesn't write. A field it writes is read too, and is listed only in `writes`.
    pub reads: BTreeSet<F>,
    /// Fields it reads as they were before this step's writes (`prev`).
    pub prev: BTreeSet<F>,
    pub writes: BTreeSet<F>,
    /// Fields it writes last whatever its key (room for field hooks).
    pub last: BTreeSet<F>,
    /// It gives the physics step input through host calls (`set_velocity`, `place_player`).
    pub feeds_physics: bool,
}

impl<K, F: Ord> Node<K, F> {
    pub fn new(key: K) -> Node<K, F> {
        Node {
            key,
            stage: None,
            reads: BTreeSet::new(),
            prev: BTreeSet::new(),
            writes: BTreeSet::new(),
            last: BTreeSet::new(),
            feeds_physics: false,
        }
    }
}

/// The fields the physics step reads and writes (one table for the whole Physics stage).
#[derive(Clone, Debug)]
pub struct Physics<F> {
    pub reads: BTreeSet<F>,
    pub writes: BTreeSet<F>,
}

impl<F> Default for Physics<F> {
    fn default() -> Self {
        Physics { reads: BTreeSet::new(), writes: BTreeSet::new() }
    }
}

/// A node of the graph: a system by its index in the input, or the physics step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum At {
    System(usize),
    Physics,
}

/// Why one node must run before another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why<F> {
    /// `to` reads the field `from` writes.
    Read(F),
    /// `from` and `to` both write the field, `from` first.
    Chain(F),
    /// `from` reads the field as it was before `to` writes it.
    Prev(F),
    /// `from` gives the physics step input through host calls.
    FeedsPhysics,
}

/// An edge `from` -> `to` a cycle dropped: `to` runs before `from` after all.
/// - [`Why::Read`]: `to` reads the field one step late.
/// - [`Why::Chain`]: `from`'s write stands over `to`'s.
/// - [`Why::Prev`]: `from` sees `to`'s write from this step.
/// - [`Why::FeedsPhysics`]: `from`'s physics input reaches the next step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Break<F> {
    pub from: At,
    pub to: At,
    pub why: Why<F>,
}

/// The order of one frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order<F> {
    /// Systems that run before the physics step, in order, by their index in the input.
    pub pre: Vec<usize>,
    /// Systems that run after it, in order.
    pub post: Vec<usize>,
    /// Every edge a cycle dropped: the pins' cuts first, in pin order, then the rest in the order the cycles were
    /// broken.
    pub breaks: Vec<Break<F>>,
    /// What became of each pin, in the order they were given.
    pub pins: Vec<PinUse>,
    /// The writers each pin decided, one list per pin: those it selected first (a kept pin's stay on time, a cut
    /// pin's go late). What the console names as the row that holds a read.
    pub decided: Vec<Vec<At>>,
}

/// A pinned break: system `reader` (its index in the input) reads `fields` one step late wherever such a read closes
/// a cycle. A pin names a component, so at field grain it covers each of that component's fields the reader reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin<F> {
    pub reader: usize,
    pub fields: BTreeSet<F>,
    /// A kept pin (pe-world `PinRow::Kept`): it cuts nothing, but the writers it selects are decided, so a later pin
    /// doesn't cut them.
    pub kept: bool,
}

impl<F: Ord> Pin<F> {
    /// A pin on one field.
    pub fn one(reader: usize, field: F) -> Pin<F> {
        Pin { reader, fields: BTreeSet::from([field]), kept: false }
    }
}

/// What became of a [`Pin`] this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinUse {
    /// Its read was on a cycle and is cut there.
    Cut,
    /// Its read is on no cycle (or its reader isn't running), so nothing is cut: kept for when one forms.
    Unused,
    /// Its read is on a cycle, but not all of it could be cut there: a declared stage keeps the reader after one of
    /// the writers, or a cycle left only pinned members to break and one of its pinned edges was dropped. For a kept
    /// pin: its read is still one step late, as the default rule broke the cycle there.
    NotHonoured,
    /// A kept pin that holds: it turned a `prev` read current, or kept a writer from a later pin's cut.
    Kept,
    /// An earlier pin (its index) already decided one of the writers this pin selects, so that writer goes the earlier
    /// pin's way (logic.md 3.5: the first row to select a writer decides). It wins over [`PinUse::NotHonoured`]: a
    /// pin both shadowed and partly held by a stage reports only this.
    Shadowed(usize),
    /// It names a field its component doesn't have (said, so a typo doesn't look like a pin waiting for a cycle).
    NoSuchField,
}

#[derive(Clone, Debug)]
struct Edge<F> {
    from: usize,
    to: usize,
    hard: bool,
    why: Option<Why<F>>,
    /// False for an edge the declared stages can never meet, or one a pin cut: reported, and left out of the graph.
    linked: bool,
    /// The pin (its index) whose `prev` edge this is.
    pin: Option<usize>,
}

/// The order of these systems around this physics step, with no pins.
pub fn order<K: Ord + Clone, F: Ord + Clone>(nodes: &[Node<K, F>], physics: &Physics<F>) -> Order<F> {
    order_pinned(nodes, physics, &[])
}

/// Every read on a cycle of these systems with no pins, as (writer, reader, field): the reads a pin can cut. In the
/// graph's edge order, so the same on every machine.
pub fn cycle_reads<K: Ord + Clone, F: Ord + Clone>(nodes: &[Node<K, F>], physics: &Physics<F>) -> Vec<(At, At, F)> {
    let g = Graph::new(nodes, physics);
    let all: BTreeSet<usize> = (0..=nodes.len()).collect();
    let mut comp_of = BTreeMap::new();
    for (c, comp) in g.components(&all).into_iter().enumerate() {
        for v in comp {
            comp_of.insert(v, c);
        }
    }
    (g.edges.iter())
        .filter(|e| e.linked && comp_of.get(&e.from) == comp_of.get(&e.to))
        .filter_map(|e| match &e.why {
            Some(Why::Read(f)) => Some((g.at(e.from), g.at(e.to), f.clone())),
            _ => None,
        })
        .collect()
}

/// The order of these systems around this physics step, with these pins, in the world's order.
pub fn order_pinned<K: Ord + Clone, F: Ord + Clone>(
    nodes: &[Node<K, F>],
    physics: &Physics<F>,
    pins: &[Pin<F>],
) -> Order<F> {
    let mut g = Graph::new(nodes, physics);
    g.pin(pins);
    g.run()
}

struct Graph<'a, K, F> {
    nodes: &'a [Node<K, F>],
    edges: Vec<Edge<F>>,
    /// Incoming and outgoing edges of each node, by edge index. Node `nodes.len()` is PHYSICS.
    into: Vec<Vec<usize>>,
    out: Vec<Vec<usize>>,
    breaks: Vec<Break<F>>,
    /// Each pin's use, and the read edges its cuts dropped: (pin, writer, the break).
    pins: Vec<PinUse>,
    decided: Vec<Vec<At>>,
    cuts: Vec<(usize, usize, Break<F>)>,
    /// Pinned edges a cycle dropped (reader, writer, field): reported once the order says which side the reader fell.
    unpinned: Vec<(usize, usize, F)>,
}

/// A node's key for every choice: a system's own key, and PHYSICS above all of them.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Rank<K> {
    System(K),
    Physics,
}

impl<'a, K: Ord + Clone, F: Ord + Clone> Graph<'a, K, F> {
    fn new(nodes: &'a [Node<K, F>], physics: &Physics<F>) -> Graph<'a, K, F> {
        let n = nodes.len();
        let p = n;
        let mut g = Graph {
            nodes,
            edges: Vec::new(),
            into: vec![Vec::new(); n + 1],
            out: vec![Vec::new(); n + 1],
            breaks: Vec::new(),
            pins: Vec::new(),
            decided: Vec::new(),
            cuts: Vec::new(),
            unpinned: Vec::new(),
        };
        // Every field anything names, with its writers, readers and prev readers (PHYSICS among them).
        #[derive(Default)]
        struct Uses {
            writers: Vec<usize>,
            readers: Vec<usize>,
            prev: Vec<usize>,
        }
        let mut fields: BTreeMap<F, Uses> = BTreeMap::new();
        for (i, s) in nodes.iter().enumerate() {
            for f in &s.writes {
                fields.entry(f.clone()).or_default().writers.push(i);
            }
            for f in s.reads.iter().filter(|f| !s.writes.contains(f) && !s.prev.contains(f)) {
                fields.entry(f.clone()).or_default().readers.push(i);
            }
            for f in s.prev.iter().filter(|f| !s.writes.contains(f)) {
                fields.entry(f.clone()).or_default().prev.push(i);
            }
        }
        for f in &physics.writes {
            fields.entry(f.clone()).or_default().writers.push(p);
        }
        for f in physics.reads.iter().filter(|f| !physics.writes.contains(f)) {
            fields.entry(f.clone()).or_default().readers.push(p);
        }
        for (f, mut uses) in fields {
            uses.writers.sort_by(|&a, &b| {
                let last = |v: usize| v < n && nodes[v].last.contains(&f);
                (last(a), g.rank(a)).cmp(&(last(b), g.rank(b)))
            });
            // Every older writer before every younger one, so a dropped chain edge always says whose write stands.
            for (i, &older) in uses.writers.iter().enumerate() {
                for &younger in &uses.writers[i + 1..] {
                    g.edge(older, younger, false, Some(Why::Chain(f.clone())));
                }
            }
            for &r in &uses.readers {
                for &w in &uses.writers {
                    g.edge(w, r, false, Some(Why::Read(f.clone())));
                }
            }
            for &r in &uses.prev {
                for &w in &uses.writers {
                    g.edge(r, w, false, Some(Why::Prev(f.clone())));
                }
            }
        }
        for (i, s) in nodes.iter().enumerate() {
            if s.feeds_physics {
                g.edge(i, p, false, Some(Why::FeedsPhysics));
            }
            match s.stage {
                Some(Side::Pre) => g.edge(i, p, true, None),
                Some(Side::Post) => g.edge(p, i, true, None),
                None => {}
            }
        }
        g
    }

    fn edge(&mut self, from: usize, to: usize, hard: bool, why: Option<Why<F>>) {
        if from == to {
            return;
        }
        let e = self.edges.len();
        if !hard
            && let (Some(a), Some(b)) = (self.side(from), self.side(to))
            && a > b
        {
            let why = why.clone().expect("a soft edge has a reason");
            self.breaks.push(Break { from: self.at(from), to: self.at(to), why: why.clone() });
            self.edges.push(Edge { from, to, hard, why: Some(why), linked: false, pin: None });
            return;
        }
        self.edges.push(Edge { from, to, hard, why, linked: true, pin: None });
        self.out[from].push(e);
        self.into[to].push(e);
    }

    /// Takes edge `e` out of the graph.
    fn unlink(&mut self, e: usize) {
        let (from, to) = (self.edges[e].from, self.edges[e].to);
        self.edges[e].linked = false;
        self.out[from].retain(|&x| x != e);
        self.into[to].retain(|&x| x != e);
    }

    /// Applies the pins one at a time, in order (module doc). A pin selects the *writers*: those on its reader's cycle
    /// that write a field it names. Each selected writer's reads into the reader all go late, since the reader now runs
    /// before it; cutting only the named field's edge would leave the writer's other edges closing the same cycle, for
    /// the default rule to break elsewhere (@fable-reviewer's F1). The first pin to select a writer decides it: a later
    /// one skips it and is [`PinUse::Shadowed`]. A kept pin cuts nothing, but decides the writers it selects.
    fn pin(&mut self, pins: &[Pin<F>]) {
        let n = self.nodes.len();
        let all: BTreeSet<usize> = (0..=n).collect();
        let mut decided: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        for (k, pin) in pins.iter().enumerate() {
            let r = pin.reader;
            let comp = if r < n { self.components(&all).into_iter().find(|c| c.contains(&r)) } else { None };
            let selected: BTreeSet<usize> = match &comp {
                Some(comp) if comp.len() > 1 => (self.into[r].iter())
                    .map(|&e| &self.edges[e])
                    .filter(|e| {
                        comp.contains(&e.from) && matches!(&e.why, Some(Why::Read(f)) if pin.fields.contains(f))
                    })
                    .map(|e| e.from)
                    .collect(),
                _ => BTreeSet::new(),
            };
            let mut shadowed = None;
            let mut writers = Vec::new();
            for w in selected {
                match decided.get(&(r, w)) {
                    Some(&by) => shadowed = shadowed.or(Some(by)),
                    None => {
                        decided.insert((r, w), k);
                        writers.push(w);
                    }
                }
            }
            self.decided.push(writers.iter().map(|&w| self.at(w)).collect());
            if pin.kept {
                self.pins.push(match (shadowed, writers.is_empty()) {
                    (Some(by), _) => PinUse::Shadowed(by),
                    (None, false) => PinUse::Kept,
                    (None, true) => PinUse::Unused,
                });
                continue;
            }
            let on_cycle: Vec<usize> = match writers.is_empty() {
                true => Vec::new(),
                false => (self.into[r].iter().copied())
                    .filter(|&e| {
                        writers.contains(&self.edges[e].from) && matches!(&self.edges[e].why, Some(Why::Read(_)))
                    })
                    .collect(),
            };
            if on_cycle.is_empty() {
                self.pins.push(shadowed.map_or(PinUse::Unused, PinUse::Shadowed));
                continue;
            }
            // A declared stage outranks a pin: the reader can't run before a writer on an earlier side (a
            // `post_physics` reader of a field PHYSICS writes). Those reads stay, and the pin is not honoured.
            let (cut, kept): (Vec<usize>, Vec<usize>) =
                on_cycle.into_iter().partition(|&e| self.meets(r, self.edges[e].from));
            self.pins.push(match (shadowed, kept.is_empty()) {
                (Some(by), _) => PinUse::Shadowed(by),
                (None, true) => PinUse::Cut,
                (None, false) => PinUse::NotHonoured,
            });
            for e in cut {
                let w = self.edges[e].from;
                let Some(Why::Read(f)) = self.edges[e].why.clone() else { unreachable!("a read edge, matched above") };
                self.unlink(e);
                self.cuts.push((k, w, Break { from: self.at(w), to: self.at(r), why: Why::Read(f.clone()) }));
                // Both ends are in one component, so the stages can meet this edge too: it is linked.
                let at = self.edges.len();
                self.edge(r, w, false, Some(Why::Prev(f)));
                self.edges[at].pin = Some(k);
            }
        }
    }

    /// Whether the declared stages let `from` run before `to`.
    fn meets(&self, from: usize, to: usize) -> bool {
        !matches!((self.side(from), self.side(to)), (Some(a), Some(b)) if a > b)
    }

    /// Where a node runs, if the stages fix it: 0 a declared `pre_physics`, 1 PHYSICS, 2 a declared `post_physics`.
    fn side(&self, v: usize) -> Option<u8> {
        match self.nodes.get(v) {
            Some(s) => s.stage.map(|x| if x == Side::Pre { 0 } else { 2 }),
            None => Some(1),
        }
    }

    fn rank(&self, v: usize) -> Rank<K> {
        match self.nodes.get(v) {
            Some(s) => Rank::System(s.key.clone()),
            None => Rank::Physics,
        }
    }

    fn at(&self, v: usize) -> At {
        if v < self.nodes.len() { At::System(v) } else { At::Physics }
    }

    fn run(mut self) -> Order<F> {
        let all: BTreeSet<usize> = (0..=self.nodes.len()).collect();
        let mut sorted = Vec::with_capacity(all.len());
        self.sort(&all, &mut sorted);
        let p = self.nodes.len();
        let split = sorted.iter().position(|&v| v == p).expect("PHYSICS is a node");
        let mut breaks: Vec<Break<F>> = self.cuts.into_iter().map(|(_, _, b)| b).collect();
        breaks.extend(self.breaks);
        // A dropped pinned edge left its reader and writer free: the reader read late if it fell first, and saw this
        // step's write otherwise.
        let place = |v: usize| sorted.iter().position(|&x| x == v).expect("every node is sorted");
        for (r, w, f) in self.unpinned {
            let (from, to) = (At::System(r), if w < p { At::System(w) } else { At::Physics });
            breaks.push(if place(r) < place(w) {
                Break { from: to, to: from, why: Why::Read(f) }
            } else {
                Break { from, to, why: Why::Prev(f) }
            });
        }
        Order {
            pre: sorted[..split].to_vec(),
            post: sorted[split + 1..].to_vec(),
            breaks,
            pins: self.pins,
            decided: self.decided,
        }
    }

    /// Appends `members` to `out` in order, breaking the cycles among them.
    fn sort(&mut self, members: &BTreeSet<usize>, out: &mut Vec<usize>) {
        let comps = self.components(members);
        let mut comp_of = BTreeMap::new();
        for (c, comp) in comps.iter().enumerate() {
            for &v in comp {
                comp_of.insert(v, c);
            }
        }
        // The condensed graph: each component's successors and the count of its predecessors (edges, not distinct).
        let mut succ: Vec<Vec<usize>> = vec![Vec::new(); comps.len()];
        let mut waiting = vec![0usize; comps.len()];
        for &v in members {
            for &e in &self.out[v] {
                let w = self.edges[e].to;
                let (Some(&a), Some(&b)) = (comp_of.get(&v), comp_of.get(&w)) else { continue };
                if a != b {
                    succ[a].push(b);
                    waiting[b] += 1;
                }
            }
        }
        let mut ready: BinaryHeap<Reverse<(Rank<K>, usize)>> = BinaryHeap::new();
        for (c, comp) in comps.iter().enumerate() {
            if waiting[c] == 0 {
                ready.push(Reverse((self.least(comp), c)));
            }
        }
        while let Some(Reverse((_, c))) = ready.pop() {
            let comp = &comps[c];
            if comp.len() == 1 {
                out.push(*comp.first().expect("one member"));
            } else {
                self.break_cycle(comp, out);
            }
            for &d in &succ[c] {
                waiting[d] -= 1;
                if waiting[d] == 0 {
                    ready.push(Reverse((self.least(&comps[d]), d)));
                }
            }
        }
    }

    fn least(&self, comp: &BTreeSet<usize>) -> Rank<K> {
        comp.iter().map(|&v| self.rank(v)).min().expect("a component has a member")
    }

    /// Runs one cycle: its first member, then the rest sorted again. The first is the lowest-keyed member with no hard
    /// or pinned edge into it from inside the cycle; if every member has one, a pinned edge goes instead (module doc).
    fn break_cycle(&mut self, comp: &BTreeSet<usize>, out: &mut Vec<usize>) {
        let held = |g: &Self, v: usize, pinned: bool| {
            g.into[v].iter().any(|&e| {
                let edge = &g.edges[e];
                comp.contains(&edge.from) && (edge.hard || (pinned && edge.pin.is_some()))
            })
        };
        let first = comp.iter().copied().filter(|&v| !held(self, v, true)).min_by_key(|&v| self.rank(v));
        let Some(first) = first else {
            // Only held members: a pinned edge goes, and the cycle is sorted again. The highest pin's edge whose drop
            // frees its member (no other hard or pinned edge into it from the cycle), so one drop is enough; if none
            // would, the highest pin's (@fable-reviewer's L3).
            let pinned: Vec<usize> = (comp.iter())
                .flat_map(|&v| self.into[v].iter().copied())
                .filter(|&e| comp.contains(&self.edges[e].from) && self.edges[e].pin.is_some())
                .collect();
            let frees = |e: usize| {
                let to = self.edges[e].to;
                !self.into[to].iter().any(|&x| {
                    let edge = &self.edges[x];
                    x != e && comp.contains(&edge.from) && (edge.hard || edge.pin.is_some())
                })
            };
            let highest = |es: &mut dyn Iterator<Item = usize>| es.max_by_key(|&e| (self.edges[e].pin, e));
            let e = highest(&mut pinned.iter().copied().filter(|&e| frees(e)))
                .or_else(|| highest(&mut pinned.iter().copied()))
                .expect("hard edges can't cycle on their own, so a member is held by a pinned edge");
            let edge = self.edges[e].clone();
            let k = edge.pin.expect("pinned");
            self.unlink(e);
            self.pins[k] = PinUse::NotHonoured;
            self.cuts.retain(|&(p, w, _)| !(p == k && w == edge.to));
            let Some(Why::Prev(f)) = edge.why else { unreachable!("a pinned edge is a prev edge") };
            self.unpinned.push((edge.from, edge.to, f));
            self.sort(comp, out);
            return;
        };
        let dropped: Vec<Break<F>> = self.into[first]
            .iter()
            .map(|&e| &self.edges[e])
            .filter(|edge| comp.contains(&edge.from))
            .inspect(|edge| debug_assert!(edge.linked, "only linked edges are in the graph"))
            .map(|edge| Break {
                from: self.at(edge.from),
                to: self.at(first),
                why: edge.why.clone().expect("only hard edges have no reason, and none comes in here"),
            })
            .collect();
        self.breaks.extend(dropped);
        out.push(first);
        let mut rest = comp.clone();
        rest.remove(&first);
        self.sort(&rest, out);
    }

    /// Tarjan's strongly connected components of the graph restricted to `members`.
    fn components(&self, members: &BTreeSet<usize>) -> Vec<BTreeSet<usize>> {
        struct Walk {
            index: BTreeMap<usize, usize>,
            low: BTreeMap<usize, usize>,
            stack: Vec<usize>,
            on: BTreeSet<usize>,
            comps: Vec<BTreeSet<usize>>,
        }
        fn visit<K, F>(g: &Graph<'_, K, F>, members: &BTreeSet<usize>, v: usize, w: &mut Walk) {
            let i = w.index.len();
            w.index.insert(v, i);
            w.low.insert(v, i);
            w.stack.push(v);
            w.on.insert(v);
            for &e in &g.out[v] {
                let u = g.edges[e].to;
                if !members.contains(&u) {
                    continue;
                }
                if !w.index.contains_key(&u) {
                    visit(g, members, u, w);
                    let l = w.low[&u].min(w.low[&v]);
                    w.low.insert(v, l);
                } else if w.on.contains(&u) {
                    let l = w.index[&u].min(w.low[&v]);
                    w.low.insert(v, l);
                }
            }
            if w.low[&v] == w.index[&v] {
                let mut comp = BTreeSet::new();
                loop {
                    let u = w.stack.pop().expect("v is on the stack");
                    w.on.remove(&u);
                    comp.insert(u);
                    if u == v {
                        break;
                    }
                }
                w.comps.push(comp);
            }
        }
        let mut w = Walk {
            index: BTreeMap::new(),
            low: BTreeMap::new(),
            stack: Vec::new(),
            on: BTreeSet::new(),
            comps: Vec::new(),
        };
        for &v in members {
            if !w.index.contains_key(&v) {
                visit(self, members, v, &mut w);
            }
        }
        w.comps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type F = (&'static str, &'static str);

    fn node(key: u32) -> Node<u32, F> {
        Node::new(key)
    }

    fn set(fields: &[F]) -> BTreeSet<F> {
        fields.iter().copied().collect()
    }

    fn physics() -> Physics<F> {
        Physics {
            reads: set(&[("Transform", "pos"), ("Velocity", "v")]),
            writes: set(&[("Transform", "pos"), ("BodyState", "v")]),
        }
    }

    /// The `positions` test script: `walk` (pre, reads Where.step, writes Transform) and `locate` (post, reads
    /// Transform, writes Where), around physics. Both declared stages hold, and at component grain the cycle breaks
    /// at walk's read of Where: walk reads it one step late.
    #[test]
    fn declared_stages_hold_through_a_cycle_with_physics() {
        let mut walk = node(1);
        walk.stage = Some(Side::Pre);
        walk.reads = set(&[("Where", "all")]);
        walk.writes = set(&[("Transform", "pos")]);
        let mut locate = node(2);
        locate.stage = Some(Side::Post);
        locate.reads = set(&[("Transform", "pos")]);
        locate.writes = set(&[("Where", "all")]);
        let o = order(&[walk, locate], &physics());
        assert_eq!((o.pre, o.post), (vec![0], vec![1]));
        assert_eq!(o.breaks, vec![Break { from: At::System(1), to: At::System(0), why: Why::Read(("Where", "all")) }]);
    }

    /// A 3-cycle a -> b -> c -> a loses one read, not two: a runs first and only c -> a is dropped.
    /// A two-system cycle: A writes x and reads y, B writes y and reads x. A is older, so by default A runs first
    /// and reads y late. A pin on B's read of x moves the break: B runs first and reads x late.
    #[test]
    fn a_pin_moves_the_break() {
        let mut a = node(0);
        a.writes = set(&[("A", "x")]);
        a.reads = set(&[("B", "y")]);
        let mut b = node(1);
        b.writes = set(&[("B", "y")]);
        b.reads = set(&[("A", "x")]);
        let nodes = [a, b];
        let o = order(&nodes, &Physics::default());
        assert_eq!(o.pre, vec![0, 1]);
        assert_eq!(o.breaks, vec![Break { from: At::System(1), to: At::System(0), why: Why::Read(("B", "y")) }]);
        let o = order_pinned(&nodes, &Physics::default(), &[Pin::one(1, ("A", "x"))]);
        assert_eq!(o.pre, vec![1, 0]);
        assert_eq!(o.breaks, vec![Break { from: At::System(0), to: At::System(1), why: Why::Read(("A", "x")) }]);
        assert_eq!(o.pins, vec![PinUse::Cut]);
        // Both reads are on the cycle, so either can be pinned; nothing else is.
        let reads = cycle_reads(&nodes, &Physics::default());
        assert_eq!(reads, vec![(At::System(0), At::System(1), ("A", "x")), (At::System(1), At::System(0), ("B", "y"))]);
    }

    /// @fable-reviewer's F1: W writes C and E and reads D; R reads C (pinned) and E, and writes D. The pin cuts R's
    /// read of C, but W and R are still a cycle through E. W is older, yet the default rule mustn't pick it: that
    /// would drop the pinned edge. R runs first, reading C (pinned) and E late.
    #[test]
    fn the_default_rule_never_drops_a_pinned_edge() {
        let mut w = node(0);
        w.writes = set(&[("C", "c"), ("E", "e")]);
        w.reads = set(&[("D", "d")]);
        let mut r = node(1);
        r.writes = set(&[("D", "d")]);
        r.reads = set(&[("C", "c"), ("E", "e")]);
        let o = order_pinned(&[w, r], &Physics::default(), &[Pin::one(1, ("C", "c"))]);
        assert_eq!(o.pre, vec![1, 0]);
        assert_eq!(o.pins, vec![PinUse::Cut]);
        assert_eq!(
            o.breaks,
            vec![
                Break { from: At::System(0), to: At::System(1), why: Why::Read(("C", "c")) },
                Break { from: At::System(0), to: At::System(1), why: Why::Read(("E", "e")) },
            ]
        );
    }

    /// @fable-reviewer's L3: when only pinned members are left, the edge that goes is the highest pin's among those
    /// whose drop frees their member. Here A holds B by pin 0, and B holds A by pins 1 and 2: dropping pin 2's edge
    /// (the highest) would leave A held by pin 1, so pin 0's goes, B runs first, and pins 1 and 2 stand.
    #[test]
    fn the_fallback_drops_a_pin_that_frees_its_member() {
        let nodes = [node(0), node(1)];
        let mut g = Graph::new(&nodes, &Physics::default());
        for (k, (from, to)) in [(0, 1), (1, 0), (1, 0)].into_iter().enumerate() {
            let at = g.edges.len();
            g.edge(from, to, false, Some(Why::Prev(("A", "x"))));
            g.edges[at].pin = Some(k);
            g.pins.push(PinUse::Cut);
        }
        let o = g.run();
        assert_eq!(o.pre, vec![1, 0]);
        assert_eq!(o.pins, vec![PinUse::NotHonoured, PinUse::Cut, PinUse::Cut]);
    }

    /// A pin on a read that closes no cycle cuts nothing (the user: cuts only where a cycle must be broken).
    #[test]
    fn a_pin_off_any_cycle_is_unused() {
        let mut w = node(0);
        w.writes = set(&[("A", "x")]);
        let mut r = node(1);
        r.reads = set(&[("A", "x")]);
        let nodes = [w, r];
        let o = order_pinned(&nodes, &Physics::default(), &[Pin::one(1, ("A", "x"))]);
        assert_eq!((o.pre.clone(), o.breaks.clone(), o.pins.clone()), (vec![0, 1], vec![], vec![PinUse::Unused]));
        // A reader index past the systems (a script that isn't running) is unused too.
        let o = order_pinned(&nodes, &Physics::default(), &[Pin::one(7, ("A", "x"))]);
        assert_eq!(o.pins, vec![PinUse::Unused]);
    }

    /// F2: two pins on one cycle. The first cuts it, so the second's read is on no cycle any more: one delay, not two.
    #[test]
    fn two_pins_on_one_cycle_cut_it_once() {
        let mut a = node(0);
        a.writes = set(&[("A", "x")]);
        a.reads = set(&[("C", "z")]);
        let mut b = node(1);
        b.writes = set(&[("B", "y")]);
        b.reads = set(&[("A", "x")]);
        let mut c = node(2);
        c.writes = set(&[("C", "z")]);
        c.reads = set(&[("B", "y")]);
        let pins = [Pin::one(2, ("B", "y")), Pin::one(1, ("A", "x"))];
        let o = order_pinned(&[a, b, c], &Physics::default(), &pins);
        assert_eq!(o.pins, vec![PinUse::Cut, PinUse::Unused]);
        assert_eq!(o.breaks, vec![Break { from: At::System(1), to: At::System(2), why: Why::Read(("B", "y")) }]);
        assert_eq!(o.pre, vec![2, 0, 1]);
    }

    #[test]
    fn a_three_cycle_breaks_once() {
        let mut a = node(1);
        a.reads = set(&[("C", "x")]);
        a.writes = set(&[("A", "x")]);
        let mut b = node(2);
        b.reads = set(&[("A", "x")]);
        b.writes = set(&[("B", "x")]);
        let mut c = node(3);
        c.reads = set(&[("B", "x")]);
        c.writes = set(&[("C", "x")]);
        let o = order(&[c, b, a], &Physics::default());
        assert_eq!(o.pre, vec![2, 1, 0], "a, b, c");
        assert_eq!(o.breaks.len(), 1);
        assert_eq!(o.breaks[0].why, Why::Read(("C", "x")));
    }

    /// Writers of one field run oldest first and pure readers after the last; nothing breaks.
    #[test]
    fn writers_chain_by_key_and_readers_follow() {
        let mut reader = node(1);
        reader.reads = set(&[("H", "hp")]);
        let mut new = node(5);
        new.writes = set(&[("H", "hp")]);
        let mut old = node(3);
        old.writes = set(&[("H", "hp")]);
        let o = order(&[reader, new, old], &Physics::default());
        assert_eq!(o.pre, vec![2, 1, 0]);
        assert!(o.breaks.is_empty());
    }

    /// The order is the same whatever order the systems are given in.
    #[test]
    fn the_order_ignores_input_order() {
        let mut nodes = Vec::new();
        for k in 0..6u32 {
            let mut s = node(k);
            s.reads = set(&[(["A", "B", "C"][(k as usize + 1) % 3], "x")]);
            s.writes = set(&[(["A", "B", "C"][k as usize % 3], "x")]);
            nodes.push(s);
        }
        let keys = |o: &Order<F>, nodes: &[Node<u32, F>]| -> (Vec<u32>, Vec<u32>) {
            (o.pre.iter().map(|&i| nodes[i].key).collect(), o.post.iter().map(|&i| nodes[i].key).collect())
        };
        let first = order(&nodes, &physics());
        let want = keys(&first, &nodes);
        nodes.reverse();
        assert_eq!(keys(&order(&nodes, &physics()), &nodes), want);
        nodes.swap(1, 4);
        assert_eq!(keys(&order(&nodes, &physics()), &nodes), want);
    }

    /// Without a declared stage: an unrelated system runs pre, a reader of physics output post, a system that feeds
    /// physics pre.
    #[test]
    fn stages_are_inferred_around_physics() {
        let unrelated = node(9);
        let mut reader = node(1);
        reader.reads = set(&[("BodyState", "v")]);
        let mut feeder = node(2);
        feeder.writes = set(&[("Velocity", "v")]);
        let mut caller = node(3);
        caller.feeds_physics = true;
        let o = order(&[unrelated, reader, feeder, caller], &physics());
        assert_eq!(o.post, vec![1]);
        assert_eq!(o.pre, vec![2, 3, 0]);
        assert!(o.breaks.is_empty());
    }

    /// @fable-reviewer's case: an older writer declared post, a newer one declared pre, and a reader that also feeds
    /// the newer one. The reader still runs after every writer of the field, or the break says otherwise.
    #[test]
    fn a_reader_sees_the_write_that_stands_or_a_break_says_so() {
        let mut old = node(1);
        old.stage = Some(Side::Post);
        old.writes = set(&[("H", "hp")]);
        let mut new = node(2);
        new.stage = Some(Side::Pre);
        new.writes = set(&[("H", "hp")]);
        new.reads = set(&[("R", "out")]);
        let mut reader = node(3);
        reader.reads = set(&[("H", "hp")]);
        reader.writes = set(&[("R", "out")]);
        let o = order(&[old, new, reader], &Physics::default());
        let all: Vec<usize> = o.pre.iter().chain(&o.post).copied().collect();
        let pos = |i: usize| all.iter().position(|&v| v == i).unwrap();
        assert_eq!(o.pre, vec![1], "new is pre");
        assert!(o.post.contains(&0), "old is post");
        assert!(pos(2) > pos(0) && pos(2) > pos(1), "the reader sees the write that stands: {o:?}");
        assert_eq!(o.post, vec![0, 2]);
        assert_eq!(
            o.breaks,
            vec![
                Break { from: At::System(0), to: At::System(1), why: Why::Chain(("H", "hp")) },
                Break { from: At::System(2), to: At::System(1), why: Why::Read(("R", "out")) },
            ],
            "old's write stands over new's, and new reads R.out one step late"
        );
    }

    /// Random graphs: every system runs once, every hard edge holds, and every edge that doesn't hold is a reported
    /// break (so nothing reorders silently).
    #[test]
    fn every_unmet_edge_is_a_reported_break_and_pins_hold() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        const FIELDS: [F; 6] =
            [("A", "x"), ("A", "y"), ("B", "x"), ("Transform", "pos"), ("Velocity", "v"), ("BodyState", "v")];
        for _ in 0..400 {
            let count = 1 + next(9) as usize;
            let mut nodes = Vec::new();
            for k in 0..count {
                let mut s = node(k as u32 * 7 % 11 + 100 * k as u32);
                for f in FIELDS {
                    match next(6) {
                        0 => drop(s.writes.insert(f)),
                        1 | 2 => drop(s.reads.insert(f)),
                        3 => drop(s.prev.insert(f)),
                        _ => {}
                    }
                }
                s.stage = [None, None, Some(Side::Pre), Some(Side::Post)][next(4) as usize];
                s.feeds_physics = next(5) == 0;
                nodes.push(s);
            }
            let pins: Vec<Pin<F>> =
                (0..next(4)).map(|_| Pin::one(next(count as u64) as usize, FIELDS[next(6) as usize])).collect();
            let o = order_pinned(&nodes, &physics(), &pins);
            assert_eq!(o.pins.len(), pins.len());
            let mut place = BTreeMap::new();
            for (i, &v) in o.pre.iter().enumerate() {
                place.insert(At::System(v), i);
            }
            place.insert(At::Physics, o.pre.len());
            for (i, &v) in o.post.iter().enumerate() {
                place.insert(At::System(v), o.pre.len() + 1 + i);
            }
            assert_eq!(place.len(), count + 1, "each system once");
            let g = Graph::new(&nodes, &physics());
            for (k, e) in g.edges.iter().enumerate() {
                let (a, b) = (g.at(e.from), g.at(e.to));
                assert_eq!(e.linked, g.out[e.from].contains(&k));
                if e.linked && place[&a] < place[&b] {
                    continue;
                }
                assert!(!e.hard, "a hard edge broke: {e:?} in {o:?}");
                let why = e.why.clone().expect("a soft edge has a reason");
                assert!(o.breaks.contains(&Break { from: a, to: b, why }), "unreported: {e:?} in {o:?}");
            }
            // Only a cycle delays a value: every break is one the stages can never meet, or lies on a cycle of edges
            // they can meet (its `to` reaches its `from` through linked edges).
            let index = |x: At| match x {
                At::System(i) => i,
                At::Physics => count,
            };
            for b in &o.breaks {
                let (from, to) = (index(b.from), index(b.to));
                let unmeetable = matches!((g.side(from), g.side(to)), (Some(x), Some(y)) if x > y);
                let mut seen = BTreeSet::from([to]);
                let mut todo = vec![to];
                while let Some(v) = todo.pop() {
                    for &e in &g.out[v] {
                        if seen.insert(g.edges[e].to) {
                            todo.push(g.edges[e].to);
                        }
                    }
                }
                assert!(unmeetable || seen.contains(&from), "a break with no cycle: {b:?} in {o:?}");
            }
            for (i, s) in nodes.iter().enumerate() {
                match s.stage {
                    Some(Side::Pre) => assert!(o.pre.contains(&i)),
                    Some(Side::Post) => assert!(o.post.contains(&i)),
                    None => {}
                }
            }
            // A cut pin's reader runs before every writer whose read it cut, so it reads the field one step late.
            for (k, (pin, used)) in pins.iter().zip(&o.pins).enumerate() {
                let cuts = o.breaks.iter().filter(|b| {
                    b.to == At::System(pin.reader) && matches!(&b.why, Why::Read(f) if pin.fields.contains(f))
                });
                match used {
                    PinUse::Cut => {
                        let mut any = false;
                        for b in cuts {
                            any = true;
                            assert!(place[&b.to] < place[&b.from], "a cut pin's reader after its writer: {o:?}");
                        }
                        assert!(any, "a cut pin cut nothing: {pin:?} in {o:?}");
                    }
                    PinUse::Shadowed(by) => assert!(*by < k, "shadowed by a later pin: {o:?}"),
                    PinUse::Unused | PinUse::NotHonoured => {}
                    PinUse::Kept | PinUse::NoSuchField => panic!("no kept or unnamed pins here: {o:?}"),
                }
            }
        }
    }

    /// @fable-reviewer's review, finding 1: A (pre) reads X, B (pre) writes X and reads Y, C (post) writes Y. Only B's
    /// read of Y is forced late by the stages; A still reads X this step.
    #[test]
    fn a_read_across_the_stages_breaks_alone() {
        let mut a = node(1);
        a.stage = Some(Side::Pre);
        a.reads = set(&[("X", "x")]);
        let mut b = node(2);
        b.stage = Some(Side::Pre);
        b.writes = set(&[("X", "x")]);
        b.reads = set(&[("Y", "y")]);
        let mut c = node(3);
        c.stage = Some(Side::Post);
        c.writes = set(&[("Y", "y")]);
        let o = order(&[a, b, c], &physics());
        assert_eq!((o.pre, o.post), (vec![1, 0], vec![2]));
        assert_eq!(o.breaks, vec![Break { from: At::System(2), to: At::System(1), why: Why::Read(("Y", "y")) }]);
    }

    /// Finding 2: a (post), b (undeclared) and c (pre) all write H. The order is b, c, then a, whose write stands over
    /// both, and both are reported.
    #[test]
    fn a_write_that_stands_over_several_says_so_for_each() {
        let mut a = node(1);
        a.stage = Some(Side::Post);
        a.writes = set(&[("H", "hp")]);
        let mut b = node(2);
        b.writes = set(&[("H", "hp")]);
        let mut c = node(3);
        c.stage = Some(Side::Pre);
        c.writes = set(&[("H", "hp")]);
        let o = order(&[a, b, c], &Physics::default());
        assert_eq!((&o.pre, &o.post), (&vec![1, 2], &vec![0]));
        let over: BTreeSet<At> = o
            .breaks
            .iter()
            .filter(|x| x.from == At::System(0) && x.why == Why::Chain(("H", "hp")))
            .map(|x| x.to)
            .collect();
        assert_eq!(over, BTreeSet::from([At::System(1), At::System(2)]), "{o:?}");
    }

    /// A `prev` read runs before every writer of the field.
    #[test]
    fn a_prev_read_runs_before_the_writers() {
        let mut w = node(1);
        w.writes = set(&[("H", "hp")]);
        let mut r = node(2);
        r.prev = set(&[("H", "hp")]);
        let o = order(&[w, r], &Physics::default());
        assert_eq!(o.pre, vec![1, 0]);
        assert!(o.breaks.is_empty());
    }

    /// A field's pinned last writer comes after the others whatever its key.
    #[test]
    fn a_pinned_writer_is_last() {
        let mut hook = node(1);
        hook.writes = set(&[("H", "hp")]);
        hook.last = set(&[("H", "hp")]);
        let mut w = node(2);
        w.writes = set(&[("H", "hp")]);
        let o = order(&[hook, w], &Physics::default());
        assert_eq!(o.pre, vec![1, 0]);
    }
}
