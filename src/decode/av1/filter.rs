//! Filters over the whole picture after its blocks are decoded: loop filter, CDEF, super-resolution and loop
//! restoration.

use super::block::{Info, Plane, Unit};
use super::fast;
use super::header::{Hdr, Restore};
use super::tab::*;

/// Runs `f(first row, samples)` over bands of rows on worker threads; `bounds` are the first rows of the bands
/// after the first one.
fn bands(d: &mut [u16], stride: usize, bounds: &[usize], f: impl Fn(usize, &mut [u16]) + Sync) {
    if bounds.is_empty() {
        return f(0, d);
    }
    let f = &f;
    std::thread::scope(|s| {
        let (mut rest, mut at) = (d, 0);
        for &b in bounds {
            let (band, r) = std::mem::take(&mut rest).split_at_mut((b - at) * stride);
            s.spawn(move || f(at, band));
            (rest, at) = (r, b);
        }
        s.spawn(move || f(at, rest));
    });
}

/// Bounds for `threads` bands of `rows` rows, each at a multiple of `step`, moved up by `offset`.
fn split(rows: usize, threads: usize, step: usize, offset: usize) -> Vec<usize> {
    let size = (rows + offset).div_ceil(threads).next_multiple_of(step);
    (1..).map(|i| i * size - offset).take_while(|&b| b < rows).collect()
}

// ---- loop filter: smooths edges of transform blocks

pub fn deblock(px: &mut [Plane; 3], info: &Info, h: &Hdr, ss: (usize, usize), depth: u32, threads: usize) {
    if h.lf[0] == 0 && h.lf[1] == 0 {
        return;
    }
    for (p, plane) in px.iter_mut().enumerate() {
        if plane.d.is_empty() || (p > 0 && h.lf[1 + p] == 0) {
            continue;
        }
        let (sx, sy) = if p == 0 { (0, 0) } else { ss };
        let stride = plane.stride;
        let rows = (h.h.div_ceil(4) + sy) >> sy;
        let cols = (h.w.div_ceil(4) + sx) >> sx;
        let e = EdgeJob { info, h, p, sx, sy, cols, stride, shift: depth - 8 };
        // the last band goes on to the end of the plane: blocks reach over the edge of the picture
        let d = &mut plane.d[..];
        let bounds = split(rows * 4, threads, 64, 0);
        bands(d, stride, &bounds, |y, d| {
            for (r, d) in d.chunks_mut(4 * stride).take(rows - y / 4).enumerate() {
                columns(d, &e, y / 4 + r);
            }
        });
        // edges never reach into each other, so only those between the bands have to wait
        bands(d, stride, &bounds, |y, d| {
            for r in (y > 0) as usize..(d.len() / stride / 4).min(rows - y / 4) {
                lines(d, &e, y / 4 + r, r * 4);
            }
            if y == 0 {
                lines(d, &e, 0, 0);
            }
        });
        for &b in &bounds {
            lines(d, &e, b / 4, b);
        }
    }
}

struct EdgeJob<'a> {
    info: &'a Info,
    h: &'a Hdr,
    p: usize,
    sx: usize,
    sy: usize,
    /// Columns of 4 samples in the picture.
    cols: usize,
    stride: usize,
    shift: u32,
}

impl EdgeJob<'_> {
    fn tx(&self, r: usize, c: usize) -> usize {
        self.info.tx[(self.p > 0) as usize][r * self.info.stride + c] as usize
    }

    fn level(&self, r: usize, c: usize, i: usize) -> i32 {
        self.info.level[(r << self.sy | self.sy) * self.info.stride + (c << self.sx | self.sx)][i] as i32
    }

    /// Filters 4 samples along an edge at `at`; `across` is the step over the edge.
    #[inline(always)]
    fn edge(&self, d: &mut [u16], at: usize, across: usize, along: usize, size: usize, level: i32) {
        let sharp = self.h.lf_sharp;
        let mut limit = level >> ((sharp > 0) as i32 + (sharp > 4) as i32);
        if sharp > 0 {
            limit = limit.min(9 - sharp);
        }
        let limit = limit.max(1);
        let outer = (2 * (level + 2) + limit) << self.shift;
        let (limit, hev, flat) = (limit << self.shift, level >> 4 << self.shift, 1 << self.shift);
        let max = (256 << self.shift) - 1;
        let half = 128 << self.shift;
        for i in 0..4 {
            let q = at + i * along;
            // samples by their distance: 0 and up behind the edge, -1 and down in front of it
            macro_rules! s {
                ($k:expr) => {
                    d[(q as isize + $k * across as isize) as usize] as i32
                };
            }
            let (p1, p0, q0, q1) = (s!(-2), s!(-1), s!(0), s!(1));
            let near = |a: i32, b: i32, l: i32| (a - b).abs() <= l;
            if !(near(p1, p0, limit) && near(q1, q0, limit) && (p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 <= outer) {
                continue;
            }
            let mut wide = size >= 8;
            if wide {
                let (p2, q2) = (s!(-3), s!(2));
                if !(near(p2, p1, limit) && near(q2, q1, limit)) {
                    continue;
                }
                wide = near(p1, p0, flat) && near(q1, q0, flat) && near(p2, p0, flat) && near(q2, q0, flat);
                if self.p > 0 {
                    if wide {
                        let v = [
                            p2 * 3 + p1 * 2 + p0 * 2 + q0,
                            p2 + p1 * 2 + p0 * 2 + q0 * 2 + q1,
                            p1 + p0 * 2 + q0 * 2 + q1 * 2 + q2,
                            p0 + q0 * 2 + q1 * 2 + q2 * 3,
                        ];
                        for (k, v) in v.into_iter().enumerate() {
                            d[q + k * across - 2 * across] = ((v + 4) >> 3) as u16;
                        }
                        continue;
                    }
                } else {
                    let (p3, q3) = (s!(-4), s!(3));
                    if !(near(p3, p2, limit) && near(q3, q2, limit)) {
                        continue;
                    }
                    wide &= near(p3, p0, flat) && near(q3, q0, flat);
                    if wide {
                        let far = size >= 16 && (4..7).all(|k| near(s!(-1 - k), p0, flat) && near(s!(k), q0, flat));
                        if far {
                            let a: [i32; 14] = std::array::from_fn(|k| s!(k as isize - 7));
                            for k in 0..12i32 {
                                // 13 samples around, the middle three twice
                                let at = |j: i32| a[(k + 1 + j).clamp(0, 13) as usize];
                                let t = (-6..=6).map(at).sum::<i32>() + at(-1) + at(0) + at(1);
                                d[q + k as usize * across - 6 * across] = ((t + 8) >> 4) as u16;
                            }
                        } else {
                            let v = [
                                p3 * 3 + p2 * 2 + p1 + p0 + q0,
                                p3 * 2 + p2 + p1 * 2 + p0 + q0 + q1,
                                p3 + p2 + p1 + p0 * 2 + q0 + q1 + q2,
                                p2 + p1 + p0 + q0 * 2 + q1 + q2 + q3,
                                p1 + p0 + q0 + q1 * 2 + q2 + q3 * 2,
                                p0 + q0 + q1 + q2 * 2 + q3 * 3,
                            ];
                            for (k, v) in v.into_iter().enumerate() {
                                d[q + k * across - 3 * across] = ((v + 4) >> 3) as u16;
                            }
                        }
                        continue;
                    }
                }
            }
            let clamp = |v: i32| v.clamp(-half, half - 1);
            let sharp = !(near(p1, p0, hev) && near(q1, q0, hev));
            let f = if sharp { clamp(p1 - q1) } else { 0 };
            let f = clamp(f + 3 * (q0 - p0));
            let (f1, f2) = (clamp(f + 4) >> 3, clamp(f + 3) >> 3);
            d[q] = (q0 - f1).clamp(0, max) as u16;
            d[q - across] = (p0 + f2).clamp(0, max) as u16;
            if !sharp {
                let f = (f1 + 1) >> 1;
                d[q + across] = (q1 - f).clamp(0, max) as u16;
                d[q - 2 * across] = (p1 + f).clamp(0, max) as u16;
            }
        }
    }
}

/// Edges between columns, in the row `r` of 4 samples whose samples are `d`.
fn columns(d: &mut [u16], e: &EdgeJob, r: usize) {
    let (mut c, mut before) = (0, 0);
    while c < e.cols {
        let tx = e.tx(r, c);
        let log = TX_WIDTH_LOG2[tx];
        if c > 0 {
            let i = if e.p == 0 { 0 } else { e.p + 1 };
            let mut level = e.level(r, c, i);
            if level == 0 {
                level = e.level(r, c - 1, i);
            }
            if level > 0 {
                e.edge(d, c * 4, 1, e.stride, 1 << log.min(before), level);
            }
        }
        before = log;
        c += 1 << (log - 2);
    }
}

/// Edges above the row `r`, which begins with the row `y` of `d`.
fn lines(d: &mut [u16], e: &EdgeJob, r: usize, y: usize) {
    if r == 0 {
        return;
    }
    let i = e.p + 1;
    let mut c = 0;
    while c < e.cols {
        let tx = e.tx(r, c);
        let log = TX_HEIGHT_LOG2[tx];
        if r & ((1 << (log - 2)) - 1) == 0 {
            let mut level = e.level(r, c, i);
            if level == 0 {
                level = e.level(r - 1, c, i);
            }
            if level > 0 {
                let size = 1 << log.min(TX_HEIGHT_LOG2[e.tx(r - 1, c)]);
                e.edge(d, y * e.stride + c * 4, e.stride, 1, size, level);
            }
        }
        c += 1;
    }
}

// ---- CDEF: removes ringing along the direction found in each 8x8 block

/// `None` when no block needs it.
pub fn cdef(
    px: &[Plane; 3],
    info: &Info,
    h: &Hdr,
    ss: (usize, usize),
    depth: u32,
    threads: usize,
) -> Option<[Plane; 3]> {
    if !h.cdef || h.cdef_strength[..1 << h.cdef_bits].iter().all(|s| *s == [0; 4]) {
        return None;
    }
    let mut out = px.clone();
    // directions are found once and serve all planes
    let (bw, bh) = (h.cols / 2, h.rows / 2);
    let mut found = vec![(0u8, 0u32); bw * bh];
    super::super::par_chunks(&mut found, bw * bh.div_ceil(threads), |i, found| {
        let first = i * bh.div_ceil(threads);
        for (r, row) in found.chunks_mut(bw).enumerate() {
            let r = r + first;
            for (c, f) in row.iter_mut().enumerate() {
                let set = info.cdef[r / 8 * info.stride.div_ceil(16) + c / 8];
                let at = 2 * r * info.stride + 2 * c;
                let s = &info.skip;
                if set < 0 || (s[at] && s[at + 1] && s[at + info.stride] && s[at + info.stride + 1]) {
                    f.1 = u32::MAX;
                } else {
                    let st = h.cdef_strength[set as usize];
                    if st[0] != 0 || st[2] != 0 {
                        *f = direction(&px[0].d[8 * r * px[0].stride + 8 * c..], px[0].stride, depth - 8);
                    }
                }
            }
        }
    });
    for (p, o) in out.iter_mut().enumerate() {
        if o.d.is_empty() {
            continue;
        }
        let (sx, sy) = if p == 0 { (0, 0) } else { ss };
        let src = &px[p];
        let rows = h.rows * 4 >> sy;
        let bounds = split(rows, threads, 64 >> sy, 0);
        bands(&mut o.d[..rows * src.stride], src.stride, &bounds, |y, d| {
            for (r, d) in d.chunks_mut(src.stride << 3 >> sy).enumerate() {
                let r = r + (y << sy) / 8;
                for c in 0..bw {
                    let (dir, var) = found[r * bw + c];
                    if var == u32::MAX {
                        continue;
                    }
                    let set = info.cdef[r / 8 * info.stride.div_ceil(16) + c / 8] as usize;
                    let st = &h.cdef_strength[set][(p > 0) as usize * 2..];
                    let up = depth - 8;
                    let (mut pri, sec) = ((st[0] as i32) << up, (st[1] as i32) << up);
                    let mut dir = if pri == 0 { 0 } else { dir };
                    if p == 0 {
                        let v = if var >> 6 != 0 { (var >> 6).ilog2().min(12) as i32 } else { 0 };
                        pri = if var != 0 { (pri * (4 + v) + 8) >> 4 } else { 0 };
                    } else if pri != 0 {
                        dir = CDEF_UV_DIR[sx][sy][dir as usize];
                    }
                    if pri == 0 && sec == 0 {
                        continue;
                    }
                    let damping = h.cdef_damping + up as i32 - (p > 0) as i32;
                    let job = Ring {
                        x: c * 8 >> sx,
                        y: r * 8 >> sy,
                        w: 8 >> sx,
                        h: 8 >> sy,
                        end: (h.cols * 4 >> sx, rows),
                        pri,
                        sec,
                        damping,
                        dir: dir as usize,
                        tap: (pri >> up & 1) as usize,
                    };
                    ring(&src.d, src.stride, d, &job);
                }
            }
        });
    }
    Some(out)
}

fast! {
    /// Direction of a block of 8x8 samples and how clear it is.
    fn direction(d: &[u16], stride: usize, shift: u32) -> (u8, u32) {
        let mut sums = [[0i32; 15]; 8];
        for (i, row) in d.chunks(stride).take(8).enumerate() {
            let row: &[u16; 8] = row[..8].try_into().unwrap();
            for (j, &v) in row.iter().enumerate() {
                let x = (v >> shift) as i32 - 128;
                sums[0][i + j] += x;
                sums[1][i + j / 2] += x;
                sums[2][i] += x;
                sums[3][3 + i - j / 2] += x;
                sums[4][7 + i - j] += x;
                sums[5][3 - i / 2 + j] += x;
                sums[6][j] += x;
                sums[7][i / 2 + j] += x;
            }
        }
        const SHARE: [i32; 9] = [0, 840, 420, 280, 210, 168, 140, 120, 105];
        let mut cost = [0i32; 8];
        for (i, (c, s)) in cost.iter_mut().zip(&sums).enumerate() {
            let sq = |j: usize| s[j] * s[j];
            *c = match i {
                2 | 6 => (0..8).map(sq).sum::<i32>() * 105,
                0 | 4 => (0..7).map(|j| (sq(j) + sq(14 - j)) * SHARE[j + 1]).sum::<i32>() + sq(7) * 105,
                _ => (3..8).map(sq).sum::<i32>() * 105
                    + (0..3).map(|j| (sq(j) + sq(10 - j)) * SHARE[2 * j + 2]).sum::<i32>(),
            };
        }
        let (mut best, mut dir) = (0, 0);
        for (i, &c) in cost.iter().enumerate() {
            if c > best {
                (best, dir) = (c, i);
            }
        }
        (dir as u8, ((best - cost[(dir + 4) & 7]) >> 10) as u32)
    }
}

struct Ring {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    /// Size of the plane; samples outside do not count.
    end: (usize, usize),
    pri: i32,
    sec: i32,
    damping: i32,
    dir: usize,
    tap: usize,
}

fast! {
    /// Filters one block; `out` are the rows of the block.
    fn ring(src: &[u16], stride: usize, out: &mut [u16], j: &Ring) -> () {
        // the block with two samples around, -1 where there is nothing
        const S: usize = 16;
        let mut t = [-1i16; S * 12];
        let x0 = j.x.saturating_sub(2);
        let x1 = (j.x + j.w + 2).min(j.end.0);
        for (y, row) in t.chunks_exact_mut(S).take(j.h + 4).enumerate() {
            let y = j.y + y;
            if y >= 2 && y - 2 < j.end.1 {
                for (o, &v) in row[x0 + 2 - j.x..].iter_mut().zip(&src[(y - 2) * stride..][x0..x1]) {
                    *o = v as i16;
                }
            }
        }
        const PRI: [[i16; 2]; 2] = [[4, 2], [3, 3]];
        let fade = |s: i32| if s > 0 { (j.damping - s.ilog2() as i32).max(0) as u32 } else { 0 };
        let (pri_fade, sec_fade) = (fade(j.pri), fade(j.sec));
        for y in 0..j.h {
            let at = (y + 2) * S + 2;
            let x: [i16; 8] = t[at..at + 8].try_into().unwrap();
            let (mut sum, mut lo, mut hi) = ([0i16; 8], x, x);
            for k in 0..2 {
                for (off, strength, fade, tap) in [
                    (0, j.pri, pri_fade, PRI[j.tap][k]),
                    (6, j.sec, sec_fade, 2 - k as i16),
                    (2, j.sec, sec_fade, 2 - k as i16),
                ] {
                    let [dy, dx] = CDEF_DIRECTIONS[(j.dir + off) & 7][k];
                    let step = dy as isize * S as isize + dx as isize;
                    for step in [step, -step] {
                        let from = (at as isize + step) as usize;
                        let p: &[i16; 8] = t[from..from + 8].try_into().unwrap();
                        for i in 0..8 {
                            let v = if p[i] < 0 { x[i] } else { p[i] };
                            let d = v - x[i];
                            let a = d.abs();
                            let c = (strength as i16 - (a >> fade)).max(0).min(a);
                            sum[i] += tap * if d < 0 { -c } else { c };
                            lo[i] = lo[i].min(v);
                            hi[i] = hi[i].max(v);
                        }
                    }
                }
            }
            for i in 0..8 {
                sum[i] = (x[i] + ((8 + sum[i] - (sum[i] < 0) as i16) >> 4)).max(lo[i]).min(hi[i]);
            }
            for (o, &v) in out[y * stride + j.x..][..j.w].iter_mut().zip(&sum) {
                *o = v as u16;
            }
        }
    }
}

// ---- super-resolution: widens the picture

pub fn widen(px: &mut [Plane; 3], h: &Hdr, ss: (usize, usize), depth: u32, threads: usize) -> Option<()> {
    for (p, plane) in px.iter_mut().enumerate() {
        if plane.d.is_empty() {
            continue;
        }
        let (sx, sy) = if p == 0 { (0, 0) } else { ss };
        let (from, to) = ((h.w + sx) >> sx, (h.full_w + sx) >> sx);
        // the filter reaches into the decoded samples behind the right edge
        let end = h.cols * 4 >> sx;
        let rows = (h.h + sy) >> sy;
        let (f, t) = (from as i64, to as i64);
        let step = ((f << 14) + t / 2) / t;
        let err = t * step - (f << 14);
        let start = ((-((t - f) << 13) + t / 2) / t + 128 - err / 2) & 0x3fff;
        let mut out = super::super::zeroed(to * rows)?;
        let max = (1 << depth) - 1;
        bands(&mut out, to, &split(rows, threads, 8, 0), |y, d| {
            let mut line = vec![0i32; end + 16];
            for (r, out) in d.chunks_mut(to).enumerate() {
                let src = &plane.d[(y + r) * plane.stride..][..end];
                line[..8].fill(src[0] as i32);
                line[8..8 + end].iter_mut().zip(src).for_each(|(o, &v)| *o = v as i32);
                line[8 + end..].fill(src[end - 1] as i32);
                let mut x = start;
                for o in out {
                    // the position begins one sample to the left
                    let a = &line[((x >> 14) + 4) as usize..][..8];
                    let taps = &UPSCALE_FILTER[(x as usize & 0x3fff) >> 8];
                    let s: i32 = a.iter().zip(taps).map(|(&a, &t)| a * t as i32).sum();
                    *o = ((s + 64) >> 7).clamp(0, max) as u16;
                    x += step;
                }
            }
        });
        *plane = Plane { d: out, stride: to };
    }
    Some(())
}

// ---- loop restoration

/// Number of restoration units of a plane down and across.
pub fn units(h: &Hdr, p: usize, sx: usize, sy: usize) -> (usize, usize) {
    let size = h.lr_size[p].max(1);
    let n = |len: usize| ((len + size / 2) / size).max(1);
    (n((h.h + sy) >> sy), n((h.full_w + sx) >> sx))
}

/// `before` are the samples before CDEF, which stand in for those of neighbouring stripes. The result replaces `px`.
pub fn restore(
    px: &mut [Plane; 3],
    before: &[Plane; 3],
    units_of: &[Vec<Unit>; 3],
    h: &Hdr,
    ss: (usize, usize),
    depth: u32,
    threads: usize,
) -> Option<()> {
    for p in 0..3 {
        if h.lr[p] == Restore::None || units_of[p].iter().all(|u| u.kind == Restore::None) {
            continue;
        }
        let (sx, sy) = if p == 0 { (0, 0) } else { ss };
        let (w, rows) = ((h.full_w + sx) >> sx, (h.h + sy) >> sy);
        let (unit_rows, unit_cols) = units(h, p, sx, sy);
        let size = h.lr_size[p];
        let (src, old) = (&px[p], &before[p]);
        let mut out = super::super::zeroed(src.d.len())?;
        // stripes are 64 rows of luma high, moved up by 8
        let (high, lift) = (64 >> sy, 8 >> sy);
        let bounds = split(rows, threads, high, lift);
        bands(&mut out[..rows * src.stride], src.stride, &bounds, |first, d| {
            let mut t = Work::new(w, high);
            let end = first + d.len() / src.stride;
            let mut y = first;
            while y < end {
                let stop = ((y + lift) / high * high + high - lift).min(end);
                let n = stop - y;
                // rows of the stripe and three around, of which the third repeats the second
                let start = ((y + lift) / high * high) as isize - lift as isize;
                let last = start + high as isize - 1;
                for (i, row) in t.src.chunks_mut(w + 8).take(n + 6).enumerate() {
                    let r = (y as isize + i as isize - 3).clamp(0, rows as isize - 1);
                    let (from, r) = match r {
                        _ if r < start => (old, r.max(start - 2)),
                        _ if r > last => (old, r.min(last + 2)),
                        _ => (src, r),
                    };
                    let a = &from.d[r as usize * from.stride..][..w];
                    row[..3].fill(a[0]);
                    row[3..3 + w].copy_from_slice(a);
                    row[3 + w..].fill(a[w - 1]);
                }
                let ur = (unit_rows - 1).min((y + lift) / size);
                for uc in 0..unit_cols {
                    let x0 = uc * size;
                    let x1 = if uc + 1 == unit_cols { w } else { x0 + size };
                    let u = &units_of[p][ur * unit_cols + uc];
                    let out = &mut d[(y - first) * src.stride..];
                    match u.kind {
                        Restore::Wiener => wiener(&mut t, w + 8, out, src.stride, (x0, x1, n), u, depth),
                        Restore::SelfGuided => self_guided(&mut t, w + 8, out, src.stride, (x0, x1, n), u, depth),
                        _ => {
                            for (i, o) in out.chunks_mut(src.stride).take(n).enumerate() {
                                o[x0..x1].copy_from_slice(&t.src[(i + 3) * (w + 8) + 3 + x0..][..x1 - x0]);
                            }
                        }
                    }
                }
                y = stop;
            }
        });
        let stride = src.stride;
        px[p] = Plane { d: out, stride };
    }
    Some(())
}

struct Work {
    src: Vec<u16>,
    a: Vec<i32>,
    sq: Vec<u32>,
    sum: Vec<u32>,
    /// The two smoothings.
    flt: [Vec<i32>; 2],
}

impl Work {
    fn new(w: usize, high: usize) -> Self {
        let n = (w + 8) * (high + 6);
        Work { src: vec![0; n], a: vec![0; n], sq: vec![0; w + 8], sum: vec![0; w + 8], flt: [vec![0; n], vec![0; n]] }
    }
}

fast! {
    fn wiener(t: &mut Work, stride: usize, out: &mut [u16], out_stride: usize, area: (usize, usize, usize), u: &Unit, depth: u32) -> () {
        let (x0, x1, n) = area;
        let w = x1 - x0;
        let taps = |c: &[i32; 3]| [c[0], c[1], c[2], 128 - 2 * (c[0] + c[1] + c[2])];
        let (v, hor) = (taps(&u.wiener[0]), taps(&u.wiener[1]));
        let (r0, r1) = if depth == 12 { (5, 9) } else { (3, 11) };
        let low = -(1 << (depth + 6 - r0));
        let high = (1 << (depth + 8 - r0)) - 1 + low;
        for (row, o) in t.src.chunks(stride).zip(t.a.chunks_mut(w)).take(n + 6) {
            let a: [&[u16]; 7] = std::array::from_fn(|k| &row[x0 + k..][..w]);
            for i in 0..w {
                let p = |k: usize| a[k][i] as i32;
                let s = hor[0] * (p(0) + p(6)) + hor[1] * (p(1) + p(5)) + hor[2] * (p(2) + p(4)) + hor[3] * p(3);
                o[i] = ((s + (1 << (r0 - 1))) >> r0).max(low).min(high);
            }
        }
        let max = (1 << depth) - 1;
        for (y, o) in out.chunks_mut(out_stride).take(n).enumerate() {
            let a: [&[i32]; 7] = std::array::from_fn(|k| &t.a[(y + k) * w..][..w]);
            for (i, o) in o[x0..x1].iter_mut().enumerate() {
                let p = |k: usize| a[k][i];
                let s = v[0] * (p(0) + p(6)) + v[1] * (p(1) + p(5)) + v[2] * (p(2) + p(4)) + v[3] * p(3);
                *o = ((s + (1 << (r1 - 1))) >> r1).max(0).min(max) as u16;
            }
        }
    }
}

/// 256 * z / (z + 1), by z.
static SHARE: [u16; 256] = {
    let mut t = [1u16; 256];
    let mut z = 1;
    while z < 255 {
        t[z] = (((z << 8) + z / 2) / (z + 1)) as u16;
        z += 1;
    }
    t[255] = 256;
    t
};

fast! {
    fn self_guided(t: &mut Work, stride: usize, out: &mut [u16], out_stride: usize, area: (usize, usize, usize), u: &Unit, depth: u32) -> () {
        let (x0, x1, n) = area;
        let w = x1 - x0;
        let set = &SGR_PARAMS[u.set];
        let (sa, sb) = (w + 2, (w + 2) * (n + 2));
        for pass in 0..2 {
            let r = set[pass * 2] as usize;
            if r == 0 {
                continue;
            }
            let side = (2 * r + 1) as u32;
            let count = side * side;
            let scale = {
                let d = count * count * set[pass * 2 + 1] as u32;
                ((1 << 20) + d / 2) / d
            };
            let one = (4096 + count / 2) / count;
            let Work { src, a: ab, sq, sum, flt } = t;
            if ab.len() < 2 * sb {
                ab.resize(2 * sb, 0);
            }
            let (a, b) = ab.split_at_mut(sb);
            // rows from -1 to n, for the larger box only every second one
            for y in (0..n + 2).step_by(1 + (pass == 0) as usize) {
                let len = w + 2 + 2 * r;
                let (sq, sum) = (&mut sq[..len], &mut sum[..len]);
                sq.fill(0);
                sum.fill(0);
                for k in 0..2 * r + 1 {
                    let row = &src[(y + 2 - r + k) * stride + x0 + 2 - r..][..len];
                    for ((q, s), &v) in sq.iter_mut().zip(sum.iter_mut()).zip(row) {
                        *q += v as u32 * v as u32;
                        *s += v as u32;
                    }
                }
                let (a, b) = (&mut a[y * sa..][..sa], &mut b[y * sa..][..sa]);
                let up = depth - 8;
                for i in 0..sa {
                    let (mut q, mut s) = (0, 0);
                    for k in 0..2 * r + 1 {
                        q += sq[i + k];
                        s += sum[i + k];
                    }
                    let q = (q + (1 << (2 * up) >> 1)) >> (2 * up);
                    let d = (s + (1 << up >> 1)) >> up;
                    let p = (q * count).saturating_sub(d * d);
                    let z = (p.wrapping_mul(scale).wrapping_add(1 << 19) >> 20).min(255);
                    let share = SHARE[z as usize] as u32;
                    a[i] = share as i32;
                    b[i] = (((256 - share).wrapping_mul(s).wrapping_mul(one)).wrapping_add(2048) >> 12) as i32;
                }
            }
            for y in 0..n {
                let px = &src[(y + 3) * stride + x0 + 3..][..w];
                let o = &mut flt[pass][y * w..][..w];
                let line = |k: usize| (&a[(y + k) * sa..][..sa], &b[(y + k) * sa..][..sa]);
                if pass == 1 {
                    let ((a0, b0), (a1, b1), (a2, b2)) = (line(0), line(1), line(2));
                    let mix = |p: &[i32], q: &[i32], r: &[i32], i: usize| {
                        4 * (p[i + 1] + q[i] + q[i + 1] + q[i + 2] + r[i + 1]) + 3 * (p[i] + p[i + 2] + r[i] + r[i + 2])
                    };
                    for i in 0..w {
                        o[i] = (mix(a0, a1, a2, i) * px[i] as i32 + mix(b0, b1, b2, i) + 256) >> 9;
                    }
                } else if y & 1 == 0 {
                    let ((a0, b0), (a2, b2)) = (line(0), line(2));
                    let mix = |p: &[i32], r: &[i32], i: usize| {
                        6 * (p[i + 1] + r[i + 1]) + 5 * (p[i] + p[i + 2] + r[i] + r[i + 2])
                    };
                    for i in 0..w {
                        o[i] = (mix(a0, a2, i) * px[i] as i32 + mix(b0, b2, i) + 256) >> 9;
                    }
                } else {
                    let (a1, b1) = line(1);
                    let mix = |q: &[i32], i: usize| 6 * q[i + 1] + 5 * (q[i] + q[i + 2]);
                    for i in 0..w {
                        o[i] = (mix(a1, i) * px[i] as i32 + mix(b1, i) + 128) >> 8;
                    }
                }
            }
        }
        let [w0, w1] = u.xqd;
        let w2 = 128 - w0 - w1;
        let max = (1 << depth) - 1;
        for (y, o) in out.chunks_mut(out_stride).take(n).enumerate() {
            let px = &t.src[(y + 3) * stride + x0 + 3..][..w];
            let (f0, f1) = (&t.flt[0][y * w..][..w], &t.flt[1][y * w..][..w]);
            for (i, o) in o[x0..x1].iter_mut().enumerate() {
                let v = (px[i] as i32) << 4;
                let a = if set[0] != 0 { f0[i] } else { v };
                let b = if set[2] != 0 { f1[i] } else { v };
                *o = ((w1 * v + w0 * a + w2 * b + 1024) >> 11).max(0).min(max) as u16;
            }
        }
    }
}
