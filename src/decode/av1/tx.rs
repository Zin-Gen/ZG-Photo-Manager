//! Inverse transforms: coefficients back to differences of samples, which are added to the prediction.
//! Always eight rows or columns are transformed at once, so that the compiler can use vector instructions.

use super::tab::*;

type V = [i32; 8];

pub struct Work {
    t: [V; 64],
    /// Rows after the first pass.
    rows: [i32; 64 * 64],
}

impl Work {
    pub fn new() -> Self {
        Work { t: [[0; 8]; 64], rows: [0; 64 * 64] }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Dct,
    Adst,
    Same,
}

/// Transforms the first `eob` coefficients (they are cleared) and adds the result to the samples in `d`.
#[allow(clippy::too_many_arguments)]
pub fn add(
    coef: &mut [i32; 1024],
    eob: usize,
    tx: usize,
    kind: u8,
    lossless: bool,
    depth: u32,
    d: &mut [u16],
    stride: usize,
    w: &mut Work,
) {
    if lossless {
        return walsh(coef, depth, d, stride);
    }
    if eob == 1 && kind == 0 {
        return only_dc(coef, tx, depth, d, stride);
    }
    both(coef, tx, kind, depth, d, stride, w)
}

fn only_dc(coef: &mut [i32; 1024], tx: usize, depth: u32, d: &mut [u16], stride: usize) {
    let (lw, lh) = (TX_WIDTH_LOG2[tx], TX_HEIGHT_LOG2[tx]);
    let mut v = std::mem::take(&mut coef[0]);
    let half = |v: i32| (v * 2896 + 2048) >> 12;
    if lw.abs_diff(lh) == 1 {
        v = half(v);
    }
    let shift = TRANSFORM_ROW_SHIFT[tx];
    v = (half(v) + (1 << shift >> 1)) >> shift;
    let lim = 1 << ((depth + 6).max(16) - 1);
    v = (half(v.clamp(-lim, lim - 1)) + 8) >> 4;
    let max = (1 << depth) - 1;
    for r in d.chunks_mut(stride).take(1 << lh) {
        for o in &mut r[..1 << lw] {
            *o = (*o as i32 + v).clamp(0, max) as u16;
        }
    }
}

super::fast! {
fn both(coef: &mut [i32; 1024], tx: usize, kind: u8, depth: u32, d: &mut [u16], stride: usize, work: &mut Work) -> () {
    let (lw, lh) = (TX_WIDTH_LOG2[tx] as usize, TX_HEIGHT_LOG2[tx] as usize);
    let (w, h) = (1usize << lw, 1usize << lh);
    let (tw, th) = (w.min(32), h.min(32));
    let row_kind = match kind {
        0 | 1 | 4 | 11 => Kind::Dct,
        9 | 10 | 12 | 14 => Kind::Same,
        _ => Kind::Adst,
    };
    let col_kind = match kind {
        0 | 2 | 5 | 10 => Kind::Dct,
        9 | 11 | 13 | 15 => Kind::Same,
        _ => Kind::Adst,
    };
    let (flip_ud, flip_lr) = (matches!(kind, 4 | 6 | 8 | 14), matches!(kind, 5 | 6 | 7 | 15));
    let last = coef[..tw * th].iter().rposition(|&c| c != 0).unwrap_or(0);
    let used = last / tw + 1;
    let Work { t, rows } = work;

    // rows; those without coefficients stay zero
    let shift = TRANSFORM_ROW_SHIFT[tx] as u32;
    let lim = 1 << ((depth + 6).max(16) - 1);
    let rect = lw.abs_diff(lh) == 1;
    for r in (0..used).step_by(8) {
        let n = 8.min(th - r);
        for (k, v) in t[..tw].iter_mut().enumerate() {
            *v = [0; 8];
            for l in 0..n {
                v[l] = coef[(r + l) * tw + k];
            }
        }
        t[tw..w].fill([0; 8]);
        if rect {
            for v in &mut t[..tw] {
                *v = v.map(|x| (x.wrapping_mul(2896).wrapping_add(2048)) >> 12);
            }
        }
        one(t, lw, row_kind, depth + 8);
        for (k, v) in t[..w].iter().enumerate() {
            let k = if flip_lr { w - 1 - k } else { k };
            for l in 0..n {
                rows[(r + l) * w + k] = ((v[l] + (1 << shift >> 1)) >> shift).clamp(-lim, lim - 1);
            }
        }
    }
    coef[..used * tw].fill(0);

    let used = used.next_multiple_of(8).min(th);
    let max = (1 << depth) - 1;
    for c in (0..w).step_by(8) {
        let n = 8.min(w - c);
        for (r, v) in t[..used].iter_mut().enumerate() {
            if n == 8 {
                *v = rows[r * w + c..][..8].try_into().unwrap();
            } else {
                v[..n].copy_from_slice(&rows[r * w + c..][..n]);
                v[n..].fill(0);
            }
        }
        t[used..h].fill([0; 8]);
        one(t, lh, col_kind, (depth + 6).max(16));
        for (r, v) in t[..h].iter().enumerate() {
            let r = if flip_ud { h - 1 - r } else { r };
            for (o, &x) in d[r * stride + c..][..n].iter_mut().zip(v) {
                *o = (*o as i32 + ((x + 8) >> 4)).clamp(0, max) as u16;
            }
        }
    }
}
}

/// One direction of a transform of 2^`l` values, which stay within `bits`.
#[inline(always)]
fn one(t: &mut [V; 64], l: usize, kind: Kind, bits: u32) {
    let lim = 1 << (bits - 1);
    match (kind, l) {
        (Kind::Dct, 2) => dct::<2>(t, lim),
        (Kind::Dct, 3) => dct::<3>(t, lim),
        (Kind::Dct, 4) => dct::<4>(t, lim),
        (Kind::Dct, 5) => dct::<5>(t, lim),
        (Kind::Dct, _) => dct::<6>(t, lim),
        (Kind::Adst, 2) => adst4(t),
        (Kind::Adst, 3) => adst8(t, lim),
        (Kind::Adst, _) => adst16(t, lim),
        (Kind::Same, l) => {
            for v in &mut t[..1 << l] {
                *v = match l {
                    2 => v.map(|x| x + ((x * 1697 + 2048) >> 12)),
                    3 => v.map(|x| x * 2),
                    4 => v.map(|x| 2 * x + ((x.wrapping_mul(3394).wrapping_add(2048)) >> 12)),
                    _ => v.map(|x| x * 4),
                };
            }
        }
    }
}

/// 4096 * cos(a * pi / 128) for a from 0 to 255.
static COS: [i32; 256] = {
    const QUARTER: [i32; 65] = [
        4096, 4095, 4091, 4085, 4076, 4065, 4052, 4036, 4017, 3996, 3973, 3948, 3920, 3889, 3857, 3822, 3784, 3745,
        3703, 3659, 3612, 3564, 3513, 3461, 3406, 3349, 3290, 3229, 3166, 3102, 3035, 2967, 2896, 2824, 2751, 2675,
        2598, 2520, 2440, 2359, 2276, 2191, 2106, 2019, 1931, 1842, 1751, 1660, 1567, 1474, 1380, 1285, 1189, 1092,
        995, 897, 799, 700, 601, 501, 401, 301, 201, 101, 0,
    ];
    let mut t = [0; 256];
    let mut a = 0;
    while a < 256 {
        t[a] = match a {
            0..=64 => QUARTER[a],
            65..=128 => -QUARTER[128 - a],
            129..=192 => -QUARTER[a - 128],
            _ => QUARTER[256 - a],
        };
        a += 1;
    }
    t
};

/// Rotates a pair of values by `angle`; `swap` also exchanges the results.
#[inline(always)]
fn turn(t: &mut [V; 64], a: usize, b: usize, angle: usize, swap: bool) {
    let (cos, sin) = (COS[angle & 255], COS[(angle + 192) & 255]);
    let (p, q) = (t[a], t[b]);
    let (mut x, mut y) = ([0; 8], [0; 8]);
    for i in 0..8 {
        // sums only overflow in damaged files
        x[i] = p[i].wrapping_mul(cos).wrapping_sub(q[i].wrapping_mul(sin)).wrapping_add(2048) >> 12;
        y[i] = p[i].wrapping_mul(sin).wrapping_add(q[i].wrapping_mul(cos)).wrapping_add(2048) >> 12;
    }
    (t[a], t[b]) = if swap { (y, x) } else { (x, y) };
}

/// Sum to `a` and difference to `b`.
#[inline(always)]
fn cross(t: &mut [V; 64], a: usize, b: usize, lim: i32) {
    let (p, q) = (t[a], t[b]);
    for i in 0..8 {
        t[a][i] = (p[i] + q[i]).clamp(-lim, lim - 1);
        t[b][i] = (p[i] - q[i]).clamp(-lim, lim - 1);
    }
}

/// Like `cross`, with the pair exchanged when `odd`.
#[inline(always)]
fn cross_if(t: &mut [V; 64], a: usize, b: usize, odd: usize, lim: i32) {
    if odd & 1 != 0 {
        cross(t, b, a, lim)
    } else {
        cross(t, a, b, lim)
    }
}

/// Lowest `n` bits of `x` in the opposite order.
#[inline(always)]
const fn rev(n: u32, x: usize) -> usize {
    x.reverse_bits() >> (usize::BITS - n)
}

#[inline(always)]
fn dct<const N: usize>(t: &mut [V; 64], lim: i32) {
    for i in 0..1 << N {
        let j = rev(N as u32, i);
        if i < j {
            t.swap(i, j);
        }
    }
    if N == 6 {
        for i in 0..16 {
            turn(t, 32 + i, 63 - i, 63 - 4 * rev(4, i), false);
        }
    }
    if N >= 5 {
        for i in 0..8 {
            turn(t, 16 + i, 31 - i, 6 + (rev(3, 7 - i) << 3), false);
        }
    }
    if N == 6 {
        for i in 0..16 {
            cross_if(t, 32 + i * 2, 33 + i * 2, i, lim);
        }
    }
    if N >= 4 {
        for i in 0..4 {
            turn(t, 8 + i, 15 - i, 12 + (rev(2, 3 - i) << 4), false);
        }
    }
    if N >= 5 {
        for i in 0..8 {
            cross_if(t, 16 + 2 * i, 17 + 2 * i, i, lim);
        }
    }
    if N == 6 {
        for i in 0..4 {
            for j in 0..2 {
                turn(t, 62 - i * 4 - j, 33 + i * 4 + j, 60 - 16 * rev(2, i) + 64 * j, true);
            }
        }
    }
    if N >= 3 {
        for i in 0..2 {
            turn(t, 4 + i, 7 - i, 56 - 32 * i, false);
        }
    }
    if N >= 4 {
        for i in 0..4 {
            cross_if(t, 8 + 2 * i, 9 + 2 * i, i, lim);
        }
    }
    if N >= 5 {
        for i in 0..2 {
            for j in 0..2 {
                turn(t, 30 - 4 * i - j, 17 + 4 * i + j, 24 + (j << 6) + ((1 - i) << 5), true);
            }
        }
    }
    if N == 6 {
        for i in 0..8 {
            for j in 0..2 {
                cross_if(t, 32 + i * 4 + j, 35 + i * 4 - j, i, lim);
            }
        }
    }
    turn(t, 0, 1, 32, true);
    turn(t, 2, 3, 48, false);
    if N >= 3 {
        cross(t, 4, 5, lim);
        cross(t, 7, 6, lim);
    }
    if N >= 4 {
        for i in 0..2 {
            turn(t, 14 - i, 9 + i, 48 + 64 * i, true);
        }
    }
    if N >= 5 {
        for i in 0..4 {
            for j in 0..2 {
                cross_if(t, 16 + 4 * i + j, 19 + 4 * i - j, i, lim);
            }
        }
    }
    if N == 6 {
        for i in 0..2 {
            for j in 0..4 {
                turn(t, 61 - i * 8 - j, 34 + i * 8 + j, 56 - i * 32 + (j >> 1) * 64, true);
            }
        }
    }
    cross(t, 0, 3, lim);
    cross(t, 1, 2, lim);
    if N >= 3 {
        turn(t, 6, 5, 32, true);
    }
    if N >= 4 {
        for i in 0..2 {
            for j in 0..2 {
                cross_if(t, 8 + 4 * i + j, 11 + 4 * i - j, i, lim);
            }
        }
    }
    if N >= 5 {
        for i in 0..4 {
            turn(t, 29 - i, 18 + i, 48 + (i >> 1) * 64, true);
        }
    }
    if N == 6 {
        for i in 0..4 {
            for j in 0..4 {
                cross_if(t, 32 + 8 * i + j, 39 + 8 * i - j, i, lim);
            }
        }
    }
    if N >= 3 {
        for i in 0..4 {
            cross(t, i, 7 - i, lim);
        }
    }
    if N >= 4 {
        for i in 0..2 {
            turn(t, 13 - i, 10 + i, 32, true);
        }
    }
    if N >= 5 {
        for i in 0..2 {
            for j in 0..4 {
                cross_if(t, 16 + i * 8 + j, 23 + i * 8 - j, i, lim);
            }
        }
    }
    if N == 6 {
        for i in 0..8 {
            turn(t, 59 - i, 36 + i, if i < 4 { 48 } else { 112 }, true);
        }
    }
    if N >= 4 {
        for i in 0..8 {
            cross(t, i, 15 - i, lim);
        }
    }
    if N >= 5 {
        for i in 0..4 {
            turn(t, 27 - i, 20 + i, 32, true);
        }
    }
    if N == 6 {
        for i in 0..8 {
            cross(t, 32 + i, 47 - i, lim);
            cross(t, 63 - i, 48 + i, lim);
        }
    }
    if N >= 5 {
        for i in 0..16 {
            cross(t, i, 31 - i, lim);
        }
    }
    if N == 6 {
        for i in 0..8 {
            turn(t, 55 - i, 40 + i, 32, true);
        }
        for i in 0..32 {
            cross(t, i, 63 - i, lim);
        }
    }
}

#[inline(always)]
fn adst4(t: &mut [V; 64]) {
    for i in 0..8 {
        let [a, b, c, d] = [t[0][i], t[1][i], t[2][i], t[3][i]];
        let m = |x: i32, k: i32| x.wrapping_mul(k);
        let s0 = m(a, 1321).wrapping_add(m(c, 3803)).wrapping_add(m(d, 2482));
        let s1 = m(a, 2482).wrapping_sub(m(c, 1321)).wrapping_sub(m(d, 3803));
        let s2 = m(a - c + d, 3344);
        let s3 = m(b, 3344);
        let round = |x: i32| x.wrapping_add(2048) >> 12;
        t[0][i] = round(s0.wrapping_add(s3));
        t[1][i] = round(s1.wrapping_add(s3));
        t[2][i] = round(s2);
        t[3][i] = round(s0.wrapping_add(s1).wrapping_sub(s3));
    }
}

#[inline(always)]
fn adst_in<const N: usize>(t: &mut [V; 64]) {
    let from = *t;
    for i in 0..N {
        t[i] = from[if i & 1 != 0 { i - 1 } else { N - 1 - i }];
    }
}

#[inline(always)]
fn adst_out<const N: usize>(t: &mut [V; 64]) {
    let from = *t;
    for i in 0..N {
        let g = i ^ (i >> 1);
        let j = rev(4, g) >> (4 - N.ilog2());
        t[i] = if i & 1 != 0 { from[j].map(|x| -x) } else { from[j] };
    }
}

#[inline(always)]
fn adst8(t: &mut [V; 64], lim: i32) {
    adst_in::<8>(t);
    for i in 0..4 {
        turn(t, 2 * i, 2 * i + 1, 60 - 16 * i, true);
    }
    for i in 0..4 {
        cross(t, i, 4 + i, lim);
    }
    turn(t, 4, 5, 48, true);
    turn(t, 7, 6, 16, true);
    for i in 0..2 {
        cross(t, i, 2 + i, lim);
        cross(t, 4 + i, 6 + i, lim);
    }
    turn(t, 2, 3, 32, true);
    turn(t, 6, 7, 32, true);
    adst_out::<8>(t);
}

#[inline(always)]
fn adst16(t: &mut [V; 64], lim: i32) {
    adst_in::<16>(t);
    for i in 0..8 {
        turn(t, 2 * i, 2 * i + 1, 62 - 8 * i, true);
    }
    for i in 0..8 {
        cross(t, i, 8 + i, lim);
    }
    for i in 0..2 {
        turn(t, 8 + 2 * i, 9 + 2 * i, 56 - 32 * i, true);
        turn(t, 13 + 2 * i, 12 + 2 * i, 8 + 32 * i, true);
    }
    for i in 0..4 {
        cross(t, i, 4 + i, lim);
        cross(t, 8 + i, 12 + i, lim);
    }
    for j in [0, 8] {
        turn(t, 4 + j, 5 + j, 48, true);
        turn(t, 7 + j, 6 + j, 16, true);
    }
    for j in 0..4 {
        for i in 0..2 {
            cross(t, 4 * j + i, 2 + 4 * j + i, lim);
        }
    }
    for i in 0..4 {
        turn(t, 2 + 4 * i, 3 + 4 * i, 32, true);
    }
    adst_out::<16>(t);
}

/// The transform of lossless blocks, always 4x4.
fn walsh(coef: &mut [i32; 1024], depth: u32, d: &mut [u16], stride: usize) {
    let one = |v: [i32; 4], shift: u32| {
        let [mut a, mut c, mut d, mut b] = v.map(|x| x >> shift);
        a = a.wrapping_add(c);
        d = d.wrapping_sub(b);
        let e = a.wrapping_sub(d) >> 1;
        b = e.wrapping_sub(b);
        c = e.wrapping_sub(c);
        a = a.wrapping_sub(b);
        d = d.wrapping_add(c);
        [a, b, c, d]
    };
    let mut t = [[0; 4]; 4];
    for (r, c) in t.iter_mut().zip(coef.chunks_mut(4)) {
        *r = one(c.try_into().unwrap(), 2);
        c.fill(0);
    }
    let max = (1 << depth) - 1;
    for c in 0..4 {
        for (r, v) in one([t[0][c], t[1][c], t[2][c], t[3][c]], 0).into_iter().enumerate() {
            let o = &mut d[r * stride + c];
            *o = (*o as i32).wrapping_add(v).clamp(0, max) as u16;
        }
    }
}
