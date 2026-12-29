//! Prediction of a transform block from the samples around it.

use super::block::{Plane, D67, DC, SMOOTH, SMOOTH_H, V};
use super::tab::*;

pub struct Job {
    pub x: usize,
    pub y: usize,
    /// Logarithms of the size.
    pub lw: usize,
    pub lh: usize,
    pub left: bool,
    pub up: bool,
    pub up_right: bool,
    pub down_left: bool,
    pub mode: u8,
    pub angle: i32,
    pub filter: Option<usize>,
    /// Size of the plane.
    pub end_x: usize,
    pub end_y: usize,
    pub edge_filter: bool,
    /// A neighbour uses a smooth mode.
    pub smooth: bool,
    pub depth: u32,
}

/// Samples above and to the left; the corner is at `O - 1` in both.
pub struct Edges {
    up: [u16; 288],
    left: [u16; 288],
}

const O: usize = 16;

impl Edges {
    pub fn new() -> Self {
        Edges { up: [0; 288], left: [0; 288] }
    }
}

pub fn predict(p: &mut Plane, j: &Job, e: &mut Edges) {
    let (w, h) = (1usize << j.lw, 1usize << j.lh);
    let stride = p.stride;
    let at = j.y * stride + j.x;
    let angle = match j.mode {
        V..=D67 => MODE_TO_ANGLE[j.mode as usize] as i32 + j.angle * 3,
        _ => 0,
    };
    // how much of the edges is needed
    let nw = if angle > 0 && angle < 90 { w + h } else { w };
    let nh = if angle > 180 { w + h } else { h };
    let half = 1u16 << (j.depth - 1);
    {
        let d = &p.d;
        let up = &mut e.up[O..O + nw];
        if j.up {
            let n = nw.min(if j.up_right { 2 * w } else { w }).min(j.end_x - j.x);
            up[..n].copy_from_slice(&d[at - stride..][..n]);
            let last = up[n - 1];
            up[n..].fill(last);
        } else {
            up.fill(if j.left { d[at - 1] } else { half - 1 });
        }
        let left = &mut e.left[O..O + nh];
        if j.left {
            let n = nh.min(if j.down_left { 2 * h } else { h }).min(j.end_y - j.y);
            for (o, row) in left[..n].iter_mut().zip(d[at - 1..].chunks(stride)) {
                *o = row[0];
            }
            let last = left[n - 1];
            left[n..].fill(last);
        } else {
            left.fill(if j.up { d[at - stride] } else { half + 1 });
        }
        let corner = match (j.up, j.left) {
            (true, true) => d[at - stride - 1],
            (true, false) => d[at - stride],
            (false, true) => d[at - 1],
            _ => half,
        };
        e.up[O - 1] = corner;
        e.left[O - 1] = corner;
    }
    let rows = p.d[at..].chunks_mut(stride).take(h).map(|r| &mut r[..w]);
    if let Some(f) = j.filter {
        recursive(&mut p.d[at..], stride, w, h, f, e, (1 << j.depth) - 1);
    } else if angle > 0 {
        directional(&mut p.d[at..], j, angle, e, stride);
    } else if j.mode == DC {
        let up = || e.up[O..O + w].iter().map(|&v| v as u32).sum::<u32>();
        let left = || e.left[O..O + h].iter().map(|&v| v as u32).sum::<u32>();
        let v = match (j.up, j.left) {
            (true, true) => (up() + left() + ((w + h) as u32 >> 1)) / (w + h) as u32,
            (true, false) => (up() + (w as u32 >> 1)) >> j.lw,
            (false, true) => (left() + (h as u32 >> 1)) >> j.lh,
            _ => half as u32,
        };
        rows.for_each(|r| r.fill(v as u16));
    } else if (SMOOTH..=SMOOTH_H).contains(&j.mode) {
        let (up, left) = (&e.up[O..O + w], &e.left[O..O + h]);
        let (right, bottom) = (up[w - 1] as u32, left[h - 1] as u32);
        let (wx, wy) = (weights(j.lw), weights(j.lh));
        for ((r, &l), &wy) in rows.zip(left).zip(wy) {
            let (l, wy) = (l as u32, wy as u32);
            let it = r.iter_mut().zip(up).zip(wx);
            match j.mode - SMOOTH {
                0 => {
                    let v = (256 - wy) * bottom + 256;
                    for ((o, &u), &wx) in it {
                        let wx = wx as u32;
                        *o = ((wy * u as u32 + v + wx * l + (256 - wx) * right) >> 9) as u16;
                    }
                }
                1 => {
                    for ((o, &u), _) in it {
                        *o = ((wy * u as u32 + (256 - wy) * bottom + 128) >> 8) as u16;
                    }
                }
                _ => {
                    for ((o, _), &wx) in it {
                        let wx = wx as u32;
                        *o = ((wx * l + (256 - wx) * right + 128) >> 8) as u16;
                    }
                }
            }
        }
    } else {
        // the neighbour nearest to left + above - corner
        let corner = e.up[O - 1] as i32;
        let up = &e.up[O..O + w];
        for (r, &l) in rows.zip(&e.left[O..]) {
            let left = l as i32;
            let to_up = (left - corner).abs();
            for (o, &u) in r.iter_mut().zip(up) {
                let above = u as i32;
                let to_left = (above - corner).abs();
                let to_corner = (above + left - 2 * corner).abs();
                *o = if to_left <= to_up && to_left <= to_corner {
                    l
                } else if to_up <= to_corner {
                    u
                } else {
                    corner as u16
                };
            }
        }
    }
}

fn weights(l: usize) -> &'static [u8] {
    match l {
        2 => &SM_WEIGHTS_TX_4X4,
        3 => &SM_WEIGHTS_TX_8X8,
        4 => &SM_WEIGHTS_TX_16X16,
        5 => &SM_WEIGHTS_TX_32X32,
        _ => &SM_WEIGHTS_TX_64X64,
    }
}

/// Blocks of 4x2 one after another, each from the 7 samples around it.
fn recursive(d: &mut [u16], stride: usize, w: usize, h: usize, filter: usize, e: &Edges, max: i32) {
    let taps = &INTRA_FILTER_TAPS[filter];
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(4) {
            let mut p = [0i32; 7];
            for i in 0..5 {
                p[i] = if y == 0 {
                    e.up[O + x + i - 1]
                } else if x + i == 0 {
                    e.left[O + y - 1]
                } else {
                    d[(y - 1) * stride + x + i - 1]
                } as i32;
            }
            for i in 0..2 {
                p[5 + i] = if x == 0 { e.left[O + y + i] } else { d[(y + i) * stride + x - 1] } as i32;
            }
            for i in 0..8 {
                let s: i32 = (0..7).map(|k| taps[i][k] as i32 * p[k]).sum();
                let v = if s < 0 { -((-s + 8) >> 4) } else { (s + 8) >> 4 };
                d[(y + i / 4) * stride + x + i % 4] = v.clamp(0, max) as u16;
            }
        }
    }
}

fn directional(d: &mut [u16], j: &Job, angle: i32, e: &mut Edges, stride: usize) {
    let (w, h) = (1usize << j.lw, 1usize << j.lh);
    let rows = d.chunks_mut(stride).take(h).map(|r| &mut r[..w]);
    if angle == 90 {
        rows.for_each(|r| r.copy_from_slice(&e.up[O..O + w]));
        return;
    }
    if angle == 180 {
        rows.zip(&e.left[O..]).for_each(|(r, &l)| r.fill(l));
        return;
    }
    let (mut twice_up, mut twice_left) = (0, 0);
    if j.edge_filter {
        if angle > 90 && angle < 180 && w + h >= 24 {
            let s = e.left[O] as u32 * 5 + e.up[O - 1] as u32 * 6 + e.up[O] as u32 * 5;
            let v = ((s + 8) >> 4) as u16;
            e.left[O - 1] = v;
            e.up[O - 1] = v;
        }
        let (du, dl) = ((angle - 90).abs(), (angle - 180).abs());
        if j.up {
            let n = w.min(j.end_x - j.x) + if angle < 90 { h } else { 0 } + 1;
            smooth_edge(&mut e.up, n, strength(w + h, j.smooth, du));
        }
        if j.left {
            let n = h.min(j.end_y - j.y) + if angle > 180 { w } else { 0 } + 1;
            smooth_edge(&mut e.left, n, strength(w + h, j.smooth, dl));
        }
        let twice = |d: i32| d > 0 && d < 40 && w + h <= if j.smooth { 8 } else { 16 };
        let max = (1 << j.depth) - 1;
        // of the edges that the direction does not use nothing is needed
        if twice(du) && angle < 180 {
            twice_up = 1;
            double(&mut e.up, w + if angle < 90 { h } else { 0 }, max);
        }
        if twice(dl) && angle > 90 {
            twice_left = 1;
            double(&mut e.left, h + if angle > 180 { w } else { 0 }, max);
        }
    }
    let mix = |a: &[u16], i: usize, s: u32| (a[i] as u32 * (32 - s) + a[i + 1] as u32 * s + 16) >> 5;
    let slope = |a: i32| DR_INTRA_DERIVATIVE[a as usize] as usize;
    if angle < 90 {
        let dx = slope(angle);
        let max = (w + h - 1) << twice_up;
        let up = &mut e.up[O..];
        let last = up[max];
        up[max + 1] = last;
        for (i, r) in rows.enumerate() {
            let at = (i + 1) * dx;
            let (base, s) = (at >> (6 - twice_up), ((at << twice_up) >> 1 & 31) as u32);
            if twice_up == 0 {
                // samples up to `max`, the rest repeats the last one
                let n = (max.saturating_sub(base)).min(w);
                let (r, rest) = r.split_at_mut(n);
                if n > 0 {
                    let a = &up[base..base + n + 1];
                    for (o, p) in r.iter_mut().zip(a.windows(2)) {
                        *o = ((p[0] as u32 * (32 - s) + p[1] as u32 * s + 16) >> 5) as u16;
                    }
                }
                rest.fill(last);
            } else {
                for (x, o) in r.iter_mut().enumerate() {
                    let b = base + 2 * x;
                    *o = if b < max { mix(up, b, s) as u16 } else { last };
                }
            }
        }
    } else if angle > 180 {
        let dy = slope(270 - angle);
        let left = &e.left[O..];
        // column after column, the edge is long enough
        for x in 0..w {
            let at = (x + 1) * dy;
            let (base, s) = (at >> (6 - twice_left), ((at << twice_left) >> 1 & 31) as u32);
            for y in 0..h {
                let b = (base + (y << twice_left)).min(286 - O);
                d[y * stride + x] = mix(left, b, s) as u16;
            }
        }
    } else {
        let (dx, dy) = (slope(180 - angle) as isize, slope(angle - 90) as isize);
        for (y, r) in rows.enumerate() {
            for (x, o) in r.iter_mut().enumerate() {
                let at = (x as isize * 64) - (y as isize + 1) * dx;
                let base = at >> (6 - twice_up);
                *o = if base >= -(1 << twice_up) {
                    let s = (at << twice_up) >> 1 & 31;
                    mix(&e.up, (O as isize + base) as usize, s as u32)
                } else {
                    let at = (y as isize * 64) - (x as isize + 1) * dy;
                    let base = at >> (6 - twice_left);
                    let s = (at << twice_left) >> 1 & 31;
                    mix(&e.left, (O as isize + base) as usize, s as u32)
                } as u16;
            }
        }
    }
}

/// Strength of smoothing of an edge, `d` is the difference from the straight direction.
fn strength(size: usize, smooth: bool, d: i32) -> usize {
    let steps: [i32; 3] = match (smooth, size) {
        (false, ..=8) => [56, 99, 99],
        (false, ..=16) => [40, 99, 99],
        (false, ..=24) => [8, 16, 32],
        (false, ..=32) => [0, 4, 32],
        (true, ..=8) => [40, 64, 99],
        (true, ..=16) => [20, 48, 99],
        (true, ..=24) => [4, 4, 4],
        _ => [0, 0, 0],
    };
    steps.iter().filter(|&&s| d >= s).count()
}

fn smooth_edge(e: &mut [u16; 288], n: usize, strength: usize) {
    const TAPS: [[u32; 5]; 3] = [[0, 4, 8, 4, 0], [0, 5, 6, 5, 0], [2, 4, 4, 4, 2]];
    if strength == 0 {
        return;
    }
    let taps = &TAPS[strength - 1];
    // two copies of the ends around
    let mut t = [0u16; 136];
    t[2..2 + n].copy_from_slice(&e[O - 1..O - 1 + n]);
    (t[0], t[1]) = (t[2], t[2]);
    (t[n + 2], t[n + 3]) = (t[n + 1], t[n + 1]);
    for (o, s) in e[O..O + n - 1].iter_mut().zip(t[1..].windows(5)) {
        let v: u32 = (0..5).map(|k| taps[k] * s[k] as u32).sum();
        *o = ((v + 8) >> 4) as u16;
    }
}

/// Doubles the number of samples of an edge of `n` samples.
fn double(e: &mut [u16; 288], n: usize, max: i32) {
    let mut t = [0i32; 40];
    for i in 0..n + 1 {
        t[i + 1] = e[O - 1 + i] as i32;
    }
    t[0] = t[1];
    t[n + 2] = t[n + 1];
    e[O - 2] = t[0] as u16;
    for i in 0..n {
        let s = 9 * (t[i + 1] + t[i + 2]) - t[i] - t[i + 3];
        e[O + 2 * i - 1] = ((s + 8) >> 4).clamp(0, max) as u16;
        e[O + 2 * i] = t[i + 2] as u16;
    }
}

/// Adds the shape of the decoded luma to a chroma block. `end` is where the decoded luma of the block ends.
#[allow(clippy::too_many_arguments)]
pub fn from_luma(
    p: &mut Plane,
    luma: &Plane,
    (x, y): (usize, usize),
    (lw, lh): (usize, usize),
    (sx, sy): (usize, usize),
    end: [usize; 2],
    alpha: i32,
    depth: u32,
) {
    let (w, h) = (1 << lw, 1 << lh);
    // most blocks are small, and clearing a large array for them takes a while
    let (mut small, mut large);
    let t: &mut [i32] = if w * h <= 128 {
        small = [0; 128];
        &mut small
    } else {
        large = [0; 1024];
        &mut large
    };
    let seen = ((end[0] >> sx) - x).min(w);
    for (i, row) in t.chunks_mut(w).take(h).enumerate() {
        let ly = ((y + i) << sy).min(end[1] - (1 << sy));
        let a = &luma.d[ly * luma.stride + (x << sx)..][..seen << sx];
        let (out, rest) = row.split_at_mut(seen);
        match (sx, sy) {
            (0, _) => out.iter_mut().zip(a).for_each(|(o, &v)| *o = (v as i32) << 3),
            (_, 0) => out.iter_mut().zip(a.chunks_exact(2)).for_each(|(o, v)| *o = (v[0] as i32 + v[1] as i32) << 2),
            _ => {
                let b = &luma.d[(ly + 1) * luma.stride + (x << sx)..][..seen << sx];
                for ((o, a), b) in out.iter_mut().zip(a.chunks_exact(2)).zip(b.chunks_exact(2)) {
                    *o = (a[0] as i32 + a[1] as i32 + b[0] as i32 + b[1] as i32) << 1;
                }
            }
        }
        rest.fill(out[seen - 1]);
    }
    let t = &t[..w * h];
    let mean = (t.iter().sum::<i32>() + (w * h) as i32 / 2) >> (lw + lh);
    let max = (1 << depth) - 1;
    for (r, t) in p.d[y * p.stride + x..].chunks_mut(p.stride).zip(t.chunks(w)) {
        for (o, &l) in r.iter_mut().zip(t) {
            let v = alpha * (l - mean);
            let v = if v < 0 { -((-v + 32) >> 6) } else { (v + 32) >> 6 };
            *o = (*o as i32 + v).clamp(0, max) as u16;
        }
    }
}
