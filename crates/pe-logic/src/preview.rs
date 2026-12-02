//! The commit's preview of the world's order (logic.md 3.5, design-ordering-r2 section 7): what a new script version
//! would change, computed with the runner's own order code ([`run::world_order`]), so it is the order the world would
//! run. pe-app turns it into `order` diagnostics on code_check, the commit's dry run and the live commit.
//!
//! - Hidden writes: a field the candidate writes that another script, or the physics step, writes too. Whose write
//!   stands comes from the computed order (the one that runs later), never from age alone.
//! - Order changes: dependencies a cycle drops that appear or go away (the difference of the two orders' break
//!   sets), and pairs of writers of one field whose order flips. Systems match by (script, system name), and a
//!   break by its kind and component, so a field named for the first time widens nothing into a change.
//! - Gone systems: one of the replaced script's systems the candidate no longer has (removed or renamed).
//! - Pin changes: a world pin whose use changes, such as a pin that a renamed system leaves unhooked.
//!
//! Not covered (3.5): systems sharing no field can still differ by event order, commands, or two `set_velocity` calls
//! on one body.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_sim::ComponentId;

use crate::manifest::Manifest;
use crate::order::{At, Order, Physics, PinUse, Why};
use crate::run::{self, CyclePin, Field, ScriptKey, WHOLE};

/// One script as the order sees it: its key, its age (`born`), its manifest and its components' ids (one per
/// manifest component, as bound).
#[derive(Clone, Debug)]
pub struct Decl {
    pub key: ScriptKey,
    pub born: u64,
    pub manifest: Arc<Manifest>,
    pub ids: Vec<ComponentId>,
}

/// A system by its script and name; `None` is the physics step.
pub type Sys = Option<(ScriptKey, String)>;

/// A field the candidate's system `mine` writes that `other` writes too.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hide {
    pub mine: String,
    pub other: Sys,
    /// The shared fields, ascending; `(c, WHOLE)` when both write all of `c` and nobody names a field of it.
    pub fields: Vec<Field>,
    /// Whether `mine` runs later, so its write stands.
    pub mine_stands: bool,
}

/// What kind of dependency changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// `to` reads what `from` writes one step late (a break), or no longer does.
    Read,
    /// `from`'s write stands over `to`'s.
    Stands,
    /// `from` sees `to`'s write from this step though it asked for last step's (a break), or no longer does.
    Prev,
    /// `from`'s physics input reaches the next step (a break), or no longer does.
    FeedsPhysics,
}

/// One change to the world's order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Change {
    pub from: Sys,
    pub to: Sys,
    pub kind: Kind,
    pub component: Option<ComponentId>,
    /// True: it holds with the candidate and didn't before; false: it held and no longer does.
    pub now: bool,
}

/// A world pin whose use changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinChange {
    pub pin: CyclePin,
    pub was: PinUse,
    pub now: PinUse,
}

/// What the candidate would change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preview {
    pub hides: Vec<Hide>,
    pub changes: Vec<Change>,
    /// The replaced script's systems the candidate doesn't have, by name.
    pub gone: Vec<String>,
    pub pins: Vec<PinChange>,
}

/// A system's reads, writes and `prev` reads (none for PHYSICS).
type Sets<'a> = (&'a BTreeSet<Field>, &'a BTreeSet<Field>, Option<&'a BTreeSet<Field>>);

/// One computed order and what it was computed over.
struct World {
    names: Vec<(ScriptKey, String)>,
    nodes: Vec<crate::order::Node<run::SystemKey, Field>>,
    physics: Physics<Field>,
    /// What PHYSICS reads and doesn't write: the graph counts it a reader only of those (order.rs `Graph::new`).
    physics_reads: BTreeSet<Field>,
    order: Order<Field>,
}

impl World {
    fn of(decls: &[&Decl], physics: &Physics<Field>, pins: &[CyclePin]) -> World {
        let mut nodes = Vec::new();
        let mut names = Vec::new();
        for d in decls {
            nodes.extend(run::nodes_of(d.key, d.born, &d.manifest, &d.ids));
            names.extend(d.manifest.systems.iter().map(|s| (d.key, s.name.clone())));
        }
        let refs: Vec<(ScriptKey, &str)> = names.iter().map(|(k, n)| (*k, n.as_str())).collect();
        let (nodes, physics, order) = run::world_order(nodes, &refs, physics, pins);
        let physics_reads = physics.reads.difference(&physics.writes).copied().collect();
        World { names, nodes, physics, physics_reads, order }
    }

    fn sys(&self, a: At) -> Sys {
        match a {
            At::System(i) => Some(self.names[i].clone()),
            At::Physics => None,
        }
    }

    /// Each system's place in the frame, PHYSICS between the stages.
    fn places(&self) -> BTreeMap<Sys, usize> {
        let mut m = BTreeMap::new();
        for (k, &i) in self.order.pre.iter().enumerate() {
            m.insert(Some(self.names[i].clone()), k);
        }
        m.insert(None, self.order.pre.len());
        for (k, &i) in self.order.post.iter().enumerate() {
            m.insert(Some(self.names[i].clone()), self.order.pre.len() + 1 + k);
        }
        m
    }

    /// The reads, writes and `prev` reads of system `s` (PHYSICS's table for `None`), if this order has it.
    fn sets(&self, s: &Sys) -> Option<Sets<'_>> {
        match s {
            None => Some((&self.physics_reads, &self.physics.writes, None)),
            Some(s) => {
                let i = self.names.iter().position(|n| n == s)?;
                let n = &self.nodes[i];
                Some((&n.reads, &n.writes, Some(&n.prev)))
            }
        }
    }

    /// Whether `from` and `to` still have the relation a dependency of `kind` on component `c` stands for: a field of
    /// `c` that `from` writes and `to` reads (`Read`), that both write (`Stands`), or that `from` reads as last step's
    /// and `to` writes (`Prev`). A break that went away because the relation did says nothing (fable's M2).
    fn relates(&self, from: &Sys, to: &Sys, kind: Kind, c: Option<ComponentId>) -> bool {
        let (Some(f), Some(t)) = (self.sets(from), self.sets(to)) else { return false };
        let meet = |a: &BTreeSet<Field>, b: &BTreeSet<Field>| a.intersection(b).any(|x| Some(x.0) == c);
        match kind {
            Kind::Read => meet(f.1, t.0),
            Kind::Stands => meet(f.1, t.1),
            Kind::Prev => f.2.is_some_and(|p| meet(p, t.1)),
            Kind::FeedsPhysics => (from.as_ref())
                .and_then(|s| self.names.iter().position(|n| n == s))
                .is_some_and(|i| self.nodes[i].feeds_physics),
        }
    }

    fn breaks(&self) -> BTreeSet<(Sys, Sys, Kind, Option<ComponentId>)> {
        (self.order.breaks.iter())
            .map(|b| {
                let (kind, c) = match &b.why {
                    Why::Read(f) => (Kind::Read, Some(f.0)),
                    Why::Chain(f) => (Kind::Stands, Some(f.0)),
                    Why::Prev(f) => (Kind::Prev, Some(f.0)),
                    Why::FeedsPhysics => (Kind::FeedsPhysics, None),
                };
                (self.sys(b.from), self.sys(b.to), kind, c)
            })
            .collect()
    }

    /// Every pair of systems (or a system and PHYSICS) writing one component's fields in common, with the
    /// component: (earlier, later) as this order runs them.
    fn writers(&self) -> BTreeSet<(Sys, Sys, ComponentId)> {
        let places = self.places();
        let mut writes: Vec<(Sys, &BTreeSet<Field>)> =
            (self.nodes.iter().enumerate()).map(|(i, n)| (Some(self.names[i].clone()), &n.writes)).collect();
        writes.push((None, &self.physics.writes));
        let mut out = BTreeSet::new();
        for (a, wa) in &writes {
            for (b, wb) in &writes {
                if places[a] >= places[b] {
                    continue;
                }
                for c in wa.intersection(wb).map(|f| f.0).collect::<BTreeSet<_>>() {
                    out.insert((a.clone(), b.clone(), c));
                }
            }
        }
        out
    }
}

/// The preview of committing `candidate` to a world whose running scripts are `world`, replacing the script
/// `replaces` (its key, when the candidate is a new version of it), with the physics table and the world's pins.
pub fn preview(
    world: &[Decl],
    candidate: &Decl,
    replaces: Option<ScriptKey>,
    physics: &Physics<Field>,
    pins: &[CyclePin],
) -> Preview {
    let old: Vec<&Decl> = world.iter().collect();
    let mut new: Vec<&Decl> = world.iter().filter(|d| Some(d.key) != replaces && d.key != candidate.key).collect();
    new.push(candidate);
    let (old, new) = (World::of(&old, physics, pins), World::of(&new, physics, pins));
    let present: BTreeSet<&(ScriptKey, String)> = new.names.iter().collect();
    let gone: Vec<String> =
        (old.names.iter()).filter(|s| Some(s.0) == replaces && !present.contains(s)).map(|s| s.1.clone()).collect();
    let here = |s: &Sys| s.as_ref().is_none_or(|s| present.contains(s));

    let mut changes = BTreeSet::new();
    let (b0, b1) = (old.breaks(), new.breaks());
    for (set, other, now) in [(&b1, &b0, true), (&b0, &b1, false)] {
        for (from, to, kind, component) in set.difference(other) {
            if here(from) && here(to) && (now || new.relates(from, to, *kind, *component)) {
                changes.insert(Change { from: from.clone(), to: to.clone(), kind: *kind, component: *component, now });
            }
        }
    }
    // Two writers of one field whose order flips, with no break either way: the later one's write stands.
    let (w0, w1) = (old.writers(), new.writers());
    for (a, b, c) in &w1 {
        let flipped = w0.contains(&(b.clone(), a.clone(), *c));
        // A dropped chain edge (from, to) leaves `to` first and `from`'s write standing: already a break change.
        let broken = b1.contains(&(b.clone(), a.clone(), Kind::Stands, Some(*c)))
            || b0.contains(&(a.clone(), b.clone(), Kind::Stands, Some(*c)));
        if flipped && !broken {
            changes.insert(Change {
                from: b.clone(),
                to: a.clone(),
                kind: Kind::Stands,
                component: Some(*c),
                now: true,
            });
        }
    }

    let places = new.places();
    let mut hides = Vec::new();
    for (i, n) in new.nodes.iter().enumerate() {
        let mine = &new.names[i];
        if mine.0 != candidate.key {
            continue;
        }
        let mut others: Vec<(Sys, &BTreeSet<Field>)> = (new.nodes.iter().enumerate())
            .filter(|(j, _)| new.names[*j].0 != candidate.key)
            .map(|(j, m)| (Some(new.names[j].clone()), &m.writes))
            .collect();
        others.push((None, &new.physics.writes));
        for (other, writes) in others {
            let shared: BTreeSet<Field> = n.writes.intersection(writes).copied().collect();
            // Both writing all of a component: that alone, not the fields others happen to name.
            let fields: Vec<Field> =
                (shared.iter()).filter(|f| f.1 == WHOLE || !shared.contains(&(f.0, WHOLE))).copied().collect();
            if fields.is_empty() {
                continue;
            }
            let mine_stands = places[&Some(mine.clone())] > places[&other];
            hides.push(Hide { mine: mine.1.clone(), other, fields, mine_stands });
        }
    }
    hides.sort();

    let pins = (pins.iter().zip(old.order.pins.iter().zip(&new.order.pins)))
        .filter(|(_, (was, now))| was != now)
        .map(|(pin, (&was, &now))| PinChange { pin: pin.clone(), was, now })
        .collect();
    Preview { hides, changes: changes.into_iter().collect(), gone, pins }
}
