// DDS writer (own code): BC1, BC3, BC7 (mode 6) or uncompressed BGRA, with mipmaps. Block colours are fitted
// along the main axis of the block's colours and then refined by least squares.
use super::Image;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DdsFormat {
    Bc1,
    Bc3,
    Bc7,
    Bgra,
}

type Px = [f32; 4];

/// The 16 pixels of the block at (bx, by), edges repeated for pictures not divisible by 4.
fn block(img: &Image, bx: usize, by: usize) -> [[u8; 4]; 16] {
    let (w, h) = (img.w as usize, img.h as usize);
    let mut b = [[0u8; 4]; 16];
    for y in 0..4 {
        for x in 0..4 {
            let sx = (bx * 4 + x).min(w - 1);
            let sy = (by * 4 + y).min(h - 1);
            let o = (sy * w + sx) * 4;
            b[y * 4 + x].copy_from_slice(&img.rgba[o..o + 4]);
        }
    }
    b
}

/// Main axis of the points (power iteration on the covariance), `dims` = 3 (RGB) or 4 (RGBA).
fn axis(pts: &[Px], dims: usize) -> (Px, Px) {
    let n = pts.len().max(1) as f32;
    let mut mean = [0f32; 4];
    for p in pts {
        for c in 0..dims {
            mean[c] += p[c] / n;
        }
    }
    let mut cov = [[0f32; 4]; 4];
    for p in pts {
        for i in 0..dims {
            for j in 0..dims {
                cov[i][j] += (p[i] - mean[i]) * (p[j] - mean[j]);
            }
        }
    }
    let mut v = [1f32, 1.0, 1.0, if dims == 4 { 1.0 } else { 0.0 }];
    for _ in 0..8 {
        let mut nv = [0f32; 4];
        for i in 0..dims {
            for j in 0..dims {
                nv[i] += cov[i][j] * v[j];
            }
        }
        let len = nv.iter().map(|x| x * x).sum::<f32>().sqrt();
        if len < 1e-6 {
            break;
        }
        v = nv.map(|x| x / len);
    }
    (mean, v)
}

/// Endpoints at the two ends of the points along the axis.
fn ends(pts: &[Px], dims: usize) -> (Px, Px) {
    let (mean, v) = axis(pts, dims);
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for p in pts {
        let t: f32 = (0..dims).map(|c| (p[c] - mean[c]) * v[c]).sum();
        lo = lo.min(t);
        hi = hi.max(t);
    }
    let at = |t: f32| -> Px { std::array::from_fn(|c| if c < dims { (mean[c] + v[c] * t).clamp(0.0, 255.0) } else { 255.0 }) };
    (at(hi), at(lo))
}

/// Least squares endpoints for given weights (w of the second endpoint, 0..1 per point).
fn refine(pts: &[Px], wts: &[f32], dims: usize) -> Option<(Px, Px)> {
    let (mut aa, mut bb, mut ab) = (0f32, 0f32, 0f32);
    let mut ax = [0f32; 4];
    let mut bx = [0f32; 4];
    for (p, &w) in pts.iter().zip(wts) {
        let a = 1.0 - w;
        aa += a * a;
        bb += w * w;
        ab += a * w;
        for c in 0..dims {
            ax[c] += a * p[c];
            bx[c] += w * p[c];
        }
    }
    let det = aa * bb - ab * ab;
    if det.abs() < 1e-6 {
        return None;
    }
    let e0: Px = std::array::from_fn(|c| if c < dims { ((ax[c] * bb - bx[c] * ab) / det).clamp(0.0, 255.0) } else { 255.0 });
    let e1: Px = std::array::from_fn(|c| if c < dims { ((bx[c] * aa - ax[c] * ab) / det).clamp(0.0, 255.0) } else { 255.0 });
    Some((e0, e1))
}

fn dist(a: &Px, b: &Px, dims: usize) -> f32 {
    (0..dims).map(|c| (a[c] - b[c]) * (a[c] - b[c])).sum()
}

// ---------------------------------------------------------------- BC1 / BC3 colour

fn to565(c: &Px) -> u16 {
    let r = (c[0] * 31.0 / 255.0 + 0.5) as u16;
    let g = (c[1] * 63.0 / 255.0 + 0.5) as u16;
    let b = (c[2] * 31.0 / 255.0 + 0.5) as u16;
    r.min(31) << 11 | g.min(63) << 5 | b.min(31)
}
fn from565(v: u16) -> Px {
    let r = (v >> 11) & 31;
    let g = (v >> 5) & 63;
    let b = v & 31;
    [((r << 3) | (r >> 2)) as f32, ((g << 2) | (g >> 4)) as f32, ((b << 3) | (b >> 2)) as f32, 255.0]
}

/// Palette of a colour block the way decoders build it.
fn palette(c0: u16, c1: u16) -> [Px; 4] {
    let (a, b) = (from565(c0), from565(c1));
    if c0 > c1 {
        [a, b, std::array::from_fn(|k| (2.0 * a[k] + b[k]) / 3.0), std::array::from_fn(|k| (a[k] + 2.0 * b[k]) / 3.0)]
    } else {
        [a, b, std::array::from_fn(|k| (a[k] + b[k]) / 2.0), [0.0; 4]]
    }
}

/// A BC1 colour block (8 bytes). `punch`: pixels with alpha below 128 become transparent (3-colour mode).
fn color_block(b: &[[u8; 4]; 16], punch: bool) -> [u8; 8] {
    let px: Vec<Px> = b.iter().map(|p| [p[0] as f32, p[1] as f32, p[2] as f32, 255.0]).collect();
    let transparent: Vec<bool> = b.iter().map(|p| punch && p[3] < 128).collect();
    let three = transparent.iter().any(|&t| t);
    let opaque: Vec<Px> = px.iter().zip(&transparent).filter(|(_, t)| !**t).map(|(p, _)| *p).collect();
    if opaque.is_empty() {
        // all transparent: c0 <= c1, every index 3
        return [0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF];
    }
    let weights4 = [0.0f32, 1.0, 1.0 / 3.0, 2.0 / 3.0];
    let weights3 = [0.0f32, 1.0, 0.5];
    let (mut e0, mut e1) = ends(&opaque, 3);
    let mut best: Option<(f32, u16, u16, [u8; 16])> = None;
    for _ in 0..3 {
        let (mut c0, mut c1) = (to565(&e0), to565(&e1));
        // the mode is set by the order of the endpoints
        if three {
            if c0 > c1 {
                std::mem::swap(&mut c0, &mut c1);
            }
        } else if c0 < c1 {
            std::mem::swap(&mut c0, &mut c1);
        }
        let pal = palette(c0, c1);
        let n = if three { 3 } else { 4 };
        let mut idx = [0u8; 16];
        let mut err = 0f32;
        for i in 0..16 {
            if transparent[i] {
                idx[i] = 3;
                continue;
            }
            let (k, d) = (0..n).map(|k| (k, dist(&px[i], &pal[k], 3))).min_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
            idx[i] = k as u8;
            err += d;
        }
        if !three && c0 == c1 {
            idx = [0; 16];
        }
        if best.as_ref().map(|b| err < b.0).unwrap_or(true) {
            best = Some((err, c0, c1, idx));
        }
        // least squares on the chosen indices for the next round
        let wt: Vec<f32> = (0..16).filter(|&i| !transparent[i]).map(|i| if three { weights3[idx[i] as usize] } else { weights4[idx[i] as usize] }).collect();
        // the weights belong to c0/c1 as stored: map back to e0/e1
        match refine(&opaque, &wt, 3) {
            Some((a, b)) => {
                e0 = a;
                e1 = b;
            }
            None => break,
        }
    }
    let (_, c0, c1, idx) = best.unwrap();
    let mut out = [0u8; 8];
    out[0..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    let bits: u32 = idx.iter().enumerate().fold(0, |acc, (i, &k)| acc | (k as u32) << (2 * i));
    out[4..8].copy_from_slice(&bits.to_le_bytes());
    out
}

/// A BC3 alpha block (8 bytes): the better of the 8-step and the 6-step (with 0 and 255) mode.
fn alpha_block(b: &[[u8; 4]; 16]) -> [u8; 8] {
    let a: Vec<i32> = b.iter().map(|p| p[3] as i32).collect();
    let pal8 = |a0: i32, a1: i32| -> [i32; 8] {
        let mut p = [a0, a1, 0, 0, 0, 0, 0, 0];
        for k in 1..7 {
            p[k + 1] = ((7 - k) as i32 * a0 + k as i32 * a1) / 7;
        }
        p
    };
    let pal6 = |a0: i32, a1: i32| -> [i32; 8] {
        let mut p = [a0, a1, 0, 0, 0, 0, 0, 255];
        for k in 1..5 {
            p[k + 1] = ((5 - k) as i32 * a0 + k as i32 * a1) / 5;
        }
        p
    };
    let fit = |pal: [i32; 8]| -> (i32, [u8; 16]) {
        let mut idx = [0u8; 16];
        let mut err = 0;
        for i in 0..16 {
            let (k, d) = (0..8).map(|k| (k, (a[i] - pal[k]).abs())).min_by_key(|x| x.1).unwrap();
            idx[i] = k as u8;
            err += d * d;
        }
        (err, idx)
    };
    let (mx, mn) = (*a.iter().max().unwrap(), *a.iter().min().unwrap());
    let mut cands = vec![];
    if mx > mn {
        let (e, i) = fit(pal8(mx, mn));
        cands.push((e, mx as u8, mn as u8, i));
    }
    // 6-step: the endpoints from the values that are not 0 or 255
    let inner: Vec<i32> = a.iter().copied().filter(|&v| v != 0 && v != 255).collect();
    let (imx, imn) = (inner.iter().copied().max().unwrap_or(mx), inner.iter().copied().min().unwrap_or(mn));
    let (e, i) = fit(pal6(imn, imx));
    cands.push((e, imn as u8, imx as u8, i));
    let (_, a0, a1, idx) = cands.into_iter().min_by_key(|c| c.0).unwrap();
    let mut out = [0u8; 8];
    out[0] = a0;
    out[1] = a1;
    let bits: u64 = idx.iter().enumerate().fold(0, |acc, (i, &k)| acc | (k as u64) << (3 * i));
    out[2..8].copy_from_slice(&bits.to_le_bytes()[..6]);
    out
}

// ---------------------------------------------------------------- BC7 mode 6

const W4: [u32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

/// The colour of fully transparent pixels does not matter: they get the mean colour of the others, so they do
/// not pull the endpoints (their error counts only in alpha).
fn dont_care(b: &[[u8; 4]; 16]) -> [[u8; 4]; 16] {
    let vis: Vec<&[u8; 4]> = b.iter().filter(|p| p[3] > 0).collect();
    if vis.is_empty() || vis.len() == 16 {
        return *b;
    }
    let n = vis.len() as u32;
    let m: [u8; 3] = std::array::from_fn(|c| (vis.iter().map(|p| p[c] as u32).sum::<u32>() / n) as u8);
    let mut o = *b;
    for p in o.iter_mut().filter(|p| p[3] == 0) {
        p[..3].copy_from_slice(&m);
    }
    o
}

fn bc7_block(b0: &[[u8; 4]; 16]) -> [u8; 16] {
    let (e6, m6) = bc7_mode6(b0);
    // transparency in the block: mode 5 keeps alpha apart from the colours
    if b0.iter().any(|p| p[3] != 255) {
        let (e5, m5) = bc7_mode5(b0);
        if e5 < e6 {
            return m5;
        }
    }
    m6
}

const W2: [u32; 4] = [0, 21, 43, 64];

/// Mode 5: colours on one line (7-bit endpoints, 2-bit indices), alpha on its own (8-bit, 2-bit indices).
fn bc7_mode5(b0: &[[u8; 4]; 16]) -> (u32, [u8; 16]) {
    let clear: [bool; 16] = std::array::from_fn(|i| b0[i][3] == 0);
    let b = &dont_care(b0);
    let px: Vec<Px> = b.iter().map(|p| [p[0] as f32, p[1] as f32, p[2] as f32, 255.0]).collect();
    let (mut e0, mut e1) = ends(&px, 3);
    let expand = |q: u8| -> u32 { ((q << 1) | (q >> 6)) as u32 };
    let mut best: Option<(u32, [u8; 3], [u8; 3], [u8; 16])> = None;
    for round in 0..3 {
        let q = |e: &Px| -> [u8; 3] { std::array::from_fn(|c| (e[c] * 127.0 / 255.0).round().clamp(0.0, 127.0) as u8) };
        let (a, bq) = (q(&e0), q(&e1));
        let pal: [[u32; 3]; 4] = std::array::from_fn(|k| std::array::from_fn(|c| ((64 - W2[k]) * expand(a[c]) + W2[k] * expand(bq[c]) + 32) >> 6));
        let mut idx = [0u8; 16];
        let mut err = 0u32;
        for i in 0..16 {
            if clear[i] {
                continue;
            }
            let (k, d) = (0..4).map(|k| (k, (0..3).map(|c| { let x = b[i][c] as i32 - pal[k][c] as i32; (x * x) as u32 }).sum::<u32>())).min_by_key(|x| x.1).unwrap();
            idx[i] = k as u8;
            err += d;
        }
        if best.as_ref().map(|x| err < x.0).unwrap_or(true) {
            best = Some((err, a, bq, idx));
        }
        if round == 2 {
            break;
        }
        let (_, _, _, idx) = best.unwrap();
        let (pts, wt): (Vec<Px>, Vec<f32>) = (0..16).filter(|&i| !clear[i]).map(|i| (px[i], W2[idx[i] as usize] as f32 / 64.0)).unzip();
        match refine(&pts, &wt, 3) {
            Some((x, y)) => {
                e0 = x;
                e1 = y;
            }
            None => break,
        }
    }
    let (cerr, mut ca, mut cb, mut cidx) = best.unwrap();
    // alpha: the two ends and the nearest of the four steps
    let (amx, amn) = (b.iter().map(|p| p[3]).max().unwrap(), b.iter().map(|p| p[3]).min().unwrap());
    let (mut a0, mut a1) = (amn, amx);
    let apal: [u32; 4] = std::array::from_fn(|k| ((64 - W2[k]) * a0 as u32 + W2[k] * a1 as u32 + 32) >> 6);
    let mut aidx = [0u8; 16];
    let mut aerr = 0u32;
    for i in 0..16 {
        let (k, d) = (0..4).map(|k| (k, { let x = b[i][3] as i32 - apal[k] as i32; (x * x) as u32 })).min_by_key(|x| x.1).unwrap();
        aidx[i] = k as u8;
        aerr += d;
    }
    // the first index of each set must have its top bit clear
    if cidx[0] >= 2 {
        std::mem::swap(&mut ca, &mut cb);
        cidx.iter_mut().for_each(|k| *k = 3 - *k);
    }
    if aidx[0] >= 2 {
        std::mem::swap(&mut a0, &mut a1);
        aidx.iter_mut().for_each(|k| *k = 3 - *k);
    }
    // mode 5 = 0b100000 (6 bits), rotation (2), R0 R1 G0 G1 B0 B1 (7 each), A0 A1 (8 each), colour and alpha indices
    let mut v: u128 = 1 << 5;
    let mut pos = 8;
    let mut put = |val: u32, n: u32| {
        v |= (val as u128) << pos;
        pos += n;
    };
    for c in 0..3 {
        put(ca[c] as u32, 7);
        put(cb[c] as u32, 7);
    }
    put(a0 as u32, 8);
    put(a1 as u32, 8);
    for (i, &k) in cidx.iter().enumerate() {
        put(k as u32, if i == 0 { 1 } else { 2 });
    }
    for (i, &k) in aidx.iter().enumerate() {
        put(k as u32, if i == 0 { 1 } else { 2 });
    }
    (cerr + aerr, v.to_le_bytes())
}

/// Mode 6: RGBA on one line, 7-bit endpoints with a p-bit each, 4-bit indices.
fn bc7_mode6(b0: &[[u8; 4]; 16]) -> (u32, [u8; 16]) {
    let clear: [bool; 16] = std::array::from_fn(|i| b0[i][3] == 0);
    let b = &dont_care(b0);
    let px: Vec<Px> = b.iter().map(|p| [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]).collect();
    let (mut e0, mut e1) = ends(&px, 4);
    // ends() keeps alpha at 255 only for dims 3; here 4 dims are fitted
    let mut best: Option<(u32, [u8; 4], [u8; 4], [u8; 16])> = None;
    for round in 0..3 {
        // the 7-bit endpoints with their p-bits (all four choices)
        for pb in 0..4u8 {
            let (p0, p1) = (pb & 1, pb >> 1);
            let q = |e: &Px, p: u8| -> [u8; 4] { std::array::from_fn(|c| ((((e[c] - p as f32) / 2.0).round().clamp(0.0, 127.0) as u8) << 1) | p) };
            let (a, bq) = (q(&e0, p0), q(&e1, p1));
            let pal: [[u32; 4]; 16] = std::array::from_fn(|k| std::array::from_fn(|c| ((64 - W4[k]) * a[c] as u32 + W4[k] * bq[c] as u32 + 32) >> 6));
            let mut idx = [0u8; 16];
            let mut err = 0u32;
            for i in 0..16 {
                let (k, d) = (0..16)
                    .map(|k| {
                        // a transparent pixel only needs its alpha
                        let d: u32 = (if clear[i] { 3..4 } else { 0..4 }).map(|c| {
                            let x = b[i][c] as i32 - pal[k][c] as i32;
                            (x * x) as u32
                        }).sum();
                        (k, d)
                    })
                    .min_by_key(|x| x.1)
                    .unwrap();
                idx[i] = k as u8;
                err += d;
            }
            if best.as_ref().map(|x| err < x.0).unwrap_or(true) {
                best = Some((err, a, bq, idx));
            }
        }
        if round == 2 {
            break;
        }
        let (_, _, _, idx) = best.unwrap();
        let wt: Vec<f32> = idx.iter().map(|&k| W4[k as usize] as f32 / 64.0).collect();
        match refine(&px, &wt, 4) {
            Some((a, b)) => {
                e0 = a;
                e1 = b;
            }
            None => break,
        }
    }
    let (err6, mut a, mut bq, mut idx) = best.unwrap();
    // the first index must have its top bit clear: swap the endpoints when it does not
    if idx[0] >= 8 {
        std::mem::swap(&mut a, &mut bq);
        for k in idx.iter_mut() {
            *k = 15 - *k;
        }
    }
    // bits from the lowest: mode 6 = 0b1000000 (7 bits), R0 R1 G0 G1 B0 B1 A0 A1 (7 each), P0, P1, indices
    let mut v: u128 = 1 << 6;
    let mut pos = 7;
    let mut put = |val: u32, n: u32| {
        v |= (val as u128) << pos;
        pos += n;
    };
    for c in 0..4 {
        put((a[c] >> 1) as u32, 7);
        put((bq[c] >> 1) as u32, 7);
    }
    put((a[0] & 1) as u32, 1);
    put((bq[0] & 1) as u32, 1);
    for (i, &k) in idx.iter().enumerate() {
        put(k as u32, if i == 0 { 3 } else { 4 });
    }
    (err6, v.to_le_bytes())
}

// ---------------------------------------------------------------- the file

fn level_size(w: usize, h: usize, fmt: DdsFormat) -> usize {
    match fmt {
        DdsFormat::Bgra => w * h * 4,
        DdsFormat::Bc1 => w.div_ceil(4).max(1) * h.div_ceil(4).max(1) * 8,
        _ => w.div_ceil(4).max(1) * h.div_ceil(4).max(1) * 16,
    }
}

/// One level, added to the end of `d` (no copy of a big picture's data).
fn level_data(img: &Image, fmt: DdsFormat, d: &mut Vec<u8>) {
    let (w, h) = (img.w as usize, img.h as usize);
    let at = d.len();
    d.resize(at + level_size(w, h, fmt), 0);
    let out = &mut d[at..];
    if fmt == DdsFormat::Bgra {
        for (o, p) in out.chunks_exact_mut(4).zip(img.rgba.chunks_exact(4)) {
            o.copy_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
        return;
    }
    let (bw, bh) = (w.div_ceil(4).max(1), h.div_ceil(4).max(1));
    let bs = if fmt == DdsFormat::Bc1 { 8 } else { 16 };
    let threads = super::threads_for(w * h / 4, 16);
    let rows_per = bh.div_ceil(threads).max(1);
    super::par_chunks(out, rows_per * bw * bs, |k, chunk| {
        for (r, row) in chunk.chunks_mut(bw * bs).enumerate() {
            let by = k * rows_per + r;
            for bx in 0..bw {
                let b = block(img, bx, by);
                let o = &mut row[bx * bs..(bx + 1) * bs];
                match fmt {
                    DdsFormat::Bc1 => o.copy_from_slice(&color_block(&b, true)),
                    DdsFormat::Bc3 => {
                        o[..8].copy_from_slice(&alpha_block(&b));
                        o[8..].copy_from_slice(&color_block(&dont_care(&b), false));
                    }
                    _ => o.copy_from_slice(&bc7_block(&b)),
                }
            }
        }
    });
}

/// DDS file; `mips`: the full chain of smaller levels down to 1 × 1.
/// `filter`: how the smaller levels are made.
#[cfg(test)]
pub fn dds(img: &Image, fmt: DdsFormat, mips: bool, filter: super::encode::Resample) -> Vec<u8> {
    let mut c = std::io::Cursor::new(Vec::new());
    dds_stream(&mut super::stream::ImageRows::raw(img), fmt, mips, filter, &mut c).unwrap();
    c.into_inner()
}

/// One level of a DDS being written: the rows passing through are packed in bands and written at the
/// level's place in the file.
struct Level<'a, 'w> {
    inner: Box<dyn super::stream::RowSource + 'a>,
    fmt: DdsFormat,
    at: u64,
    band: Vec<u8>,
    /// rows that have passed
    seen: usize,
    wr: &'a std::cell::RefCell<&'w mut dyn super::encode::WriteSeek>,
    err: &'a std::cell::Cell<Option<std::io::Error>>,
}

impl Level<'_, '_> {
    fn pack(&mut self, rows: usize) {
        use std::io::SeekFrom;
        let w = self.inner.width();
        if rows == 0 {
            return;
        }
        let rest = self.band.split_off(rows * w * 4);
        let img = Image { w: w as u32, h: rows as u32, rgba: std::mem::replace(&mut self.band, rest) };
        let mut d = Vec::new();
        level_data(&img, self.fmt, &mut d);
        let mut wr = self.wr.borrow_mut();
        if let Err(e) = wr.seek(SeekFrom::Start(self.at)).and_then(|_| wr.write_all(&d)) {
            self.err.set(Some(e));
        }
        self.at += d.len() as u64;
    }
}

impl super::stream::RowSource for Level<'_, '_> {
    fn width(&self) -> usize {
        self.inner.width()
    }
    fn height(&self) -> usize {
        self.inner.height()
    }
    fn read(&mut self, out: &mut Vec<u8>, max: usize) -> usize {
        let at = out.len();
        let n = self.inner.read(out, max);
        self.band.extend_from_slice(&out[at..]);
        self.seen += n;
        // bands of 64 rows: whole blocks, and enough of them for the cores; the rest at the end
        let rows = self.band.len() / (self.width() * 4);
        if n == 0 || self.seen >= self.height() {
            self.pack(rows);
        } else if rows >= 64 {
            self.pack(rows / 4 * 4);
        }
        n
    }
    fn restart(&mut self) {}
    fn alpha(&self) -> bool {
        self.inner.alpha()
    }
    fn grey(&self) -> bool {
        self.inner.grey()
    }
}

/// DDS of the rows of `src`; `mips`: the full chain of smaller levels down to 1 × 1, each made from the one
/// before as its rows pass (the picture is read once and never held whole).
pub fn dds_stream(src: &mut dyn super::stream::RowSource, fmt: DdsFormat, mips: bool, filter: super::encode::Resample, wr: &mut dyn super::encode::WriteSeek) -> std::io::Result<()> {
    let (w, h) = (src.width() as u32, src.height() as u32);
    // the sizes of all levels, so the file is made in one buffer
    let mut sizes = vec![(w, h)];
    while mips && sizes.last().map(|&(a, b)| a > 1 || b > 1).unwrap() {
        let (a, b) = *sizes.last().unwrap();
        sizes.push(((a / 2).max(1), (b / 2).max(1)));
    }
    let compressed = fmt != DdsFormat::Bgra;
    let mut d = Vec::with_capacity(148);
    let u = |d: &mut Vec<u8>, v: u32| d.extend_from_slice(&v.to_le_bytes());
    d.extend_from_slice(b"DDS ");
    u(&mut d, 124);
    let mut flags = 0x1 | 0x2 | 0x4 | 0x1000;
    flags |= if compressed { 0x80000 } else { 0x8 };
    if mips {
        flags |= 0x20000;
    }
    u(&mut d, flags);
    u(&mut d, h);
    u(&mut d, w);
    u(&mut d, if compressed { level_size(w as usize, h as usize, fmt) as u32 } else { w * 4 });
    u(&mut d, 0);
    u(&mut d, if mips { sizes.len() as u32 } else { 0 });
    for _ in 0..11 {
        u(&mut d, 0);
    }
    // pixel format
    u(&mut d, 32);
    if compressed {
        u(&mut d, 0x4);
        d.extend_from_slice(match fmt {
            DdsFormat::Bc1 => b"DXT1",
            DdsFormat::Bc3 => b"DXT5",
            _ => b"DX10",
        });
        for _ in 0..5 {
            u(&mut d, 0);
        }
    } else {
        u(&mut d, 0x41);
        u(&mut d, 0);
        for m in [32u32, 0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
            u(&mut d, m);
        }
    }
    u(&mut d, 0x1000 | if mips { 0x8 | 0x40_0000 } else { 0 });
    for _ in 0..4 {
        u(&mut d, 0);
    }
    if fmt == DdsFormat::Bc7 {
        // DX10 header: BC7_UNORM, 2D texture, one item
        for v in [98u32, 3, 0, 1, 0] {
            u(&mut d, v);
        }
    }
    wr.write_all(&d)?;
    let mut at = d.len() as u64;
    let wr = std::cell::RefCell::new(wr);
    let err = std::cell::Cell::new(None);
    let mut chain: Box<dyn super::stream::RowSource + '_> = Box::new(src);
    for (k, &(a, b)) in sizes.iter().enumerate() {
        if k > 0 {
            chain = Box::new(super::stream::Resized::new(chain, a as usize, b as usize, filter));
        }
        chain = Box::new(Level { inner: chain, fmt, at, band: Vec::new(), seen: 0, wr: &wr, err: &err });
        at += level_size(a as usize, b as usize, fmt) as u64;
    }
    // pulling the smallest level drives all of them
    let mut rows = Vec::new();
    while chain.read(&mut rows, 64) > 0 {
        rows.clear();
    }
    drop(chain);
    if let Some(e) = err.take() {
        return Err(e);
    }
    let wr = wr.into_inner();
    wr.seek(std::io::SeekFrom::Start(at)).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PSNR of what is seen: colours weighted by alpha (premultiplied), and the alpha itself
    fn psnr(a: &Image, b: &Image) -> f64 {
        let pm = |p: &[u8]| -> [f64; 4] { let k = p[3] as f64 / 255.0; [p[0] as f64 * k, p[1] as f64 * k, p[2] as f64 * k, p[3] as f64] };
        let mse: f64 = a.rgba.chunks_exact(4).zip(b.rgba.chunks_exact(4)).map(|(x, y)| {
            let (x, y) = (pm(x), pm(y));
            (0..4).map(|c| (x[c] - y[c]).powi(2)).sum::<f64>()
        }).sum::<f64>() / a.rgba.len() as f64;
        if mse == 0.0 { 99.0 } else { 10.0 * (255.0f64 * 255.0 / mse).log10() }
    }

    fn sample(w: u32, h: u32, alpha: bool) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                let r = (128.0 + 100.0 * ((x as f32) / 9.0).sin()) as u8;
                let g = (y * 255 / h.max(1)) as u8;
                let b = ((x + y) * 2 % 256) as u8;
                let a = if alpha { (x * 255 / w.max(1)) as u8 } else { 255 };
                img.rgba[o..o + 4].copy_from_slice(&[r, g, b, a]);
            }
        }
        img
    }

    #[test]
    fn round_trip_quality() {
        for (fmt, alpha, min_psnr) in [(DdsFormat::Bc1, false, 30.0), (DdsFormat::Bc3, true, 30.0), (DdsFormat::Bc7, true, 38.0), (DdsFormat::Bgra, true, 99.0)] {
            let img = sample(70, 45, alpha);
            let d = dds(&img, fmt, true, crate::decode::encode::Resample::Lanczos);
            let p = crate::decode::decode(&d, "dds").ok().unwrap_or_else(|| panic!("{:?}", fmt));
            assert_eq!((p.image.w, p.image.h), (70, 45));
            let q = psnr(&img, &p.image);
            println!("{:?}: PSNR {:.1} dB, {} mips, {} bytes", fmt, q, p.mips.len(), d.len());
            assert!(q >= min_psnr, "{:?} PSNR {:.1}", fmt, q);
            assert_eq!(p.mips.len(), 6, "{:?}", fmt); // 35×22, 17×11, 8×5, 4×2, 2×1, 1×1
        }
        // BC1 with transparency: transparent pixels stay transparent
        let mut img = sample(16, 16, false);
        for p in img.rgba.chunks_exact_mut(4).step_by(3) {
            p[3] = 0;
        }
        let p = crate::decode::decode(&dds(&img, DdsFormat::Bc1, false, crate::decode::encode::Resample::Lanczos), "dds").ok().unwrap();
        assert!(img.rgba.chunks_exact(4).zip(p.image.rgba.chunks_exact(4)).all(|(a, b)| (a[3] == 0) == (b[3] == 0)));
    }

    /// DDS_FILES="a b" DDS_OUT=dir: real pictures in every format (PSNR, time)
    #[test]
    #[ignore]
    fn photos() {
        let out = std::env::var("DDS_OUT").unwrap();
        for f in std::env::var("DDS_FILES").unwrap().split_whitespace() {
            let d = std::fs::read(f).unwrap();
            let ext = std::path::Path::new(f).extension().unwrap().to_string_lossy().to_lowercase();
            let img = crate::decode::decode(&d, &ext).ok().unwrap().image;
            let name = std::path::Path::new(f).file_stem().unwrap().to_string_lossy().to_string();
            for fmt in [DdsFormat::Bc1, DdsFormat::Bc3, DdsFormat::Bc7] {
                let t = std::time::Instant::now();
                let dd = dds(&img, fmt, true, crate::decode::encode::Resample::Lanczos);
                let el = t.elapsed();
                let back = crate::decode::decode(&dd, "dds").ok().unwrap().image;
                println!("{} {}x{} {:?}: PSNR {:.1} dB, {:?}", name, img.w, img.h, fmt, psnr(&img, &back), el);
                std::fs::write(format!("{}/{}_{:?}.dds", out, name, fmt), dd).unwrap();
            }
        }
    }
}
