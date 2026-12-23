//! A directory entry selects a domain. Each timeline on the right keeps its own
//! address, key and session tag, even if another timeline has the same name.
use super::*;
use crate::browse::{DomainRow, LiveSession};
use crate::domains::DomainId;
use std::collections::{BTreeMap, BTreeSet};

type Line = [u8; 32];

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Identity {
    Local(String),
    Directory(DomainId, bool, Option<u64>),
    Card(DomainId, bool, Option<Line>, [u8; 32], Option<std::net::SocketAddr>, Option<[u8; 4]>),
}

struct Local {
    line: Option<Line>,
    id: Option<DomainId>,
    home: bool,
    key: u32,
}

impl Local {
    fn new(line: Option<Line>, home: bool, key: u32) -> Self {
        Self { line, id: line.and_then(crate::domains::on_line), home, key }
    }
}

impl Identity {
    fn card(d: &DomainRow, s: &LiveSession) -> Self {
        Self::Card(d.id, d.remembered, s.row.line, s.via.0, s.row.at, s.row.tag)
    }
}

// Leave room for the rest of the catalogue both before and after refreshing.
const MAX_EXTRA: usize = SLOTS as usize - 2 * MAX_CATALOGUE;

fn extra_slots(ctx: &Ctx) -> usize {
    ctx.listing.map_or(0, |l| l.domains.len() + l.domains.iter().map(|d| d.sessions.len()).max().unwrap_or(0))
}

// Keep distinct visit names short. Add an age only to duplicates, and
// number ties in stable button order, even when the directory reorders.
fn distinguish(buttons: &mut [Button], visits: &BTreeMap<u32, u64>, now: u64) {
    let mut names = BTreeMap::<&str, Vec<usize>>::new();
    for (i, b) in buttons.iter().enumerate() {
        names.entry(&b.label).or_default().push(i);
    }
    // Release the references to labels before changing them.
    let duplicates: Vec<_> = names.into_values().filter(|v| v.len() > 1).collect();
    for group in duplicates {
        let mut ties = BTreeMap::<String, Vec<usize>>::new();
        for i in group {
            let b = &mut buttons[i];
            if let Some(when) = visits.get(&b.id) {
                b.label = format!("{} / {}", b.label, ago(now, *when));
            }
            ties.entry(b.label.clone()).or_default().push(i);
        }
        for mut tied in ties.into_values().filter(|v| v.len() > 1) {
            tied.sort_unstable_by_key(|&i| buttons[i].id);
            for (n, i) in tied.into_iter().enumerate() {
                buttons[i].label = format!("{} / {}", n + 1, buttons[i].label);
            }
        }
    }
}

fn via(session: &LiveSession) -> String {
    crate::leave::capitalized(crate::leave::player(session.via))
}

impl SessionsPage {
    pub(super) fn need_fresh_slots(&self, ctx: &Ctx) -> bool {
        let used = self.slots.len() + MAX_CATALOGUE;
        let extra = extra_slots(ctx);
        if used > SLOTS as usize {
            return true;
        }
        if used + extra <= SLOTS as usize || extra > MAX_EXTRA {
            return false;
        }
        // On a crowded page reserve only keys not already allocated, or
        // every frame could reset the very same selection.
        let Some(listing) = ctx.listing else { return false };
        let mut missing = 0;
        let mut largest = 0;
        for d in &listing.domains {
            missing += usize::from(!self.slots.contains_key(&Identity::Directory(d.id, d.remembered, d.admitted_unix)));
            largest =
                largest.max(d.sessions.iter().filter(|s| !self.slots.contains_key(&Identity::card(d, s))).count());
        }
        used + missing + largest > SLOTS as usize
    }

    /// Keys correspond to marked rows. Unmarked action rows travel with their parent.
    pub(super) fn add_timelines(
        &mut self,
        ctx: &Ctx,
        rows: &mut Vec<Row>,
        keys: &mut Vec<u32>,
        lines: &mut Vec<String>,
    ) {
        let domains = ctx.listing.map_or(&[][..], |l| l.domains.as_slice());
        let mut local = vec![Local::new(ctx.here_line, ctx.home, LIST)];
        local.extend(self.connected.iter().map(|(slot, c)| Local::new(c.line.map(|l| l.0.0), c.home, SELECT + *slot)));
        if keys.contains(&SAVED_HOME) {
            local.push(Local::new(None, true, SAVED_HOME));
        }
        let home = domains.iter().find(|d| d.remembered && d.saved_locally);
        let known: BTreeSet<_> = domains.iter().filter(|d| d.remembered).map(|d| d.id).collect();
        let mut visits = BTreeMap::new();
        let home_id = home.map(|d| d.id).or_else(|| local.iter().find(|l| l.home).and_then(|l| l.id));
        self.directory.clear();
        for (i, (row, key)) in rows.iter_mut().filter(|r| r.marks.is_some()).zip(keys.iter_mut()).enumerate() {
            if let Some(session) = local.get(i) {
                if !session.home && session.id.is_some() && session.id == home_id {
                    // Another timeline reported by one of the home's people
                    // still has none of the local home's controls.
                    if let Some(card) = home.and_then(|h| h.sessions.iter().find(|s| s.row.line == session.line)) {
                        row.text = format!("Copy of My Domain, via {}", via(card));
                        if let Some(marks) = &mut row.marks {
                            marks.friend_open = Some(true);
                        }
                    } else {
                        row.text = format!("Unverified: {}", row.text);
                    }
                } else if !session.home
                    && session.id.is_some()
                    && let Some(first) = local[..i].iter().find(|l| !l.home && l.id == session.id)
                {
                    if self.pane == *key {
                        self.pane = first.key;
                    }
                    *key = first.key;
                    continue;
                }
            }
            self.directory.push(Button::new(*key, crate::player_name::dress(&row.text)));
        }

        // Reserve all directory buttons and the largest possible right page
        // together. An oversized listing must never alias another action range.
        if extra_slots(ctx) > MAX_EXTRA {
            lines.push("Too many reported sessions to list safely. Find is still available.".into());
            return;
        }
        for d in domains {
            // Even admission to a session with the home's id doesn't make that
            // session the home. Only the local session manager knows that.
            let warning = !d.remembered
                && (known.contains(&d.id)
                    || Some(d.id) == home_id
                    || d.label.trim().eq_ignore_ascii_case("My Domain")
                    || home.is_some_and(|h| d.label.trim().eq_ignore_ascii_case(h.label.trim())));
            // The local session can arrive before the poll that marks this
            // domain remembered. Match both the line and the registered id.
            let same = |l: &&Local| {
                if d.saved_locally {
                    return d.remembered && l.home;
                }
                !l.home
                    && Some(d.id) != home_id
                    && l.id == Some(d.id)
                    && (d.remembered
                        || (!warning && l.line.is_some() && d.sessions.iter().any(|s| s.row.line == l.line)))
            };
            let group = local.iter().find(same);
            let identity = Identity::Directory(d.id, d.remembered, d.admitted_unix);
            let key = if let Some(l) = group {
                // Follow the card the player selected into its local entry.
                if self.slots.get(&identity).is_some_and(|slot| self.pane == SELECT + *slot) {
                    self.pane = l.key;
                }
                l.key
            } else {
                let key = SELECT + self.identify(identity);
                let label = if warning { format!("Unverified: {}", d.label) } else { d.label.clone() };
                self.directory.push(Button::new(key, crate::player_name::dress(&label)));
                key
            };
            if let Some(then) = d.admitted_unix {
                visits.insert(key, then);
            }
            if key != self.pane {
                continue;
            }

            // A card on the same line as a local session contributes its star,
            // never a second copy of the session or a second set of actions.
            for (l, row) in local.iter().zip(rows.iter_mut().filter(|r| r.marks.is_some())) {
                if same(&l) && !(ctx.busy && l.key == LIST) {
                    let open = l.line.is_some() && d.sessions.iter().any(|s| s.row.line == l.line);
                    if let Some(marks) = &mut row.marks {
                        marks.friend_open = Some(open);
                    }
                }
            }
            if d.sessions.is_empty() && !keys.contains(&key) {
                keys.push(key);
                let mut buttons = Vec::new();
                if let Some(then) = d.admitted_unix
                    && d.remembered
                    && !d.saved_locally
                    && !d.joined_now
                    && Some(d.id) != home_id
                    && !ctx.busy
                    && !local.iter().any(|l| l.id == Some(d.id))
                {
                    let id = FORGET_DOMAIN + (key - SELECT);
                    let asked = self.confirm.is_some_and(|(b, until)| b == id && ctx.now_unix <= until);
                    buttons.push(Button::new(id, if asked { "Press again" } else { "Forget" }));
                    self.cards.push((id, Action::ForgetDomain(d.id, then)));
                }
                rows.push(Row {
                    buttons,
                    text: d.label.clone(),
                    detail: "No live session found".into(),
                    marks: Some(DomainMarks {
                        saved: Some(false),
                        joined: Some(false),
                        friend_open: Some(false),
                        read_only: None,
                    }),
                    ..Default::default()
                });
            }
            let mut sources = BTreeMap::new();
            for s in &d.sessions {
                *sources.entry(s.via.0).or_insert(0usize) += 1;
            }
            for session in &d.sessions {
                let line = session.row.line;
                let here = local.iter().find(|l| line.is_some() && l.line == line);
                if group.is_some() && here.is_some() {
                    continue;
                }
                let state = here.map(|l| {
                    if self.connected.iter().any(|(slot, c)| SELECT + *slot == l.key && !c.ready) {
                        "Connecting"
                    } else if l.id == Some(d.id) && Some(d.id) != home_id && !l.home {
                        "You're in it already"
                    } else {
                        "Conflicting session identity"
                    }
                });
                let mut name = format!("{}'s session", via(session));
                if sources[&session.via.0] > 1
                    && let Some(l) = line
                {
                    name = format!("{name} / {}", &crate::recent::hex32(&l)[..8]);
                }
                if warning {
                    name = format!("Unverified: {name}");
                }
                keys.push(key);
                rows.push(self.card(ctx, d, session, state, name));
            }
        }
        distinguish(&mut self.directory, &visits, ctx.now_unix);
    }

    fn card(&mut self, ctx: &Ctx, d: &DomainRow, session: &LiveSession, state: Option<&str>, name: String) -> Row {
        let r = &session.row;
        let slot = self.identify(Identity::card(d, session));
        let target = lan_target(r);
        let available = r.domain == Some(d.id)
            && r.tag.is_some()
            && target.is_some()
            && r.key == Some(session.via)
            && !r.key_changed
            && state.is_none();
        let joinable = available && r.not_joinable.is_none();
        let join = self.join_button(CARD_JOIN + slot, !ctx.busy && joinable, false, ctx.now_unix);
        let connect = Self::connect_button(CARD_CONNECT + slot, joinable, ctx);
        let mut browse = Self::browse_button(CARD_BROWSE + slot, r);
        browse.enabled &= available;
        if let Some(at) = target {
            let key = Some(session.via);
            if join.enabled {
                self.cards.push((join.id, Action::Join(at.clone(), key)));
            }
            if connect.enabled {
                self.cards.push((connect.id, Action::Connect(at.clone(), key)));
            }
            if browse.enabled {
                self.cards.push((browse.id, Action::Browse(at, key, r.label.clone())));
            }
        }
        Row {
            text: name,
            detail: state.map_or_else(|| player_detail(r), str::to_owned),
            marks: Some(DomainMarks {
                saved: Some(false),
                joined: Some(false),
                friend_open: Some(true),
                read_only: None,
            }),
            dim: !joinable,
            buttons: vec![join, connect, browse],
        }
    }
}
