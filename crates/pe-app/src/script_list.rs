//! The scripts of the domain this machine is in, for the menu's Scripts page ([`crate::scripts_page`];
//! @ticket:primordial-engine/a-saved-domain-and-a-saved-object-keep-their-scr): which there are, whether each runs and why
//! not, what removing one would take, and the presses.
//!
//! [`Scripts::view`] is asked each frame the page shows. It reads the newest snapshot at most every [`READ_EVERY`], in the
//! frame: at most 256 rows of tables, never the objects. What a removal would take goes over the script's own rows, so
//! that is read on a thread, for the one script whose page is open.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pe_api::api::WorldSource;
use pe_api::builds::Builds;
use pe_api::removal::script_name;
use pe_seams::MemberKey;
use pe_seams::world_api::{ApplyOpts, ObjectList, ScriptRemoval, ScriptUse, WorldApi};
use pe_world::script::{AssetId, VoidKind};
use pe_world::{WorldSnapshot, perm};

use crate::api::{ApiShared, ApiWorld};
use crate::held::{Held, Switch};

/// How often the list and the open script are read again.
const READ_EVERY: Duration = Duration::from_millis(250);

/// One script, as the list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub asset: AssetId,
    pub name: String,
    /// Why it isn't running; `None` for one that runs.
    pub not_running: Option<String>,
    /// It has no running version, so [`Scripts::again`] can help.
    pub idle: bool,
    /// The newest of them: no other changed after it.
    pub newest: bool,
    /// This machine's member may change it, remove it or try to start it.
    pub may_change: bool,
}

/// What the page shows.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub held: Held,
    /// Those that aren't running first, then by name.
    pub scripts: Vec<Line>,
    /// Whether this machine's member may add scripts, and is an admin.
    pub may_add: bool,
    pub admin: bool,
    /// What removing the open script would take, once read.
    pub removal: Option<(AssetId, ScriptRemoval)>,
}

/// What became of a press of Remove.
#[derive(Clone, Debug, PartialEq)]
pub enum Removed {
    /// It is gone; its name.
    Done(String),
    /// What it takes has changed since it was shown, so nothing was removed.
    Changed,
    Refused(String),
}

#[derive(Default)]
struct State {
    read: Option<(Instant, View)>,
    /// The script whose page is open, when what its removal takes was read last, and whether that is being read.
    open: Option<AssetId>,
    planned: Option<Instant>,
    planning: bool,
    removal: Option<(AssetId, ScriptRemoval)>,
    /// A removal under way, then what became of it.
    removing: bool,
    removed: Option<Removed>,
}

/// One session's scripts (module doc).
pub struct Scripts {
    shared: Arc<ApiShared>,
    api: Arc<dyn WorldApi>,
    builds: Option<Arc<dyn Builds>>,
    me: MemberKey,
    pub switch: Switch,
    state: Mutex<State>,
}

impl Scripts {
    pub fn new(
        shared: Arc<ApiShared>,
        api: Arc<dyn WorldApi>,
        builds: Option<Arc<dyn Builds>>,
        me: MemberKey,
        after_crash: bool,
    ) -> Scripts {
        let switch = Switch::new(shared.clone(), api.clone(), me, after_crash);
        Scripts { shared, api, builds, me, switch, state: Mutex::default() }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The page's content now, with `open`'s script open.
    pub fn view(self: &Arc<Self>, open: Option<AssetId>, now: Instant) -> View {
        let mut s = self.lock();
        if s.open != open {
            (s.open, s.planned, s.removal) = (open, None, None);
        }
        let due = |at: Option<Instant>| at.is_none_or(|t| now.saturating_duration_since(t) >= READ_EVERY);
        if due(s.read.as_ref().map(|r| r.0)) {
            s.read = Some((now, self.read(&self.shared.newest())));
        }
        if let Some(a) = open
            && !s.planning
            && due(s.planned)
        {
            s.planning = true;
            let me = self.clone();
            let job = std::thread::Builder::new().name("pe-script-plan".into()).spawn(move || {
                let plan = me.plan(&a);
                let mut s = me.lock();
                (s.planning, s.planned) = (false, Some(Instant::now()));
                if s.open == Some(a) {
                    s.removal = plan.map(|p| (a, p));
                }
            });
            s.planning = job.is_ok();
        }
        let mut view = s.read.as_ref().expect("read above").1.clone();
        view.removal = s.removal.clone();
        view
    }

    fn plan(&self, a: &AssetId) -> Option<ScriptRemoval> {
        let inputs = ApiWorld(self.shared.clone()).order_inputs();
        pe_api::removal::report(&self.shared.newest(), a, self.me, &inputs, self.builds.as_ref())
    }

    fn read(&self, snap: &WorldSnapshot) -> View {
        let not = ApiWorld(self.shared.clone()).session().scripts_not_running;
        View {
            held: self.switch.held(),
            scripts: lines(snap, self.me, |a| not.iter().find(|n| n.script == *a).map(|n| n.why.clone())),
            may_add: snap.permits(self.me, perm::EDIT | perm::SCRIPT),
            admin: snap.permits(self.me, perm::ADMIN),
            removal: None,
        }
    }

    /// Tries again to start script `a`.
    pub fn again(&self, a: AssetId) {
        self.shared.start_again(a);
    }

    /// Removes script `a` for the player at the controls, unless it takes more by now than `shown` says ([`takes_more`]).
    /// [`Scripts::removed`] has what became of it.
    pub fn remove(self: &Arc<Self>, a: AssetId, shown: ScriptRemoval) {
        let mut s = self.lock();
        if s.removing {
            return;
        }
        (s.removing, s.removed) = (true, None);
        let me = self.clone();
        let started = std::thread::Builder::new().name("pe-script-remove".into()).spawn(move || {
            let became = me.remove_now(a, &shown);
            let mut s = me.lock();
            (s.removing, s.removed, s.planned) = (false, Some(became), None);
        });
        if let Err(e) = started {
            (s.removing, s.removed) = (false, Some(Removed::Refused(e.to_string())));
        }
    }

    fn remove_now(&self, a: AssetId, shown: &ScriptRemoval) -> Removed {
        let name = script_name(&self.shared.newest(), &a);
        match self.plan(&a) {
            // Someone else was faster.
            None => return Removed::Done(name),
            Some(now) if takes_more(shown, &now) => return Removed::Changed,
            Some(_) => {}
        }
        let script = pe_api::resolve::asset_text(&a);
        let op = serde_json::json!({ "op": "remove_script", "script": script, "if_version": shown.version });
        let tx = serde_json::from_value(serde_json::json!({ "label": format!("Remove {name}"), "ops": [op] }));
        match self.api.apply(&crate::spawn::person(self.me), tx.expect("a removal"), &ApplyOpts::default()) {
            Ok(o) => o.refusal.map_or(Removed::Done(name), |f| Removed::Refused(f.message)),
            Err(e) => Removed::Refused(e.message),
        }
    }

    /// Whether a removal is under way.
    pub fn removing(&self) -> bool {
        self.lock().removing
    }

    /// Takes what became of the last [`Scripts::remove`].
    pub fn removed(&self) -> Option<Removed> {
        self.lock().removed.take()
    }
}

/// Whether a removal that would take `now` needs asking for again, when `shown` is what the player agreed to: another
/// version, or something of a kind that wasn't there. Not for numbers that grew: a script that makes objects in every step
/// is just the one somebody wants to be rid of.
fn takes_more(shown: &ScriptRemoval, now: &ScriptRemoval) -> bool {
    let came = |of: fn(&ScriptRemoval) -> u64| of(shown) == 0 && of(now) > 0;
    let known = |u: &ScriptUse| shown.used_by.iter().any(|s| s.script == u.script);
    now.version != shown.version
        || now.used_by.iter().any(|u| !known(u))
        || came(|r| r.protected.count)
        || came(|r| r.deleted.count)
        || came(|r| r.loses_data.count + r.deleted.count)
}

/// The scripts of `snap`, `why` telling why one doesn't run here. A shader isn't one of them: nothing of it runs.
fn lines(snap: &WorldSnapshot, me: MemberKey, why: impl Fn(&AssetId) -> Option<String>) -> Vec<Line> {
    let running = snap.modules().iter().map(|(a, m)| (*a, Some(m.changed), false));
    let idle = snap.idle_scripts().iter().filter(|(_, i)| i.kind != pe_world::script::Kind::Shader);
    let idle = idle.map(|(a, i)| (*a, i.ran.map(|r| r.changed), true));
    let all: Vec<_> = running.chain(idle).collect();
    let newest = all.iter().filter_map(|(a, at, _)| Some((at.as_ref()?, a))).max().map(|(_, a)| *a);
    let mut out: Vec<Line> = all
        .iter()
        .map(|&(asset, _, idle)| Line {
            asset,
            name: script_name(snap, &asset),
            not_running: why(&asset).or_else(|| idle.then(|| first_version(snap, &asset))),
            idle,
            newest: newest == Some(asset),
            may_change: snap.may_change_script(&asset, me),
        })
        .collect();
    out.sort_by_cached_key(|l| (l.not_running.is_none(), l.name.to_lowercase(), l.asset));
    out
}

/// Why script `a`, new here, has no running version yet.
fn first_version(snap: &WorldSnapshot, a: &AssetId) -> String {
    match snap.pending().get(a).map(|p| p.void) {
        Some(None) => "it is starting: the players' PCs are building it".into(),
        Some(Some((_, VoidKind::Unattested | VoidKind::QuorumUnreachable))) => {
            "the other players' PCs didn't build it".into()
        }
        _ => "it never started".into(),
    }
}

/// "1 object", "3 objects".
pub fn objects(l: &ObjectList) -> String {
    if l.count == 1 { "1 object".into() } else { format!("{} objects", l.count) }
}

#[cfg(test)]
mod tests {
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::world_api::Version;
    use pe_seams::{Class, Frame, Hash, Outcome, StepRecord};
    use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
    use pe_world::script::{pack_source, script_component_id, tag_desc};
    use pe_world::{BlobRef, BlobStore, GENESIS, World};

    use super::*;

    /// Only something new of a kind is asked about again.
    #[test]
    fn a_removal_is_asked_for_again_only_for_something_new_of_a_kind() {
        let count = |count| ObjectList { count, objects: vec![] };
        let user = |n: &str| ScriptUse { script: n.into(), name: "Door".into(), stops: true };
        let shown = ScriptRemoval {
            version: Version("v:1".into()),
            loses_data: count(3),
            loses_mark: count(5),
            deleted: count(0),
            protected: count(0),
            used_by: vec![user("a:1")],
            unknown: 0,
        };
        let more = |change: &dyn Fn(&mut ScriptRemoval)| {
            let mut now = shown.clone();
            change(&mut now);
            takes_more(&shown, &now)
        };
        assert!(!more(&|r| (r.loses_data, r.loses_mark, r.unknown) = (count(4000), count(0), 2)), "numbers");
        assert!(!more(&|r| r.used_by.clear()), "less");
        assert!(more(&|r| r.version = Version("v:2".into())), "another version");
        assert!(
            more(&|r| r.used_by = vec![user("a:2")]),
            "another script, though it has the name of one that was there"
        );
        assert!(more(&|r| r.protected = count(1)));
        assert!(more(&|r| r.deleted = count(1)));
        let bare = ScriptRemoval { loses_data: count(0), ..shown.clone() };
        assert!(takes_more(&bare, &shown), "data, where it had none");
        let goes = ScriptRemoval { deleted: count(2), ..bare };
        assert!(!takes_more(&goes, &ScriptRemoval { deleted: count(9), loses_data: count(1), ..goes.clone() }));
    }

    /// A script that makes new objects in every step can be removed, whatever its count was when the player pressed.
    /// Red: any count that changed since asks again.
    #[test]
    fn a_script_whose_count_keeps_rising_can_be_removed() {
        let keys = TestKeys::new(1, 1);
        let me = keys.key(0);
        let mut w = World::new(1, BlobStore::default());
        w.set_member(me, perm::EDITOR);
        w.register_folders();
        let object = |n: u128| pe_seams::ObjectId::from_u128(n);
        for n in 1..=9 {
            w.create(object(n), None, me, GENESIS).unwrap();
            w.insert(object(n), pe_world::components::Folder::default()).unwrap();
        }
        let mut b = EntryBuilder::new(&keys, 0);
        let edit = |ops| Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        // A local script, so it runs from its commit on.
        let archive = pack_source(&[("src/lib.rs", b"// makes one more\n".as_slice())]).unwrap();
        let v = Hash(BlobRef::of(&archive).hash);
        let fields = vec![pe_sim::FieldDesc::new("speed", pe_sim::FieldKind::F32, 0, 1)];
        let spin = script_component_id(&v, "Spin", fields.clone()).unwrap();
        let components = vec![tag_desc(&v), pe_sim::ComponentDesc::new(spin, "Spin", fields).unwrap()];
        let commit = Op::commit_script(AssetTarget::New(0), None, archive.into(), v, v, v, 0).as_local();
        let mut step = |w: &mut World, tx: &Transaction| {
            let at = w.snapshot(Frame(0)).frame();
            let e = b.next(Class::Edit, at, bytes::Bytes::from(tx.encode()));
            let (o, _) = w.apply_edit(at, &e);
            w.end_frame(at);
            w.set_frame(Frame(at.0 + 1));
            (StepRecord { entry: e.id(), author: me, class: Class::Edit, frame: at, outcome: o, corrected: false }, e)
        };
        let (made, _) = step(&mut w, &edit(vec![Op::Register { components, modes: vec![] }, commit]));
        assert!(matches!(made.outcome, Outcome::Applied { .. }), "{:?}", made.outcome);
        let one_more = |n| {
            let row = Row { component: spin, instance: 0, bytes: 1.0f32.to_le_bytes().to_vec() };
            edit(vec![Op::SetRow { id: Target::Existing(object(n)), row }])
        };
        step(&mut w, &one_more(1));

        let facts = crate::api::Facts {
            world_name: "test".into(),
            line: pe_seams::LineId::origin(),
            rate: pe_seams::SimRate::DEFAULT,
            me: Some(me),
        };
        let ports = crate::api::Ports::new(w.snapshot(Frame(1)), facts, || {});
        ports.shared.caught_up(true);
        let s = Arc::new(Scripts::new(ports.shared.clone(), ports.api(), None, me, false));
        let a = *w.modules().keys().next().unwrap();
        let shown = s.plan(&a).expect("what it takes");
        assert_eq!(shown.loses_data.count, 1);
        for n in 2..=9 {
            step(&mut w, &one_more(n));
        }
        ports.shared.keep(w.snapshot(Frame(1)));
        s.remove(a, shown);
        let until = Instant::now() + Duration::from_secs(20);
        let became = loop {
            for (ticket, sub) in ports.queue.drain(1) {
                let (stepped, e) = step(&mut w, &sub.tx);
                ports.shared.keep(w.snapshot(Frame(1)));
                let (change, frame) = (e.id().into(), stepped.frame.0);
                let sent = pe_api::queue::Receipt::Submitted { change, frame, chain: e.entry.chain, seq: e.entry.seq };
                ports.queue.settle(ticket, sent);
                ports.log.record(&[stepped], None);
            }
            if let Some(r) = s.removed() {
                break r;
            }
            assert!(Instant::now() < until, "no answer");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(matches!(became, Removed::Done(_)), "{became:?}");
        assert!(w.modules().is_empty());
    }
}
