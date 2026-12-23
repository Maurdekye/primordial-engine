//! Rows and their selectors share a top edge. Each rail lies outside the button quad.
use super::*;
use std::sync::OnceLock;

const WIDTH: f64 = 0.052;
const INSET: f64 = 0.036;
#[cfg(test)]
pub(super) const OUTER: f64 = PAGE_X + PAGE_WIDTH / 2. + INSET + WIDTH / 2.;
fn stroke(thumb: bool) -> Arc<OverlayImage> {
    static BAR: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    static KNOB: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    (if thumb { &KNOB } else { &BAR })
        .get_or_init(|| {
            let mut c = Canvas::instrument([96, if thumb { 96 } else { 768 }]);
            if thumb {
                c.stroke(&[[48., 5.], [69., 48.], [48., 91.], [27., 48.]], true, 4., GOLD, 1.);
                c.stroke(&[[48., 42.], [48., 54.]], false, 8., CHALK, 1.);
            } else {
                c.stroke(&[[48., 0.], [48., 768.]], false, 3., GOLD, 0.72);
                for i in 0..=12 {
                    let y = (i as f32 * 64.).clamp(2., 766.);
                    let w = if i % 3 == 0 { 18. } else { 8. };
                    c.stroke(&[[48. - w, y], [48. + w, y]], false, 2., GOLD, 0.83);
                }
            }
            Arc::new(c.image())
        })
        .clone()
}

impl Gnomon {
    /// Keep the glyph cache across frames. A missing fraction means the whole list fits.
    pub fn set_directory(&mut self, spec: PanelSpec, scroll: [Option<f64>; 2]) {
        self.scroll = scroll;
        if let Some(p) = &mut self.directory {
            p.spec = spec;
        } else {
            self.directory = Some(MenuPanel::dashboard(spec, self.anchor, self.scale));
        }
        self.place_directory();
    }
    pub(super) fn place_directory(&mut self) {
        let room = self.page_room();
        let Some(p) = &mut self.directory else { return };
        p.scale = self.scale;
        let [w, h] = p.size();
        p.scale *= self.motion.growth() * (room / h).min(PAGE_WIDTH * self.scale / w).min(1.);
        let up = (self.arrangement.height - PAGE_GAP) * self.scale - p.size()[1] / 2.;
        let pose = self.on_arc(-PAGE_X, up);
        self.directory.as_mut().unwrap().pose = pose;
    }
    fn rail_size(&self) -> [f64; 2] {
        [WIDTH * self.scale, self.page_room()].map(|d| d * self.motion.growth())
    }
    fn travel(&self) -> f64 {
        let [width, height] = self.rail_size();
        height - width
    }
    fn rail_pose(&self, i: usize) -> WorldPose {
        let x = (PAGE_X + PAGE_WIDTH / 2. + INSET) * if i == 0 { -1. } else { 1. };
        self.on_arc(x, self.arrangement.height * self.scale / 2.)
    }
    /// Project even a pointer that has wandered off the track. Capture belongs to it until release.
    pub fn rail_fraction(&self, i: usize, origin: Pos, dir: DVec3) -> Option<f64> {
        self.scroll[i]?;
        let pose = self.rail_pose(i);
        let (_, p) = self.project_arc(pose, origin, dir)?;
        let y = p.y;
        Some((0.5 - y / self.travel()).clamp(0., 1.))
    }
    pub fn rail_point(&self, i: usize, fraction: f64) -> Pos {
        self.rail_pose(i).moved(self.anchor.rot * DVec3::Y * ((0.5 - fraction) * self.travel())).pos
    }
    pub(super) fn rail_hit(&self, origin: Pos, dir: DVec3) -> Option<(Part, RayHit)> {
        (0..2).find_map(|i| {
            self.scroll[i]?;
            let hit = self.panel_hit(self.rail_pose(i), self.rail_size(), origin, dir)?;
            Some((Part::Scroll(i), hit))
        })
    }
    pub(super) fn draw_rails(&self, out: &mut Vec<Overlay>) {
        for (i, fraction) in self.scroll.iter().enumerate() {
            let Some(f) = fraction else { continue };
            let pose = self.rail_pose(i);
            let [width, height] = self.rail_size().map(|s| s as f32);
            out.push(Overlay {
                radius: Some(self.arc_radius() as f32),
                blur: 0.0,
                image: stroke(false),
                pose,
                size: [width, height],
            });
            out.push(Overlay {
                radius: Some(self.arc_radius() as f32),
                blur: 0.0,
                image: stroke(true),
                pose: WorldPose { pos: self.rail_point(i, *f), ..pose },
                size: [width; 2],
            });
        }
    }
}
