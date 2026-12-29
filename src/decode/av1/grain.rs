//! Film grain: noise that the encoder removed and described, put back over the finished picture.

use super::header::Grain;
use super::tab::GAUSSIAN_SEQUENCE;
use super::Frame;

struct Random(u16);

impl Random {
    fn bits(&mut self, n: u32) -> usize {
        let r = self.0;
        let bit = (r ^ (r >> 1) ^ (r >> 3) ^ (r >> 12)) & 1;
        self.0 = r >> 1 | bit << 15;
        (self.0 >> (16 - n)) as usize
    }
}

fn round(v: i32, shift: u32) -> i32 {
    (v + (1 << shift >> 1)) >> shift
}

/// A sample of noise, 82 values a row.
type Sample = [[i32; 82]; 73];

fn white(seed: u16, w: usize, h: usize, shift: u32) -> Box<Sample> {
    let mut r = Random(seed);
    let mut t = Box::new([[0; 82]; 73]);
    for row in &mut t[..h] {
        for v in &mut row[..w] {
            *v = round(GAUSSIAN_SEQUENCE[r.bits(11)] as i32, shift);
        }
    }
    t
}

/// Strength of the noise by brightness, between the given points.
fn strengths(points: &[[u8; 2]]) -> [i32; 257] {
    let mut t = [0; 257];
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return t;
    };
    t[..first[0] as usize].fill(first[1] as i32);
    for w in points.windows(2) {
        let [[x0, y0], [x1, y1]] = [w[0], w[1]].map(|p| p.map(|v| v as i32));
        let dx = x1 - x0;
        let slope = (y1 - y0) * ((65536 + (dx >> 1)) / dx);
        for x in 0..dx {
            t[(x0 + x) as usize] = y0 + ((x * slope + 32768) >> 16);
        }
    }
    t[last[0] as usize..].fill(last[1] as i32);
    t
}

pub fn apply(f: &mut Frame, g: &Grain) {
    let depth = f.depth;
    let up = depth - 8;
    let center = 128 << up;
    let (low, high) = (-center, (256 << up) - 1 - center);
    let shift = 12 - depth + g.scale_shift;
    let planes = if f.mono { 1 } else { 3 };
    let has = [!g.y.is_empty(), g.from_luma || !g.cb.is_empty(), g.from_luma || !g.cr.is_empty()];

    // samples of noise, each value depends on those before it
    let mut noise: [Box<Sample>; 3] = std::array::from_fn(|_| Box::new([[0; 82]; 73]));
    for p in 0..planes {
        if !has[p] {
            continue;
        }
        let (sx, sy) = if p == 0 { (0, 0) } else { (f.ssx, f.ssy) };
        let (w, h) = (if sx == 1 { 44 } else { 82 }, if sy == 1 { 38 } else { 73 });
        let mut t = white(g.seed ^ [0, 0xb524, 0x49d8][p], w, h, shift);
        let taps = [&g.ar_y, &g.ar_cb, &g.ar_cr][p];
        for y in 3..h {
            for x in 3..w - 3 {
                let mut s = 0;
                let mut c = taps.iter();
                for dy in (0..=g.lag).rev() {
                    let n = if dy == 0 { g.lag } else { 2 * g.lag + 1 };
                    for (v, c) in t[y - dy][x - g.lag..][..n].iter().zip(&mut c) {
                        s += v * c;
                    }
                }
                if p > 0 && has[0] {
                    let (lx, ly) = (((x - 3) << sx) + 3, ((y - 3) << sy) + 3);
                    let luma: i32 = noise[0][ly..=ly + sy].iter().flat_map(|r| &r[lx..=lx + sx]).sum();
                    s += round(luma, (sx + sy) as u32) * taps[taps.len() - 1];
                }
                t[y][x] = (t[y][x] + round(s, g.ar_shift)).clamp(low, high);
            }
        }
        noise[p] = t;
    }

    let (min, max_y, max_uv) = match (g.restricted, f.matrix) {
        (false, _) => (0, (256 << up) - 1, (256 << up) - 1),
        (true, 0) => (16 << up, 235 << up, 235 << up),
        _ => (16 << up, 235 << up, 240 << up),
    };
    let luma = f.px[0].clone();
    let all = (1 << depth) - 1;
    for p in 0..planes {
        if !has[p] {
            continue;
        }
        let (sx, sy) = if p == 0 { (0, 0) } else { (f.ssx, f.ssy) };
        let (w, h) = ((f.w + sx) >> sx, (f.h + sy) >> sy);
        let lut = strengths(if p == 0 || g.from_luma { &g.y } else { [&g.cb, &g.cr][p - 1] });
        let strength = |v: i32| {
            let x = (v >> up) as usize;
            let rest = v - ((x as i32) << up);
            // the last value stands also behind the end
            lut[x] + if x == 255 { 0 } else { round((lut[x + 1] - lut[x]) * rest, up) }
        };
        let max = if p == 0 { max_y } else { max_uv };
        // stripes of 32 rows of luma, each with two rows more that blend into the next one
        let (high_rows, wide) = (34 >> sy, w + 34);
        let mut before: Vec<i32> = vec![];
        for (n, y0) in (0..h).step_by(32 >> sy).enumerate() {
            let mut seed = Random(g.seed ^ ((n * 37 + 178) as u16 & 255) << 8 ^ ((n * 173 + 105) as u16 & 255));
            let mut stripe = vec![0; wide * high_rows];
            for x0 in (0..w).step_by(32 >> sx) {
                let r = seed.bits(8);
                let (ox, oy) = (r >> 4, r & 15);
                let ox = if sx == 1 { 6 + ox } else { 9 + 2 * ox };
                let oy = if sy == 1 { 6 + oy } else { 9 + 2 * oy };
                for (i, out) in stripe.chunks_mut(wide).enumerate() {
                    for (j, o) in out[x0..x0 + (34 >> sx)].iter_mut().enumerate() {
                        let v = noise[p][oy + i][ox + j];
                        *o = if g.overlap && x0 > 0 { blend(*o, v, j, sx).clamp(low, high) } else { v };
                    }
                }
            }
            let rows = (32 >> sy).min(h - y0);
            for i in 0..rows {
                let y = y0 + i;
                let out = &mut f.px[p].d[y * f.px[p].stride..][..w];
                let l = &luma.d[(y << sy) * luma.stride..][..f.w];
                for (x, o) in out.iter_mut().enumerate() {
                    let mut v = stripe[i * wide + x];
                    if g.overlap && n > 0 && i < 2 >> sy {
                        v = blend(before[(i + (32 >> sy)) * wide + x], v, i, sy).clamp(low, high);
                    }
                    let old = *o as i32;
                    let by = if p == 0 {
                        old
                    } else {
                        let lx = x << sx;
                        let mean = match sx {
                            0 => l[lx] as i32,
                            _ => (l[lx] as i32 + l[(lx + 1).min(f.w - 1)] as i32 + 1) >> 1,
                        };
                        if g.from_luma {
                            mean
                        } else {
                            let m = g.mult[p - 1];
                            let v = mean * (m[1] - 128) + old * (m[0] - 128);
                            ((v >> 6) + ((m[2] - 256) << up)).clamp(0, all)
                        }
                    };
                    *o = (old + round(strength(by) * v, g.scaling_shift)).clamp(min, max) as u16;
                }
            }
            before = stripe;
        }
    }
}

/// Noise where two samples meet, `i` rows or columns from the border.
fn blend(old: i32, new: i32, i: usize, half: usize) -> i32 {
    match (half, i) {
        (0, 0) => round(old * 27 + new * 17, 5),
        (0, 1) => round(old * 17 + new * 27, 5),
        (1, 0) => round(old * 23 + new * 22, 5),
        _ => new,
    }
}
