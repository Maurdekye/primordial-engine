//! Arc length is the common horizontal unit for layout, texture sampling, picking and drag.
use super::*;

impl Gnomon {
    pub(super) fn arc_radius(&self) -> f64 {
        (self.arrangement.ahead - GLOBE_Z) * self.scale
    }

    // The centre of curvature travels with the instrument. Only at the default placement
    // does it coincide with the player's vertical axis. Looking around never bends a page.
    pub(super) fn on_arc(&self, along: f64, up: f64) -> WorldPose {
        let r = self.arc_radius();
        let a = along * self.scale / r;
        let z = self.scale * (GLOBE_Z - 0.09 * (1. - self.motion.unfold));
        self.anchor
            .moved(self.anchor.rot * DVec3::new(r * a.sin(), up, z + r * (1. - a.cos())))
            .with_rot(self.anchor.rot * DQuat::from_rotation_y(-a))
    }

    pub(super) fn on_panel(&self, pose: WorldPose, flat: DVec3) -> Pos {
        let r = self.arc_radius();
        let a = flat.x / r;
        pose.moved(pose.rot * DVec3::new(r * a.sin(), flat.y, r * (1. - a.cos()))).pos
    }

    // The positive square-root intersection exits the cylinder through its inward-facing surface.
    // Keep the projection unbounded for a captured pointer that has wandered beyond the track.
    pub(super) fn project_arc(&self, pose: WorldPose, origin: Pos, dir: DVec3) -> Option<(f64, DVec3)> {
        let r = self.arc_radius();
        let inv = pose.rot.inverse();
        let o = inv * offset_vec(origin - pose.pos) - DVec3::Z * r;
        let d = inv * dir;
        let a = d.x * d.x + d.z * d.z;
        let b = o.x * d.x + o.z * d.z;
        let c = o.x * o.x + o.z * o.z - r * r;
        let disc = b * b - a * c;
        if a < 1e-16 || disc <= 0. {
            return None;
        }
        let t = (disc.sqrt() - b) / a;
        if !t.is_finite() || t <= 0. {
            return None;
        }
        let p = o + d * t;
        Some((t, DVec3::new(p.x.atan2(-p.z) * r, p.y, 0.)))
    }

    pub(super) fn panel_hit(&self, pose: WorldPose, size: [f64; 2], origin: Pos, dir: DVec3) -> Option<RayHit> {
        let (distance, p) = self.project_arc(pose, origin, dir)?;
        let uv = [0.5 + p.x / size[0], 0.5 - p.y / size[1]];
        if !uv.iter().all(|v| (0.0..=1.0).contains(v)) {
            return None;
        }
        Some(RayHit { distance, uv, point: self.on_panel(pose, p) })
    }
}
