//! The players' foxes (render.md 8.5): each player in the view, posed from what is drawn for them this display frame
//! (their body's feet and velocity, their head, their hands), drawn as the fox in place of their capsule and head
//! sphere. Their hands stay drawn: they are the objects the simulation grabs with.
//!
//! Display only: nothing here changes what the simulation computes. Each machine poses the foxes from its own view
//! and its own display clock; there is no shared "now" and nothing to agree on.

use std::collections::BTreeMap;

use glam::DQuat;
use pe_seams::{FrameView, Hand, HostTime, MemberKey, ObjectId, Pos};

use crate::avatar::AvatarAsset;
use crate::display::DisplayFrame;
use crate::fox::{FoxDriver, FoxInput, FoxPose, FoxRig, Placed};
use crate::pose::{WorldPose, offset_vec, quat};
use crate::scene::Scene;
use crate::skin::AvatarItem;

/// How the local player's own fox is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OwnFox {
    /// Not at all: the desktop's first-person view (its body is hidden too). Others still see it.
    Hidden,
    /// Without its head (the camera is in it), its head following this pose: VR, where you see your own body and
    /// arms.
    HeadHidden(WorldPose),
}

/// The palette for a member: a deterministic choice from their key, until a chooser exists (the same on every
/// machine, so everyone sees a player in the same colours).
pub fn palette_of(member: &MemberKey, palettes: u32) -> u32 {
    let k = &member.0;
    u32::from_le_bytes([k[0], k[1], k[2], k[3]]) % palettes.max(1)
}

/// The players' display memory: one driver per member, and where their feet were last frame.
pub struct Avatars {
    rig: Option<FoxRig>,
    drivers: BTreeMap<MemberKey, (FoxDriver, Pos)>,
    /// Members seen this frame, to forget the rest.
    seen: Vec<MemberKey>,
}

impl Default for Avatars {
    fn default() -> Self {
        Avatars { rig: FoxRig::of(AvatarAsset::fox()), drivers: BTreeMap::new(), seen: Vec::new() }
    }
}

fn f32_quat(q: DQuat) -> [f32; 4] {
    let q = q.normalize();
    [q.x as f32, q.y as f32, q.z as f32, q.w as f32]
}

/// `p` relative to `origin`, in f64 before the cast (render.md 5).
fn placed(origin: Pos, p: &WorldPose) -> Placed {
    let o = offset_vec(p.pos - origin);
    ([o.x as f32, o.y as f32, o.z as f32], f32_quat(p.rot))
}

/// A player's feet as drawn, their feet in the view (at its simulated frame), and the body's velocity, from the body's drawn capsule (world-model.md 8.2): the view
/// has no row for the body's root, which has no shape, but its capsule child stands over the feet with its lower end
/// on them, and carries the body's velocity. `None` for a body with no capsule drawn: it keeps its own parts.
fn feet_of(
    view: &FrameView,
    member: MemberKey,
    drawn: &impl Fn(ObjectId) -> Option<WorldPose>,
) -> Option<(WorldPose, Pos, [f32; 3])> {
    view.objects.iter().find_map(|o| {
        let pe_seams::Shape::Capsule { radius, half_height } = o.shape? else { return None };
        if o.body_of != Some(member) || o.hand_of.is_some() {
            return None;
        }
        let reach = f64::from((half_height + radius) * o.scale[1].abs());
        let lower = |p: WorldPose| {
            p.pos.checked_add(pe_seams::Offset((p.rot * glam::DVec3::new(0.0, -reach, 0.0)).to_array())).ok()
        };
        let p = drawn(o.id)?;
        Some((WorldPose { pos: lower(p)?, rot: p.rot }, lower(WorldPose::of(o))?, o.linear_velocity))
    })
}

impl Avatars {
    /// Pose every player's fox for this display frame and put it in `scene` (built by [`Scene::displayed`] from
    /// `view` and `frame`), removing their capsule and head sphere.
    pub fn apply(&mut self, scene: &mut Scene, view: &FrameView, frame: &DisplayFrame, own: OwnFox) {
        let Some(rig) = &self.rig else { return };
        let fox = AvatarAsset::fox();
        let time = frame.t_draw.secs_since(HostTime::default());
        let drawn = |id: ObjectId| -> Option<WorldPose> {
            frame
                .objects
                .binary_search_by_key(&id, |d| d.id)
                .ok()
                .map(|i| frame.objects[i].pose)
                .or_else(|| view.object(id).map(WorldPose::of))
        };
        let mut replaced: Vec<MemberKey> = Vec::new();
        let mut heads_drawn: Vec<WorldPose> = Vec::new();
        self.seen.clear();
        for h in &view.heads {
            let head = if h.own {
                match own {
                    OwnFox::Hidden => continue,
                    OwnFox::HeadHidden(p) => p,
                }
            } else {
                match frame.heads.iter().find(|d| d.member == h.member) {
                    Some(d) => d.pose,
                    None => WorldPose { pos: h.pos, rot: quat(h.rotation) },
                }
            };
            let Some((feet, view_feet, velocity)) = feet_of(view, h.member, &drawn) else { continue };
            // A remote head stands where the view has it over the feet (both at its simulated frame), from the drawn
            // feet: the display layer extrapolates the head and the capsule each its own way, and during a jump
            // they part by tens of centimetres, which the head's IK would bend the spine to reach.
            let posed_head = if h.own {
                head
            } else {
                match feet.pos.checked_add(pe_seams::Offset(offset_vec(h.pos - view_feet).to_array())) {
                    Ok(pos) => WorldPose { pos, rot: head.rot },
                    Err(_) => head,
                }
            };
            let mut hands = [None, None];
            for o in &view.objects {
                if let Some((m, hand)) = o.hand_of
                    && m == h.member
                    && let Some(p) = drawn(o.id)
                {
                    hands[matches!(hand, Hand::Right) as usize] = Some(placed(feet.pos, &p));
                }
            }
            let (driver, last) = self.drivers.entry(h.member).or_insert_with(|| (FoxDriver::default(), feet.pos));
            let moved = offset_vec(feet.pos - *last);
            *last = feet.pos;
            let input = FoxInput {
                time,
                feet: [0.0; 3],
                moved: [moved.x as f32, moved.y as f32, moved.z as f32],
                velocity,
                head: Some(placed(feet.pos, &posed_head)),
                hands,
                hide_head: h.own,
            };
            let mut pose = FoxPose::default();
            driver.pose(fox, rig, &input, &mut pose);
            scene.avatars.push(AvatarItem {
                origin: feet.pos,
                pose,
                palette: palette_of(&h.member, fox.palettes.len() as u32),
            });
            self.seen.push(h.member);
            replaced.push(h.member);
            if !h.own {
                heads_drawn.push(head);
            }
        }
        let seen = &self.seen;
        self.drivers.retain(|m, _| seen.contains(m));

        // The fox stands in for the body's drawn parts (not its hands) and the head sphere.
        let is_body_part = |id: ObjectId| {
            view.object(id).is_some_and(|o| o.hand_of.is_none() && o.body_of.is_some_and(|m| replaced.contains(&m)))
        };
        scene.items.retain(|it| {
            if it.id == ObjectId::NONE {
                // A head sphere (`head_item`): the drawn head's pose, exactly.
                !(matches!(it.shape, pe_seams::Shape::Sphere { .. }) && heads_drawn.contains(&it.pose))
            } else {
                !is_body_part(it.id)
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::{DrawnHead, DrawnObject};
    use pe_seams::{
        DomainId, Frame, HeadView, ObjectClass, Offset, RigTransform, Shape, ViewCounters, ViewFlags, ViewObject,
    };

    const ID: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

    fn at(d: [f64; 3]) -> Pos {
        Pos::ORIGIN.checked_add(Offset(d)).unwrap()
    }

    /// Within a micrometre (the capsule's f32 sizes).
    fn near(a: Pos, b: Pos) -> bool {
        offset_vec(a - b).length() < 1e-6
    }

    fn object(id: u128, pos: Pos, shape: Option<Shape>) -> ViewObject {
        ViewObject {
            id: ObjectId::from_u128(id),
            class: ObjectClass::World,
            pos,
            rotation: ID,
            scale: [1.0; 3],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            shape,
            appearance: None,
            light: None,
            radius: 0.3,
            hand_of: None,
            body_of: None,
            held_by: None,
            flags: ViewFlags::default(),
            version: None,
        }
    }

    /// Two players: the local one (own) at the origin, and `other` 3 m ahead with a capsule, a right hand and a head.
    fn world(own: MemberKey, other: MemberKey) -> (FrameView, DisplayFrame) {
        let mut objects = vec![
            // As pe-replica publishes them: no row for a body's root (it has no shape), its capsule 0.85 m over the
            // feet with the body's velocity.
            ViewObject {
                body_of: Some(own),
                flags: ViewFlags::OWN_BODY,
                ..object(1, at([0.0, 0.85, 0.0]), Some(Shape::Capsule { radius: 0.25, half_height: 0.6 }))
            },
            ViewObject {
                body_of: Some(other),
                linear_velocity: [0.0, 0.0, 1.1],
                ..object(3, at([0.0, 0.85, -3.0]), Some(Shape::Capsule { radius: 0.25, half_height: 0.6 }))
            },
            ViewObject {
                hand_of: Some((other, Hand::Right)),
                ..object(4, at([0.25, 1.1, -3.35]), Some(Shape::Sphere { radius: 0.05 }))
            },
            object(5, at([1.0, 0.5, -2.0]), Some(Shape::Sphere { radius: 0.2 })),
        ];
        objects.sort_by_key(|o| o.id);
        let head =
            |member, body: u128, pos, own| HeadView { member, body: ObjectId::from_u128(body), pos, rotation: ID, own };
        let view = FrameView {
            frame: Frame(1),
            domain: DomainId::default(),
            sim_time: HostTime(0),
            final_frame: None,
            health: pe_seams::Health::Agreed,
            local_rig: RigTransform { pos: Pos::ORIGIN, rotation: ID, scale: 1.0 },
            objects,
            effects: vec![],
            retracted: vec![],
            counters: ViewCounters::default(),
            changes: vec![],
            activations: Vec::new(),
            activations_retracted: Vec::new(),
            hits: Vec::new(),
            hits_from: None,
            heads: vec![head(own, 1, at([0.0, 1.6, 0.0]), true), head(other, 2, at([0.0, 1.6, -3.0]), false)],
        };
        let drawn = view
            .objects
            .iter()
            .map(|o| {
                let pose = WorldPose::of(o);
                DrawnObject { id: o.id, pose, target: pose, cue: None }
            })
            .collect();
        let frame = DisplayFrame {
            t_draw: HostTime::from_millis(1000),
            span: 0.0,
            view_age: 0.0,
            objects: drawn,
            heads: vec![DrawnHead {
                member: other,
                pose: WorldPose { pos: at([0.0, 1.6, -3.0]), rot: DQuat::IDENTITY },
            }],
        };
        (view, frame)
    }

    #[test]
    fn a_remote_player_is_a_fox_in_place_of_its_capsule_and_head_and_keeps_its_hands() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (view, frame) = world(own, other);
        let mut scene = Scene::displayed(&view, &frame);
        let before = scene.items.len();
        let mut a = Avatars::default();
        a.apply(&mut scene, &view, &frame, OwnFox::Hidden);
        // On the desktop: the other player's fox only, standing at their feet, posed.
        assert_eq!(scene.avatars.len(), 1);
        let fox = &scene.avatars[0];
        assert!(near(fox.origin, at([0.0, 0.0, -3.0])), "the fox stands at the capsule's lower end");
        assert_eq!(fox.pose.model.len(), AvatarAsset::fox().skeleton.len());
        assert_eq!(fox.palette, palette_of(&other, 7));
        // The capsule and the head sphere are gone; the hand and the ball stay.
        assert_eq!(scene.items.len(), before - 2);
        let ids: Vec<ObjectId> = scene.items.iter().map(|i| i.id).collect();
        assert!(ids.contains(&ObjectId::from_u128(4)) && ids.contains(&ObjectId::from_u128(5)));
        assert!(!ids.contains(&ObjectId::from_u128(3)) && !ids.contains(&ObjectId::NONE));
    }

    #[test]
    fn in_a_headset_the_own_fox_is_drawn_headless_and_a_player_who_leaves_is_forgotten() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (mut view, frame) = world(own, other);
        let mut scene = Scene::displayed(&view, &frame);
        let mut a = Avatars::default();
        let eyes = WorldPose { pos: at([0.0, 1.6, 0.0]), rot: DQuat::IDENTITY };
        a.apply(&mut scene, &view, &frame, OwnFox::HeadHidden(eyes));
        assert_eq!(scene.avatars.len(), 2);
        let own_fox = scene.avatars.iter().find(|f| near(f.origin, Pos::ORIGIN)).expect("the own fox");
        let rig = FoxRig::of(AvatarAsset::fox()).unwrap();
        assert_eq!(own_fox.pose.model[rig.head].s, [0.0; 3]);
        assert_eq!(a.drivers.len(), 2);
        view.heads.retain(|h| h.own);
        let mut scene = Scene::displayed(&view, &frame);
        a.apply(&mut scene, &view, &frame, OwnFox::HeadHidden(eyes));
        assert_eq!(a.drivers.len(), 1);
    }

    /// In a jump the display layer extrapolates the capsule and the head apart: the fox is posed the same from its
    /// drawn feet, its head where the view has it over the feet (not bent to reach the drawn head sphere).
    #[test]
    fn a_body_drawn_ahead_of_its_head_is_posed_as_one() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (view, frame) = world(own, other);
        let pose_of = |frame: &DisplayFrame| {
            let mut scene = Scene::displayed(&view, frame);
            Avatars::default().apply(&mut scene, &view, frame, OwnFox::Hidden);
            let fox = scene.avatars.pop().expect("the other player's fox");
            (fox.origin, fox.pose)
        };
        let (origin, agreed) = pose_of(&frame);
        let (_, mut apart) = world(own, other);
        // The capsule and the hand drawn 0.5 m up (extrapolated along the jump), the head sphere left behind.
        for d in apart.objects.iter_mut().filter(|d| [3u128, 4].map(ObjectId::from_u128).contains(&d.id)) {
            d.pose.pos = d.pose.pos.checked_add(Offset([0.0, 0.5, 0.0])).unwrap();
        }
        let (lifted, posed) = pose_of(&apart);
        assert!(near(lifted, origin.checked_add(Offset([0.0, 0.5, 0.0])).unwrap()), "the fox follows the drawn feet");
        let joints = posed.model.iter().zip(&agreed.model);
        let worst = joints.map(|(a, b)| pe_anim::math::len(pe_anim::math::sub(a.t, b.t))).fold(0f32, f32::max);
        assert!(worst < 1e-4, "the pose over its feet moved by up to {worst} m");
    }

    #[test]
    fn palettes_spread_over_members_and_stay_in_range() {
        let used: std::collections::BTreeSet<u32> = (0..64u8).map(|i| palette_of(&MemberKey([i; 32]), 7)).collect();
        assert!(used.len() == 7 && used.iter().all(|p| *p < 7));
    }
}
