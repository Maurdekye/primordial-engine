//! What a member's links do when the session's member list changes (M2 F6; the F4b plan's seam point 1, with
//! @engine-architect and @coordinator-opus).
//!
//! - **The list is the present set** once F6 wires it: the keys whose membership is open in F4b's fold. It can shrink
//!   and grow back out of order, as when a kick later loses its effect.
//! - **This module is pure.** [`Presence::update`] turns each new list into [`LinkAction`]s, and
//!   [`Presence::refusal`] says whether a handshake from a key is refused. `Core::set_clock_members` applies them, and
//!   the hello checks the refusal (M2 F6).
//! - **The rules:**
//!   - a key that leaves the list is **removed**: its live link and its connecting attempts are closed with
//!     [`Refusal::removed`], which its machine can show, its redial ends, nothing dials it, and its session
//!     handshakes (no invite token: a redial, a mesh dial) are refused before the app hears of it. Its last known
//!     addresses are kept;
//!   - **removal is not a ban.** A removed key's handshake that asks to join (its hello carries an invite's token,
//!     [`Handshake::Join`]) goes to the join rule exactly as a never-listed key's does, so a player who left, or was
//!     kicked and is invited back, can rejoin with the same key. Bans are the world's optional access list, applied by
//!     the join rule (user ruling 2026-11-01: a kick doesn't ban). A join already under way when its key is removed
//!     (a player who left and dialled again at once) is spared by the `Close` too, until a welcome makes it a session
//!     link (`Core`'s `drop_link`): a player who left is never told "removed" (@coordinator-opus' ruling);
//!   - a removed key that comes back on the list is **dialled at once** from those addresses, with no redial state
//!     or backoff left over. If it removed me too, it dials as well; the lower-client-key rule keeps one connection;
//!   - a key that was **never on the list** (a joiner before its `Admit`) is neither refused nor dialled: today's
//!     join rule handles it. Only removal refuses;
//!   - a key on the old list and the new one is left alone, even if it left and came back between the two updates.
//!     Only if it has no live link and no redial is it dialled, from its known addresses. That also redials, at each
//!     list change, a continuing member whose redial ended for another reason (say a terminal refusal). This is
//!     intended: it is bounded by list changes, so it never loops, and a list change is a fair moment to retry.
//! - **A rejoin's race:** a rejoiner's mesh dials carry no token, so a member whose list doesn't hold its new `Admit`
//!   yet refuses one as removed, as today's mesh is refused by a member that doesn't know of a join yet (6.7). It
//!   recovers the same way: that member dials it at once when the `Admit` reaches its list. The app should read such
//!   a refusal on a mesh link right after a welcome as "not yet", not as "you were removed" (F6, with the close code).

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

use pe_seams::PeerId;

#[cfg(test)]
use crate::lifecycle::CloseCode;
use crate::lifecycle::{Hello, MAX_ADDRS, Refusal};

/// What a handshake asks for, read from its hello's token (6.3): an invite's token asks to join the session; no
/// token asks for one of the session's own links (a redial, a mesh dial, the clock, entry exchange, rendezvous).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handshake {
    /// It carries an invite's token: the join rule answers it, for any key.
    Join,
    /// It carries no token: a link between members, refused from a removed key.
    Session,
}

impl Handshake {
    /// What `hello` asks for.
    pub fn of(hello: &Hello) -> Self {
        if hello.token.is_empty() { Handshake::Session } else { Handshake::Join }
    }
}

/// What a member does to its links after a change of the member list ([`Presence::update`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkAction {
    /// Close every connection to `peer`, live or connecting, with `refusal`; end its redial; drop its queued dials.
    Close { peer: PeerId, refusal: Refusal },
    /// Dial `peer` at once at `addrs`, with fresh redial state: no backoff is left over.
    Dial { peer: PeerId, addrs: Vec<SocketAddr> },
}

/// One key's links as the caller sees them when the list changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkView {
    /// It has a live connection (up or opening), or a dial or redial to it is under way.
    pub linked: bool,
    /// Its last known addresses (its link's, or its redial's); empty if none.
    pub addrs: Vec<SocketAddr>,
}

/// The member list as pe-net last applied it, and the keys removed from it (module doc).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presence {
    members: BTreeSet<PeerId>,
    removed: BTreeSet<PeerId>,
    /// (The split-on-proof item) Keys the session split from ([`Presence::split`]): every handshake refused, never
    /// dialled, for as long as this endpoint runs.
    split: BTreeSet<PeerId>,
    /// A removed key's last known addresses, kept for its re-entry dial.
    addrs: BTreeMap<PeerId, Vec<SocketAddr>>,
}

/// Put `new` ahead of `addrs`, each address once, at most [`MAX_ADDRS`] in all.
pub(crate) fn put_first(addrs: &mut Vec<SocketAddr>, new: Vec<SocketAddr>) {
    let old = std::mem::take(addrs);
    for a in new.into_iter().chain(old) {
        if addrs.len() < MAX_ADDRS && !addrs.contains(&a) {
            addrs.push(a);
        }
    }
}

impl Presence {
    /// The list `next` replaces the last one (my own key is ignored). `view` tells the caller's links to a key. Returns
    /// the link actions, in key order: a `Close` for each key that left, then a `Dial` for each removed key back on
    /// the list, and for each listed key with no link at all and known addresses.
    pub fn update(
        &mut self,
        me: PeerId,
        next: &BTreeSet<PeerId>,
        view: impl Fn(&PeerId) -> LinkView,
    ) -> Vec<LinkAction> {
        let next: BTreeSet<PeerId> = next.iter().copied().filter(|k| *k != me).collect();
        let mut out = Vec::new();
        for k in self.members.difference(&next) {
            // A split key's links are closed already, with its own code.
            if self.split.contains(k) {
                self.removed.insert(*k);
                continue;
            }
            let v = view(k);
            if !v.addrs.is_empty() {
                self.addrs.insert(*k, v.addrs);
            }
            self.removed.insert(*k);
            out.push(LinkAction::Close { peer: *k, refusal: Refusal::removed() });
        }
        for k in &next {
            if self.split.contains(k) {
                continue;
            }
            let back = self.removed.remove(k);
            let kept = self.addrs.remove(k);
            // A key new to the list, never removed, is the join rule's: neither refused nor dialled here.
            if !back && !self.members.contains(k) {
                continue;
            }
            // A live link, or a dial or redial under way, already covers it: no second dial, no backoff reset.
            let v = view(k);
            if v.linked {
                continue;
            }
            let addrs = kept.filter(|a| !a.is_empty()).unwrap_or(v.addrs);
            if !addrs.is_empty() {
                out.push(LinkAction::Dial { peer: *k, addrs });
            }
        }
        self.members = next;
        out
    }

    /// The refusal of a handshake from `peer` that asks for `ask`: [`Refusal::removed`] for a session handshake while
    /// it is removed, else `None`. A join handshake is never refused here, removed or not: the join rule answers it,
    /// as for a key never on the list (removal is not a ban).
    /// A key the session split from is refused [`Refusal::split`] for any handshake, a join's included.
    pub fn refusal(&self, peer: &PeerId, ask: Handshake) -> Option<Refusal> {
        if self.split.contains(peer) {
            return Some(Refusal::split());
        }
        (ask == Handshake::Session && self.removed.contains(peer)).then(Refusal::removed)
    }

    /// Whether `peer` is removed, or the session split from it: its session handshakes refused, and never dialled (a
    /// mesh dial or a rendezvous skips it).
    pub fn is_removed(&self, peer: &PeerId) -> bool {
        self.removed.contains(peer) || self.split.contains(peer)
    }

    /// A member introduced `peer`, which is removed: its game is at `addrs` now, and those come first in its re-entry dial.
    /// Nothing is kept for any other key.
    pub fn told(&mut self, peer: &PeerId, addrs: Vec<SocketAddr>) {
        if self.removed.contains(peer) && !self.split.contains(peer) {
            put_first(self.addrs.entry(*peer).or_default(), addrs);
        }
    }

    /// (The split-on-proof item) The session split from `peer`: from now on every handshake of it is refused
    /// ([`Refusal::split`]), a join's included, and nothing dials it. Returns whether it is new. Never undone: the way
    /// back is a new session.
    pub fn split(&mut self, peer: PeerId) -> bool {
        self.split.insert(peer)
    }

    /// Whether the session split from `peer`.
    pub fn is_split(&self, peer: &PeerId) -> bool {
        self.split.contains(peer)
    }

    /// The removed keys, in key order.
    pub fn removed(&self) -> impl Iterator<Item = &PeerId> + '_ {
        self.removed.iter()
    }

    /// The list as last applied, without my own key.
    pub fn members(&self) -> &BTreeSet<PeerId> {
        &self.members
    }
}

#[cfg(test)]
mod tests;
