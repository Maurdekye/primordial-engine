//! The players' foxes (render.md 8.5): each player in the view, posed from what is drawn for them this display frame
//! (their body's feet and velocity, their head, their hands), drawn as the fox in place of their capsule and head
//! sphere and hand markers (the user's ruling for v0.1.3: the fox's own hands show where they are). The hand bodies
//! stay in the simulation, unchanged: only their drawing goes. What a hand holds is its own object and stays drawn.
//! A player not drawn as the fox keeps their hand markers ([`hand_marker`], an avatar fallback: render.md 6): a player
//! with no body (the ball pit), and the desktop's own hand, the first-person reach, which has no fox around it.
//! [`Avatars::set_hand_spheres`] keeps them all, as a debug view.
//!
//! Display only: nothing here changes what the simulation computes. Each machine poses the foxes from its own view
//! and its own display clock; there is no shared "now" and nothing to agree on.

use std::collections::BTreeMap;

use glam::{DQuat, DVec3};
use pe_seams::{FrameView, Hand, HostTime, MemberKey, ObjectId, Pos, ViewHas};

use crate::avatar::AvatarAsset;
use crate::display::DisplayFrame;
use crate::fox::{Fingers, FoxDriver, FoxInput, FoxPose, FoxRig, Placed};
use crate::instances::FADE;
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

/// The radius of a hand's marker: the reach the hand pushes with (pe-replica's push sphere, 9 cm), so what is seen
/// is what touches.
pub const HAND_MARKER_RADIUS: f32 = 0.09;

/// A hand's marker, where no fox covers it: an avatar fallback, as the head sphere is (render.md 8: the ball pit gives
/// players no body, and the desktop's own hand has no fox). A sphere of the hand's reach, in the player's palette's
/// mantle colour, so each player's hands read as theirs. The hand's push sphere itself is a collider and draws
/// nothing (render.md 6).
pub fn hand_marker(member: &MemberKey) -> (pe_seams::Shape, pe_seams::Appearance) {
    let fox = AvatarAsset::fox();
    let mantle = fox.slots.iter().position(|s| s == "Mantle");
    let palette = palette_of(member, fox.palettes.len() as u32) as usize;
    let colour = mantle.and_then(|i| fox.palettes.get(palette)?.1.get(i).map(|m| m.base));
    let head = crate::scene::HEAD_APPEARANCE;
    let look = pe_seams::Appearance { base_color: colour.unwrap_or(head.base_color), ..head };
    (pe_seams::Shape::Sphere { radius: HAND_MARKER_RADIUS }, look)
}

/// The palette for a member: a deterministic choice from their key, until a chooser exists (the same on every
/// machine, so everyone sees a player in the same colours).
pub fn palette_of(member: &MemberKey, palettes: u32) -> u32 {
    let k = &member.0;
    u32::from_le_bytes([k[0], k[1], k[2], k[3]]) % palettes.max(1)
}

/// The time constant a remote empty hand follows its place by the body with, seconds [I, tuning]. The simulated hand
/// stalls and catches up as its entries arrive in lumps, which showed as jitter against the walking body (12-21 point
/// 15); this evens it out, at the price of a waving hand trailing by its speed times this.
pub const HAND_EASE: f64 = 0.03;

/// How long the eyes take to shut or to open, seconds [I, tuning].
pub const EYES_SHUT_SECS: f32 = 0.2;

/// How far the eyes are shut (0 to 1) `dt` seconds after `last`, going to shut while the player is `away` and to open
/// while they are here.
fn eyes_next(last: f32, away: bool, dt: f64) -> f32 {
    let step = dt.max(0.0) as f32 / EYES_SHUT_SECS;
    if away { (last + step).min(1.0) } else { (last - step).max(0.0) }
}

/// A remote hand's place, in metres from the drawn feet, kept between display frames.
#[derive(Clone, Copy, Debug)]
struct HandEase {
    from_feet: DVec3,
    /// While it holds something: what is left of the step from where it was when the hold began. It decays with
    /// [`HAND_EASE`]; the rest of the hand's place is the held object's, exactly.
    left: DVec3,
    holds: bool,
}

impl HandEase {
    /// The hand's place `dt` seconds after `last` (`None`: it wasn't drawn last frame), given the place it goes to.
    fn next(last: Option<HandEase>, to: DVec3, holds: bool, dt: f64) -> HandEase {
        let Some(last) = last else { return HandEase { from_feet: to, left: DVec3::ZERO, holds } };
        let keep = (-dt.max(0.0) / HAND_EASE).exp();
        if holds {
            let left = if last.holds { last.left } else { last.from_feet - to } * keep;
            HandEase { from_feet: to + left, left, holds }
        } else {
            HandEase { from_feet: to + (last.from_feet - to) * keep, left: DVec3::ZERO, holds }
        }
    }
}

/// One player's display memory.
#[derive(Clone, Debug)]
struct Player {
    driver: FoxDriver,
    /// The drawn feet last frame, and its time, s.
    feet: Pos,
    time: f64,
    /// Left then right; another player's only.
    hands: [Option<HandEase>; 2],
    /// How far the eyes are shut ([`eyes_next`]).
    eyes_shut: f32,
    /// Their body in the view.
    body: ObjectId,
    /// They came with their place at this time, s, and fade in.
    came: Option<f64>,
    /// As they were last drawn; another player's only.
    last: Option<AvatarItem>,
}

/// How far a fade is `since` seconds after it began, 0 to 1.
fn faded(since: f64) -> f32 {
    (since / FADE.as_secs_f64()).clamp(0.0, 1.0) as f32
}

/// The players' display memory, by member.
pub struct Avatars {
    rig: Option<FoxRig>,
    drivers: BTreeMap<MemberKey, Player>,
    /// The players who left with their place, as they last looked, and when each began to fade out, s.
    leaving: BTreeMap<MemberKey, (AvatarItem, f64)>,
    /// Members seen this frame, to forget the rest.
    seen: Vec<MemberKey>,
    /// Keep the hand spheres of players drawn as the fox (a debug view).
    hand_spheres: bool,
    /// The own fox's fingers this frame (from the local hands: render.md 8.5); others' are left as posed.
    own_fingers: [Option<Fingers>; 2],
    /// The own palms' facing in their hands' frames, from tracked joints (`fox::palm_in_hand`).
    own_palms: [Option<[f32; 3]>; 2],
}

impl Default for Avatars {
    fn default() -> Self {
        Avatars {
            rig: FoxRig::of(AvatarAsset::fox()),
            drivers: BTreeMap::new(),
            leaving: BTreeMap::new(),
            seen: Vec::new(),
            hand_spheres: false,
            own_fingers: [None, None],
            own_palms: [None, None],
        }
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
    view.objects.having(ViewHas::BODY).into_iter().find_map(|o| {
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
    /// Keep drawing the hand spheres (and a tracked hand's joints) of players drawn as the fox: a debug view, off by
    /// default.
    pub fn set_hand_spheres(&mut self, keep: bool) {
        self.hand_spheres = keep;
    }

    pub fn hand_spheres(&self) -> bool {
        self.hand_spheres
    }

    /// The own fox's fingers for the next [`Avatars::apply`], from the local hands: a tracked hand's joints, else a
    /// controller's grip, else as posed. Only this machine has them: other players' foxes keep the clips' fingers.
    /// Call it before each `apply`: they are kept until the next call.
    pub fn set_own_fingers(&mut self, hands: &[Option<crate::DisplayHand>; 2]) {
        self.own_palms = std::array::from_fn(|side| {
            let h = hands[side]?;
            crate::fox::palm_in_hand(side, &h.joints?, h.pose.orientation)
        });
        self.own_fingers = std::array::from_fn(|side| {
            let h = hands[side]?;
            match h.joints {
                Some(j) => crate::fox::fingers_from_joints(side, &j),
                None => h.grip.map(crate::fox::fingers_from_grip),
            }
        });
    }

    /// Pose every player's fox for this display frame and put it in `scene` (built by [`Scene::displayed`] from
    /// `view` and `frame`), removing their capsule, head sphere and hand markers. One that came or went with its place
    /// ([`crate::edge::Edge::with_place`]) fades, any other comes and goes at once.
    pub fn apply(&mut self, scene: &mut Scene, view: &FrameView, frame: &DisplayFrame, own: OwnFox) {
        let Some(rig) = &self.rig else { return };
        let fox = AvatarAsset::fox();
        let time = frame.t_draw.secs_since(HostTime::default());
        let drawn = |id: ObjectId| -> Option<WorldPose> { frame.object(view, id).map(|d| d.pose) };
        let mut replaced: Vec<MemberKey> = Vec::new();
        let mut heads_drawn: Vec<WorldPose> = Vec::new();
        self.seen.clear();
        let with_place = scene.edge.with_place.clone();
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
            // One who is back before they were gone, here or elsewhere, is there as far as they still were.
            let left = self.leaving.remove(&h.member).map_or(0.0, |(_, from)| 1.0 - f64::from(faded(time - from)));
            let came = with_place.contains(&h.body) && !h.own;
            let player = self.drivers.entry(h.member).or_insert_with(|| Player {
                driver: FoxDriver::default(),
                feet: feet.pos,
                time,
                hands: [None, None],
                // Someone first seen away has their eyes shut already.
                eyes_shut: f32::from(h.away),
                body: h.body,
                came: came.then_some(time - left * FADE.as_secs_f64()),
                last: None,
            });
            player.body = h.body;
            let share = player.came.map_or(1.0, |from| faded(time - from));
            player.came = player.came.filter(|_| share < 1.0);
            let dt = time - player.time;
            player.time = time;
            player.eyes_shut = eyes_next(player.eyes_shut, h.away, dt);
            let eased = std::mem::take(&mut player.hands);
            let mut hands = [None, None];
            let mut grips = [None, None];
            let mut bends = [None, None];
            for o in view.objects.having(ViewHas::HAND) {
                if let Some((m, hand)) = o.hand_of
                    && m == h.member
                    && let Some(p) = drawn(o.id)
                {
                    // A remote hand goes to the view's offset from the view's feet, applied to the drawn feet, as the
                    // head does: drawn on its own, the display layer extrapolates it apart from the capsule, and it
                    // jittered against the body while the player moved (12-21 point 15). It follows that place with
                    // HAND_EASE and keeps its drawn orientation. A hand that holds something is placed from the drawn
                    // object instead, as the view has the two, so they never part. The own hands are this machine's,
                    // late-latched: as drawn.
                    let side = matches!(hand, Hand::Right) as usize;
                    let p = if h.own {
                        p
                    } else {
                        let held = view
                            .objects
                            .having(ViewHas::HELD)
                            .into_iter()
                            .find(|x| x.held_by.as_ref().is_some_and(|b| b.hand == o.id));
                        let in_hold = held.and_then(|x| {
                            let (at, now) = (WorldPose::of(x), drawn(x.id)?);
                            let turn = (now.rot * at.rot.inverse()).normalize();
                            let hand = WorldPose::of(o);
                            Some(
                                now.moved(turn * offset_vec(hand.pos - at.pos)).with_rot((turn * hand.rot).normalize()),
                            )
                        });
                        let (to, rot) = match in_hold {
                            Some(q) => (offset_vec(q.pos - feet.pos), q.rot),
                            None => (offset_vec(o.pos - view_feet), p.rot),
                        };
                        let ease = HandEase::next(eased[side], to, in_hold.is_some(), dt);
                        player.hands[side] = Some(ease);
                        match feet.pos.checked_add(pe_seams::Offset(ease.from_feet.to_array())) {
                            Ok(pos) => WorldPose { pos, rot },
                            Err(_) => p,
                        }
                    };
                    hands[side] = Some(placed(feet.pos, &p));
                    grips[side] = o.grip;
                    bends[side] = o.fingers;
                }
            }
            let moved = offset_vec(feet.pos - player.feet);
            player.feet = feet.pos;
            let input = FoxInput {
                time,
                feet: [0.0; 3],
                moved: [moved.x as f32, moved.y as f32, moved.z as f32],
                velocity,
                head: Some(placed(feet.pos, &posed_head)),
                hands,
                // The own paw from the local hands; another player's by their recorded finger bends (S5's
                // `ViewObject::fingers`), or else by the grip their hand entries carry (`ViewObject::grip`): a curl
                // from open to fist, the same for every finger.
                fingers: if h.own {
                    self.own_fingers
                } else {
                    std::array::from_fn(|i| match bends[i] {
                        Some(b) => Some(crate::fox::fingers_of_bends(&b)),
                        None => grips[i].map(crate::fox::fingers_from_grip),
                    })
                },
                palms: if h.own { self.own_palms } else { [None, None] },
                eyes_shut: player.eyes_shut,
            };
            let mut pose = FoxPose::default();
            player.driver.pose(fox, rig, &input, &mut pose);
            let item = AvatarItem {
                origin: feet.pos,
                pose,
                palette: palette_of(&h.member, fox.palettes.len() as u32),
                own: h.own,
                share,
                leaves: false,
            };
            player.last = (!h.own).then(|| item.clone());
            scene.avatars.push(item);
            self.seen.push(h.member);
            replaced.push(h.member);
            if !h.own {
                heads_drawn.push(head);
            }
        }
        let (seen, leaving) = (&self.seen, &mut self.leaving);
        self.drivers.retain(|m, p| {
            let stays = seen.contains(m);
            if !stays
                && with_place.contains(&p.body)
                && let Some(last) = p.last.take()
            {
                let from = time - f64::from(1.0 - last.share) * FADE.as_secs_f64();
                leaving.insert(*m, (AvatarItem { leaves: true, ..last }, from));
            }
            stays
        });
        leaving.retain(|_, (_, from)| faded(time - *from) < 1.0);
        for (item, from) in leaving.values() {
            scene.avatars.push(AvatarItem { share: 1.0 - faded(time - from), ..item.clone() });
        }

        // The fox stands in for the body's drawn parts, its hands (unless kept) and the head sphere. The own hands are
        // in `front`, the others' in `items`.
        let keep_hands = self.hand_spheres;
        let is_body_part = |id: ObjectId| {
            view.object(id).is_some_and(|o| match o.hand_of {
                Some((m, _)) => !keep_hands && replaced.contains(&m),
                None => o.body_of.is_some_and(|m| replaced.contains(&m)),
            })
        };
        scene.front.retain(|it| !is_body_part(it.id));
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
    use glam::DVec3;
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
            light: None,
            sound: None,
            // As every shipped preset's things have a renderer (a collider alone draws nothing).
            drawn: shape.map(|s| pe_seams::Drawn::plain(s, 0.3)),
            face: None,
            file: None,
            radius: 0.3,
            hand_of: None,
            body_of: None,
            held_by: None,
            grip: None,
            fingers: None,
            flags: ViewFlags::default(),
            version: None,
        }
    }

    /// Pure, glowing colours no fox palette has: the own hand blue, the other's green.
    fn glowing(c: [f32; 3]) -> Option<pe_seams::Drawn> {
        let material = pe_seams::Material {
            color: [c[0], c[1], c[2], 1.0],
            emissive: c,
            roughness: 1.0,
            ..pe_seams::Material::PLAIN
        };
        Some(pe_seams::Drawn {
            mesh: Shape::Sphere { radius: 0.05 },
            radius: 0.05,
            shadows: true,
            material: std::sync::Arc::new(material),
        })
    }

    /// Two players: the local one (own) at the origin with a left hand in front of their eyes, and `other` 3 m ahead
    /// with a capsule, a right hand holding a ball, and a head.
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
                hand_of: Some((own, Hand::Left)),
                flags: ViewFlags::OWN_HAND,
                drawn: glowing([0.0, 0.0, 1.0]),
                ..object(2, at([-0.2, 1.45, -0.5]), Some(Shape::Sphere { radius: 0.05 }))
            },
            ViewObject {
                hand_of: Some((other, Hand::Right)),
                drawn: glowing([0.0, 1.0, 0.0]),
                ..object(4, at([0.25, 1.1, -3.35]), Some(Shape::Sphere { radius: 0.05 }))
            },
            ViewObject {
                held_by: Some(pe_seams::Holder { member: other, hand: ObjectId::from_u128(4) }),
                grip: None,
                fingers: None,
                ..object(5, at([1.0, 0.5, -2.0]), Some(Shape::Sphere { radius: 0.2 }))
            },
        ];
        objects.sort_by_key(|o| o.id);
        let head = |member, body: u128, pos, own| HeadView {
            member,
            body: ObjectId::from_u128(body),
            pos,
            rotation: ID,
            own,
            away: false,
        };
        let view = FrameView {
            frame: Frame(1),
            domain: DomainId::default(),
            sim_time: HostTime(0),
            final_frame: None,
            health: pe_seams::Health::Agreed,
            local_rig: RigTransform { pos: Pos::ORIGIN, rotation: ID, scale: 1.0 },
            objects: objects.into(),
            effects: vec![],
            retracted: vec![],
            counters: ViewCounters::default(),
            changes: vec![],
            activations: Vec::new(),
            activations_retracted: Vec::new(),
            hits: Vec::new(),
            hits_from: None,
            unlisted_corrections: None,
            heads: vec![head(own, 1, at([0.0, 1.6, 0.0]), true), head(other, 2, at([0.0, 1.6, -3.0]), false)],
            places: None,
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

    /// Invisible by default (the user's rule; render.md 6): an object without a `Renderer` (a collider only) draws
    /// nothing, at the simulated poses or the drawn ones, while a light still lights; a hand without one draws as its
    /// avatar's hand marker, not as its push sphere.
    #[test]
    fn a_collider_alone_draws_nothing_and_a_hand_still_does() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (mut view, mut frame) = world(own, other);
        let collider =
            ViewObject { drawn: None, ..object(9, at([2.0, 0.5, -2.0]), Some(Shape::Sphere { radius: 0.2 })) };
        let lamp = ViewObject {
            drawn: None,
            light: Some(pe_seams::Light {
                kind: pe_seams::LightKind::Point,
                color: [1.0; 3],
                intensity: 1.0,
                range: 5.0,
            }),
            ..object(10, at([0.0, 2.5, -2.0]), None)
        };
        let bare_hand = ViewObject {
            hand_of: Some((other, Hand::Left)),
            drawn: None,
            ..object(11, at([-0.25, 1.1, -3.35]), Some(Shape::Sphere { radius: 0.09 }))
        };
        for o in [collider, lamp, bare_hand] {
            let pose = WorldPose::of(&o);
            frame.objects.push(DrawnObject { id: o.id, pose, target: pose, cue: None });
            view.objects.put(o);
        }
        let ids = |s: &Scene| s.items.iter().chain(&s.front).map(|it| it.id).collect::<Vec<_>>();
        for scene in [Scene::simulated(&view), Scene::displayed(&view, &frame)] {
            let drawn = ids(&scene);
            assert!(!drawn.contains(&ObjectId::from_u128(9)), "a collider only: not drawn");
            assert!(!drawn.contains(&ObjectId::from_u128(10)), "a light only: not drawn");
            assert_eq!(scene.lights.len(), 1, "but it lights");
            let hand = scene.items.iter().find(|it| it.id == ObjectId::from_u128(11)).expect("a hand still draws");
            assert_eq!((hand.shape, hand.appearance), hand_marker(&other), "as its avatar's hand marker");
            assert!(drawn.contains(&ObjectId::from_u128(5)), "an object with a renderer draws");
        }
    }

    #[test]
    fn a_remote_player_is_a_fox_in_place_of_its_capsule_head_and_hand_spheres() {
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
        // The capsule, the head sphere and the hand sphere are gone; the ball the hand holds stays. The own hand (no
        // fox on the desktop: it is the first-person reach) stays too.
        assert_eq!(scene.items.len(), before - 3);
        let ids: Vec<ObjectId> = scene.items.iter().map(|i| i.id).collect();
        assert!(ids.contains(&ObjectId::from_u128(5)));
        assert!(![3, 4].map(ObjectId::from_u128).iter().any(|i| ids.contains(i)) && !ids.contains(&ObjectId::NONE));
        assert!(scene.front.iter().any(|i| i.id == ObjectId::from_u128(2)), "the desktop's own hand stays");
    }

    /// A player who goes away shuts their eyes over [`EYES_SHUT_SECS`], and opens them as long when they are back; one
    /// first seen away (this player joined later) has them shut from the first frame.
    #[test]
    fn a_player_who_goes_away_shuts_their_eyes_and_opens_them_when_back() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (mut view, mut frame) = world(own, other);
        let mut a = Avatars::default();
        let mut shut_at = |a: &mut Avatars, ms: i64, away: bool| {
            frame.t_draw = HostTime::from_millis(1000 + ms);
            view.heads[1].away = away;
            let mut scene = Scene::displayed(&view, &frame);
            a.apply(&mut scene, &view, &frame, OwnFox::Hidden);
            a.drivers[&other].eyes_shut
        };
        assert_eq!(shut_at(&mut a, 0, false), 0.0);
        assert_eq!(shut_at(&mut a, 10, false), 0.0);
        let half = shut_at(&mut a, 110, true);
        assert!((half - 0.5).abs() < 1e-3, "half shut after 0.1 s: {half}");
        assert_eq!(shut_at(&mut a, 300, true), 1.0);
        assert_eq!(shut_at(&mut a, 5_000, true), 1.0, "and they stay shut");
        let half = shut_at(&mut a, 5_100, false);
        assert!((half - 0.5).abs() < 1e-3, "half open after 0.1 s: {half}");
        assert_eq!(shut_at(&mut a, 5_300, false), 0.0);
        assert_eq!(shut_at(&mut Avatars::default(), 0, true), 1.0, "first seen away");
    }

    /// An empty remote hand stands at the view's hand-from-feet offset from the drawn feet (12-21 point 15), as the
    /// head does: the display layer extrapolates the hand and the capsule each its own way, so placing the hand where
    /// it is drawn made it jitter against the body while the player moved. The drawn capsule moved off its view pose by
    /// a few centimetres, the hand not: the fox's wrist keeps its place relative to its feet.
    #[test]
    fn a_remote_hand_keeps_its_view_offset_from_the_feet_while_the_body_is_extrapolated() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let wrist_from_feet = |shift: [f64; 3]| {
            let (mut view, mut frame) = world(own, other);
            view.objects.edit_all(|o| o.held_by = None);
            let capsule = frame.objects.iter_mut().find(|d| d.id == ObjectId::from_u128(3)).unwrap();
            capsule.pose.pos = capsule.pose.pos.checked_add(Offset(shift)).unwrap();
            let mut scene = Scene::displayed(&view, &frame);
            Avatars::default().apply(&mut scene, &view, &frame, OwnFox::Hidden);
            let fox = &scene.avatars[0];
            let rig = FoxRig::of(AvatarAsset::fox()).unwrap();
            fox.pose.root.point(fox.pose.model[rig.arms[1][2]].t)
        };
        let still = wrist_from_feet([0.0; 3]);
        for shift in [[0.06, 0.0, 0.0], [0.0, 0.0, -0.05], [-0.04, 0.02, 0.03]] {
            let moved = wrist_from_feet(shift);
            let gap = (0..3).map(|i| (moved[i] - still[i]).abs()).fold(0.0f32, f32::max);
            assert!(gap < 1e-3, "body drawn {shift:?} off its view pose: the wrist moved {gap} m against the feet");
        }
    }

    /// The other player's right wrist joint against the drawn feet, over `frames` display frames 1/90 s apart. `at(k)`
    /// sets up frame `k`'s view and drawn poses.
    fn wrists(frames: u32, mut set: impl FnMut(u32, &mut FrameView, &mut DisplayFrame)) -> Vec<DVec3> {
        let rig = FoxRig::of(AvatarAsset::fox()).unwrap();
        let mut a = Avatars::default();
        (0..frames)
            .map(|k| {
                let (mut view, mut frame) = world(MemberKey([1; 32]), MemberKey([2; 32]));
                frame.t_draw = HostTime(1_000_000_000 + i64::from(k) * 1_000_000_000 / 90);
                set(k, &mut view, &mut frame);
                let mut scene = Scene::displayed(&view, &frame);
                a.apply(&mut scene, &view, &frame, OwnFox::Hidden);
                let fox = &scene.avatars[0];
                DVec3::from_array(fox.pose.root.point(fox.pose.model[rig.arms[1][2]].t).map(f64::from))
            })
            .collect()
    }

    /// Moves object `id` by `by`, in the view and as drawn.
    fn shift(view: &mut FrameView, frame: &mut DisplayFrame, id: u128, by: [f64; 3]) {
        let id = ObjectId::from_u128(id);
        view.objects.edit(id, |o| o.pos = o.pos.checked_add(Offset(by)).unwrap());
        let d = frame.objects.iter_mut().find(|d| d.id == id).unwrap();
        d.pose.pos = d.pose.pos.checked_add(Offset(by)).unwrap();
    }

    /// An empty remote hand that jumps in the view (a correction, or entries that arrive in lumps) eases there: no
    /// frame shows the whole jump, and it arrives. A hand waving on a still body moves every display frame, though its
    /// view comes only every third.
    #[test]
    fn an_empty_remote_hand_eases_to_its_place_and_moves_every_frame() {
        let w = wrists(40, |k, v, f| {
            v.objects.edit_all(|o| o.held_by = None);
            shift(v, f, 4, [0.0, if k >= 10 { 0.1 } else { 0.0 }, 0.0]);
        });
        let step = (1..w.len()).map(|k| (w[k] - w[k - 1]).length()).fold(0.0, f64::max);
        assert!(step < 0.05, "a 10 cm jump: {step} m in one frame");
        let moved = (w[39] - w[9]).length();
        assert!((moved - 0.1).abs() < 0.01, "it arrives: {moved}");
        let w = wrists(30, |k, v, f| {
            v.objects.edit_all(|o| o.held_by = None);
            shift(v, f, 4, [0.0, f64::from(k / 3) * 0.02, 0.0]);
        });
        for k in 4..30 {
            assert!(w[k].y - w[k - 1].y > 1e-3, "frame {k}: the hand stood still");
        }
    }

    /// A remote hand that holds something stays on it however the object is drawn (extrapolated ahead of its view, or
    /// blended from a correction): the wrist keeps its place by the object.
    #[test]
    fn a_remote_hand_never_leaves_what_it_holds() {
        // The ball (object 5) in the other player's right hand (object 4), drawn off its view pose by a new amount
        // each frame.
        let off = |k: u32| DVec3::new(0.03 * (f64::from(k) * 0.9).sin(), 0.04 * (f64::from(k) * 0.7).cos(), 0.0);
        let w = wrists(30, |k, v, f| {
            shift(v, f, 5, [-0.75, 0.6, -1.35]);
            let d = f.objects.iter_mut().find(|d| d.id == ObjectId::from_u128(5)).unwrap();
            d.pose.pos = d.pose.pos.checked_add(Offset(off(k).to_array())).unwrap();
        });
        for k in 1..30 {
            let slip = ((w[k] - off(k as u32)) - (w[0] - off(0))).length();
            assert!(slip < 2e-3, "frame {k}: the wrist slipped {slip} m from the held ball");
        }
    }

    /// The ids of the hand spheres drawn, own (in `front`) and others' (in `items`).
    fn hands_drawn(scene: &Scene) -> Vec<u128> {
        let hands = [2u128, 4];
        let ids = scene.items.iter().chain(&scene.front).map(|i| i.id);
        let mut v: Vec<u128> = ids.filter_map(|id| hands.into_iter().find(|h| ObjectId::from_u128(*h) == id)).collect();
        v.sort();
        v
    }

    /// In a headset the own fox is drawn too, so neither hand sphere is; the debug view keeps both.
    #[test]
    fn no_hand_sphere_is_drawn_on_a_fox_unless_kept() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (view, frame) = world(own, other);
        let eyes = WorldPose { pos: at([0.0, 1.6, 0.0]), rot: DQuat::IDENTITY };
        for (own_fox, keep, drawn) in [
            (OwnFox::HeadHidden(eyes), false, vec![]),
            (OwnFox::Hidden, false, vec![2]),
            (OwnFox::HeadHidden(eyes), true, vec![2, 4]),
            (OwnFox::Hidden, true, vec![2, 4]),
        ] {
            let mut scene = Scene::displayed(&view, &frame);
            let mut a = Avatars::default();
            a.set_hand_spheres(keep);
            a.apply(&mut scene, &view, &frame, own_fox);
            assert_eq!(hands_drawn(&scene), drawn, "{own_fox:?}, kept {keep}");
            assert!(scene.items.iter().any(|i| i.id == ObjectId::from_u128(5)), "the held ball stays");
        }
    }

    /// The own fox's fingers come from the local hands (a controller's grip here); the other player's stay as the
    /// clips pose them, and so does the own paw with no grip.
    #[test]
    fn the_own_paw_closes_with_the_grip_and_no_one_elses_does() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (view, frame) = world(own, other);
        let eyes = WorldPose { pos: at([0.0, 1.6, 0.0]), rot: DQuat::IDENTITY };
        let rig = FoxRig::of(AvatarAsset::fox()).unwrap();
        let tip = rig.digits[0][2][2];
        let poses = |grip: Option<f32>| {
            let mut scene = Scene::displayed(&view, &frame);
            let mut a = Avatars::default();
            let hand = crate::DisplayHand { pose: pe_seams::RigPose::IDENTITY, joints: None, grip };
            a.set_own_fingers(&[Some(hand), None]);
            a.apply(&mut scene, &view, &frame, OwnFox::HeadHidden(eyes));
            let fox = |o: Pos| scene.avatars.iter().find(|f| near(f.origin, o)).unwrap().pose.clone();
            (fox(Pos::ORIGIN), fox(at([0.0, 0.0, -3.0])))
        };
        let (open_own, open_other) = poses(None);
        let (fist_own, fist_other) = poses(Some(1.0));
        assert_ne!(open_own.model[tip], fist_own.model[tip], "the own left paw closes");
        assert_eq!(open_other.model, fist_other.model, "the other player's paw doesn't: it has its own grip");
        let (zero_own, _) = poses(Some(0.0));
        assert_ne!(zero_own.model[tip], fist_own.model[tip]);
    }

    /// Another player's paw closes by the grip their hand entries carry (S5's `ViewObject::grip`); with none it keeps
    /// the clips' fingers.
    #[test]
    fn another_players_paw_closes_by_their_grip() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (mut view, frame) = world(own, other);
        let rig = FoxRig::of(AvatarAsset::fox()).unwrap();
        // The other player's right hand (object 4).
        let tip = rig.digits[1][2][2];
        let mut paw = |grip: Option<f32>| {
            view.objects.edit(ObjectId::from_u128(4), |h| h.grip = grip);
            let mut scene = Scene::displayed(&view, &frame);
            Avatars::default().apply(&mut scene, &view, &frame, OwnFox::Hidden);
            scene.avatars.pop().expect("the other player's fox").pose.model[tip]
        };
        let (none, open, fist) = (paw(None), paw(Some(0.0)), paw(Some(1.0)));
        assert_ne!(open, fist, "the grip closes it");
        assert_ne!(none, fist);
    }

    /// Another player's paw follows their recorded finger bends (S5's `ViewObject::fingers`), which take the place of
    /// their grip's curl: a bent index differs from the straight one, whatever the grip says.
    #[test]
    fn another_players_paw_follows_their_recorded_bends() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (mut view, frame) = world(own, other);
        let rig = FoxRig::of(AvatarAsset::fox()).unwrap();
        let index_tip = rig.digits[1][1][2];
        let mut paw = |grip: Option<f32>, bends: Option<[f32; 15]>| {
            view.objects.edit(ObjectId::from_u128(4), |h| (h.grip, h.fingers) = (grip, bends));
            let mut scene = Scene::displayed(&view, &frame);
            Avatars::default().apply(&mut scene, &view, &frame, OwnFox::Hidden);
            scene.avatars.pop().expect("the other player's fox").pose.model[index_tip]
        };
        let straight = [0.0f32; 15];
        let mut pointing = [1.2f32; 15];
        pointing[3..6].copy_from_slice(&[0.0; 3]);
        let mut bent = straight;
        bent[3..6].copy_from_slice(&[1.0, 1.2, 0.6]);
        assert_ne!(paw(None, Some(straight)), paw(None, Some(bent)), "the index bends as recorded");
        assert_eq!(paw(Some(1.0), Some(straight)), paw(Some(0.0), Some(straight)), "the bends, not the grip");
        assert_ne!(paw(Some(1.0), Some(pointing)), paw(Some(1.0), None), "a pointing index, not the grip's fist");
    }

    /// A tracked hand's joints take the place of its hand sphere (hands.rs), run after the foxes (present.rs): on
    /// the own fox's hand in a headset they are not drawn either; kept, or with no fox, they are.
    #[test]
    fn a_tracked_hand_on_the_own_fox_draws_no_joints() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (view, frame) = world(own, other);
        let eyes = WorldPose { pos: at([0.0, 1.6, 0.0]), rot: DQuat::IDENTITY };
        let mut joints = [crate::HandJoint::default(); crate::HandJoints::COUNT];
        for (i, j) in joints.iter_mut().enumerate() {
            *j = crate::HandJoint { position: [-0.2, 1.45, -0.5 - 0.01 * i as f32], radius: 0.01, valid: true };
        }
        let hand = crate::DisplayHand {
            pose: pe_seams::RigPose { position: [-0.2, 1.45, -0.5], orientation: ID },
            joints: Some(crate::HandJoints(joints)),
            grip: None,
        };
        let local = crate::LocalPresentation { display_time: HostTime::from_millis(1000), hands: [Some(hand), None] };
        let joints_drawn = |own_fox: Option<OwnFox>, keep: bool| {
            let mut scene = Scene::displayed(&view, &frame);
            if let Some(own_fox) = own_fox {
                let mut a = Avatars::default();
                a.set_hand_spheres(keep);
                a.apply(&mut scene, &view, &frame, own_fox);
            }
            crate::hands::draw_tracked_joints(&mut scene, &view, &local, &view.local_rig);
            scene.front.iter().filter(|i| i.id == ObjectId::NONE).count()
        };
        assert_eq!(joints_drawn(Some(OwnFox::HeadHidden(eyes)), false), 0);
        assert!(joints_drawn(Some(OwnFox::HeadHidden(eyes)), true) > 20);
        assert!(joints_drawn(None, false) > 20, "without foxes, as before");
    }

    /// The same on a software adapter, read back: no blue (own) or green (other) hand pixel on the foxes, in a
    /// headset and on the desktop, except the desktop's own hand; the debug view draws them, so the row can see them.
    #[test]
    fn read_back_no_hand_sphere_is_drawn_on_a_fox() {
        use crate::camera::{Camera, DepthRange, Fov};
        let Some(mut r) = crate::testing::TestRenderer::new(
            crate::gpu::AdapterChoice::SoftwareOnly,
            crate::scene::RenderSettings::default(),
        ) else {
            return;
        };
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (mut view, frame) = world(own, other);
        // The other's sphere at the size a hand's marker has, so it shows around the paw.
        view.objects.edit(ObjectId::from_u128(4), |h| {
            let look = h.drawn.as_mut().expect("it glows");
            (look.mesh, look.radius) = (Shape::Sphere { radius: HAND_MARKER_RADIUS }, HAND_MARKER_RADIUS);
        });
        let eyes = WorldPose { pos: at([0.0, 1.6, 0.0]), rot: DQuat::IDENTITY };
        let size = [512u32, 288];
        let cam = Camera::placed(eyes, Fov::symmetric(1.0, size[0] as f32 / size[1] as f32), DepthRange::DESKTOP);
        let mut shot = |own_fox: OwnFox, keep: bool| {
            let mut scene = Scene::displayed(&view, &frame);
            let mut a = Avatars::default();
            a.set_hand_spheres(keep);
            a.apply(&mut scene, &view, &frame, own_fox);
            let mut read = |scene: &Scene| {
                r.capture(scene, cam, size)
                    .expect("capture")
                    .wait(&r.context().device, std::time::Duration::from_secs(60))
                    .expect("readback")
                    .rgba
            };
            let img = read(&scene);
            let foxes = scene.avatars.len();
            scene.avatars.clear();
            let bare = read(&scene);
            let pure = |px: &[u8], c: usize| px[c] > 120 && (0..3).all(|k| k == c || px[k] < 60);
            let count = |c: usize| img.chunks(4).filter(|px| pure(px, c)).count();
            let fox = img.chunks(4).zip(bare.chunks(4)).filter(|(a, b)| a != b).count();
            (count(2), count(1), fox, foxes)
        };
        // (own blue px, other green px, px the foxes change, foxes)
        let vr = shot(OwnFox::HeadHidden(eyes), false);
        let vr_kept = shot(OwnFox::HeadHidden(eyes), true);
        let desk = shot(OwnFox::Hidden, false);
        let desk_kept = shot(OwnFox::Hidden, true);
        eprintln!("vr {vr:?} kept {vr_kept:?} desktop {desk:?} kept {desk_kept:?}");
        assert!(vr_kept.0 > 20 && vr_kept.1 > 5, "the debug view draws both hands: {vr_kept:?}");
        assert_eq!((vr.0, vr.1), (0, 0), "in a headset no hand sphere is drawn");
        assert_eq!(vr.3, 2);
        assert!(vr.2 > 1000, "the foxes are drawn: {vr:?}");
        assert!(desk.0 > 20, "the desktop's own hand (no fox) stays: {desk:?}");
        assert_eq!(desk.1, 0, "on the desktop the other's fox has no hand sphere");
        assert!(desk.2 > 1000 && desk.3 == 1, "the other's fox is drawn: {desk:?}");
        assert!(desk_kept.1 > 5, "the debug view draws it: {desk_kept:?}");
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
        // The skin pass leaves the head out of the own fox's mesh (skin.rs); its pose keeps the head, for the shadow.
        assert_eq!(scene.avatars.iter().filter(|f| f.own).count(), 1);
        assert!(own_fox.own);
        assert!(own_fox.pose.model[rig.head].s.iter().all(|s| (s - 1.0).abs() < 1e-4));
        assert_eq!(a.drivers.len(), 2);
        view.heads.retain(|h| h.own);
        let mut scene = Scene::displayed(&view, &frame);
        a.apply(&mut scene, &view, &frame, OwnFox::HeadHidden(eyes));
        assert_eq!(a.drivers.len(), 1);
    }

    /// Another player who comes or goes with their place fades in and out, once; one who is back meanwhile goes on from there.
    /// Anyone else comes and goes at once, and the own fox always.
    #[test]
    fn a_player_fades_with_their_place() {
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (view, mut frame) = world(own, other);
        let mut alone = view.clone();
        alone.heads.retain(|h| h.own);
        let eyes = WorldPose { pos: at([0.0, 1.6, 0.0]), rot: DQuat::IDENTITY };
        let bodies = |ids: &[u128]| crate::edge::Edge {
            with_place: std::sync::Arc::new(ids.iter().map(|&n| ObjectId::from_u128(n)).collect()),
            ..Default::default()
        };
        // The other's fox at `ms`: how much of it is there, and whether they are gone.
        let mut show = |a: &mut Avatars, there: bool, ids: &[u128], ms: i64| {
            let view = if there { &view } else { &alone };
            frame.t_draw = HostTime::from_millis(ms);
            let mut scene = Scene::displayed(view, &frame);
            scene.edge = bodies(ids);
            a.apply(&mut scene, view, &frame, OwnFox::HeadHidden(eyes));
            let mine: Vec<_> = scene.avatars.iter().filter(|f| f.own).map(|f| (f.share, f.leaves)).collect();
            assert_eq!(mine, [(1.0, false)], "the own fox");
            let others: Vec<_> = scene.avatars.iter().filter(|f| !f.own).collect();
            assert!(others.len() < 2, "{} of them", others.len());
            others.first().map(|f| (f.share, f.leaves))
        };
        let near = |got: Option<(f32, bool)>, share: f32, leaves: bool| {
            let (s, l) = got.expect("a fox");
            assert!((s - share).abs() < 1e-3 && l == leaves, "{s} {l}, not {share} {leaves}");
        };
        let mut a = Avatars::default();
        near(show(&mut a, true, &[1, 2], 1000), 0.0, false);
        near(show(&mut a, true, &[], 1150), 0.5, false);
        near(show(&mut a, true, &[], 1300), 1.0, false);
        near(show(&mut a, true, &[2], 1400), 1.0, false);
        // Gone with their place, and back before they were gone.
        near(show(&mut a, false, &[2], 2000), 1.0, true);
        near(show(&mut a, false, &[], 2075), 0.75, true);
        near(show(&mut a, true, &[2], 2150), 0.5, false);
        near(show(&mut a, true, &[], 2225), 0.75, false);
        // Gone again, before they were all there.
        near(show(&mut a, false, &[2], 2225), 0.75, true);
        near(show(&mut a, false, &[2], 2375), 0.25, true);
        assert_eq!(show(&mut a, false, &[2], 2450), None);
        assert!(a.leaving.is_empty() && a.drivers.len() == 1);
        // Not with their place.
        near(show(&mut a, true, &[], 3000), 1.0, false);
        assert_eq!(show(&mut a, false, &[], 3010), None);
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
        // The capsule, the hand and the ball it holds drawn 0.5 m up (extrapolated along the jump), the head sphere left
        // behind.
        for d in apart.objects.iter_mut().filter(|d| [3u128, 4, 5].map(ObjectId::from_u128).contains(&d.id)) {
            d.pose.pos = d.pose.pos.checked_add(Offset([0.0, 0.5, 0.0])).unwrap();
        }
        let (lifted, posed) = pose_of(&apart);
        assert!(near(lifted, origin.checked_add(Offset([0.0, 0.5, 0.0])).unwrap()), "the fox follows the drawn feet");
        let joints = posed.model.iter().zip(&agreed.model);
        let worst = joints.map(|(a, b)| pe_anim::math::len(pe_anim::math::sub(a.t, b.t))).fold(0f32, f32::max);
        assert!(worst < 1e-4, "the pose over its feet moved by up to {worst} m");
    }

    /// A hand's marker is its avatar's (render.md 8, option A of @coordinator-opus's ruling): the mantle colour of the
    /// player's palette, never the grey of a shape without a look, at the hand's reach whatever size the view's push
    /// sphere has. After the fox pass it stays where no fox covers the hand (a player with no body, as in the ball
    /// pit, and the desktop's own hand) and goes where one does.
    #[test]
    fn a_bare_hand_draws_as_its_players_marker_until_a_fox_covers_it() {
        let fox = AvatarAsset::fox();
        let mantle = fox.slots.iter().position(|s| s == "Mantle").expect("a Mantle slot");
        let mut colours = std::collections::BTreeSet::new();
        for i in 0..64u8 {
            let m = MemberKey([i; 32]);
            let (shape, look) = hand_marker(&m);
            assert_eq!(shape, Shape::Sphere { radius: HAND_MARKER_RADIUS });
            assert_eq!(look.base_color, fox.palettes[palette_of(&m, 7) as usize].1[mantle].base);
            assert_ne!(look.base_color, crate::scene::DEFAULT_APPEARANCE.base_color);
            colours.insert(look.base_color.map(f32::to_bits));
        }
        assert_eq!(colours.len(), 7, "one colour per palette");

        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let stranger = MemberKey([3; 32]);
        let (mut view, mut frame) = world(own, other);
        let bare = |id: u128, who: MemberKey, hand: Hand, x: f64| ViewObject {
            hand_of: Some((who, hand)),
            drawn: None,
            // The view's push sphere: never what is drawn.
            ..object(id, at([x, 1.2, -1.0]), Some(Shape::Sphere { radius: 0.3 }))
        };
        // The stranger has no body (the ball pit): a hand and a head, no capsule. The other player's left hand is bare.
        for o in [bare(12, other, Hand::Left, 0.4), bare(13, stranger, Hand::Right, 1.5)] {
            let pose = WorldPose::of(&o);
            frame.objects.push(DrawnObject { id: o.id, pose, target: pose, cue: None });
            view.objects.put(o);
        }
        let mut scene = Scene::displayed(&view, &frame);
        for id in [12, 13] {
            let it = scene.items.iter().find(|it| it.id == ObjectId::from_u128(id)).expect("drawn before the fox pass");
            let who = if id == 12 { other } else { stranger };
            assert_eq!((it.shape, it.appearance), hand_marker(&who), "hand {id}");
            assert_eq!(it.radius, HAND_MARKER_RADIUS, "hand {id}: the marker's radius, not the push sphere's");
        }
        Avatars::default().apply(&mut scene, &view, &frame, OwnFox::Hidden);
        let drawn = |id: u128| scene.items.iter().chain(&scene.front).any(|it| it.id == ObjectId::from_u128(id));
        assert!(!drawn(12), "the other player's fox covers their hand");
        assert!(drawn(13), "no fox for a player with no body: the marker stays");
    }

    /// Debug markers (render.md 6): each object that draws nothing (a collider, a light, a group or spawn point) gets
    /// a cube coloured by its kind at its drawn pose; a drawn shape, a hand and a player's body get none.
    #[test]
    fn debug_markers_mark_each_object_that_draws_nothing_by_its_kind() {
        use crate::markers::{MARKER_HALF, MarkerKind, add, kind_of};
        let (own, other) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let (mut view, mut frame) = world(own, other);
        let collider =
            ViewObject { drawn: None, ..object(9, at([2.0, 0.5, -2.0]), Some(Shape::Sphere { radius: 0.2 })) };
        let lamp = ViewObject {
            drawn: None,
            light: Some(pe_seams::Light {
                kind: pe_seams::LightKind::Point,
                color: [1.0; 3],
                intensity: 1.0,
                range: 5.0,
            }),
            ..object(10, at([0.0, 2.5, -2.0]), None)
        };
        let group = ViewObject { drawn: None, radius: 0.0, ..object(11, at([3.0, 0.0, 0.0]), None) };
        for o in [collider, lamp, group] {
            let pose = WorldPose::of(&o);
            frame.objects.push(DrawnObject { id: o.id, pose, target: pose, cue: None });
            view.objects.put(o);
        }
        // The group is drawn a little off its simulated pose: the marker follows the drawn one.
        let moved = at([3.0, 0.1, 0.0]);
        frame.objects.last_mut().unwrap().pose.pos = moved;
        let mut scene = Scene::displayed(&view, &frame);
        let before = scene.items.len();
        add(&mut scene, &view, Some(&frame));
        let marks: Vec<_> = scene.items[before..].iter().map(|it| (it.id, it.appearance.emissive)).collect();
        assert_eq!(
            marks,
            vec![
                (ObjectId::from_u128(9), MarkerKind::Collider.color()),
                (ObjectId::from_u128(10), MarkerKind::Light.color()),
                (ObjectId::from_u128(11), MarkerKind::Other.color()),
            ],
            "only what draws nothing, by kind"
        );
        assert!(scene.items[before..].iter().all(|it| it.shape == Shape::Box { half_extents: [MARKER_HALF; 3] }));
        assert_eq!(scene.items.last().unwrap().pose.pos, moved);
        for id in [1, 2, 3, 4, 5] {
            assert_eq!(
                kind_of(view.object(ObjectId::from_u128(id)).unwrap()),
                None,
                "object {id} draws or is an avatar's"
            );
        }
    }

    #[test]
    fn palettes_spread_over_members_and_stay_in_range() {
        let used: std::collections::BTreeSet<u32> = (0..64u8).map(|i| palette_of(&MemberKey([i; 32]), 7)).collect();
        assert!(used.len() == 7 && used.iter().all(|p| *p < 7));
    }
}
