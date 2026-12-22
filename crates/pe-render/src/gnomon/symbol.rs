//! Configuration models. Gold sections cut on different planes have real parallax.
//! They reuse the same few textures in both eyes and throughout idle motion.
use super::*;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Symbol {
    Voice,
    Display,
    System,
    Door,
    Debug,
    Lag,
    Groups,
    Beacon,
    Ahead,
    /// A stylized graph index. The drawing never represents measured samples.
    Trace(usize),
}

type Image = Arc<OverlayImage>;
fn tile(cell: &'static OnceLock<Image>, draw: impl FnOnce(&mut Canvas)) -> Image {
    cell.get_or_init(|| {
        let mut c = Canvas::instrument([256; 2]);
        draw(&mut c);
        Arc::new(c.image())
    })
    .clone()
}

fn square() -> Image {
    static IMAGE: OnceLock<Image> = OnceLock::new();
    tile(&IMAGE, |c| {
        c.stroke(&[[3., 3.], [253., 3.], [253., 253.], [3., 253.]], true, 4., GOLD, 0.96);
    })
}

fn hoop() -> Image {
    static IMAGE: OnceLock<Image> = OnceLock::new();
    tile(&IMAGE, |c| c.stroke(&arc([128.; 2], [124.; 2], 0., 360., 80), true, 5., GOLD, 0.95))
}

fn trace(index: usize) -> Image {
    static WAVES: [OnceLock<Image>; 5] = [const { OnceLock::new() }; 5];
    let i = index % WAVES.len();
    tile(&WAVES[i], |c| {
        let mut line = vec![];
        for j in 0..=24 {
            let x = 8. + 10. * j as f32;
            let y = 205.
                - match i {
                    0 => 25. + 48. * ((j / 4) % 4) as f32,
                    1 => {
                        if j % 9 == 4 {
                            162.
                        } else {
                            20.
                        }
                    }
                    2 => (j % 6) as f32 * 30.,
                    3 => {
                        if j % 11 < 4 {
                            145.
                        } else {
                            40.
                        }
                    }
                    _ => 76. + 64. * (j as f32 * 0.38).sin(),
                };
            line.push([x, y]);
            c.stroke(&[[x, y], [x, 221.]], false, 1.5, GOLD, 0.5);
        }
        c.stroke(&line, false, 5., CHALK, 1.);
        c.stroke(&[[6., 221.], [250., 221.]], false, 3., GOLD, 1.);
    })
}

impl Symbol {
    pub(super) fn draw(
        self,
        centre: DVec3,
        r: f64,
        phase: f64,
        recoil: f64,
        push: &mut impl FnMut(Image, DVec3, DQuat, [f64; 2]),
    ) {
        use std::f64::consts::FRAC_PI_2;
        if r <= 0. {
            return;
        }
        let spin = DQuat::from_rotation_x(0.34) * DQuat::from_rotation_y(-0.56 + phase.sin() * 0.33 + recoil);
        let mut part = |image, v: DVec3, q, w, h| {
            push(image, centre + spin * v * r, spin * q, [r * w, r * h]);
        };
        let front = DQuat::IDENTITY;
        let side = DQuat::from_rotation_y(FRAC_PI_2);
        let floor = DQuat::from_rotation_x(FRAC_PI_2);
        let [x, y, z] = [DVec3::X, DVec3::Y, DVec3::Z];
        match self {
            Self::Debug | Self::Groups => {
                let size = if self == Self::Debug { 0.91 } else { 0.58 };
                let places: &[_] = if self == Self::Debug { &[0.] } else { &[-0.36, 0.36] };
                for &dx in places {
                    let at = x * dx + y * dx * 0.5;
                    for sign in [-1., 1.] {
                        for (axis, q) in [(x, side), (y, floor), (z, front)] {
                            part(square(), at + axis * (sign * size * 0.5), q, size, size);
                        }
                    }
                }
            }
            Self::Voice | Self::Lag => {
                for j in -2..=2 {
                    let k = f64::from(j);
                    let d = if self == Self::Voice { 0.86 + 0.23 * k } else { 1.2 - k.abs() * 0.36 };
                    part(hoop(), x * k * 0.24, side, d, d);
                }
            }
            Self::Display => {
                for dz in [-0.09, 0.09] {
                    part(square(), z * dz, front, 1.44, 0.87);
                }
                part(square(), -y * 0.53, side, 0.2, 0.19);
                part(square(), -y * 0.65, floor, 0.67, 0.38);
            }
            Self::System => {
                for dy in [-0.35, 0., 0.35] {
                    part(square(), y * dy, floor, 1., 1.);
                    part(hoop(), y * dy, floor, 0.78, 0.78);
                }
            }
            Self::Door => {
                for dz in [-0.2, 0.2] {
                    part(square(), z * dz, front, 0.78, 1.35);
                }
                part(square(), z * 0.46 - x * 0.12, DQuat::from_rotation_y(-0.8), 0.78, 1.35);
            }
            Self::Beacon => {
                for q in [front, side] {
                    part(square(), DVec3::ZERO, q, 0.72, 1.12);
                    part(hoop(), DVec3::ZERO, q, 0.49, 0.49);
                }
                for dy in [-0.56, 0.56] {
                    part(square(), y * dy, floor, 0.72, 0.72);
                }
                part(hoop(), y * 0.68, front, 0.26, 0.26);
            }
            Self::Ahead => {
                static ARROW: OnceLock<Image> = OnceLock::new();
                let arrow = tile(&ARROW, |c| c.stroke(&[[55., 10.], [186., 128.], [55., 246.]], false, 9., CHALK, 1.));
                for j in -1..=1 {
                    part(arrow.clone(), x * 0.43 * f64::from(j), front, 0.74, 0.96);
                }
                part(square(), -y * 0.48, floor, 1.48, 0.48);
            }
            Self::Trace(i) => {
                for j in -1..=1 {
                    part(trace(i), z * 0.37 * f64::from(j), front, 1.36, 0.92);
                }
                part(square(), -y * 0.334, floor, 1.36, 0.76);
            }
        }
    }
}
