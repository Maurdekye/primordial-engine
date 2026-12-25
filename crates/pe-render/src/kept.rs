//! The picture's objects that stay from one picture to the next: what is drawn where the view has it needn't be built
//! again in each. So a picture costs what changed, not what the world holds (Isolation Invariance).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pe_seams::idmap::{IdMap, Row, Sum};
use pe_seams::{FrameView, ObjectId, Shared, ViewObject, ViewObjects};

use crate::display::DisplayFrame;
use crate::edge::Edge;
use crate::faces::FaceItem;
use crate::instances::FADE;
use crate::own_looks::OwnLooks;
use crate::placements::Placements;
use crate::scene::{DrawItem, Drew, LightItem, Scene};

/// Whether an object came into view or left it with its place, because that was loaded or dropped (regions). Then it
/// fades ([`crate::scene::RenderSettings::fades`]); whatever else comes or goes does so at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Passing {
    #[default]
    Stays,
    /// It came so. It keeps this for as long as it is there, and fades once.
    Came,
    /// It is gone from the world, and here as it last was, to fade out.
    Leaves,
}

/// What one object draws.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeptObject {
    pub passing: Passing,
    pub item: Option<DrawItem>,
    pub light: Option<LightItem>,
    pub faces: Vec<FaceItem>,
}

/// A [`KeptObject`] as a scene's map holds it.
pub type Kept = Shared<KeptObject>;

/// What some object among several has, to find those with a light or a face without going over the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeptHas {
    pub light: bool,
    pub face: bool,
}

impl Sum for KeptHas {
    fn add(self, o: KeptHas) -> KeptHas {
        KeptHas { light: self.light || o.light, face: self.face || o.face }
    }
}

impl Row for KeptObject {
    type Sum = KeptHas;
    fn sum(&self) -> KeptHas {
        KeptHas { light: self.light.is_some(), face: !self.faces.is_empty() }
    }
    fn same(&self, other: &KeptObject) -> bool {
        self == other
    }
}

/// Makes each picture's scene from the one before.
///
/// [`Scene::displayed_to`] builds the same picture from nothing; a test holds the two against each other.
#[derive(Default)]
pub struct SceneKeeper {
    kept: IdMap<Kept>,
    /// The view the last picture showed.
    view: ViewObjects,
    /// The objects the last picture didn't draw simply as the view has them, or drew in the scene's lists: the next one
    /// looks at each again.
    again: BTreeSet<ObjectId>,
    own: Arc<OwnLooks>,
    /// The view's objects by the material they are drawn with: its own values show on each.
    users: BTreeMap<ObjectId, BTreeSet<ObjectId>>,
    /// How far the rolling check has gone round.
    looked: usize,
    /// How often that check found objects wrong; several in one picture are once.
    misses: u32,
    /// The next picture draws every object anew.
    anew: bool,
    /// What is there only while the player is near, and which objects came or went with their place lately.
    edge: Edge,
    /// Those that left so, and until when they are kept for the renderer to fade out.
    leaving: BTreeMap<ObjectId, Instant>,
    /// The lights that came so, and when: each comes up from dark.
    dawning: BTreeMap<ObjectId, Instant>,
    /// The objects that check compared since this was last taken.
    pub compared: u64,
    /// The objects that check found drawn otherwise than they should have been, since this was last taken: each is a bug.
    pub missed: u64,
}

fn material_of(o: &ViewObject) -> Option<ObjectId> {
    o.drawn.as_ref()?.material.source
}

/// How many objects of the view, and how many of those kept, each picture draws anew only to compare them.
const LOOKED_AT: usize = 4;
/// How long what left with its place is kept: longer than its fade.
const LEAVES: Duration = Duration::from_millis(600);
/// The most of them that are let go in one picture.
const LET_GO: usize = 500;

impl SceneKeeper {
    /// [`Edge::with_place`] alone.
    pub fn set_with_place(&mut self, ids: Arc<BTreeSet<ObjectId>>) {
        self.edge.with_place = ids;
    }

    /// Which part of the world is there, from this picture on.
    pub fn set_edge(&mut self, edge: Edge) {
        self.edge = edge;
    }

    /// Whether the rolling check found objects wrong a second time: every picture is drawn anew from there on.
    pub fn off(&self) -> bool {
        self.misses > 1
    }

    /// Whether `id`, which nothing says has changed, is kept as it is drawn now.
    fn right(&self, view: &FrameView, frame: &DisplayFrame, id: ObjectId, own: &OwnLooks) -> bool {
        let kept = self.kept.get(&id);
        let Some(o) = view.object(id) else { return kept.is_none_or(|k| k.passing == Passing::Leaves) };
        let d = frame.of(o);
        let Drew { mut object, front } = Scene::draw(o, &d, own, None);
        object.passing = kept.map_or(Passing::Stays, |k| k.passing);
        if front || o.hand_of.is_some() || o.body_of.is_some() {
            return kept.is_none();
        }
        let kept = kept.map_or_else(KeptObject::default, |kept| KeptObject::clone(kept));
        // By their print too: a NaN isn't equal to itself.
        kept == object || format!("{kept:?}") == format!("{object:?}")
    }

    /// Spoils what is kept of `id` for a test: it is gone, or stands a metre higher, and nothing says so.
    #[doc(hidden)]
    pub fn spoil(&mut self, id: ObjectId, gone: bool) {
        let mut o = self.kept.remove(&id).expect("a kept object").take();
        let item = o.item.as_mut().expect("drawn");
        item.pose.pos = item.pose.pos.checked_add(pe_seams::Offset([0.0, 1.0, 0.0])).expect("in range");
        if !gone {
            self.kept.insert(id, o.into());
        }
    }

    /// The picture of `view` as `frame` has it, with the local player's `own` values and `placed` objects. What is drawn
    /// with the player's hands, is cued, or belongs to a player goes into the scene's lists, since what comes after may
    /// change it (avatars.rs, hands.rs); the rest is kept.
    pub fn picture(
        &mut self,
        view: &FrameView,
        frame: &DisplayFrame,
        own: &Arc<OwnLooks>,
        placed: &Placements,
    ) -> Scene {
        let placed = placed.resolve(view, frame);
        if self.anew || self.off() {
            self.anew = false;
            (self.kept, self.view) = (IdMap::new(), ViewObjects::new());
            self.again.clear();
            self.users.clear();
            self.leaving.clear();
            self.dawning.clear();
        }
        let mut ids = std::mem::take(&mut self.again);
        let mut passed = BTreeSet::new();
        view.objects.diff(&self.view, |d| {
            ids.insert(d.id);
            if d.now.is_some() != d.was.is_some() && self.edge.with_place.contains(&d.id) {
                passed.insert(d.id);
            }
            let [now, was] = [d.now, d.was].map(|o| o.and_then(material_of));
            if now == was {
                return;
            }
            if let Some(m) = was
                && let Some(users) = self.users.get_mut(&m)
            {
                users.remove(&d.id);
                if users.is_empty() {
                    self.users.remove(&m);
                }
            }
            if let Some(m) = now {
                self.users.entry(m).or_default().insert(d.id);
            }
        });
        ids.extend(frame.objects.iter().map(|d| d.id));
        ids.extend(placed.keys());
        if !Arc::ptr_eq(own, &self.own) {
            let both = self.own.keys().chain(own.keys());
            for id in both.filter(|id| self.own.get(*id) != own.get(*id)) {
                ids.insert(*id);
                ids.extend(self.users.get(id).into_iter().flatten());
            }
            self.own = own.clone();
        }
        self.view = view.objects.clone();
        // Another few each time, in every build of the game, so that all of them come round: were a change missed, the
        // object would stay where it no longer is. The view may have one that isn't kept, and the other way round.
        let at = self.looked;
        self.looked = at.wrapping_add(LOOKED_AT);
        let mut looked = BTreeSet::new();
        for k in (0..LOOKED_AT).map(|k| at.wrapping_add(k)) {
            looked.extend(view.objects.nth(k % view.objects.len().max(1)).map(|o| o.id));
            looked.extend(self.kept.nth(k % self.kept.len().max(1)).map(|(id, _)| *id));
        }
        looked.retain(|id| !ids.contains(id));
        self.compared += looked.len() as u64;
        looked.retain(|id| !self.right(view, frame, *id, own));
        if !looked.is_empty() {
            self.missed += looked.len() as u64;
            self.misses += 1;
            // What left one wrong may have left others.
            self.anew = true;
        }
        ids.extend(looked);
        let mut scene = Scene::default();
        let mut fresh = Vec::new();
        for id in ids {
            let Some(o) = view.object(id) else {
                if passed.contains(&id)
                    && let Some(was) = self.kept.get(&id)
                {
                    let leaves = KeptObject { passing: Passing::Leaves, light: None, ..KeptObject::clone(was) };
                    fresh.push((id, leaves.into()));
                    self.leaving.insert(id, Instant::now() + LEAVES);
                } else if !self.leaving.contains_key(&id) {
                    self.kept.remove(&id);
                }
                continue;
            };
            self.leaving.remove(&id);
            let d = frame.of(o);
            let moved = placed.get(&id);
            let Drew { mut object, front } = Scene::draw(o, &d, own, moved);
            let loose = front || d.cue.is_some() || o.hand_of.is_some() || o.body_of.is_some();
            if loose || moved.is_some() || frame.unrested(id).is_some() {
                self.again.insert(id);
            }
            if loose {
                self.kept.remove(&id);
                scene.push(object, front);
            } else if object == KeptObject::default() {
                self.kept.remove(&id);
            } else {
                let kept = self.kept.get(&id);
                if passed.contains(&id) || kept.is_some_and(|k| k.passing == Passing::Came) {
                    object.passing = Passing::Came;
                }
                if passed.contains(&id) && object.light.is_some() {
                    self.dawning.insert(id, Instant::now());
                }
                if kept.is_none_or(|kept| **kept != object) {
                    fresh.push((id, object.into()));
                }
            }
        }
        self.kept.insert_all(fresh);
        if !self.leaving.is_empty() {
            let now = Instant::now();
            let gone = self.leaving.iter().filter(|(_, until)| **until <= now).map(|(id, _)| *id);
            for id in gone.take(LET_GO).collect::<Vec<_>>() {
                self.leaving.remove(&id);
                self.kept.remove(&id);
            }
        }
        if !self.dawning.is_empty() {
            let now = Instant::now();
            self.dawning.retain(|_, from| now.saturating_duration_since(*from) < FADE);
            let up = |from: &Instant| now.saturating_duration_since(*from).as_secs_f32() / FADE.as_secs_f32();
            scene.dawning = self.dawning.iter().map(|(id, from)| (*id, up(from))).collect();
        }
        scene.edge = self.edge.clone();
        scene.push_heads(frame);
        scene.kept = self.kept.clone();
        scene
    }
}
