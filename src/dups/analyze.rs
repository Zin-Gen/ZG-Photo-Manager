// The analysis of one picture for the duplicate search (ported from Pixel Sorter): a perceptual hash that does
// not depend on size, format or compression, and the measures the copies of a group are ranked by.
use super::look;
use crate::decode::{self, jpeg::Coefs, Image};

/// The picture is reduced to 17 × 16 grey cells; the hash is 16 × 16 = 256 bits (horizontal gradient, "dHash").
pub const HASH_COLS: usize = 17;
pub const HASH_ROWS: usize = 16;
pub const HASH_WORDS: usize = 4;
/// A gradient bit is set only when the left cell is brighter than the right one by more than this
/// (× 16 grey levels = 2 levels), so noise in flat areas does not flip bits.
const DEADBAND: i32 = 32;
/// Standard deviation (grey levels) below which an 8 × 8 luma block counts as flat.
pub const COEF_SIGMA: f64 = 2.0;

/// Statistics of the grey picture, measured while it is reduced.
#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub struct Stats {
    /// squared differences at distance 1 over distance 4 (low: smooth, probably enlarged)
    pub fine: f64,
    /// log2 of the squared differences at distance 2 over distance 1
    pub slope: f64,
    /// strength of an 8 × 8 block grid (left by JPEG compression; 1 = none)
    pub block: f64,
    /// share of flat 8 × 8 blocks (-1 = not measured)
    pub flat_blocks: f64,
}

/// What the analysis found out about one picture.
#[derive(Clone, Debug, Default)]
pub struct Analysis {
    pub hash: [u64; HASH_WORDS],
    /// average grey level of the reduced picture
    pub mean: i32,
    pub fine: f64,
    pub slope: f64,
    /// estimated compression quality 0–100 (100 = lossless) and a note ("JPEG ~q85 4:2:0")
    pub quality: u32,
    pub note: String,
    /// share of flat luma blocks; -1 = unknown
    pub coef_flat: f64,
    pub look: Option<[f64; look::LOOK_N]>,
    pub map: Option<Vec<u8>>,
}

/// The sums a reduction collects (by the processor or the GPU).
#[derive(Default, Clone, PartialEq, Debug)]
pub struct Sums {
    pub w: usize,
    pub h: usize,
    pub sum: Vec<i64>,
    pub cnt: Vec<i64>,
    pub h1: i64,
    pub h4: i64,
    pub v1: i64,
    pub v4: i64,
    pub h2: i64,
    pub v2: i64,
    pub ph_h: [i64; 8],
    pub ph_v: [i64; 8],
}

/// Reduces an upright RGBA picture to the grey cells by exact area averaging (transparent pixels over white),
/// measuring the fine-detail ratio, the slope, the block grid and the flat blocks on the way.
pub fn reduce(img: &Image) -> (Vec<i32>, Stats) {
    let (w, h) = (img.w as usize, img.h as usize);
    let mut s = Sums { w, h, sum: vec![0; HASH_COLS * HASH_ROWS], cnt: vec![0; HASH_COLS * HASH_ROWS], ..Default::default() };
    let col_cell: Vec<usize> = (0..w).map(|x| (HASH_COLS - 1).min(x * HASH_COLS / w)).collect();
    let mut ring = vec![vec![0u8; w]; 5];
    let wb = w / 8;
    let (mut blk_sum, mut blk_sq) = (vec![0i64; wb + 1], vec![0i64; wb + 1]);
    let (mut flat_n, mut flat_all) = (0i64, 0i64);
    for y in 0..h {
        let row = &img.rgba[y * w * 4..(y + 1) * w * 4];
        let rc = (HASH_ROWS - 1).min(y * HASH_ROWS / h) * HASH_COLS;
        {
            let g = &mut ring[y % 5];
            for x in 0..w {
                let grey = look::grey_on_white(&row[x * 4..x * 4 + 4]);
                g[x] = grey as u8;
                let c = rc + col_cell[x];
                s.sum[c] += grey as i64;
                s.cnt[c] += 1;
            }
        }
        let g = &ring[y % 5];
        if (y >> 3) & 1 == 0 && y < (h / 8) * 8 {
            for x in 0..wb * 8 {
                if (x >> 3) & 1 == 0 {
                    let gv = g[x] as i64;
                    blk_sum[x >> 3] += gv;
                    blk_sq[x >> 3] += gv * gv;
                }
            }
            if y & 7 == 7 {
                for bx in (0..wb).step_by(2) {
                    let var = (blk_sq[bx] as f64 - blk_sum[bx] as f64 * blk_sum[bx] as f64 / 64.0) / 64.0;
                    flat_all += 1;
                    if var < 4.0 {
                        flat_n += 1;
                    }
                    blk_sum[bx] = 0;
                    blk_sq[bx] = 0;
                }
            }
        }
        for x in 1..w {
            let d = g[x] as i64 - g[x - 1] as i64;
            s.h1 += d * d;
            s.ph_h[x & 7] += d.abs();
            if x >= 2 {
                let e = g[x] as i64 - g[x - 2] as i64;
                s.h2 += e * e;
            }
            if x >= 4 {
                let e = g[x] as i64 - g[x - 4] as i64;
                s.h4 += e * e;
            }
        }
        if y >= 1 {
            let p1 = &ring[(y - 1) % 5];
            let (mut qa, mut qs) = (0i64, 0i64);
            for x in 0..w {
                let d = g[x] as i64 - p1[x] as i64;
                qa += d * d;
                qs += d.abs();
            }
            s.v1 += qa;
            s.ph_v[y & 7] += qs;
        }
        if y >= 2 {
            let p2 = &ring[(y - 2) % 5];
            s.v2 += (0..w).map(|x| (g[x] as i64 - p2[x] as i64).pow(2)).sum::<i64>();
        }
        if y >= 4 {
            let p4 = &ring[(y - 4) % 5];
            s.v4 += (0..w).map(|x| (g[x] as i64 - p4[x] as i64).pow(2)).sum::<i64>();
        }
    }
    let (cells, mut st) = finish(&s);
    st.flat_blocks = if flat_all > 0 { flat_n as f64 / flat_all as f64 } else { -1.0 };
    (cells, st)
}

/// The grey cells (× 16) and the statistics from the sums.
pub fn finish(s: &Sums) -> (Vec<i32>, Stats) {
    let (w, h) = (s.w, s.h);
    let res: Vec<i32> = s.sum.iter().zip(&s.cnt).map(|(&sm, &c)| if c == 0 { 0 } else { ((sm * 16 + c / 2) / c) as i32 }).collect();
    let mut st = Stats { block: 1.0, flat_blocks: -1.0, ..Default::default() };
    if w >= 16 && h >= 16 {
        let (nh1, nh2, nh4) = ((h * (w - 1)) as f64, (h * w.saturating_sub(2)) as f64, (h * w.saturating_sub(4)) as f64);
        let (nv1, nv2, nv4) = (((h - 1) * w) as f64, (h.saturating_sub(2) * w) as f64, (h.saturating_sub(4) * w) as f64);
        let d1 = (s.h1 as f64 / nh1 + s.v1 as f64 / nv1) / 2.0;
        let d4 = (s.h4 as f64 / nh4 + s.v4 as f64 / nv4) / 2.0;
        st.fine = if d4 > 0.0 { d1 / d4 } else { 0.0 };
        let d2 = (s.h2 as f64 / nh2 + s.v2 as f64 / nv2) / 2.0;
        st.slope = if d1 > 0.0 && d2 > 0.0 { (d2 / d1).log2() } else { 0.0 };
    }
    // a JPEG leaves block edges in both directions
    if w >= 64 && h >= 64 {
        st.block = phase_ratio(&s.ph_h).min(phase_ratio(&s.ph_v));
    }
    (res, st)
}

/// The strongest of the 8 positions of the block grid against the average of the others (1 = no grid).
fn phase_ratio(ph: &[i64; 8]) -> f64 {
    let mut mi = 0;
    for i in 1..8 {
        if ph[i] > ph[mi] {
            mi = i;
        }
    }
    let (mut others, mut second) = (0i64, 0i64);
    for i in 0..8 {
        if i != mi {
            others += ph[i];
            second = second.max(ph[i]);
        }
    }
    // a JPEG grid has ONE strong position; enlarged pictures show several equal ones
    if (ph[mi] as f64) < 1.04 * second as f64 {
        return 1.0;
    }
    let mo = others as f64 / 7.0;
    if mo > 0.0 { ph[mi] as f64 / mo } else { 1.0 }
}

/// The quality estimate (0–100, 100 = lossless) and a short note.
fn quality(d: &[u8], fmt: &str, st: &Stats) -> (u32, String) {
    if fmt == "JPEG" {
        return decode::jpeg::quality_info(d);
    }
    if fmt == "WEBP" {
        if decode::webp::is_lossless(d) {
            return (100, "WebP lossless".into());
        }
        let q = decode::webp::quality_of(decode::webp::LAST_Q.with(|c| c.get()).max(0));
        return (q, format!("WebP lossy ~q{}", q));
    }
    if fmt == "AVIF" {
        let q = 100 - decode::avif::LAST_Q.with(|c| c.get()).min(255) * 100 / 255;
        return (q, if q == 100 { "AVIF lossless".into() } else { format!("AVIF lossy ~q{}", q) });
    }
    let (mut q, mut note) = (100u32, "lossless".to_string());
    // lossless containers: the 8 × 8 block edges an earlier JPEG compression left
    let b = st.block;
    if b >= 1.10 {
        q = if b < 1.15 { 80 } else if b < 1.25 { 70 } else if b < 1.4 { 55 } else if b < 1.6 { 40 } else { 28 };
        note = format!("JPEG artifacts ~q{}", q);
    }
    if fmt == "GIF" {
        q = q.min(80);
        note = if note == "lossless" { "GIF (256 colors)".into() } else { note + ", GIF" };
    }
    (q, note)
}

/// The hash and the mean from the grey cells.
pub fn hash_of(cells: &[i32]) -> ([u64; HASH_WORDS], i32) {
    let mut hash = [0u64; HASH_WORDS];
    let mut sum = 0i64;
    for y in 0..HASH_ROWS {
        for x in 0..HASH_COLS {
            let cur = cells[y * HASH_COLS + x];
            sum += cur as i64;
            if x < HASH_COLS - 1 {
                let bit = y * (HASH_COLS - 1) + x;
                if cur > cells[y * HASH_COLS + x + 1] + DEADBAND {
                    hash[bit >> 6] |= 1u64 << (bit & 63);
                }
            }
        }
    }
    (hash, (sum / (HASH_COLS * HASH_ROWS * 16) as i64) as i32)
}

/// Analyses the file's data. `gpu`: let the GPU reconstruct a JPEG's pixels (None = the processor).
pub fn analyze(d: &[u8], ext: &str, gpu: Option<&super::gpu::Gpu>) -> Option<Analysis> {
    let fmt = decode::sniff(d, ext)?;
    let mut look = None;
    let mut map = None;
    let mut coef_flat = -1.0;
    let mut reduced: Option<(Vec<i32>, Stats)> = None;
    let from_coefs = |c: &Coefs, look: &mut Option<[f64; look::LOOK_N]>, map: &mut Option<Vec<u8>>, coef_flat: &mut f64| {
        if let Some(f) = look::coef_flat(c, COEF_SIGMA) {
            *coef_flat = f;
        }
        *look = look::look_from_coefs(c);
        *map = look::map_from_coefs(c);
    };
    if fmt == "JPEG" {
        if let Some(g) = gpu {
            // the processor decodes the Huffman data, the GPU makes the pixels and the sums
            if let Some(c) = decode::jpeg::decode_coefs(d) {
                from_coefs(&c, &mut look, &mut map, &mut coef_flat);
                reduced = g.reduce(&c, d).map(|s| finish(&s));
            }
        }
    }
    if reduced.is_none() {
        let (img, coefs) = if fmt == "JPEG" {
            let (img, c) = std::panic::catch_unwind(|| decode::jpeg::decode_with_coefs(d)).ok().flatten()?;
            let o = decode::jpeg::orientation(d);
            (if o > 1 { decode::orient(&img, o) } else { img }, c)
        } else {
            let s = decode::decode_source(d, ext).ok()?;
            (if s.orientation > 1 { decode::orient(&s.image, s.orientation) } else { s.image }, None)
        };
        let (w, h) = (img.w as usize, img.h as usize);
        let (cells, st) = reduce(&img);
        if fmt == "JPEG" {
            if let Some(c) = &coefs {
                from_coefs(c, &mut look, &mut map, &mut coef_flat);
            }
        } else {
            look = look::look_from_pixels(&img.rgba, w, h);
            map = look::map_from_pixels(&img.rgba, w, h);
            coef_flat = st.flat_blocks;
        }
        reduced = Some((cells, st));
    }
    let (cells, st) = reduced?;
    if cells.len() < HASH_COLS * HASH_ROWS {
        return None;
    }
    let (hash, mean) = hash_of(&cells);
    let (quality, note) = quality(d, fmt, &st);
    Some(Analysis { hash, mean, fine: st.fine, slope: st.slope, quality, note, coef_flat, look, map })
}
