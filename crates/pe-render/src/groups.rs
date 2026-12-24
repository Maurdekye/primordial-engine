//! The group-tint debug view (render.md 8.4): each physics object drawn in its physics group's colour, the group
//! being the unit re-solve step 4 hashes and restores (an island, or a non-static body with no island; S2's
//! [`PhysicsGroups`]). A replay's reach is made of several of them, closed over couplings: the tint is not the replay
//! set. Display only: it changes nothing the simulation computes, and it is off by default.
//!
//! - **Colour:** a hue hashed from the group's key, its least member. Groups merge and split under it, so a merged
//!   group keeps the colour of the part whose key is least, and on a split the part keeping the least member keeps
//!   it: colours don't flicker as membership changes. Two groups can still get close hues; the hash knows nothing of
//!   neighbours.
//! - **Asleep:** the same hue, darker ([`ASLEEP_VALUE`]).
//! - **No group:** a static body is dark grey ([`STATIC_COLOR`]); an object with no body is a light grey
//!   ([`NO_BODY_COLOR`]). The hand markers and heads ([`ObjectId::NONE`]) keep their own colours.
//!
//! The groups come from the simulation thread, read from the live physics state when it publishes a view
//! ([`GroupSlot`]), and the presenter tints a view only with the groups read at that view's own frame: never another
//! frame's grouping.
//!
//! Switched by the console's `groups on|off`, the desktop window's G, and the Settings page's button ([`shown`]).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use pe_seams::{Appearance, Frame, ObjectId, PhysicsGroups};

use crate::scene::{DrawItem, Scene};

/// An awake group's colour: its saturation and value (HSV, linear).
const SATURATION: f32 = 0.8;
const AWAKE_VALUE: f32 = 0.9;
/// An asleep group's value: the same hue, darker.
pub const ASLEEP_VALUE: f32 = 0.3;
/// A static body: in no group (the shared part of the physics hash).
pub const STATIC_COLOR: [f32; 3] = [0.06, 0.06, 0.06];
/// An object with no physics body.
pub const NO_BODY_COLOR: [f32; 3] = [0.45, 0.45, 0.45];
/// How many frames' groups the slot keeps, for a presenter a few frames behind the simulation.
const KEPT: usize = 16;

/// Whether the view is on: off by default.
pub fn shown() -> &'static AtomicBool {
    static SHOWN: AtomicBool = AtomicBool::new(false);
    &SHOWN
}

/// Switch the view, saying so.
pub fn set_shown(on: bool) -> String {
    set(shown(), on)
}

/// Switch it the other way.
pub fn toggle() -> String {
    set_shown(!shown().load(Ordering::Relaxed))
}

fn set(flag: &AtomicBool, on: bool) -> String {
    flag.store(on, Ordering::Relaxed);
    if on { "Physics groups tint on".into() } else { "Physics groups tint off".into() }
}

/// The console's `groups on|off`: `None` if the line isn't it; otherwise what to say, or why it is refused.
pub fn on_command(line: &str) -> Option<Result<String, String>> {
    command(line, shown())
}

fn command(line: &str, flag: &AtomicBool) -> Option<Result<String, String>> {
    let mut w = line.split_whitespace();
    if w.next()? != "groups" {
        return None;
    }
    Some(match (w.next(), w.next()) {
        (Some("on"), None) => Ok(set(flag, true)),
        (Some("off"), None) => Ok(set(flag, false)),
        _ => Err("`groups` takes `on` (tint each physics object by its physics group) or `off` (the default)".into()),
    })
}

/// The groups of the last few published frames, newest last: the simulation thread pushes, the presenter reads.
#[derive(Debug, Default)]
pub struct GroupSlot(Mutex<VecDeque<Arc<PhysicsGroups>>>);

/// The process's slot: each session's simulation writes it, the presenter reads it.
pub fn slot() -> Arc<GroupSlot> {
    static SLOT: OnceLock<Arc<GroupSlot>> = OnceLock::new();
    SLOT.get_or_init(Arc::default).clone()
}

impl GroupSlot {
    /// The groups at a frame. A frame read again (a re-step after a rollback) replaces the earlier reading.
    pub fn push(&self, g: PhysicsGroups) {
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        q.retain(|x| x.frame != g.frame);
        q.push_back(Arc::new(g));
        while q.len() > KEPT {
            q.pop_front();
        }
    }

    /// The groups read at exactly `frame`, if kept.
    pub fn at(&self, frame: Frame) -> Option<Arc<PhysicsGroups>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().find(|g| g.frame == frame).cloned()
    }

    /// Forget every frame (a new session's frames are not the last one's).
    pub fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// The colour of a group keyed by `key`, linear RGB.
pub fn group_color(key: ObjectId, asleep: bool) -> [f32; 3] {
    let k = key.to_u128();
    // splitmix64's finaliser over both halves: neighbouring ids get unrelated hues.
    let mut z = (k as u64) ^ ((k >> 64) as u64).rotate_left(32);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    let hue = (z >> 40) as f32 / (1u64 << 24) as f32;
    hsv(hue, SATURATION, if asleep { ASLEEP_VALUE } else { AWAKE_VALUE })
}

fn hsv(h: f32, s: f32, v: f32) -> [f32; 3] {
    let f = |n: f32| {
        let k = (n + h * 6.0) % 6.0;
        v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)
    };
    [f(5.0), f(3.0), f(1.0)]
}

/// Each object's colour under `groups`.
pub fn colors(groups: &PhysicsGroups) -> HashMap<ObjectId, [f32; 3]> {
    let mut m = HashMap::new();
    for g in &groups.groups {
        let Some(&key) = g.members.first() else { continue };
        let c = group_color(key, g.asleep);
        m.extend(g.members.iter().map(|&o| (o, c)));
    }
    m.extend(groups.statics.iter().map(|&o| (o, STATIC_COLOR)));
    m
}

fn tint(it: &mut DrawItem, colors: &HashMap<ObjectId, [f32; 3]>) {
    if it.id.is_none() {
        return;
    }
    let [r, g, b] = colors.get(&it.id).copied().unwrap_or(NO_BODY_COLOR);
    it.appearance = Appearance {
        base_color: [r, g, b, it.appearance.base_color[3]],
        emissive: [0.0; 3],
        roughness: 0.8,
        metalness: 0.0,
        material: None,
    };
}

impl Scene {
    /// Draw each object in its physics group's colour (the module's rules), the own hands and what they hold too.
    /// Outlines and ghosts stay.
    pub fn tint_groups(&mut self, groups: &PhysicsGroups) {
        let colors = colors(groups);
        for it in self.items.iter_mut().chain(self.front.iter_mut()) {
            tint(it, &colors);
        }
        self.kept = (self.kept.iter())
            .map(|(id, o)| {
                let mut o = o.clone().take();
                o.item.iter_mut().for_each(|it| tint(it, &colors));
                (*id, o.into())
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::PhysicsGroup;

    fn id(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn groups(frame: u64, groups: Vec<(Vec<u128>, bool)>, statics: Vec<u128>) -> PhysicsGroups {
        PhysicsGroups {
            frame: Frame(frame),
            groups: groups
                .into_iter()
                .map(|(m, asleep)| PhysicsGroup { members: m.into_iter().map(id).collect(), asleep })
                .collect(),
            statics: statics.into_iter().map(id).collect(),
        }
    }

    #[test]
    fn the_console_switches_it_and_says_so() {
        let flag = AtomicBool::new(false);
        assert_eq!(command("lag on", &flag), None, "not its line");
        assert_eq!(command("groups on", &flag), Some(Ok("Physics groups tint on".into())));
        assert!(flag.load(Ordering::Relaxed));
        assert_eq!(command("groups off", &flag), Some(Ok("Physics groups tint off".into())));
        assert!(!flag.load(Ordering::Relaxed));
        assert!(matches!(command("groups", &flag), Some(Err(_))));
        assert!(matches!(command("groups on now", &flag), Some(Err(_))));
    }

    /// A merge keeps the least key's colour, and a split's part with the least member keeps it: no flicker.
    #[test]
    fn a_group_s_colour_follows_its_least_member_through_merges_and_splits() {
        let apart = colors(&groups(1, vec![(vec![3, 9], false), (vec![5, 7], false)], vec![]));
        let merged = colors(&groups(2, vec![(vec![3, 5, 7, 9], false)], vec![]));
        let split = colors(&groups(3, vec![(vec![3, 7], false), (vec![5, 9], false)], vec![]));
        assert_eq!(merged[&id(5)], apart[&id(3)], "the merged group takes the least key's colour");
        assert_eq!(split[&id(3)], apart[&id(3)], "the part with the least member keeps it");
        assert_eq!(split[&id(9)], group_color(id(5), false), "the other part takes its own least member's");
        assert_ne!(apart[&id(3)], apart[&id(5)]);
    }

    #[test]
    fn asleep_is_the_same_hue_darker_and_statics_and_bodiless_objects_are_grey() {
        let c = colors(&groups(1, vec![(vec![2], false), (vec![4], true)], vec![6]));
        let (awake, asleep) = (group_color(id(4), false), c[&id(4)]);
        for i in 0..3 {
            assert!((asleep[i] * AWAKE_VALUE / ASLEEP_VALUE - awake[i]).abs() < 1e-4, "{asleep:?} against {awake:?}");
        }
        assert_eq!(c[&id(6)], STATIC_COLOR);
        let mut s = Scene::default();
        for n in [2, 6, 8] {
            s.items.push(DrawItem {
                id: id(n),
                pose: crate::pose::WorldPose { pos: pe_seams::Pos::ORIGIN, rot: glam::DQuat::IDENTITY },
                scale: [1.0; 3],
                shape: pe_seams::Shape::Sphere { radius: 0.1 },
                appearance: crate::scene::DEFAULT_APPEARANCE,
                material: None,
                radius: 0.1,
                outline: Some([1.0; 4]),
                ghost: None,
                shadows: true,
            });
        }
        let mut hand = s.items[0].clone();
        hand.id = ObjectId::NONE;
        s.front.push(hand.clone());
        s.tint_groups(&groups(1, vec![(vec![2], false)], vec![6]));
        let rgb = |i: &DrawItem| [i.appearance.base_color[0], i.appearance.base_color[1], i.appearance.base_color[2]];
        assert_eq!(rgb(&s.items[0]), group_color(id(2), false));
        assert_eq!(rgb(&s.items[1]), STATIC_COLOR);
        assert_eq!(rgb(&s.items[2]), NO_BODY_COLOR, "no body");
        assert_eq!(s.front[0], hand, "a marker naming no object keeps its look");
        assert_eq!(s.items[0].outline, Some([1.0; 4]), "outlines stay");
    }

    #[test]
    fn the_slot_answers_only_the_frame_asked_and_a_re_read_frame_replaces_the_old() {
        let slot = GroupSlot::default();
        slot.push(groups(10, vec![(vec![1], false)], vec![]));
        slot.push(groups(11, vec![(vec![1, 2], false)], vec![]));
        assert_eq!(slot.at(Frame(10)).unwrap().groups[0].members, vec![id(1)]);
        assert!(slot.at(Frame(12)).is_none(), "never another frame's grouping");
        slot.push(groups(10, vec![(vec![1], true)], vec![]));
        assert!(slot.at(Frame(10)).unwrap().groups[0].asleep, "the re-step's reading");
        for f in 20..20 + KEPT as u64 {
            slot.push(groups(f, vec![], vec![]));
        }
        assert!(slot.at(Frame(11)).is_none(), "only the last {KEPT} kept");
        slot.clear();
        assert!(slot.at(Frame(20 + KEPT as u64 - 1)).is_none());
    }
}
