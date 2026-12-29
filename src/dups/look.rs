// How a picture looks, in a few numbers (ported from Pixel Sorter, the same maths so its learned weights fit):
// a coarse map for finding overlays (watermarks, logos, captions), extended look measures and the share of
// flat blocks. JPEGs give them from their DCT coefficients, other formats from their pixels, on the same scale.
use crate::decode::jpeg::Coefs;

/// Grey level of an RGBA pixel, laid over white when it is transparent (as the analysis sees it).
#[inline]
pub fn grey_on_white(p: &[u8]) -> i32 {
    let (mut r, mut g, mut b, a) = (p[0] as i32, p[1] as i32, p[2] as i32, p[3] as i32);
    if a < 255 {
        r = (r * a + 255 * (255 - a)) / 255;
        g = (g * a + 255 * (255 - a)) / 255;
        b = (b * a + 255 * (255 - a)) / 255;
    }
    (299 * r + 587 * g + 114 * b) / 1000
}

#[inline]
fn rgb_on_white(p: &[u8]) -> (i32, i32, i32) {
    let (mut r, mut g, mut b, a) = (p[0] as i32, p[1] as i32, p[2] as i32, p[3] as i32);
    if a < 255 {
        r = (r * a + 255 * (255 - a)) / 255;
        g = (g * a + 255 * (255 - a)) / 255;
        b = (b * a + 255 * (255 - a)) / 255;
    }
    (r, g, b)
}

// ---------------------------------------------------------------- the coarse map

/// 64 × 64 cells, each with the mean level and the detail of its 8 × 8 blocks.
pub const G: usize = 64;
/// means, then details (8 bit; detail = 2 × standard deviation), then the number of blocks across (max 255)
pub const MAP_SIZE: usize = G * G * 2 + 1;

/// Turns cell `(x, y)` of a G × G grid as orientation `o` turns a picture (where it lands).
fn orient_cell(x: usize, y: usize, o: u32) -> (usize, usize) {
    let (w, h) = (G, G);
    match o {
        2 => (w - 1 - x, y),
        3 => (w - 1 - x, h - 1 - y),
        4 => (x, h - 1 - y),
        5 => (y, x),
        6 => (h - 1 - y, x),
        7 => (h - 1 - y, w - 1 - x),
        8 => (y, w - 1 - x),
        _ => (x, y),
    }
}

fn build(bm: &[f32], bv: &[f32], bw: usize, bh: usize, orient: u32) -> Option<Vec<u8>> {
    if bw < 4 || bh < 4 {
        return None;
    }
    let mut mean = vec![0u8; G * G];
    let mut det = vec![0u8; G * G];
    // every cell covers 1/64 of the picture; a block counts with the size of its overlap with the cell
    for j in 0..G {
        let (ya, yb) = (j as f64 * bh as f64 / G as f64, (j + 1) as f64 * bh as f64 / G as f64);
        let (y0, y1) = (ya as usize, (bh - 1).min(yb.ceil() as usize - 1));
        for i in 0..G {
            let (xa, xb) = (i as f64 * bw as f64 / G as f64, (i + 1) as f64 * bw as f64 / G as f64);
            let (x0, x1) = (xa as usize, (bw - 1).min(xb.ceil() as usize - 1));
            let (mut sm, mut sv, mut sw) = (0f64, 0f64, 0f64);
            for y in y0..=y1 {
                let wy = yb.min(y as f64 + 1.0) - ya.max(y as f64);
                if wy <= 0.0 {
                    continue;
                }
                for x in x0..=x1 {
                    let wx = xb.min(x as f64 + 1.0) - xa.max(x as f64);
                    if wx <= 0.0 {
                        continue;
                    }
                    let wt = wx * wy;
                    sm += bm[y * bw + x] as f64 * wt;
                    sv += bv[y * bw + x] as f64 * wt;
                    sw += wt;
                }
            }
            if sw <= 0.0 {
                sw = 1.0;
            }
            let (dx, dy) = if orient > 1 && orient <= 8 { orient_cell(i, j, orient) } else { (i, j) };
            mean[dy * G + dx] = ((sm / sw + 0.5) as i32).clamp(0, 255) as u8;
            det[dy * G + dx] = (((sv / sw).sqrt() * 2.0 + 0.5) as i32).clamp(0, 255) as u8;
        }
    }
    let mut m = Vec::with_capacity(MAP_SIZE);
    m.extend_from_slice(&mean);
    m.extend_from_slice(&det);
    m.push(bw.min(bh).min(255) as u8);
    Some(m)
}

pub fn map_from_coefs(c: &Coefs) -> Option<Vec<u8>> {
    if c.comps.is_empty() || c.mode == 1 {
        return None;
    }
    let y = &c.comps[0];
    if y.h != c.hmax || y.v != c.vmax {
        return None;
    }
    let (bw, bh) = (y.bw.min(c.w / 8), y.bh.min(c.h / 8));
    if bw < 4 || bh < 4 {
        return None;
    }
    let mut bm = vec![0f32; bw * bh];
    let mut bv = vec![0f32; bw * bh];
    for by in 0..bh {
        for bx in 0..bw {
            let o = (by * y.bw + bx) * 64;
            let mut e = 0f64;
            for k in 1..64 {
                let f = y.coef[o + k] as f64 * y.q[k] as f64;
                e += f * f;
            }
            bm[by * bw + bx] = (y.coef[o] as f64 * y.q[0] as f64 / 8.0 + 128.0) as f32;
            bv[by * bw + bx] = (e / 64.0) as f32;
        }
    }
    build(&bm, &bv, bw, bh, if (1..=8).contains(&c.orient) { c.orient } else { 1 })
}

/// `rgba`: the upright picture.
pub fn map_from_pixels(rgba: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
    let (bw, bh) = (w / 8, h / 8);
    if bw < 4 || bh < 4 {
        return None;
    }
    let mut bm = vec![0f32; bw * bh];
    let mut bv = vec![0f32; bw * bh];
    for by in 0..bh {
        for bx in 0..bw {
            let (mut s, mut sq) = (0i64, 0i64);
            for yy in 0..8 {
                let o = ((by * 8 + yy) * w + bx * 8) * 4;
                for xx in 0..8 {
                    let g = grey_on_white(&rgba[o + xx * 4..o + xx * 4 + 4]) as i64;
                    s += g;
                    sq += g * g;
                }
            }
            let mean = s as f64 / 64.0;
            bm[by * bw + bx] = mean as f32;
            bv[by * bw + bx] = (sq as f64 / 64.0 - mean * mean).max(0.0) as f32;
        }
    }
    build(&bm, &bv, bw, bh, 1)
}

fn median(a: &[f64]) -> f64 {
    let mut s = a.to_vec();
    s.sort_by(|x, y| x.total_cmp(y));
    s[s.len() / 2]
}

const EDGE_K: f64 = 0.8;
const ODD_LUMA: f64 = 10.0;
const MAX_SHARE: f64 = 0.12;
const MIN_CELLS: usize = 6;

/// Compares the maps of two copies of the same picture: 0 when nothing special is found, else the strength
/// (0..1] of an overlay; positive = copy A has the extra content, negative = copy B has it.
pub fn overlay(a: &[u8], b: &[u8]) -> f64 {
    if a.len() != MAP_SIZE || b.len() != MAP_SIZE {
        return 0.0;
    }
    let bw = (a[G * G * 2] as usize).min(b[G * G * 2] as usize);
    let f = if bw >= 128 { 1 } else if bw >= 64 { 2 } else if bw >= 32 { 4 } else { 8 };
    let g = G / f;
    let n = g * g;
    let (mut dm, mut la, mut lb) = (vec![0f64; n], vec![0f64; n], vec![0f64; n]);
    for y in 0..g {
        for x in 0..g {
            let (mut sa, mut sb) = (0f64, 0f64);
            for yy in 0..f {
                for xx in 0..f {
                    let o = (y * f + yy) * G + x * f + xx;
                    sa += a[o] as f64;
                    sb += b[o] as f64;
                }
            }
            let ff = (f * f) as f64;
            dm[y * g + x] = (sa - sb) / ff;
            la[y * g + x] = sa / ff;
            lb[y * g + x] = sb / ff;
        }
    }
    let md = median(&dm);
    let mut odd = vec![false; n];
    let mut cnt = 0usize;
    for i in 0..n {
        // a strong edge in both copies moves a little with resizing: the tolerance follows the weaker gradient
        let (x, y) = ((i % g) as i64, (i / g) as i64);
        let (mut ga, mut gb) = (0f64, 0f64);
        for (dx, dy) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)] {
            let (qx, qy) = (x + dx, y + dy);
            if qx < 0 || qy < 0 || qx >= g as i64 || qy >= g as i64 {
                continue;
            }
            let q = qy as usize * g + qx as usize;
            ga = ga.max((la[i] - la[q]).abs());
            gb = gb.max((lb[i] - lb[q]).abs());
        }
        if (dm[i] - md).abs() > ODD_LUMA + EDGE_K * ga.min(gb) {
            odd[i] = true;
            cnt += 1;
        }
    }
    let min_cells = 2usize.max((MIN_CELLS as f64 / (f * f) as f64).ceil() as usize);
    if cnt < min_cells || cnt as f64 > n as f64 * MAX_SHARE {
        return 0.0;
    }
    // compactness: the largest group of odd cells (neighbours within 2 cells) must hold most of them
    let mut comp = vec![0usize; n];
    let (mut best, mut id) = (0usize, 0usize);
    let mut st: Vec<usize> = Vec::new();
    for i in 0..n {
        if !odd[i] || comp[i] != 0 {
            continue;
        }
        id += 1;
        let mut size = 0;
        comp[i] = id;
        st.push(i);
        while let Some(p) = st.pop() {
            size += 1;
            let (px, py) = ((p % g) as i64, (p / g) as i64);
            for dy in -2..=2i64 {
                for dx in -2..=2i64 {
                    let (qx, qy) = (px + dx, py + dy);
                    if qx < 0 || qy < 0 || qx >= g as i64 || qy >= g as i64 {
                        continue;
                    }
                    let q = qy as usize * g + qx as usize;
                    if odd[q] && comp[q] == 0 {
                        comp[q] = id;
                        st.push(q);
                    }
                }
            }
        }
        best = best.max(size);
    }
    let compact = best as f64 / cnt as f64;
    if compact < 0.6 {
        return 0.0;
    }
    // which copy has the extra content: the detail maps decide
    let lr: Vec<f64> = (0..G * G).map(|i| ((a[G * G + i] as f64 / 2.0 + 2.0) / (b[G * G + i] as f64 / 2.0 + 2.0)).ln()).collect();
    let ml = median(&lr);
    let mut extra = 0f64;
    for y in 0..g {
        for x in 0..g {
            if !odd[y * g + x] {
                continue;
            }
            for yy in 0..f {
                for xx in 0..f {
                    extra += lr[(y * f + yy) * G + x * f + xx] - ml;
                }
            }
        }
    }
    let strength = (cnt as f64 * (f * f) as f64 / (MIN_CELLS * 3) as f64).min(1.0) * compact;
    if extra >= 0.0 { strength } else { -strength }
}

/// Four numbers about how the picture is built (for the learned order): detail in the centre against the
/// border, how concentrated the detail is, left-right and top-bottom brightness difference.
pub fn map_features(m: &[u8]) -> Option<[f64; 4]> {
    if m.len() != MAP_SIZE {
        return None;
    }
    let n = G * G;
    let (mut c, mut r, mut nc, mut nr) = (0f64, 0f64, 0usize, 0usize);
    let mut det = vec![0f64; n];
    for y in 0..G {
        for x in 0..G {
            let d = m[n + y * G + x] as f64 / 2.0;
            det[y * G + x] = d;
            if (16..48).contains(&x) && (16..48).contains(&y) {
                c += d;
                nc += 1;
            } else {
                r += d;
                nr += 1;
            }
        }
    }
    let mut f = [0f64; 4];
    f[0] = ((c / nc as f64 + 1.0) / (r / nr as f64 + 1.0)).log2();
    det.sort_by(|a, b| a.total_cmp(b));
    f[1] = ((det[(0.9 * (n - 1) as f64) as usize] + 1.0) / (det[n / 2] + 1.0)).log2();
    let (mut l, mut rr, mut t, mut b) = (0f64, 0f64, 0f64, 0f64);
    for y in 0..G {
        for x in 0..G {
            let v = m[y * G + x] as f64;
            if x < G / 2 {
                l += v;
            } else {
                rr += v;
            }
            if y < G / 2 {
                t += v;
            } else {
                b += v;
            }
        }
    }
    f[2] = (l - rr).abs() / (n / 2) as f64 / 255.0;
    f[3] = (t - b).abs() / (n / 2) as f64 / 255.0;
    Some(f)
}

// ---------------------------------------------------------------- extended look measures

pub const LOOK_N: usize = 11;

#[derive(Default)]
struct Acc {
    mean: Vec<f32>,
    sig: Vec<f32>,
    e_ac: f64,
    e_hf: f64,
    e_mid: f64,
    cb2: f64,
    cr2: f64,
    nc: i64,
}

impl Acc {
    fn block(&mut self, mean: f64, e: f64, e_hf: f64, e_mid: f64) {
        self.mean.push(mean as f32);
        self.sig.push((e / 64.0).sqrt() as f32);
        self.e_ac += e;
        self.e_hf += e_hf;
        self.e_mid += e_mid;
    }
}

fn pct(sorted: &[f32], p: f64) -> f64 {
    sorted[(sorted.len() - 1).min((p * (sorted.len() - 1) as f64 + 0.5) as usize)] as f64
}

fn finish(mut a: Acc) -> Option<[f64; LOOK_N]> {
    let n = a.mean.len();
    if n < 16 {
        return None;
    }
    let mm = a.mean.iter().map(|&v| v as f64).sum::<f64>() / n as f64;
    let vv: f64 = a.mean.iter().map(|&v| (v as f64 - mm) * (v as f64 - mm)).sum();
    let contrast = (vv / n as f64).sqrt() / 64.0;
    let hi = a.mean.iter().filter(|&&v| v >= 245.0).count();
    let lo = a.mean.iter().filter(|&&v| v <= 10.0).count();
    let edge = a.sig.iter().filter(|&&v| v > 20.0).count();
    a.mean.sort_by(|x, y| x.total_cmp(y));
    a.sig.sort_by(|x, y| x.total_cmp(y));
    let (m, sg) = (&a.mean, &a.sig);
    let mut r = [0f64; LOOK_N];
    r[0] = contrast;
    r[1] = (pct(m, 0.95) - pct(m, 0.05)) / 255.0;
    r[2] = hi as f64 / n as f64;
    r[3] = lo as f64 / n as f64;
    r[4] = if a.nc > 0 { (a.cb2 / a.nc as f64 + a.cr2 / a.nc as f64).sqrt() / 128.0 } else { 0.0 };
    r[5] = (1.0 + pct(sg, 0.20)).log2();
    r[6] = (1.0 + pct(sg, 0.50)).log2();
    r[7] = (1.0 + pct(sg, 0.80)).log2();
    r[8] = if a.e_ac > 0.0 { a.e_hf / a.e_ac } else { 0.0 };
    r[9] = if a.e_ac > 0.0 { a.e_mid / a.e_ac } else { 0.0 };
    r[10] = edge as f64 / n as f64;
    Some(r)
}

#[inline]
fn bands(k: usize, f2: f64, e_hf: &mut f64, e_mid: &mut f64) {
    let s = (k & 7) + (k >> 3);
    if s >= 6 {
        *e_hf += f2;
    } else if s >= 3 {
        *e_mid += f2;
    }
}

pub fn look_from_coefs(c: &Coefs) -> Option<[f64; LOOK_N]> {
    if c.comps.is_empty() || c.mode == 1 {
        return None;
    }
    let mut a = Acc::default();
    let y = &c.comps[0];
    for by in (0..y.bh).step_by(2) {
        for bx in (0..y.bw).step_by(2) {
            let o = (by * y.bw + bx) * 64;
            let (mut e, mut eh, mut em) = (0f64, 0f64, 0f64);
            for k in 1..64 {
                let f = y.coef[o + k] as f64 * y.q[k] as f64;
                let f2 = f * f;
                e += f2;
                bands(k, f2, &mut eh, &mut em);
            }
            a.block(y.coef[o] as f64 * y.q[0] as f64 / 8.0 + 128.0, e, eh, em);
        }
    }
    if c.comps.len() >= 3 {
        let (cb, cr) = (&c.comps[1], &c.comps[2]);
        for by in (0..cb.bh).step_by(2) {
            for bx in (0..cb.bw).step_by(2) {
                let d = cb.coef[(by * cb.bw + bx) * 64] as f64 * cb.q[0] as f64 / 8.0;
                a.cb2 += d * d;
                a.nc += 1;
            }
        }
        let mut n2 = 0i64;
        for by in (0..cr.bh).step_by(2) {
            for bx in (0..cr.bw).step_by(2) {
                let d = cr.coef[(by * cr.bw + bx) * 64] as f64 * cr.q[0] as f64 / 8.0;
                a.cr2 += d * d;
                n2 += 1;
            }
        }
        if n2 > 0 && a.nc > 0 {
            a.cr2 *= a.nc as f64 / n2 as f64;
        }
    }
    finish(a)
}

fn cos_table() -> &'static [[f64; 8]; 8] {
    static T: std::sync::OnceLock<[[f64; 8]; 8]> = std::sync::OnceLock::new();
    T.get_or_init(|| std::array::from_fn(|u| std::array::from_fn(|x| (if u == 0 { 0.125f64.sqrt() } else { 0.5 }) * ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0).cos())))
}

pub fn look_from_pixels(rgba: &[u8], w: usize, h: usize) -> Option<[f64; LOOK_N]> {
    if w < 16 || h < 16 {
        return None;
    }
    let t = cos_table();
    let mut a = Acc::default();
    let mut blk = [[0f64; 8]; 8];
    let mut tmp = [[0f64; 8]; 8];
    let mut by = 0;
    while by + 8 <= h {
        let mut bx = 0;
        while bx + 8 <= w {
            let (mut sr, mut sg, mut sb) = (0f64, 0f64, 0f64);
            for yy in 0..8 {
                for xx in 0..8 {
                    let o = ((by + yy) * w + bx + xx) * 4;
                    let (r, g, b) = rgb_on_white(&rgba[o..o + 4]);
                    blk[yy][xx] = (299 * r + 587 * g + 114 * b) as f64 / 1000.0 - 128.0;
                    sr += r as f64;
                    sg += g as f64;
                    sb += b as f64;
                }
            }
            for yy in 0..8 {
                for u in 0..8 {
                    let mut s = 0f64;
                    for xx in 0..8 {
                        s += blk[yy][xx] * t[u][xx];
                    }
                    tmp[yy][u] = s;
                }
            }
            let (mut e, mut eh, mut em, mut dc) = (0f64, 0f64, 0f64, 0f64);
            for u in 0..8 {
                for v in 0..8 {
                    let mut s = 0f64;
                    for yy in 0..8 {
                        s += tmp[yy][u] * t[v][yy];
                    }
                    if u == 0 && v == 0 {
                        dc = s;
                        continue;
                    }
                    let f2 = s * s;
                    e += f2;
                    bands(v * 8 + u, f2, &mut eh, &mut em);
                }
            }
            a.block(dc / 8.0 + 128.0, e, eh, em);
            let (r, g, b) = (sr / 64.0, sg / 64.0, sb / 64.0);
            let cbv = -0.168736 * r - 0.331264 * g + 0.5 * b;
            let crv = 0.5 * r - 0.418688 * g - 0.081312 * b;
            a.cb2 += cbv * cbv;
            a.cr2 += crv * crv;
            a.nc += 1;
            bx += 16;
        }
        by += 16;
    }
    finish(a)
}

/// Share of flat 8 × 8 luma blocks of a JPEG (standard deviation below `sigma`), every second block both ways.
pub fn coef_flat(c: &Coefs, sigma: f64) -> Option<f64> {
    if c.comps.is_empty() || c.mode == 1 {
        return None;
    }
    let sig2 = sigma * sigma;
    let y = &c.comps[0];
    let (mut nb, mut nf) = (0i64, 0i64);
    for by in (0..y.bh).step_by(2) {
        for bx in (0..y.bw).step_by(2) {
            let o = (by * y.bw + bx) * 64;
            let mut e = 0f64;
            for k in 1..64 {
                let f = y.coef[o + k] as f64 * y.q[k] as f64;
                e += f * f;
            }
            nb += 1;
            if e / 64.0 < sig2 {
                nf += 1;
            }
        }
    }
    if nb == 0 { None } else { Some(nf as f64 / nb as f64) }
}
