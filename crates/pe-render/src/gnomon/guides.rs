//! Continuations of the two reading surfaces. These sit on the same arc, behind
//! the text, and never participate in picking. The open centre stays clear.
use super::*;
use std::sync::OnceLock;

fn plate<const W: u32, const H: u32>(
    slot: &'static OnceLock<Arc<OverlayImage>>,
    draw: impl FnOnce(&mut Canvas),
) -> Arc<OverlayImage> {
    slot.get_or_init(|| {
        let mut c = Canvas::instrument([W, H]);
        draw(&mut c);
        Arc::new(c.image())
    })
    .clone()
}

fn compass() -> Arc<OverlayImage> {
    static IMAGE: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    plate::<896, 1024>(&IMAGE, |c| {
        let o = [448., 512.];
        for sx in [-1., 1.] {
            for sy in [-1., 1.] {
                let p = |x: f32, y: f32| [448. + sx * x, 512. + sy * y];
                // Paired compass sweeps touch the extended rules above the panel.
                for radius in [414., 425.] {
                    let points: Vec<_> = (0..=72)
                        .map(|i| {
                            let t = (i as f32 * 1.15).to_radians();
                            p(radius * t.cos(), radius * t.sin())
                        })
                        .collect();
                    c.stroke(&points, false, 1.65, GOLD, 0.62);
                }
                for j in 0..=18 {
                    let t = (j as f32 * 5.).to_radians();
                    let at = |r: f32| p(r * t.cos(), r * t.sin());
                    c.stroke(&[at(425.), at(if j % 3 == 0 { 444. } else { 431. })], false, 1.65, GOLD, 0.69);
                }
                c.stroke(&[p(126., 362.), p(126., 493.)], false, 1.4, GOLD, 0.48);
                c.stroke(&[p(126., 425.), p(446., 425.)], false, 1.8, GOLD, 0.79);
                c.stroke(&[p(268., 268.), p(425., 425.), p(425., 0.)], false, 1.65, GOLD, 0.49);
                for (x, y) in [(126., 425.), (425., 425.), (298., 298.)] {
                    c.stroke(&arc(p(x, y), [8.; 2], 0., 360., 20), true, 2., GOLD, 0.84);
                    c.fill_disc(p(x, y), 2.7, CHALK, 0.96);
                }
            }
            c.stroke(&[[o[0] + sx * 321., 512.], [o[0] + sx * 447., 512.]], false, 2., GOLD, 0.8);
        }
    })
}

fn uprights() -> Arc<OverlayImage> {
    static IMAGE: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    plate::<960, 1024>(&IMAGE, |c| {
        for x in [8., 952.] {
            c.stroke(&[[x, 3.], [x, 1021.]], false, 1.8, GOLD, 0.5);
            for y in [12., 1012.] {
                c.stroke(&[[x - 8., y], [x + 8., y]], false, 2., GOLD, 0.85);
                c.fill_disc([x, y], 3., CHALK, 1.);
            }
        }
    })
}
fn rule() -> Arc<OverlayImage> {
    static IMAGE: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    plate::<1536, 32>(&IMAGE, |c| {
        c.stroke(&[[0., 16.], [1536., 16.]], false, 2.1, GOLD, 0.78);
        for x in [12., 1524.] {
            c.stroke(&[[x, 4.], [x, 28.]], false, 2.3, GOLD, 0.95);
            c.fill_disc([x, 16.], 3., CHALK, 1.);
        }
    })
}

pub(super) fn prepare() {
    drop((compass(), uprights(), rule()));
}

impl Gnomon {
    pub(super) fn guides(&self, out: &mut Vec<Overlay>, panels: [&Overlay; 2]) {
        let unit = self.scale;
        let h = self.arrangement.height;
        let radius = Some(self.arc_radius() as f32);
        let growth = 0.02 + 0.98 * self.motion.proof;
        let top = h - PAGE_GAP;
        let mid = h * 0.5 + 0.008;
        let pitch = (top - mid - 0.005) / 425.;
        let size = |w: f64, h: f64| [(unit * w) as f32, (unit * h) as f32];
        out.push(Overlay {
            image: compass(),
            radius,
            blur: 0.0,
            pose: self.on_arc(0., mid * unit),
            size: size(896. * pitch * growth, 1024. * pitch * growth),
        });
        for (panel, side) in panels.into_iter().zip([-1., 1.]) {
            // reading_plate's long rules sit eight pixels in from the image edges.
            let w = f64::from(panel.size[0]) / unit;
            let px = w / f64::from(panel.image.width);
            let inner = (PAGE_X - w / 2. + 8. * px).min(0.242);
            let outer = PAGE_X + w / 2. + 0.115;
            let width = (outer - inner) * growth;
            out.push(Overlay {
                image: rule(),
                radius,
                blur: 0.0,
                pose: self.on_arc(side * (inner + width / 2.), (top - 8. * px) * unit),
                size: size(width, 0.016),
            });
            let x = (w - 16. * px) * 960. / 944.;
            let extent = (h + 0.064) * growth;
            out.push(Overlay {
                image: uprights(),
                radius,
                blur: 0.0,
                pose: self.on_arc(side * PAGE_X, (h + 0.032 - extent / 2.) * unit),
                size: size(x, extent),
            });
        }
    }
}
