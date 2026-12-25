//! Plates of the instrument. The only work per idle frame is changing their transforms.
use super::*;
use glam::{DMat3, dvec3};
use std::f64::consts::TAU;
use std::sync::OnceLock;

const X: DVec3 = DVec3::X;
const Y: DVec3 = DVec3::Y;
const Z: DVec3 = DVec3::Z;

fn belt_center(a: &Arrangement) -> DVec3 {
    dvec3(0., if *a == Arrangement::WINDOW { 0.13 } else { 0.106 }, 0.)
}
const RX: f64 = 0.167;
const RY: f64 = 0.076;
const RZ: f64 = 0.052;
const BUTTON: f64 = 0.026;
const PX: f64 = 0.00062;
const AT: [f32; 2] = [160., 50.];

pub(super) fn station(g: Glyph) -> usize {
    match g {
        Glyph::Sessions => 0,
        Glyph::People => 2,
        Glyph::Settings => 4,
        _ => 3,
    }
}

pub(super) fn selected(spec: &DialSpec) -> usize {
    spec.nodes.iter().find(|n| Some(n.id) == spec.selected).map_or(0, |n| station(n.glyph))
}

fn hoop(c: &mut Canvas, p: [f32; 2], r: f32, w: f32, a: f32) {
    c.stroke(&arc(p, [r; 2], 0., 360., 128), true, w, GOLD, a);
}

fn plate(n: u32, paint: impl FnOnce(&mut Canvas, [f32; 2], f32)) -> Arc<OverlayImage> {
    let mut c = Canvas::instrument([n; 2]);
    let half = n as f32 / 2.;
    paint(&mut c, [half; 2], half);
    Arc::new(c.image())
}

fn meridian() -> Arc<OverlayImage> {
    static IMAGE: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            plate(768, |c, o, r| {
                for radius in [r - 5., r - 12., r - 25.] {
                    hoop(c, o, radius, 1.7, 0.87);
                }
                for i in 0..192 {
                    let (s, t) = (std::f32::consts::TAU * i as f32 / 192.).sin_cos();
                    let p = |d: f32| [o[0] + t * (r - d), o[1] + s * (r - d)];
                    c.stroke(
                        &[
                            p(12.),
                            p(if i % 8 == 0 {
                                34.
                            } else if i % 4 == 0 {
                                25.
                            } else {
                                18.
                            }),
                        ],
                        false,
                        1.3,
                        GOLD,
                        0.84,
                    );
                    if i % 16 == 0 {
                        hoop(c, p(44.), 5., 1.6, 0.94);
                        c.fill_disc(p(44.), 1.9, CHALK, 1.);
                    }
                }
            })
        })
        .clone()
}

fn construction() -> Arc<OverlayImage> {
    static IMAGE: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            plate(768, |c, o, r| {
                let cr = (r - 20.) / 2.;
                for i in 0..6 {
                    let a = i as f32 * std::f32::consts::PI / 3.;
                    let point = |phi: f32, d: f32| [o[0] + d * phi.cos(), o[1] + d * phi.sin()];
                    let p = point(a + std::f32::consts::PI / 6., cr);
                    hoop(c, p, cr, 1.15, 0.50);
                    c.fill_disc(p, 2.6, CHALK, 0.8);
                    c.stroke(&[o, point(a, r - 5.)], false, 1.0, GOLD, 0.56);
                    let q = point(a, cr * 3f32.sqrt());
                    hoop(c, q, 6., 1.4, 0.86);
                    c.fill_disc(q, 2., CHALK, 1.);
                }
                for i in 0..2 {
                    for j in -14..=14 {
                        let v = j as f32 * 24.;
                        let p = |u: f32| if i == 0 { [r + v, r + u] } else { [r + u, r + v] };
                        c.stroke(&[p(-354.), p(354.)], false, 0.95, GOLD, if j == 0 { 0.6 } else { 0.13 });
                        c.fill_disc(p(0.), 1.8, GOLD, 0.81);
                        c.stroke(&[p(-7.), p(7.)], false, 1.1, GOLD, 0.67);
                    }
                }
            })
        })
        .clone()
}

fn gimbal() -> Arc<OverlayImage> {
    static IMAGE: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            plate(512, |c, o, r| {
                hoop(c, o, r - 10., 1.35, 0.76);
                c.stroke(&arc(o, [r - 15.; 2], -48., 0., 32), false, 1.6, GOLD, 0.85);
                for side in [-1., 1.] {
                    let p = [o[0] + side * (r - 10.), o[1]];
                    for (d, a) in [(9., 0.13), (6., 0.35), (3., 1.)] {
                        c.fill_disc(p, d, CHALK, a);
                    }
                }
            })
        })
        .clone()
}

fn equator() -> Arc<OverlayImage> {
    static IMAGE: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            plate(640, |c, o, r| {
                for radius in [r - 7., r - 15., r - 23.] {
                    hoop(c, o, radius, 2., 0.97);
                }
                for i in 0..120 {
                    let (s, t) = (std::f32::consts::TAU * i as f32 / 120.).sin_cos();
                    let p = |d: f32| [o[0] + t * (r - d), o[1] + s * (r - d)];
                    c.stroke(&[p(7.), p(if i % 5 == 0 { 25. } else { 15. })], false, 1.3, CHALK, 0.75);
                    if i % 10 == 0 {
                        c.fill_disc(p(15.), 4.1, CHALK, 1.);
                    }
                }
            })
        })
        .clone()
}

fn catch() -> Arc<OverlayImage> {
    static IMAGE: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            plate(160, |c, o, _| {
                for start in [0., 180.] {
                    for r in [57., 63.] {
                        c.stroke(&arc(o, [r; 2], start - 56., start + 56., 32), false, 2.4, GOLD, 0.98);
                    }
                }
                c.fill_poly(&[[69., 7.], [91., 7.], [80., 21.]], GOLD, 0.92);
            })
        })
        .clone()
}

/// Rasterize the shared hoops once during menu setup. GPU uploads still happen
/// on the first render. No device or camera is needed here.
pub fn prepare_instrument() {
    guides::prepare();
    drop((construction(), meridian(), gimbal(), equator(), catch(), grip_image(Grip::Plain)));
}

#[derive(PartialEq)]
pub(super) struct Face {
    node: Node,
    chosen: bool,
    alert: bool,
    waits: bool,
    hover: bool,
    pressed: bool,
}
impl Face {
    fn image(&self) -> Arc<OverlayImage> {
        let mut c = Canvas::instrument([320, 160]);
        for (r, alpha) in [(48., 0.10), (43., 0.13), (38., 0.2)] {
            c.fill_disc(AT, r, if self.hover || self.chosen { GOLD } else { INK }, alpha);
        }
        c.fill_disc(AT, 34., INK, 0.98);
        let glow = if self.pressed {
            1.
        } else if self.chosen {
            0.86
        } else if self.hover {
            0.28
        } else {
            0.
        };
        c.fill_disc(AT, 33., GOLD, glow);
        let tint = if self.alert { Tone::Bad.rgb() } else { GOLD };
        c.stroke(&arc(AT, [34.; 2], 0., 360., 52), true, 2.3, tint, 1.);
        if self.alert {
            for a in [20., 200.] {
                c.stroke(&arc(AT, [44.; 2], a, a + 140., 30), false, 3.4, tint, 1.);
            }
        } else if self.hover {
            hoop(&mut c, AT, 44., 2., 1.);
        }
        if self.waits {
            c.fill_disc([AT[0] + 30., AT[1] - 30.], 11., INK, 1.);
            c.fill_disc([AT[0] + 30., AT[1] - 30.], 8., GOLD, 1.);
        }
        glyph(&mut c, self.node.glyph, AT, 2.15, if glow > 0.5 { INK } else { CHALK });
        c.label([160., 124.], &self.node.label, 44., 320., if self.chosen { GOLD } else { CHALK });
        Arc::new(c.image())
    }
}

fn place(anchor: WorldPose, scale: f64, p: DVec3, q: DQuat) -> WorldPose {
    WorldPose { pos: anchor.moved(anchor.rot * p * scale).pos, rot: anchor.rot * q }
}

fn center(a: &Arrangement) -> DVec3 {
    dvec3(0., a.height * 0.5 + 0.008, GLOBE_Z)
}
fn radius(a: &Arrangement) -> f64 {
    if *a == Arrangement::WINDOW { 0.19 } else { 0.211 }
}

fn belt(a: &Arrangement) -> DQuat {
    DQuat::from_rotation_x(-a.tilt_deg.to_radians())
}
fn rail(a: &Arrangement) -> DVec3 {
    belt(a) * Y * RY.hypot(RZ)
}

impl Gnomon {
    // Coordinate of the glyph. Level lettering is offset below it, never rolled with the band.
    fn station_offset(&self, n: &Node) -> DVec3 {
        let h = self.arrangement.height;
        match n.place {
            Place::Left => dvec3(-0.31, h + 0.024, 0.),
            Place::Right => dvec3(0.31, h + 0.024, 0.),
            Place::Aux => dvec3(0.155, h + 0.024, 0.),
            Place::Orbit => {
                let p = self.motion;
                // The band drives the mechanism, but the stations keep their order across the front 135 degrees.
                let side = match n.glyph {
                    Glyph::Settings => -1.,
                    Glyph::People => 1.,
                    _ => 0.,
                };
                let a = side * 67.5_f64.to_radians() + (1. - p.band) * 0.28;
                let deploy = 0.02 + 0.98 * p.band.clamp(0., 1.);
                belt_center(&self.arrangement)
                    + (X * RX * a.sin() - rail(&self.arrangement) * a.cos()) * deploy
                    + Z * (1. - p.seat) * 0.011
            }
        }
    }

    pub fn node_point(&self, id: u32) -> Option<Pos> {
        let n = self.dial.nodes.iter().find(|n| n.id == id)?;
        Some(place(self.anchor, self.scale, self.station_offset(n), DQuat::IDENTITY).pos)
    }

    fn ordered(&self) -> Vec<(&Node, DVec3)> {
        let mut ns: Vec<_> = self.dial.nodes.iter().map(|n| (n, self.station_offset(n))).collect();
        ns.sort_by(|a, b| a.1.z.total_cmp(&b.1.z));
        ns
    }

    pub(super) fn station_hit(&self, origin: Pos, dir: DVec3) -> Option<(Part, RayHit)> {
        self.ordered().into_iter().rev().find_map(|(n, p)| {
            let pose = place(self.anchor, self.scale, p, DQuat::IDENTITY);
            let hit = hit_quad(&pose, [BUTTON * 2. * self.scale * self.motion.growth(); 2], origin, dir)?;
            let [x, y] = hit.uv;
            ((x - 0.5).powi(2) + (y - 0.5).powi(2) <= 0.25).then_some((Part::Dial(Some(n.id)), hit))
        })
    }

    pub(super) fn mechanism(&mut self, dial: (Option<u32>, Option<u32>)) -> Vec<Overlay> {
        let mut out = Vec::with_capacity(24);
        let pose = self.motion;
        let mut push = |image: Arc<OverlayImage>, p: DVec3, q: DQuat, size: [f64; 2]| {
            out.push(Overlay {
                radius: None,
                blur: 0.0,
                image,
                pose: place(self.anchor, self.scale, p, q),
                size: size.map(|x| (x * self.scale) as f32),
            });
        };
        let o = center(&self.arrangement);
        let r = radius(&self.arrangement) * (0.014 + 0.986 * pose.aperture);
        push(construction(), o - Z * 0.142 * pose.proof, DQuat::IDENTITY, [r * (1.64 + 0.57 * pose.proof); 2]);
        push(meridian(), o, DQuat::from_rotation_z(pose.phase / 6. - pose.drive * 1.5), [r * 2.; 2]);
        for (j, q) in pose.axes().into_iter().enumerate() {
            let sign = if j == 1 { -1. } else { 1. };
            push(
                gimbal(),
                o,
                q * DQuat::from_rotation_z(sign * pose.phase + 2.28 * j as f64 + pose.drive * 2.),
                [r * (1.72 + 0.091 * j as f64); 2],
            );
            // The shadow of a circle in two linked rotation planes. The second projected
            // basis vector shrinks as it rotates out of the visible three dimensions.
            let b = sign * pose.phase + pose.drive;
            let a = TAU * j as f64 / 3.;
            let roll = DQuat::from_rotation_z(a);
            let u = roll * dvec3(b.cos(), 0., b.sin());
            let v = roll
                * dvec3(-0.34 * b.sin() * (2. * b + a).sin(), (2. * b + a).cos(), 0.34 * b.cos() * (2. * b + a).sin());
            let normal = u.cross(v).normalize();
            let rot = DQuat::from_mat3(&DMat3::from_cols(u, v.normalize(), normal));
            push(gimbal(), o - Z * 0.025, rot, [1.49 * r, 1.49 * r * v.length()]);
        }
        if let Some(model) = self.symbol {
            model.draw(o, r, pose.phase, pose.recoil, &mut push);
        }
        let deploy = 0.02 + 0.98 * pose.band.clamp(0., 1.);
        push(
            equator(),
            belt_center(&self.arrangement),
            belt(&self.arrangement),
            [RX, RY.hypot(RZ)].map(|x| x * deploy * 640. / 305.),
        );
        let pivot = belt_center(&self.arrangement) - rail(&self.arrangement) * deploy;
        let jaw = 1. - pose.seat;
        push(
            catch(),
            pivot,
            DQuat::from_rotation_z(jaw * 0.36),
            [(0.084 + 0.019 * jaw + 0.010 * pose.pulse) * deploy; 2],
        );
        let faces: Vec<_> = self
            .ordered()
            .into_iter()
            .map(|(n, p)| {
                (
                    Face {
                        node: n.clone(),
                        chosen: Some(n.id) == self.dial.selected,
                        alert: Some(n.id) == self.dial.alert,
                        waits: Some(n.id) == self.dial.waits,
                        hover: Some(n.id) == dial.0,
                        pressed: Some(n.id) == dial.1,
                    },
                    p,
                )
            })
            .collect();
        for (face, p) in faces {
            let image = if let Some((_, img)) = self.cache.iter().find(|(key, _)| *key == face) {
                img.clone()
            } else {
                let img = face.image();
                if self.cache.len() >= 32 {
                    self.cache.remove(0);
                }
                self.cache.push((face, img.clone()));
                img
            };
            let px = PX * pose.growth();
            push(image, p - Y * 30. * px, DQuat::IDENTITY, [320. * px, 160. * px]);
        }
        out
    }
}

pub fn outline_overlays(anchor: &WorldPose, scale: f64, a: &Arrangement) -> [Overlay; 2] {
    static IMG: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    // Only the owner needs contrast edges and shadows. Keep the remote hoops faint and hollow.
    let blank = IMG.get_or_init(|| {
        let mut c = Canvas::new([512; 2]);
        hoop(&mut c, [256.; 2], 250., 2., 0.45);
        Arc::new(c.image())
    });
    let at = |p, q, size: [f64; 2]| Overlay {
        radius: None,
        blur: 0.0,
        image: blank.clone(),
        pose: place(*anchor, scale, p, q),
        size: size.map(|x| (x * scale) as f32),
    };
    [at(center(a), DQuat::IDENTITY, [2. * radius(a); 2]), at(belt_center(a), belt(a), [2. * RX, 2. * RY.hypot(RZ)])]
}
