//! A faithful port of libopus's src/opus_compare.c (v1.5.2, BSD-3, Jean-Marc Valin and Timothy B. Terriberry;
//! SHA-256 of the C file 387e5486b93899b012065f1c71fe27d96eade36a7c0bd419f03945d124a110c7): the RFC 6716/8251
//! test-vector pass criterion, at 48 kHz only (the bake-off decodes at 48 kHz). Same float/double split as the C.

const NBANDS: usize = 21;
const NFREQS: usize = 240;
const BANDS: [usize; NBANDS + 1] = [0, 2, 4, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 40, 48, 56, 68, 80, 96, 120, 156, 200];
const TEST_WIN_SIZE: usize = 480;
const TEST_WIN_STEP: usize = 120;
const PI: f32 = 3.141_592_65;

#[allow(clippy::too_many_arguments)]
fn band_energy(
    mut out: Option<&mut [f32]>,
    ps: &mut [f32],
    bands: &[usize],
    nbands: usize,
    input: &[f32],
    nch: usize,
    nframes: usize,
    window_sz: usize,
    step: usize,
    downsample: usize,
) {
    let window: Vec<f32> =
        (0..window_sz).map(|j| 0.5 - 0.5 * ((2.0 * PI / (window_sz - 1) as f32) * j as f32).cos()).collect();
    let c: Vec<f32> = (0..window_sz).map(|j| ((2.0 * PI / window_sz as f32) * j as f32).cos()).collect();
    let s: Vec<f32> = (0..window_sz).map(|j| ((2.0 * PI / window_sz as f32) * j as f32).sin()).collect();
    let mut x = vec![0f32; nch * window_sz];
    let ps_sz = window_sz / 2;
    for xi in 0..nframes {
        for ci in 0..nch {
            for xk in 0..window_sz {
                x[ci * window_sz + xk] = window[xk] * input[(xi * step + xk) * nch + ci];
            }
        }
        let mut xj = 0;
        for bi in 0..nbands {
            let mut p = [0f32; 2];
            while xj < bands[bi + 1] {
                for ci in 0..nch {
                    let (mut re, mut im) = (0f32, 0f32);
                    let mut ti = 0;
                    for xk in 0..window_sz {
                        re += c[ti] * x[ci * window_sz + xk];
                        im -= s[ti] * x[ci * window_sz + xk];
                        ti += xj;
                        if ti >= window_sz {
                            ti -= window_sz;
                        }
                    }
                    re *= downsample as f32;
                    im *= downsample as f32;
                    let v = re * re + im * im + 100_000.0;
                    ps[(xi * ps_sz + xj) * nch + ci] = v;
                    p[ci] += v;
                }
                xj += 1;
            }
            if let Some(out) = out.as_deref_mut() {
                let width = (bands[bi + 1] - bands[bi]) as f32;
                out[(xi * nbands + bi) * nch] = p[0] / width;
                if nch == 2 {
                    out[(xi * nbands + bi) * nch + 1] = p[1] / width;
                }
            }
        }
    }
}

/// opus_compare's verdict: `Ok(quality %)` when the vector passes, `Err(weighted error)` when it fails.
/// `reference` is always stereo (as the .dec files are); for `nch` = 1 it is downmixed, as the C does.
pub fn compare(reference_stereo: &[i16], test: &[i16], nch: usize) -> Result<f32, f64> {
    let mut x: Vec<f32> = reference_stereo.iter().map(|&s| f32::from(s)).collect();
    let xlength = x.len() / 2;
    if nch == 1 {
        for xi in 0..xlength {
            x[xi] = 0.5 * (x[2 * xi] + x[2 * xi + 1]);
        }
        x.truncate(xlength);
    }
    let y: Vec<f32> = test.iter().map(|&s| f32::from(s)).collect();
    let ylength = y.len() / nch;
    assert_eq!(xlength, ylength, "sample counts do not match");
    assert!(xlength >= TEST_WIN_SIZE);
    let nframes = (xlength - TEST_WIN_SIZE + TEST_WIN_STEP) / TEST_WIN_STEP;
    let (ybands, yfreqs, downsample) = (NBANDS, NFREQS, 1);
    let mut xb = vec![0f32; nframes * NBANDS * nch];
    let mut xs = vec![0f32; nframes * NFREQS * nch];
    let mut ys = vec![0f32; nframes * yfreqs * nch];
    band_energy(Some(&mut xb), &mut xs, &BANDS, NBANDS, &x, nch, nframes, TEST_WIN_SIZE, TEST_WIN_STEP, 1);
    band_energy(None, &mut ys, &BANDS, ybands, &y, nch, nframes, TEST_WIN_SIZE / downsample, TEST_WIN_STEP / downsample, downsample);
    for xi in 0..nframes {
        for bi in 1..NBANDS {
            for ci in 0..nch {
                xb[(xi * NBANDS + bi) * nch + ci] += 0.1 * xb[(xi * NBANDS + bi - 1) * nch + ci];
            }
        }
        for bi in (0..NBANDS - 1).rev() {
            for ci in 0..nch {
                xb[(xi * NBANDS + bi) * nch + ci] += 0.03 * xb[(xi * NBANDS + bi + 1) * nch + ci];
            }
        }
        if xi > 0 {
            for bi in 0..NBANDS {
                for ci in 0..nch {
                    xb[(xi * NBANDS + bi) * nch + ci] += 0.5 * xb[((xi - 1) * NBANDS + bi) * nch + ci];
                }
            }
        }
        if nch == 2 {
            for bi in 0..NBANDS {
                let l = xb[(xi * NBANDS + bi) * nch];
                let r = xb[(xi * NBANDS + bi) * nch + 1];
                xb[(xi * NBANDS + bi) * nch] += 0.01 * r;
                xb[(xi * NBANDS + bi) * nch + 1] += 0.01 * l;
            }
        }
        for bi in 0..ybands {
            for xj in BANDS[bi]..BANDS[bi + 1] {
                for ci in 0..nch {
                    let m = 0.1 * xb[(xi * NBANDS + bi) * nch + ci];
                    xs[(xi * NFREQS + xj) * nch + ci] += m;
                    ys[(xi * yfreqs + xj) * nch + ci] += m;
                }
            }
        }
    }
    for bi in 0..ybands {
        for xj in BANDS[bi]..BANDS[bi + 1] {
            for ci in 0..nch {
                let mut xtmp = xs[xj * nch + ci];
                let mut ytmp = ys[xj * nch + ci];
                for xi in 1..nframes {
                    let xtmp2 = xs[(xi * NFREQS + xj) * nch + ci];
                    let ytmp2 = ys[(xi * yfreqs + xj) * nch + ci];
                    xs[(xi * NFREQS + xj) * nch + ci] += xtmp;
                    ys[(xi * yfreqs + xj) * nch + ci] += ytmp;
                    xtmp = xtmp2;
                    ytmp = ytmp2;
                }
            }
        }
    }
    let max_compare = BANDS[NBANDS];
    let mut err = 0f64;
    for xi in 0..nframes {
        let mut ef = 0f64;
        for bi in 0..ybands {
            let mut eb = 0f64;
            let mut xj = BANDS[bi];
            while xj < BANDS[bi + 1] && xj < max_compare {
                for ci in 0..nch {
                    let re: f32 = ys[(xi * yfreqs + xj) * nch + ci] / xs[(xi * NFREQS + xj) * nch + ci];
                    let mut im: f32 = (f64::from(re) - f64::from(re).ln() - 1.0) as f32;
                    if (79..=81).contains(&xj) {
                        im *= 0.1;
                    }
                    if xj == 80 {
                        im *= 0.1;
                    }
                    eb += f64::from(im);
                }
                xj += 1;
            }
            eb /= ((BANDS[bi + 1] - BANDS[bi]) * nch) as f64;
            ef += eb * eb;
        }
        ef /= NBANDS as f64;
        ef *= ef;
        err += ef * ef;
    }
    let err = (err / nframes as f64).powf(1.0 / 16.0);
    let q = (100.0 * (1.0 - 0.5 * (1.0 + err).ln() / 1.13f64.ln())) as f32;
    if q < 0.0 { Err(err) } else { Ok(q) }
}
