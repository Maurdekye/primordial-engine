//! Debug markers (render.md 6, "Debug markers"). The user asked for "a debug mode that renders billboarded sprites or
//! simple geometry overtop of objects that have no rendered component to them, to see where they are, toggleable on
//! or of". This is a local view switch, off by default: everything that doesn't render stays invisible by default.
//! While it is on, each object of the view that draws nothing gets a small glowing cube at its pose, coloured by what
//! it is:
//! - a collider without a renderer: magenta;
//! - a light: yellow;
//! - anything else placed (a group, a spawn point, a script's holder): cyan.
//!
//! Display only: no machine sets it for another, and nothing simulated reads it. The same view entries give the
//! inspector (pe-app's Index) its reach while the markers are shown.

use std::sync::atomic::{AtomicBool, Ordering};

use pe_seams::{Appearance, FrameView, Shape, ViewFlags, ViewObject};

use crate::display::DisplayFrame;
use crate::pose::WorldPose;
use crate::scene::{DrawItem, Scene};

/// A marker cube's half side, m [I, tuning]: small beside a hand (9 cm), visible at a few metres.
pub const MARKER_HALF: f32 = 0.04;
/// The radius the inspector picks a marker by, and its drawn bounding radius: the cube's half diagonal.
pub const MARKER_RADIUS: f32 = MARKER_HALF * 1.732_050_8;

/// What a marker stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkerKind {
    /// A collider without a renderer: solid, and nothing is drawn.
    Collider,
    /// A light with no shape that draws.
    Light,
    /// Anything else placed: a group, a spawn point, a script's holder.
    Other,
}

impl MarkerKind {
    /// The marker's colour, linear RGB.
    pub fn color(self) -> [f32; 3] {
        match self {
            MarkerKind::Collider => [1.0, 0.1, 0.9],
            MarkerKind::Light => [1.0, 0.85, 0.1],
            MarkerKind::Other => [0.1, 0.85, 1.0],
        }
    }
}

/// The marker an object gets, if it draws nothing of its own (render.md 6). Hands and a player's body are their
/// avatar's (a hand draws as its marker or the fox), so they get none.
pub fn kind_of(o: &ViewObject) -> Option<MarkerKind> {
    if o.hand_of.is_some() || o.body_of.is_some() || o.flags.contains(ViewFlags::OWN_BODY) {
        return None;
    }
    match (o.shape, o.light) {
        _ if o.is_drawn() => None,
        (Some(_), _) => Some(MarkerKind::Collider),
        (None, Some(_)) => Some(MarkerKind::Light),
        (None, None) => Some(MarkerKind::Other),
    }
}

/// Whether the markers are shown: off by default.
pub fn shown() -> &'static AtomicBool {
    static SHOWN: AtomicBool = AtomicBool::new(false);
    &SHOWN
}

/// Switch the markers, saying so.
pub fn set_shown(on: bool) -> String {
    set(shown(), on)
}

/// Switch them the other way.
pub fn toggle() -> String {
    set_shown(!shown().load(Ordering::Relaxed))
}

fn set(flag: &AtomicBool, on: bool) -> String {
    flag.store(on, Ordering::Relaxed);
    if on { "Debug markers on".into() } else { "Debug markers off".into() }
}

/// The console's `markers on|off`: `None` if the line isn't it; otherwise what to say, or why it is refused.
pub fn on_command(line: &str) -> Option<Result<String, String>> {
    command(line, shown())
}

fn command(line: &str, flag: &AtomicBool) -> Option<Result<String, String>> {
    let mut w = line.split_whitespace();
    if w.next()? != "markers" {
        return None;
    }
    Some(match (w.next(), w.next()) {
        (Some("on"), None) => Ok(set(flag, true)),
        (Some("off"), None) => Ok(set(flag, false)),
        _ => Err("`markers` takes `on` (a marker on each object that draws nothing) or `off` (the default)".into()),
    })
}

/// Add a marker to `scene` for each object of `view` that draws nothing, at its drawn pose in `display` when it has
/// one, else at its pose in the view.
pub fn add(scene: &mut Scene, view: &FrameView, display: Option<&DisplayFrame>) {
    for o in &view.objects {
        let Some(kind) = kind_of(o) else { continue };
        let drawn = display.and_then(|d| d.unrested(o.id)).map(|d| d.pose);
        let c = kind.color();
        scene.items.push(DrawItem {
            id: o.id,
            pose: drawn.unwrap_or_else(|| WorldPose::of(o)),
            scale: [1.0; 3],
            shape: Shape::Box { half_extents: [MARKER_HALF; 3] },
            appearance: Appearance {
                base_color: [c[0], c[1], c[2], 1.0],
                emissive: c,
                roughness: 1.0,
                metalness: 0.0,
                material: None,
            },
            radius: MARKER_RADIUS,
            material: None,
            outline: None,
            ghost: None,
            shadows: true,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A renderer is something drawn, whether or not the object is solid.
    #[test]
    fn an_object_with_a_look_needs_no_marker() {
        let ball = Shape::Sphere { radius: 0.1 };
        let o = crate::testing::view_object(1);
        assert_eq!(kind_of(&o), Some(MarkerKind::Other));
        let drawn = Some(pe_seams::Drawn::plain(ball, 0.1));
        assert_eq!(kind_of(&ViewObject { drawn: drawn.clone(), ..o.clone() }), None);
        assert_eq!(kind_of(&ViewObject { drawn, shape: Some(ball), ..o.clone() }), None);
        assert_eq!(kind_of(&ViewObject { shape: Some(ball), ..o }), Some(MarkerKind::Collider));
    }

    #[test]
    fn the_console_switches_them_and_refuses_anything_else() {
        let flag = AtomicBool::new(false);
        assert!(command("groups on", &flag).is_none());
        assert_eq!(command("markers on", &flag), Some(Ok("Debug markers on".into())));
        assert!(flag.load(Ordering::Relaxed));
        assert_eq!(command("markers off", &flag), Some(Ok("Debug markers off".into())));
        assert!(!flag.load(Ordering::Relaxed));
        assert!(matches!(command("markers", &flag), Some(Err(_))));
        assert!(matches!(command("markers on now", &flag), Some(Err(_))));
        assert!(!shown().load(Ordering::Relaxed), "off by default");
    }
}
